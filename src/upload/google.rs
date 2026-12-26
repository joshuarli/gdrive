//! Google Drive v3 request/response codec; networking and account credentials live outside it.

use super::{Ack, Error, Identity, Intent, Provider, Verified, valid_id, valid_intent};
use crate::drive;
use std::borrow::Cow;
use std::io;

const MAX_JSON: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
}

// Do not Debug-print this type: a session request contains a private locator.
pub struct Request<'a> {
    pub method: Method,
    pub url: Cow<'a, str>,
    pub headers: Vec<(&'static str, String)>,
    pub body: Cow<'a, [u8]>,
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub trait Wire {
    /// Execute exactly one request with no redirects or retries, using the
    /// already selected account and bounding collected response bytes.
    fn exchange(&mut self, request: Request<'_>) -> io::Result<Reply>;
}

pub struct Google<W> {
    wire: W,
    scope: String,
    origin: String,
    upload: String,
}

impl<W: Wire> Google<W> {
    pub fn new(wire: W, scope: String) -> Self {
        Self::with_origin(wire, scope, crate::http::GOOGLE)
    }

    /// Point the codec at another origin, such as a loopback server. Session
    /// validation stays strict: the returned `Location` must still use
    /// the documented upload path under this origin.
    pub fn with_origin(wire: W, scope: String, origin: &str) -> Self {
        Self {
            wire,
            scope,
            upload: format!("{origin}/upload/drive/v3/files?"),
            origin: origin.trim_end_matches('/').to_owned(),
        }
    }

    fn check(&self, intent: &Intent) -> Result<(), Error> {
        if valid_intent(intent) && intent.scope == self.scope {
            Ok(())
        } else {
            Err(Error::InvalidIntent)
        }
    }

    fn send_request(&mut self, request: Request<'_>) -> Result<Reply, Error> {
        let reply = self.wire.exchange(request).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                Error::AuthorizationRequired
            } else {
                Error::Retryable
            }
        })?;
        if reply.body.len() > MAX_JSON {
            return Err(Error::InvalidReply);
        }
        Ok(reply)
    }

    fn json_request(&mut self, method: Method, url: String, body: Vec<u8>) -> Result<Reply, Error> {
        let mut headers = vec![("content-type", "application/json; charset=UTF-8".into())];
        if !body.is_empty() {
            headers.push(("content-length", body.len().to_string()));
        }
        self.send_request(Request {
            method,
            url: url.into(),
            headers,
            body: body.into(),
        })
    }

    fn decode_created(&self, reply: Reply) -> Result<String, Error> {
        require(&reply, 200)?;
        let parsed: serde_json::Value =
            serde_json::from_slice(&reply.body).map_err(|_| Error::InvalidReply)?;
        parsed
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| valid_id(s))
            .map(str::to_owned)
            .ok_or(Error::InvalidReply)
    }

    /// Create a folder under `parent` (empty = top level). Returns the
    /// new folder ID. Callers must re-lookup before binding a root.
    pub fn create_folder(&mut self, name: &str, parent: &str) -> Result<String, Error> {
        if !crate::uri::valid_segment(name) || (!parent.is_empty() && !valid_id(parent)) {
            return Err(Error::InvalidIntent);
        }
        let mut metadata = serde_json::json!({
            "name": name,
            "mimeType": "application/vnd.google-apps.folder"
        });
        if !parent.is_empty() {
            metadata["parents"] = serde_json::json!([parent]);
        }
        let body = serde_json::to_vec(&metadata).map_err(|_| Error::InvalidIntent)?;
        let url = format!("{}/drive/v3/files", self.origin);
        let reply = self.json_request(Method::Post, url, body)?;
        self.decode_created(reply)
    }

    /// Move a file, or a folder with everything below it, to Drive's trash.
    /// Returns what Drive reports for that ID afterwards.
    pub fn trash(&mut self, id: &str) -> Result<drive::File, drive::Error> {
        if !valid_id(id) {
            return Err(drive::Error::Scope);
        }
        let url = format!(
            "{}/drive/v3/files/{id}?fields={}",
            self.origin,
            drive::FILE_FIELDS
        );
        let reply = self
            .json_request(Method::Patch, url, br#"{"trashed":true}"#.to_vec())
            .map_err(|error| match error {
                Error::AuthorizationRequired => drive::Error::Auth,
                Error::Retryable => drive::Error::Retryable,
                _ => drive::Error::Malformed,
            })?;
        if reply.status != 200 {
            return Err(drive::refusal(reply.status, reply.body.as_slice()));
        }
        let raw = serde_json::from_slice(&reply.body).map_err(|_| drive::Error::Malformed)?;
        let file = drive::decode_file(&raw)?;
        if file.id != id || !file.trashed {
            return Err(drive::Error::Malformed);
        }
        Ok(file)
    }
}

impl<W: Wire> Provider for Google<W> {
    fn generate_id(&mut self, intent: &Intent) -> Result<String, Error> {
        self.check(intent)?;
        let reply = self.send_request(get(format!(
            "{}/drive/v3/files/generateIds?count=1&space=drive&type=files",
            self.origin
        )))?;
        require(&reply, 200)?;
        let parsed: serde_json::Value =
            serde_json::from_slice(&reply.body).map_err(|_| Error::InvalidReply)?;
        let ids = parsed["ids"]
            .as_array()
            .filter(|ids| ids.len() == 1)
            .ok_or(Error::InvalidReply)?;
        ids[0]
            .as_str()
            .filter(|s| valid_id(s))
            .map(str::to_owned)
            .ok_or(Error::InvalidReply)
    }

    fn lookup(&mut self, intent: &Intent, id: &str) -> Result<Option<Verified>, Error> {
        self.check(intent)?;
        if !valid_id(id) {
            return Err(Error::InvalidIntent);
        }
        let reply = self.send_request(get(format!(
            "{}/drive/v3/files/{id}?fields={}",
            self.origin,
            crate::drive::FILE_FIELDS
        )))?;
        if reply.status == 404 {
            return Ok(None);
        }
        require(&reply, 200)?;
        let raw = serde_json::from_slice(&reply.body).map_err(|_| Error::InvalidReply)?;
        let file = crate::drive::decode_file(&raw).map_err(|_| Error::InvalidReply)?;
        if file.id != id
            || file.name != intent.name
            || file.trashed
            || !file.parents.contains(&intent.parent)
            || file.kind != crate::drive::Kind::Binary
        {
            return Err(Error::Conflict);
        }
        Ok(Some(Verified {
            id: file.id,
            intent: intent.clone(),
            object: Identity {
                bytes: file.bytes.ok_or(Error::Unverified)?,
                sha256: file.sha256.ok_or(Error::Unverified)?,
            },
        }))
    }

    fn begin(&mut self, intent: &Intent, id: &str, object: Identity) -> Result<String, Error> {
        self.check(intent)?;
        if !valid_id(id) {
            return Err(Error::InvalidIntent);
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "id":id, "name":intent.name, "parents":[intent.parent], "mimeType":"application/octet-stream"
        })).map_err(|_| Error::InvalidIntent)?;
        let reply = self.send_request(Request {
            method: Method::Post,
            url: format!("{}uploadType=resumable", self.upload).into(),
            headers: vec![
                ("content-type", "application/json; charset=UTF-8".into()),
                ("content-length", body.len().to_string()),
                ("x-upload-content-type", "application/octet-stream".into()),
                ("x-upload-content-length", object.bytes.to_string()),
            ],
            body: body.into(),
        })?;
        // An earlier, uncertain create may have committed under this ID.
        // Do not allocate another ID; the next run reconciles before beginning.
        if reply.status == 409 {
            return Err(Error::Retryable);
        }
        require(&reply, 200)?;
        let locator = one(&reply, "location")?.ok_or(Error::InvalidReply)?;
        check_session(locator, &self.upload, None)?;
        Ok(locator.to_owned())
    }

    /// Open a resumable update session for an existing object ID.
    /// Initiation is `PATCH .../files/{id}?uploadType=resumable`;
    /// the `Location` carries the `files/{id}?` prefix, and media
    /// replaces the object's bytes under the same stable ID.
    fn begin_update(
        &mut self,
        intent: &Intent,
        id: &str,
        object: Identity,
    ) -> Result<String, Error> {
        self.check(intent)?;
        if !valid_id(id) {
            return Err(Error::InvalidIntent);
        }
        let base = self.upload.trim_end_matches('?');
        let reply = self.send_request(Request {
            method: Method::Patch,
            url: format!("{base}/{id}?uploadType=resumable").into(),
            headers: vec![
                ("x-upload-content-type", "application/octet-stream".into()),
                ("x-upload-content-length", object.bytes.to_string()),
            ],
            body: Cow::Borrowed(&[]),
        })?;
        if reply.status == 409 {
            return Err(Error::Retryable);
        }
        require(&reply, 200)?;
        let locator = one(&reply, "location")?.ok_or(Error::InvalidReply)?;
        check_session(locator, &self.upload, Some(id))?;
        Ok(locator.to_owned())
    }

    fn probe(&mut self, session: &str, total: u64) -> Result<Ack, Error> {
        check_session_any(session, &self.upload)?;
        let reply = self.send_request(put(session, format!("bytes */{total}"), &[]))?;
        if session_is_dead(&reply) {
            return Ok(Ack::Expired);
        }
        decode_ack(reply, total)
    }

    fn send(&mut self, session: &str, start: u64, total: u64, bytes: &[u8]) -> Result<Ack, Error> {
        check_session_any(session, &self.upload)?;
        let limit = start
            .checked_add(bytes.len() as u64)
            .ok_or(Error::InvalidIntent)?;
        if bytes.is_empty()
            || limit > total
            || (limit < total && !bytes.len().is_multiple_of(super::CHUNK))
        {
            return Err(Error::InvalidIntent);
        }
        let range = format!("bytes {start}-{}/{total}", limit - 1);
        let reply = self.send_request(put(session, range.clone(), bytes))?;
        decode_ack(reply, total)
    }
}

fn get(url: String) -> Request<'static> {
    Request {
        method: Method::Get,
        url: url.into(),
        headers: Vec::new(),
        body: Cow::Borrowed(&[]),
    }
}

fn put<'a>(url: &'a str, range: String, bytes: &'a [u8]) -> Request<'a> {
    Request {
        method: Method::Put,
        url: Cow::Borrowed(url),
        headers: vec![
            ("content-length", bytes.len().to_string()),
            ("content-range", range),
        ],
        body: Cow::Borrowed(bytes),
    }
}

/// Validate a session locator for `probe`/`send`: create sessions
/// use `files?`, update sessions use `files/{id}?`. The ID is not
/// pinned here — `begin`/`begin_update` pin it at creation.
fn check_session_any(location: &str, upload: &str) -> Result<(), Error> {
    if location.strip_prefix(upload).is_some() {
        return validate_session_query(location.strip_prefix(upload).ok_or(Error::InvalidReply)?);
    }
    let base = upload.strip_suffix('?').ok_or(Error::InvalidReply)?;
    let rest = location.strip_prefix(base).ok_or(Error::InvalidReply)?;
    let rest = rest.strip_prefix('/').ok_or(Error::InvalidReply)?;
    let Some((id, query)) = rest.split_once('?') else {
        return Err(Error::InvalidReply);
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(Error::InvalidReply);
    }
    validate_session_query(query)
}

fn check_session(location: &str, upload: &str, target: Option<&str>) -> Result<(), Error> {
    // Qualify the documented create-session URI only. No alias, userinfo,
    // port changes, percent-encoded authority, fragments, or redirects.
    // Google appends `session_crd` (session credential) to the
    // `Location` it returns; it uses the same safe charset as
    // `upload_id` and carries no authority. Anything else is refused.
    // For an update, the `Location` targets `files/{id}/upload` under
    // the same upload origin; the ID must match the intended object.
    // Create sessions use `files?`; update sessions use
    // `files/{id}?`. When a target ID is given, pin the prefix.
    let query = if let Some(id) = target {
        let update = upload
            .strip_suffix('?')
            .map(|base| format!("{base}/{id}?"))
            .ok_or(Error::InvalidReply)?;
        location.strip_prefix(&update).ok_or(Error::InvalidReply)?
    } else {
        location.strip_prefix(upload).ok_or(Error::InvalidReply)?
    };
    validate_session_query(query)
}

fn validate_session_query(query: &str) -> Result<(), Error> {
    let mut id_seen = false;
    let mut mode_seen = false;
    for field in query.split('&') {
        let (name, value) = field.split_once('=').ok_or(Error::InvalidReply)?;
        match name {
            "upload_id" | "session_crd"
                if !value.is_empty()
                    && value.len() <= 4096
                    && value.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
                    }) =>
            {
                if name == "upload_id" {
                    if id_seen {
                        return Err(Error::InvalidReply);
                    }
                    id_seen = true;
                }
            }
            "uploadType" if !mode_seen && value == "resumable" => mode_seen = true,
            _ => return Err(Error::InvalidReply),
        }
    }
    if id_seen && mode_seen {
        Ok(())
    } else {
        Err(Error::InvalidReply)
    }
}

fn one<'a>(reply: &'a Reply, header: &str) -> Result<Option<&'a str>, Error> {
    let mut values = reply
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(header));
    let value = values.next().map(|(_, value)| value.as_str());
    if values.next().is_some() {
        Err(Error::InvalidReply)
    } else {
        Ok(value)
    }
}

fn require(reply: &Reply, expected: u16) -> Result<(), Error> {
    match reply.status {
        x if x == expected => Ok(()),
        403 if rate_limited(&reply.body) => Err(Error::Retryable),
        403 if quota_exceeded(&reply.body) => Err(Error::QuotaExceeded),
        401 | 403 => Err(Error::AuthorizationRequired),
        408 | 429 | 500..=599 => Err(Error::Retryable),
        _ => Err(Error::InvalidReply),
    }
}

fn reasons(body: &[u8]) -> Vec<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value["error"]["errors"].as_array().map(|errors| {
                errors
                    .iter()
                    .filter_map(|item| item["reason"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
        })
        .unwrap_or_default()
}

pub(crate) fn rate_limited(body: &[u8]) -> bool {
    reasons(body).iter().any(|reason| {
        matches!(
            reason.as_str(),
            "rateLimitExceeded" | "userRateLimitExceeded"
        )
    })
}

/// Fatal quota reasons from rclone's `shouldRetry` taxonomy. These
/// never become retryable: a drained upload/download quota, a full
/// storage quota, or a Shared Drive file limit.
pub(crate) fn quota_exceeded(body: &[u8]) -> bool {
    reasons(body).iter().any(|reason| {
        matches!(
            reason.as_str(),
            "downloadQuotaExceeded"
                | "quotaExceeded"
                | "storageQuotaExceeded"
                | "teamDriveFileLimitExceeded"
        )
    })
}

/// Whether a status query says that this session will never take another byte.
/// The object needs a new session then; asking the old one again would fail
/// the same way on every later run.
fn session_is_dead(reply: &Reply) -> bool {
    match reply.status {
        401 | 408 | 429 => false,
        403 => {
            !rate_limited(&reply.body)
                && !quota_exceeded(&reply.body)
                && !reasons(&reply.body)
                    .iter()
                    .any(|reason| reason == "insufficientPermissions")
        }
        400..=499 => true,
        _ => false,
    }
}

fn decode_ack(reply: Reply, total: u64) -> Result<Ack, Error> {
    match reply.status {
        200 | 201 => Ok(Ack::Complete),
        // 409 means the session was opened as a create against an
        // ID that now exists (stale checkpoint from an earlier
        // create); treat it as expired so the caller re-begins.
        404 | 409 | 410 => Ok(Ack::Expired),
        308 => {
            if one(&reply, "location")?.is_some() {
                return Err(Error::InvalidReply);
            }
            let Some(range) = one(&reply, "range")? else {
                return Ok(Ack::Pending(0));
            };
            let last = range
                .strip_prefix("bytes=0-")
                .filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|r| r.parse::<u64>().ok())
                .and_then(|r| r.checked_add(1))
                .filter(|n| *n <= total)
                .ok_or(Error::InvalidReply)?;
            Ok(Ack::Pending(last))
        }
        _ => {
            require(&reply, 200)?;
            Err(Error::InvalidReply)
        }
    }
}
