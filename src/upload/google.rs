//! Google Drive v3 request/response codec; networking and account credentials live outside it.

use super::{Ack, Error, Identity, Intent, Provider, Verified, valid_id, valid_intent};
use std::borrow::Cow;
use std::io;

const ORIGIN: &str = "https://www.googleapis.com";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files?";
const MAX_JSON: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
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
}

impl<W: Wire> Google<W> {
    pub fn new(wire: W, scope: String) -> Self {
        Self { wire, scope }
    }

    fn check(&self, intent: &Intent) -> Result<(), Error> {
        if valid_intent(intent) && intent.scope == self.scope {
            Ok(())
        } else {
            Err(Error::InvalidIntent)
        }
    }

    fn send_request(&mut self, request: Request<'_>) -> Result<Reply, Error> {
        let reply = self.wire.exchange(request).map_err(|_| Error::Retryable)?;
        if reply.body.len() > MAX_JSON {
            return Err(Error::InvalidReply);
        }
        Ok(reply)
    }
}

impl<W: Wire> Provider for Google<W> {
    fn generate_id(&mut self, intent: &Intent) -> Result<String, Error> {
        self.check(intent)?;
        let reply = self.send_request(get(format!(
            "{ORIGIN}/drive/v3/files/generateIds?count=1&space=drive&type=files"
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
            "{ORIGIN}/drive/v3/files/{id}?fields={}",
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
        if !valid_id(id) || object.bytes == 0 {
            return Err(Error::InvalidIntent);
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "id":id, "name":intent.name, "parents":[intent.parent], "mimeType":"application/octet-stream"
        })).map_err(|_| Error::InvalidIntent)?;
        let reply = self.send_request(Request {
            method: Method::Post,
            url: format!("{UPLOAD}uploadType=resumable").into(),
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
        check_session(locator)?;
        Ok(locator.to_owned())
    }

    fn probe(&mut self, session: &str, total: u64) -> Result<Ack, Error> {
        check_session(session)?;
        decode_ack(
            self.send_request(put(session, format!("bytes */{total}"), &[]))?,
            total,
        )
    }

    fn send(&mut self, session: &str, start: u64, total: u64, bytes: &[u8]) -> Result<Ack, Error> {
        check_session(session)?;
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
        decode_ack(self.send_request(put(session, range, bytes))?, total)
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

fn check_session(location: &str) -> Result<(), Error> {
    // Qualify the documented create-session URI only. No alias, userinfo,
    // port changes, percent-encoded authority, fragments, or redirects.
    let query = location.strip_prefix(UPLOAD).ok_or(Error::InvalidReply)?;
    let mut id_seen = false;
    let mut mode_seen = false;
    for field in query.split('&') {
        let (name, value) = field.split_once('=').ok_or(Error::InvalidReply)?;
        match name {
            "upload_id"
                if !id_seen
                    && !value.is_empty()
                    && value.len() <= 4096
                    && value.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
                    }) =>
            {
                id_seen = true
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
        401 | 403 => Err(Error::AuthorizationRequired),
        408 | 429 | 500..=599 => Err(Error::Retryable),
        _ => Err(Error::InvalidReply),
    }
}

fn rate_limited(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value["error"]["errors"].as_array().map(|errors| {
                errors.iter().any(|item| {
                    matches!(
                        item["reason"].as_str(),
                        Some("rateLimitExceeded" | "userRateLimitExceeded")
                    )
                })
            })
        })
        .unwrap_or(false)
}

fn decode_ack(reply: Reply, total: u64) -> Result<Ack, Error> {
    match reply.status {
        200 | 201 => Ok(Ack::Complete),
        404 | 410 => Ok(Ack::Expired),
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
