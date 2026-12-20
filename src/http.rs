//! Bounded blocking HTTP transport over `h12tiny-client-sync`.
//!
//! Implements the two seams the offline codecs already define:
//! [`crate::drive::Transport`] for read-only Drive v3 GETs and
//! [`crate::upload::google::Wire`] for resumable-upload exchanges. Each
//! call performs exactly one request: no redirects, no retries, no
//! connection pooling, and no credentials are attached — account selection
//! and `Authorization` belong to a future auth layer in front of these
//! traits. Response bodies are streamed with a per-read timeout; only the
//! upload codec collects a body, and it is capped before the codec's own
//! JSON bound is applied.
//!
//! The default base is `https://www.googleapis.com`; the crate's TLS
//! posture is h12tiny's system-trust, Graviola-provider configuration. It
//! fails closed when the host trust store is unavailable.

use crate::drive::{Get, Response, Transport};
use crate::upload::google::{Method, Reply, Request, Wire};
use h12tiny_client_sync::http::{self, HeaderName, HeaderValue, Request as HttpRequest};
use h12tiny_client_sync::{Client, ErrorKind, ResponseBody};
use std::io::{self, Cursor, Read};
use std::time::Duration;

const DEFAULT_BASE: &str = "https://www.googleapis.com";
/// Responses carry at most this many headers; h12tiny already bounds the
/// raw head to 64 KiB, this bounds the parsed header count.
const MAX_HEADERS: usize = 64;
/// Upload-codec replies are JSON bounded at 64 KiB by the codec; collect
/// at most one byte past that so an overlong body is rejected, not stored.
const MAX_WIRE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// TCP connect and TLS handshake.
    pub connect: Duration,
    /// Request write plus response-header read, as one deadline.
    pub dispatch: Duration,
    /// Each individual response-body read.
    pub read: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            dispatch: Duration::from_secs(30),
            read: Duration::from_secs(60),
        }
    }
}

/// Supplies a bearer token for a request. Implementations refresh when
/// needed; the token is attached only to requests under the base origin.
pub trait TokenSource {
    fn token(&mut self) -> io::Result<String>;
}

pub struct Http {
    client: Client,
    base: String,
    timeouts: Timeouts,
    token: Option<Box<dyn TokenSource + Send>>,
}

impl Clone for Http {
    fn clone(&self) -> Self {
        Self {
            client: self.client.clone(),
            base: self.base.clone(),
            timeouts: self.timeouts,
            token: None,
        }
    }
}

impl Http {
    pub fn new() -> io::Result<Self> {
        Self::with_base(DEFAULT_BASE, Timeouts::default())
    }

    pub fn with_timeouts(timeouts: Timeouts) -> io::Result<Self> {
        Self::with_base(DEFAULT_BASE, timeouts)
    }

    /// Attach a token source. Cloning the client drops the source; the
    /// caller must re-attach on the clone.
    pub fn with_auth(mut self, token: Box<dyn TokenSource + Send>) -> Self {
        self.token = Some(token);
        self
    }

    fn authorization(&mut self) -> io::Result<Option<String>> {
        match &mut self.token {
            Some(source) => source.token().map(Some),
            None => Ok(None),
        }
    }

    /// Test-only entry point: point the adapter at a loopback server.
    /// Production callers use [`Http::new`].
    pub fn with_base(base: &str, timeouts: Timeouts) -> io::Result<Self> {
        let parsed: http::Uri = base
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid base URL"))?;
        if !matches!(parsed.scheme_str(), Some("http") | Some("https"))
            || parsed.authority().is_none()
            || parsed.query().is_some()
            || parsed.path().contains('#')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "base URL needs an http(s) authority and no query or fragment",
            ));
        }
        let client = Client::builder()
            .connect_timeout(timeouts.connect)
            .map_err(map_error)?
            .build();
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
            timeouts,
            token: None,
        })
    }

    fn send_streaming<R: Read>(
        &self,
        request: HttpRequest<R>,
        content_length: u64,
    ) -> io::Result<http::Response<ResponseBody>> {
        self.client
            .request_streaming(request, content_length, Some(self.timeouts.dispatch))
            .map_err(map_error)
    }
}

impl Transport for Http {
    type Body = ResponseBody;

    fn get(&mut self, request: Get) -> io::Result<Response<Self::Body>> {
        if !request.path.starts_with('/')
            || request
                .path
                .bytes()
                .any(|b| b.is_ascii_whitespace() || matches!(b, b'?' | b'#' | b'\\'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Drive request path is not a bare origin-form path",
            ));
        }
        let mut url = format!("{}{}", self.base, request.path);
        if !request.query.is_empty() {
            url.push('?');
            for (index, (name, value)) in request.query.iter().enumerate() {
                if index > 0 {
                    url.push('&');
                }
                url.push_str(&encode_query(name));
                url.push('=');
                url.push_str(&encode_query(value));
            }
        }
        let mut builder = HttpRequest::builder().method(http::Method::GET).uri(url);
        if let Some(token) = self.authorization()? {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        let response = self.send_streaming(
            builder
                .body(Cursor::new(&[][..]))
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid GET request"))?,
            0,
        )?;
        let status = response.status().as_u16();
        let mut body = response.into_body();
        body.set_read_timeout(Some(self.timeouts.read))
            .map_err(map_io)?;
        Ok(Response { status, body })
    }
}

impl Wire for Http {
    fn exchange(&mut self, request: Request<'_>) -> io::Result<Reply> {
        let mut builder = HttpRequest::builder()
            .method(match request.method {
                Method::Get => http::Method::GET,
                Method::Post => http::Method::POST,
                Method::Put => http::Method::PUT,
                Method::Patch => http::Method::PATCH,
            })
            .uri(request.url.as_ref());
        for (name, value) in &request.headers {
            builder = builder.header(
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid header name")
                })?,
                HeaderValue::from_str(value).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid header value")
                })?,
            );
        }
        if let Some(token) = self.authorization()? {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        let length = request.body.len() as u64;
        let response = self.send_streaming(
            builder
                .body(Cursor::new(request.body.as_ref()))
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid request"))?,
            length,
        )?;
        let status = response.status().as_u16();
        let headers = response.headers();
        if headers.len() > MAX_HEADERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload response has too many headers",
            ));
        }
        let headers = headers
            .iter()
            .map(|(name, value)| {
                value
                    .to_str()
                    .map(|v| (name.as_str().to_owned(), v.to_owned()))
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 header value")
                    })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut body = response.into_body();
        body.set_read_timeout(Some(self.timeouts.read))
            .map_err(map_io)?;
        let mut bytes = Vec::new();
        body.take(MAX_WIRE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(map_io)?;
        if bytes.len() > MAX_WIRE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upload response body exceeds the codec bound",
            ));
        }
        Ok(Reply {
            status,
            headers,
            body: bytes,
        })
    }
}

/// Bounded form-POST for OAuth token exchanges. The body is collected
/// under the same 64 KiB cap as the upload codec; no bearer token is
/// attached (this is the credential exchange itself).
pub trait Exchange {
    fn post_form(&mut self, url: &str, body: &str) -> io::Result<Reply>;
}

impl Exchange for Http {
    fn post_form(&mut self, url: &str, body: &str) -> io::Result<Reply> {
        let response = self.send_streaming(
            HttpRequest::builder()
                .method(http::Method::POST)
                .uri(url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Cursor::new(body.as_bytes()))
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid token request")
                })?,
            body.len() as u64,
        )?;
        let status = response.status().as_u16();
        let mut body_reader = response.into_body();
        body_reader
            .set_read_timeout(Some(self.timeouts.read))
            .map_err(map_io)?;
        let mut bytes = Vec::new();
        body_reader
            .take(MAX_WIRE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(map_io)?;
        if bytes.len() > MAX_WIRE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "token response exceeds bound",
            ));
        }
        Ok(Reply {
            status,
            headers: Vec::new(),
            body: bytes,
        })
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// RFC 3986 query encoding: everything outside the unreserved set is
/// percent-encoded, exactly once, so `q` text, page tokens and field
/// lists cannot break out of their parameter.
pub fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0xf) as usize] as char);
        }
    }
    out
}

fn map_error(error: h12tiny_client_sync::Error) -> io::Error {
    if error.kind() == ErrorKind::Timeout {
        io::Error::new(io::ErrorKind::TimedOut, error)
    } else {
        io::Error::other(error)
    }
}

fn map_io(error: io::Error) -> io::Error {
    error
}

#[cfg(test)]
mod tests {
    use super::encode_query;

    #[test]
    fn encodes_reserved_and_non_ascii_bytes_exactly_once() {
        assert_eq!(encode_query(""), "");
        assert_eq!(encode_query("abc-._~XYZ09"), "abc-._~XYZ09");
        assert_eq!(
            encode_query("'root' in parents and trashed = false"),
            "%27root%27%20in%20parents%20and%20trashed%20%3D%20false"
        );
        assert_eq!(encode_query("a+b/c=d%"), "a%2Bb%2Fc%3Dd%25");
        assert_eq!(encode_query("caf\u{e9}"), "caf%C3%A9");
    }
}
