//! Read-only Drive v3 requests over an injected transport. No credentials or real transport here.

use crate::upload::google;
use crate::uri::{DriveUri, valid_segment};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};

pub(crate) const FILE_FIELDS: &str =
    "id,name,mimeType,parents,trashed,size,sha256Checksum,md5Checksum";
const FOLDER: &str = "application/vnd.google-apps.folder";
const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_LIST: usize = 100_000;
const MAX_PAGES: usize = 1_000;
const MAX_DEPTH: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Get {
    pub path: String,
    /// Pass as individual URL query values; do not concatenate into a raw URL.
    pub query: Vec<(&'static str, String)>,
}

pub struct Response<R> {
    pub status: u16,
    pub body: R,
}

pub trait Transport {
    type Body: Read;
    fn get(&mut self, request: Get) -> io::Result<Response<Self::Body>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Auth,
    Missing,
    Retryable,
    /// The account's storage or transfer quota is exhausted.
    Quota,
    Rejected,
    Malformed,
    Scope,
    TooManyResults,
    Ambiguous(Vec<String>),
    Unsupported,
    Unverifiable,
    Integrity,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Binary,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub bytes: Option<u64>,
    pub sha256: Option<[u8; 32]>,
    /// MD5 fallback for objects that report only MD5 (legacy uploads).
    /// SHA-256 always wins when both are present.
    pub md5: Option<[u8; 16]>,
    pub(crate) parents: Vec<String>,
    pub(crate) trashed: bool,
}

impl File {
    pub fn parents(&self) -> &[String] {
        &self.parents
    }
    pub fn trashed(&self) -> bool {
        self.trashed
    }

    /// An object that does not exist yet, so its ID is empty.
    pub(crate) fn planned_folder(name: &str) -> Self {
        Self {
            id: String::new(),
            name: name.to_owned(),
            kind: Kind::Folder,
            bytes: None,
            sha256: None,
            md5: None,
            parents: Vec::new(),
            trashed: false,
        }
    }

    pub(crate) fn planned_binary(name: &str, bytes: u64, sha256: [u8; 32]) -> Self {
        Self {
            kind: Kind::Binary,
            bytes: Some(bytes),
            sha256: Some(sha256),
            ..Self::planned_folder(name)
        }
    }
}

/// A file found below a folder, with its path from that folder.
#[derive(Debug, Clone)]
pub struct Node {
    pub path: Vec<String>,
    pub file: File,
}

/// How a tree walk treats siblings that share a name, which Drive allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameNames {
    Keep,
    Refuse,
}

enum Expected {
    Sha256(Sha256, [u8; 32]),
    Md5(md5::Md5, [u8; 16]),
}

/// Checks written bytes against a file's size and checksum. SHA-256 wins when
/// Drive reports both.
pub struct Verifier {
    expected: Expected,
    remaining: u64,
}

impl Verifier {
    pub fn new(file: &File) -> Result<Self, Error> {
        let expected = match (file.sha256, file.md5) {
            (Some(digest), _) => Expected::Sha256(Sha256::new(), digest),
            (None, Some(digest)) => Expected::Md5(md5::Md5::new(), digest),
            (None, None) => return Err(Error::Unverifiable),
        };
        Ok(Self {
            expected,
            remaining: file.bytes.ok_or(Error::Unverifiable)?,
        })
    }

    pub fn matches(self) -> bool {
        self.remaining == 0
            && match self.expected {
                Expected::Sha256(hash, digest) => hash.finalize().as_slice() == digest,
                Expected::Md5(hash, digest) => hash.finalize().as_slice() == digest,
            }
    }
}

impl Write for Verifier {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(io::ErrorKind::InvalidData)?;
        match &mut self.expected {
            Expected::Sha256(hash, _) => hash.update(bytes),
            Expected::Md5(hash, _) => hash.update(bytes),
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Root {
    alias: String,
    id: String,
}

impl Root {
    pub fn new(alias: String, id: String) -> Result<Self, Error> {
        if !crate::uri::valid_alias(&alias) || !valid_id(&id) {
            return Err(Error::Scope);
        }
        Ok(Self { alias, id })
    }

    pub fn alias(&self) -> &str {
        &self.alias
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

pub struct Drive<T> {
    transport: T,
}

impl<T: Transport> Drive<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Find a child of `parent` by exact name. Returns `Ok(None)` when
    /// no match exists and `Ambiguous` when more than one does. Callers
    /// must never pick the first of several.
    pub fn find_in(&mut self, parent: &str, name: &str) -> Result<Option<File>, Error> {
        validate_name(name)?;
        let matches = self.children(parent, Some(name))?;
        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.into_iter().next()),
            _ => Err(Error::Ambiguous(
                matches.into_iter().map(|f| f.id).collect(),
            )),
        }
    }

    /// Find a top-level folder by exact name. Returns `Ok(None)` when no
    /// folder matches and `Ambiguous` when more than one does. Callers must
    /// never pick the first of several.
    pub fn find_root_folder(&mut self, name: &str) -> Result<Option<File>, Error> {
        validate_name(name)?;
        let matches = self.children("root", Some(name))?;
        match matches.len() {
            0 => Ok(None),
            1 => {
                let Some(file) = matches.into_iter().next() else {
                    return Err(Error::Malformed);
                };
                if file.kind != Kind::Folder || file.trashed {
                    return Ok(None);
                }
                Ok(Some(file))
            }
            _ => Err(Error::Ambiguous(
                matches.into_iter().map(|f| f.id).collect(),
            )),
        }
    }

    /// Every file below a folder, depth first in name order. Folders appear
    /// only in the paths of the files they contain.
    pub fn tree(&mut self, folder_id: &str, same_names: SameNames) -> Result<Vec<Node>, Error> {
        let mut nodes = Vec::new();
        self.walk(folder_id, &mut Vec::new(), same_names, &mut nodes)?;
        Ok(nodes)
    }

    fn walk(
        &mut self,
        folder_id: &str,
        path: &mut Vec<String>,
        same_names: SameNames,
        nodes: &mut Vec<Node>,
    ) -> Result<(), Error> {
        if path.len() == MAX_DEPTH {
            return Err(Error::TooManyResults);
        }
        let children = self.children(folder_id, None)?;
        if same_names == SameNames::Refuse
            && let Some([a, b]) = children
                .array_windows()
                .find(|[a, b]| a.name == b.name)
        {
            return Err(Error::Ambiguous(vec![a.id.clone(), b.id.clone()]));
        }
        for file in children {
            path.push(file.name.clone());
            if file.kind == Kind::Folder {
                self.walk(&file.id, path, same_names, nodes)?;
            } else if nodes.len() == MAX_LIST {
                return Err(Error::TooManyResults);
            } else {
                nodes.push(Node {
                    path: path.clone(),
                    file,
                });
            }
            path.pop();
        }
        Ok(())
    }

    /// List the direct children of a folder.
    pub fn children_of(&mut self, folder_id: &str) -> Result<Vec<File>, Error> {
        self.children(folder_id, None)
    }

    pub fn stat(&mut self, root: &Root, uri: &DriveUri) -> Result<File, Error> {
        let (record, parent) = self.resolve(root, uri)?;
        let Some(parent) = parent else {
            return Ok(record);
        };
        let file = self.metadata(&record.id)?;
        if uri.is_directory() && file.kind != Kind::Folder {
            return Err(Error::Unsupported);
        }
        if file.trashed
            || !file.parents.contains(&parent)
            || file.name != record.name
            || file.kind != record.kind
        {
            return Err(Error::Scope);
        }
        Ok(file)
    }

    /// Stream a file into a staging sink. The caller must discard whatever was
    /// written unless this succeeds.
    pub fn download_file(&mut self, file: &File, stage: &mut dyn Write) -> Result<(), Error> {
        if file.kind != Kind::Binary {
            return Err(Error::Unsupported);
        }
        let mut verifier = Verifier::new(file)?;
        let mut body = self.request(Get {
            path: format!("/drive/v3/files/{}", file.id),
            query: vec![("alt", "media".into())],
        })?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let n = body.read(&mut buffer).map_err(|_| Error::Retryable)?;
            if n == 0 {
                break;
            }
            verifier
                .write_all(&buffer[..n])
                .map_err(|_| Error::Integrity)?;
            stage.write_all(&buffer[..n]).map_err(|_| Error::Io)?;
        }
        if verifier.matches() {
            Ok(())
        } else {
            Err(Error::Integrity)
        }
    }

    fn request(&mut self, request: Get) -> Result<T::Body, Error> {
        let response = self.transport.get(request).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                Error::Auth
            } else {
                Error::Retryable
            }
        })?;
        if response.status == 200 {
            Ok(response.body)
        } else {
            Err(refusal(response.status, response.body))
        }
    }

    fn json(&mut self, request: Get) -> Result<Value, Error> {
        let body = self.request(request)?;
        let mut bytes = Vec::new();
        body.take((MAX_METADATA + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Retryable)?;
        if bytes.len() > MAX_METADATA {
            return Err(Error::TooManyResults);
        }
        serde_json::from_slice(&bytes).map_err(|_| Error::Malformed)
    }

    /// Fetch one file by exact ID. Public for root binding checks.
    pub fn stat_by_id(&mut self, id: &str) -> Result<File, Error> {
        self.metadata(id)
    }

    fn metadata(&mut self, id: &str) -> Result<File, Error> {
        let file = decode_file(&self.json(Get {
            path: format!("/drive/v3/files/{id}"),
            query: vec![("fields", FILE_FIELDS.into())],
        })?)?;
        if file.id != id {
            return Err(Error::Scope);
        }
        Ok(file)
    }

    fn children(&mut self, parent: &str, name: Option<&str>) -> Result<Vec<File>, Error> {
        let mut file_list = Vec::new();
        let mut seen_ids: Vec<String> = Vec::new();
        let mut seen_tokens: Vec<String> = Vec::new();
        let mut page_token: Option<String> = None;
        let mut q = format!("'{parent}' in parents and trashed = false");
        if let Some(name) = name {
            let escaped = name.replace('\\', "\\\\").replace('\'', "\\'");
            q.push_str(&format!(" and name = '{escaped}'"));
        }
        for _ in 0..MAX_PAGES {
            let mut query = vec![
                ("q", q.clone()),
                ("fields", format!("nextPageToken,files({FILE_FIELDS})")),
                ("pageSize", "1000".into()),
            ];
            if let Some(token) = page_token {
                query.push(("pageToken", token));
            }
            let data = self.json(Get {
                path: "/drive/v3/files".into(),
                query,
            })?;
            let object = data.as_object().ok_or(Error::Malformed)?;
            if let Some(rows) = object.get("files") {
                for row in rows.as_array().ok_or(Error::Malformed)? {
                    let file = decode_file(row)?;
                    // "root" is a pseudo-parent in Drive queries; real
                    // top-level entries carry the opaque root folder ID
                    // in `parents`, so only enforce membership for
                    // concrete IDs.
                    if (parent != "root" && !file.parents.iter().any(|id| id == parent))
                        || file.trashed
                    {
                        return Err(Error::Scope);
                    }
                    match seen_ids.binary_search(&file.id) {
                        Ok(_) => return Err(Error::Malformed),
                        Err(index) => seen_ids.insert(index, file.id.clone()),
                    }
                    // Drive's own name comparison ignores case.
                    if name.is_some_and(|name| file.name != name) {
                        continue;
                    }
                    if file_list.len() == MAX_LIST {
                        return Err(Error::TooManyResults);
                    }
                    file_list.push(file);
                }
            }
            let Some(token) = object.get("nextPageToken") else {
                // Names can repeat; stable IDs determine display order within each name.
                file_list.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
                return Ok(file_list);
            };
            let token = token
                .as_str()
                .filter(|t| !t.is_empty())
                .ok_or(Error::Malformed)?;
            if seen_tokens.iter().any(|seen| seen == token) {
                return Err(Error::Malformed);
            }
            seen_tokens.push(token.to_owned());
            page_token = Some(token.to_owned());
        }
        Err(Error::TooManyResults)
    }

    fn resolve(&mut self, root: &Root, uri: &DriveUri) -> Result<(File, Option<String>), Error> {
        if root.alias != uri.root() {
            return Err(Error::Scope);
        }
        let mut item = self.metadata(&root.id)?;
        if item.trashed || item.kind != Kind::Folder {
            return Err(Error::Scope);
        }
        let mut parent = None;
        for name in uri.path() {
            if item.kind != Kind::Folder {
                return Err(Error::Unsupported);
            }
            let files = self.children(&item.id, Some(name))?;
            item = match files.len() {
                0 => return Err(Error::Missing),
                1 => {
                    parent = Some(item.id);
                    files.into_iter().next().ok_or(Error::Malformed)?
                }
                _ => return Err(Error::Ambiguous(files.into_iter().map(|x| x.id).collect())),
            };
        }
        Ok((item, parent))
    }
}

/// What a status other than 200 means.
pub(crate) fn refusal(status: u16, body: impl Read) -> Error {
    match status {
        401 => Error::Auth,
        403 => {
            let mut bytes = Vec::new();
            if body.take(64 * 1024).read_to_end(&mut bytes).is_err() || google::rate_limited(&bytes)
            {
                Error::Retryable
            } else if google::quota_exceeded(&bytes) {
                Error::Quota
            } else {
                Error::Rejected
            }
        }
        404 => Error::Missing,
        408 | 429 | 500..=599 => Error::Retryable,
        _ => Error::Rejected,
    }
}

fn validate_name(name: &str) -> Result<(), Error> {
    if valid_segment(name) {
        Ok(())
    } else {
        Err(Error::Scope)
    }
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn decode_file(row: &Value) -> Result<File, Error> {
    let str_field = |key| row.get(key).and_then(Value::as_str).ok_or(Error::Malformed);
    let id = str_field("id")?;
    if !valid_id(id) {
        return Err(Error::Malformed);
    }
    let name = str_field("name")?;
    let mime = str_field("mimeType")?;
    let kind = if mime == FOLDER {
        Kind::Folder
    } else if mime.starts_with("application/vnd.google-apps.") || mime.is_empty() {
        Kind::Unsupported
    } else {
        Kind::Binary
    };
    let parents = match row.get("parents") {
        None => Vec::new(),
        Some(array) => array
            .as_array()
            .ok_or(Error::Malformed)?
            .iter()
            .map(|p| {
                p.as_str()
                    .filter(|p| valid_id(p))
                    .map(str::to_owned)
                    .ok_or(Error::Malformed)
            })
            .collect::<Result<_, _>>()?,
    };
    let trashed = row
        .get("trashed")
        .and_then(Value::as_bool)
        .ok_or(Error::Malformed)?;
    let bytes = row
        .get("size")
        .map(|n| {
            n.as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Malformed)
        })
        .transpose()?;
    let sha256 = row
        .get("sha256Checksum")
        .map(|s| s.as_str().and_then(decode_digest).ok_or(Error::Malformed))
        .transpose()?;
    let md5 = row
        .get("md5Checksum")
        .map(|s| s.as_str().and_then(decode_md5).ok_or(Error::Malformed))
        .transpose()?;
    Ok(File {
        id: id.into(),
        name: name.into(),
        kind,
        bytes,
        sha256,
        md5,
        parents,
        trashed,
    })
}

fn decode_md5(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (out, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        let s = std::str::from_utf8(pair).ok()?;
        *out = u8::from_str_radix(s, 16).ok()?;
    }
    Some(bytes)
}

fn decode_digest(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (out, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        let s = std::str::from_utf8(pair).ok()?;
        *out = u8::from_str_radix(s, 16).ok()?;
    }
    Some(bytes)
}
