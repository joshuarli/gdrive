//! A loopback Google Drive and OAuth token endpoint for the real binary.

use gdrive::auth::{ClientCreds, Token};
use gdrive::backend::LOOPBACK_CLIENT;
use gdrive::profile::{Paths, Profile, RootBinding, Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, MutexGuard};

pub const FOLDER: &str = "application/vnd.google-apps.folder";
pub const BINARY: &str = "application/octet-stream";
pub const ACCOUNT: &str = "user@example.com";

#[derive(Clone)]
pub struct Object {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub trashed: bool,
}

struct Session {
    id: String,
    target: Object,
}

pub struct State {
    pub objects: Vec<Object>,
    sessions: Vec<Session>,
    /// Every request as `METHOD path`, without its query.
    pub requests: Vec<String>,
    /// The start offset of every media chunk received.
    pub chunks: Vec<usize>,
    pub access: String,
    /// The `error` a refresh gets, or none to grant a new access token.
    pub refresh_error: Option<&'static str>,
    pub account: String,
    /// Accept this many media chunks, then answer 503 until reset.
    pub chunk_budget: Option<usize>,
    /// Write these bytes into this file when the first media chunk arrives.
    pub rewrite_source: Option<(PathBuf, Vec<u8>)>,
    /// Answer every request to a session opened before now with this status.
    pub dead_sessions: Option<(usize, u16)>,
    /// Answer every Drive request for a name starting with this with 503.
    pub broken_prefix: Option<&'static str>,
    /// Send half of any download, then hold the connection open.
    pub stall_downloads: bool,
    /// Answer a request to trash an object with this status.
    pub trash_error: Option<u16>,
    next: usize,
}

impl State {
    pub fn add(&mut self, parent: &str, name: &str, mime: &str, bytes: &[u8]) -> String {
        self.next += 1;
        let id = format!("object-{}", self.next);
        self.objects.push(Object {
            id: id.clone(),
            name: name.to_owned(),
            parent: parent.to_owned(),
            mime: mime.to_owned(),
            bytes: bytes.to_owned(),
            trashed: false,
        });
        id
    }

    pub fn named(&self, name: &str) -> Vec<&Object> {
        self.objects.iter().filter(|o| o.name == name).collect()
    }

    pub fn object(&mut self, id: &str) -> &mut Object {
        self.objects.iter_mut().find(|o| o.id == id).unwrap()
    }

    /// Refuse every session opened so far with `status`.
    pub fn end_sessions(&mut self, status: u16) {
        self.dead_sessions = Some((self.sessions.len(), status));
    }

    pub fn writes(&self) -> usize {
        self.requests
            .iter()
            .filter(|r| !r.starts_with("GET ") && *r != "POST /token")
            .count()
    }
}

/// One host with its own home directory, talking to its own Drive.
pub struct Host {
    pub home: tempfile::TempDir,
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl Host {
    /// No profile yet.
    pub fn signed_out() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            objects: Vec::new(),
            sessions: Vec::new(),
            requests: Vec::new(),
            chunks: Vec::new(),
            access: "access-0".into(),
            refresh_error: None,
            account: ACCOUNT.into(),
            chunk_budget: None,
            rewrite_source: None,
            dead_sessions: None,
            broken_prefix: None,
            stall_downloads: false,
            trash_error: None,
            next: 0,
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let _ = serve(stream, port, &shared);
                });
            }
        });
        Self {
            home: tempfile::tempdir().unwrap(),
            port,
            state,
        }
    }

    /// Signed in as `default`, with `drive://archives` bound to `root-id`.
    pub fn new() -> Self {
        let host = Self::signed_out();
        host.state().objects.push(Object {
            id: "root-id".into(),
            name: "archives".into(),
            parent: "top-id".into(),
            mime: FOLDER.into(),
            bytes: Vec::new(),
            trashed: false,
        });
        host.save_profile("default", &profile());
        host
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn paths(&self) -> Paths {
        Paths::resolve(self.home.path(), None, None)
    }

    pub fn store(&self, name: &str) -> Store {
        Store::new(&self.paths(), name)
    }

    pub fn save_profile(&self, name: &str, profile: &Profile) {
        self.store(name)
            .update(|_| Ok::<_, io::Error>(profile.clone()))
            .unwrap();
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Relative paths in `args` resolve against the home directory.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gdrive"));
        command
            .args(args)
            .current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("GDRIVE_LOOPBACK_PORT", self.port.to_string())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("GDRIVE_PROFILE");
        command
    }

    pub fn run(&self, args: &[&str], code: i32) -> Value {
        parsed(&self.command(args).output().unwrap(), args, code)
    }

    pub fn uploads(&self, profile: &str) -> PathBuf {
        self.path(".local/state/gdrive/profiles")
            .join(profile)
            .join("uploads")
    }
}

pub fn parsed(output: &Output, args: &[&str], code: i32) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {text}{errors}");
    assert!(errors.is_empty(), "{args:?}: {errors}");
    for secret in ["access-", "refresh-secret", "client-secret", "upload_id"] {
        assert!(!text.contains(secret), "{args:?} leaked {secret}");
    }
    serde_json::from_slice(&output.stdout).unwrap()
}

pub fn client() -> ClientCreds {
    ClientCreds {
        client_id: LOOPBACK_CLIENT.into(),
        client_secret: Some("client-secret".into()),
        project_id: None,
    }
}

pub fn profile() -> Profile {
    Profile {
        account: ACCOUNT.into(),
        client: client(),
        token: Token {
            access: "access-0".into(),
            refresh: "refresh-secret".into(),
            expires_at: Some(u64::from(u32::MAX)),
            scope: gdrive::auth::SCOPE.into(),
        },
        roots: vec![RootBinding {
            alias: "archives".into(),
            folder_id: "root-id".into(),
            name: "archives".into(),
        }],
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every file below `root` as sorted relative path and content.
pub fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, directory: &Path, found: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap().to_owned();
                found.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.sort();
    found
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn read(stream: &mut TcpStream) -> io::Result<Self> {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        let head_end = loop {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(position) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
        let mut lines = head.lines();
        let mut first = lines.next().unwrap_or_default().split(' ');
        let method = first.next().unwrap_or_default().to_owned();
        let target = first.next().unwrap_or_default();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let mut request = Self {
            method,
            path: path.to_owned(),
            query: form(query),
            headers,
            body: raw[head_end..].to_vec(),
        };
        let length: usize = request
            .header("content-length")
            .map_or(0, |n| n.parse().unwrap());
        while request.body.len() < length {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            request.body.extend_from_slice(&chunk[..n]);
        }
        Ok(request)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn query(&self, name: &str) -> Option<&str> {
        field(&self.query, name)
    }
}

pub fn form(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), percent_decode(v)))
        .collect()
}

pub fn field<'a>(form: &'a [(String, String)], name: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn percent_decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let pair = [bytes.next().unwrap(), bytes.next().unwrap()];
            u8::from_str_radix(std::str::from_utf8(&pair).unwrap(), 16).unwrap()
        } else {
            byte
        });
    }
    String::from_utf8(out).unwrap()
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

fn metadata(object: &Object) -> Value {
    let mut value = json!({
        "id": object.id, "name": object.name, "mimeType": object.mime,
        "parents": [object.parent], "trashed": object.trashed,
    });
    if !object.mime.starts_with("application/vnd.google-apps.") {
        value["size"] = json!(object.bytes.len().to_string());
        value["sha256Checksum"] = json!(sha256(&object.bytes));
    }
    value
}

fn serve(mut stream: TcpStream, port: u16, shared: &Mutex<State>) -> io::Result<()> {
    let request = Request::read(&mut stream)?;
    let mut state = shared.lock().unwrap();
    state
        .requests
        .push(format!("{} {}", request.method, request.path));
    if request.path == "/token" {
        let (status, body) = token(&mut state, &request);
        return respond(&mut stream, status, &[], body.to_string().as_bytes());
    }
    let bearer = format!("Bearer {}", state.access);
    if request.header("authorization") != Some(&bearer) {
        return respond(&mut stream, 401, &[], b"{}");
    }
    let missing = |stream: &mut TcpStream| respond(stream, 404, &[], b"{}");
    let session = |target: &str, id: &str| {
        format!("http://127.0.0.1:{port}/upload/drive/v3/files{target}?uploadType=resumable&upload_id={id}")
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/drive/v3/files/generateIds") => {
            state.next += 1;
            let body = json!({ "ids": [format!("object-{}", state.next)] });
            respond(&mut stream, 200, &[], body.to_string().as_bytes())
        }
        ("GET", "/drive/v3/files") => {
            let query = request.query("q").unwrap();
            let mut quoted = query.split('\'');
            let parent = quoted.nth(1).unwrap();
            let name = query
                .split_once("name = '")
                .map(|(_, rest)| rest.strip_suffix('\'').unwrap().replace("\\'", "'"));
            if let (Some(prefix), Some(name)) = (state.broken_prefix, &name)
                && name.starts_with(prefix)
            {
                return respond(&mut stream, 503, &[], b"{}");
            }
            let rows: Vec<Value> = state
                .objects
                .iter()
                .filter(|o| !o.trashed && (o.parent == parent || parent == "root" && o.parent == "top-id"))
                .filter(|o| {
                    name.as_ref()
                        .is_none_or(|name| o.name.eq_ignore_ascii_case(name))
                })
                .map(metadata)
                .collect();
            let body = json!({ "files": rows }).to_string();
            respond(&mut stream, 200, &[], body.as_bytes())
        }
        ("POST", "/drive/v3/files") => {
            let body: Value = serde_json::from_slice(&request.body)?;
            let parent = body["parents"][0].as_str().unwrap_or("top-id").to_owned();
            let name = body["name"].as_str().unwrap().to_owned();
            let id = state.add(&parent, &name, body["mimeType"].as_str().unwrap(), b"");
            respond(&mut stream, 200, &[], json!({ "id": id }).to_string().as_bytes())
        }
        ("GET", path) => {
            let id = path.strip_prefix("/drive/v3/files/").unwrap();
            let Some(object) = state.objects.iter().find(|o| o.id == id).cloned() else {
                return missing(&mut stream);
            };
            if request.query("alt") != Some("media") {
                let body = metadata(&object).to_string();
                return respond(&mut stream, 200, &[], body.as_bytes());
            }
            if state.stall_downloads {
                drop(state);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", object.bytes.len());
                stream.write_all(head.as_bytes())?;
                stream.write_all(&object.bytes[..object.bytes.len() / 2])?;
                let _ = stream.read(&mut [0]);
                return Ok(());
            }
            respond(&mut stream, 200, &[], &object.bytes)
        }
        ("POST", "/upload/drive/v3/files") => {
            let body: Value = serde_json::from_slice(&request.body)?;
            let id = body["id"].as_str().unwrap().to_owned();
            if state.objects.iter().any(|o| o.id == id) {
                return respond(&mut stream, 409, &[], b"{}");
            }
            let upload = format!("session-{}", state.sessions.len());
            state.sessions.push(Session {
                id: upload.clone(),
                target: Object {
                    id,
                    name: body["name"].as_str().unwrap().to_owned(),
                    parent: body["parents"][0].as_str().unwrap().to_owned(),
                    mime: BINARY.into(),
                    bytes: Vec::new(),
                    trashed: false,
                },
            });
            respond(&mut stream, 200, &[("Location", &session("", &upload))], b"")
        }
        ("PATCH", path) if path.starts_with("/drive/v3/files/") => {
            if let Some(status) = state.trash_error {
                return respond(&mut stream, status, &[], b"{}");
            }
            let body: Value = serde_json::from_slice(&request.body)?;
            assert_eq!(body, json!({ "trashed": true }));
            let object = state.object(path.strip_prefix("/drive/v3/files/").unwrap());
            object.trashed = true;
            let body = metadata(object).to_string();
            respond(&mut stream, 200, &[], body.as_bytes())
        }
        ("PATCH", path) => {
            let id = path.strip_prefix("/upload/drive/v3/files/").unwrap();
            let mut target = state.object(id).clone();
            target.bytes.clear();
            let upload = format!("session-{}", state.sessions.len());
            state.sessions.push(Session {
                id: upload.clone(),
                target,
            });
            let location = session(&format!("/{id}"), &upload);
            respond(&mut stream, 200, &[("Location", &location)], b"")
        }
        ("PUT", _) => {
            let (status, range) = media(&mut state, &request);
            match range {
                Some(range) => respond(&mut stream, status, &[("Range", &range)], b""),
                None => respond(&mut stream, status, &[], b""),
            }
        }
        _ => missing(&mut stream),
    }
}

fn media(state: &mut State, request: &Request) -> (u16, Option<String>) {
    let upload = request.query("upload_id").unwrap();
    let range = request.header("content-range").unwrap();
    let (span, total) = range.strip_prefix("bytes ").unwrap().split_once('/').unwrap();
    let total: usize = total.parse().unwrap();
    let index = state.sessions.iter().position(|s| s.id == upload).unwrap();
    if let Some((count, status)) = state.dead_sessions
        && index < count
    {
        return (status, None);
    }
    if span != "*" {
        if state.chunk_budget == Some(0) {
            return (503, None);
        }
        state.chunk_budget = state.chunk_budget.map(|left| left - 1);
        let start: usize = span.split_once('-').unwrap().0.parse().unwrap();
        state.chunks.push(start);
        let bytes = &mut state.sessions[index].target.bytes;
        assert_eq!(start, bytes.len(), "client skipped or replayed bytes");
        bytes.extend_from_slice(&request.body);
        if let Some((path, bytes)) = state.rewrite_source.take() {
            std::fs::write(path, bytes).unwrap();
        }
    }
    let received = state.sessions[index].target.bytes.len();
    if received < total {
        return (308, (received > 0).then(|| format!("bytes=0-{}", received - 1)));
    }
    let finished = state.sessions[index].target.clone();
    state.objects.retain(|o| o.id != finished.id);
    state.objects.push(finished);
    (200, None)
}

fn token(state: &mut State, request: &Request) -> (u16, Value) {
    let form = form(std::str::from_utf8(&request.body).unwrap());
    assert_eq!(field(&form, "client_id"), Some(LOOPBACK_CLIENT));
    assert_eq!(field(&form, "client_secret"), Some("client-secret"));
    if field(&form, "grant_type") == Some("refresh_token") {
        assert_eq!(field(&form, "refresh_token"), Some("refresh-secret"));
        if let Some(error) = state.refresh_error {
            return (400, json!({ "error": error }));
        }
        state.access = "access-refreshed".into();
        return (200, json!({ "access_token": state.access, "expires_in": 3600 }));
    }
    assert_eq!(field(&form, "code"), Some("browser-code"));
    assert!(field(&form, "code_verifier").is_some_and(|v| v.len() >= 43));
    let claims = json!({
        "iss": "https://accounts.google.com", "aud": LOOPBACK_CLIENT,
        "email": state.account, "email_verified": true,
    });
    (
        200,
        json!({
            "access_token": state.access, "refresh_token": "refresh-secret", "expires_in": 3600,
            "scope": gdrive::auth::SCOPE,
            "id_token": format!("header.{}.signature", base64url(claims.to_string().as_bytes())),
        }),
    )
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk
            .iter()
            .enumerate()
            .fold(0u32, |word, (i, b)| word | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(TABLE[(word >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}
