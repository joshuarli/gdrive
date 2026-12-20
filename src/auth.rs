//! OAuth 2.0 authorization code flow with PKCE (S256) against a loopback
//! callback, plus a private, atomic token store and refresh.
//!
//! No credential value is ever printed: tokens live only in the
//! `TokenStore` and in the `Authorization` header. The store format is
//! versioned JSON, owner-only (0700 directory, 0600 files, no-follow
//! opens), and replacement is atomic — a failed login or refresh never
//! destroys the previous token.

use getrandom::fill as getrandom_fill;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// `drive.file` is the only Drive access. `openid email` makes the
/// token endpoint return an `id_token` so the account email can be
/// verified instead of guessed from the profile name.
pub const SCOPE: &str = "openid email https://www.googleapis.com/auth/drive.file";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    Io(io::ErrorKind),
    Usage,
    Timeout,
    Callback,
    StateMismatch,
    Denied,
    Invalid,
    RefreshFailed,
    NoToken,
}

impl From<io::Error> for AuthError {
    fn from(error: io::Error) -> Self {
        AuthError::Io(error.kind())
    }
}

pub fn random_bytes(n: usize) -> Result<Vec<u8>, AuthError> {
    let mut buf = vec![0u8; n];
    getrandom_fill(&mut buf).map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    Ok(buf)
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b[2] & 63) as usize] as char);
        }
    }
    out
}

pub fn pkce_pair() -> Result<(String, String), AuthError> {
    let verifier = base64url(&random_bytes(32)?);
    let challenge = base64url(Sha256::digest(verifier.as_bytes()).as_slice());
    Ok((verifier, challenge))
}

pub fn state_token() -> Result<String, AuthError> {
    Ok(base64url(&random_bytes(16)?))
}

pub fn authorization_url(
    client_id: &str,
    redirect_uri: &str,
    scope: &str,
    challenge: &str,
    state: &str,
) -> String {
    format!(
        "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline&prompt=consent",
        crate::http::encode_query(client_id),
        crate::http::encode_query(redirect_uri),
        crate::http::encode_query(scope),
        crate::http::encode_query(challenge),
        crate::http::encode_query(state),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub access: String,
    pub refresh: Option<String>,
    pub expires_at: Option<Instant>,
    pub scope: String,
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCreds {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub project_id: Option<String>,
}

impl ClientCreds {
    /// Parse a downloaded Desktop-app OAuth client JSON. Installers use
    /// `installed`, web/CI use `web`.
    pub fn from_client_json(text: &str) -> Result<Self, AuthError> {
        let value: Value = serde_json::from_str(text).map_err(|_| AuthError::Invalid)?;
        let node = ["installed", "web"]
            .iter()
            .find_map(|k| value.get(*k))
            .ok_or(AuthError::Invalid)?;
        let str_field = |key: &str| {
            node.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Ok(Self {
            client_id: str_field("client_id").ok_or(AuthError::Invalid)?,
            client_secret: str_field("client_secret"),
            project_id: str_field("project_id"),
        })
    }
}

/// Persists one profile's token, atomically and privately.
pub trait TokenStore {
    fn load(&self) -> io::Result<Option<Token>>;
    fn save(&self, token: &Token) -> io::Result<()>;
    fn clear(&self) -> io::Result<()>;
}

/// In-memory store for tests and ephemeral callers.
#[derive(Default)]
pub struct MemoryTokenStore {
    token: Mutex<Option<Token>>,
}

impl TokenStore for MemoryTokenStore {
    fn load(&self) -> io::Result<Option<Token>> {
        self.token
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| io::Error::other("token store lock poisoned"))
    }
    fn save(&self, token: &Token) -> io::Result<()> {
        self.token
            .lock()
            .map(|mut guard| *guard = Some(token.clone()))
            .map_err(|_| io::Error::other("token store lock poisoned"))
    }
    fn clear(&self) -> io::Result<()> {
        self.token
            .lock()
            .map(|mut guard| *guard = None)
            .map_err(|_| io::Error::other("token store lock poisoned"))
    }
}

#[cfg(unix)]
pub mod disk {
    use super::*;
    use rustix::fd::OwnedFd;
    use rustix::fs::{
        AtFlags, FileType, Mode, OFlags, fsync, mkdirat, open, openat, renameat, unlinkat,
    };
    use rustix::io::Errno;
    use rustix::process::geteuid;
    use std::fs::File;

    const RECORD: &str = "token.json";
    const TEMP: &str = ".token.next";
    const MAX: usize = 16 * 1024;
    const OWNER_DIR: Mode = Mode::from_bits_retain(0o700);
    const OWNER_FILE: Mode = Mode::from_bits_retain(0o600);

    pub struct DiskTokenStore {
        dir: OwnedFd,
    }

    impl DiskTokenStore {
        pub fn open(path: &Path) -> io::Result<Self> {
            let name = path
                .file_name()
                .ok_or_else(|| invalid("expected a named token directory"))?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            // Create the profile tree parents (e.g. ~/.gcsf/profiles/)
            // privately before the leaf mkdirat; the leaf anchor open
            // below requires the parent to already exist.
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }
            let anchor = open(
                parent,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            match mkdirat(&anchor, name, OWNER_DIR) {
                Ok(()) => fsync(&anchor)?,
                Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            let dir = openat(
                &anchor,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            check_access(&dir, true)?;
            Ok(Self { dir })
        }

        fn existing(&self, name: &str) -> io::Result<Option<OwnedFd>> {
            match openat(
                &self.dir,
                name,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => {
                    check_access(&fd, false)?;
                    Ok(Some(fd))
                }
                Err(Errno::NOENT) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }

    impl TokenStore for DiskTokenStore {
        fn load(&self) -> io::Result<Option<Token>> {
            let Some(fd) = self.existing(RECORD)? else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            File::from(fd)
                .take((MAX + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX {
                return Err(invalid("token exceeds size limit"));
            }
            decode(&bytes).map(Some)
        }

        fn save(&self, token: &Token) -> io::Result<()> {
            // Store an absolute epoch expiry, not a relative duration:
            // decoding must not recompute it from the load time.
            let expires_epoch = token.expires_at.map(|t| {
                let remaining = t.saturating_duration_since(Instant::now());
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() + remaining.as_secs())
                    .unwrap_or(0)
            });
            let bytes = serde_json::to_vec(&serde_json::json!({
                "schema_version": 1,
                "access": token.access,
                "refresh": token.refresh,
                "expires_at": expires_epoch,
                "scope": token.scope,
                "account": token.account,
            }))
            .map_err(|_| invalid("cannot encode token"))?;
            if bytes.len() > MAX {
                return Err(invalid("token exceeds size limit"));
            }
            decode(&bytes)?;
            if self.existing(TEMP)?.is_some() {
                unlinkat(&self.dir, TEMP, AtFlags::empty())?;
            }
            let fd = openat(
                &self.dir,
                TEMP,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                OWNER_FILE,
            )?;
            check_access(&fd, false)?;
            let mut temp = File::from(fd);
            temp.write_all(&bytes)?;
            temp.sync_all()?;
            renameat(&self.dir, TEMP, &self.dir, RECORD)?;
            fsync(&self.dir)?;
            Ok(())
        }

        fn clear(&self) -> io::Result<()> {
            match self.existing(RECORD)? {
                Some(_) => unlinkat(&self.dir, RECORD, AtFlags::empty()).map_err(From::from),
                None => Ok(()),
            }
        }
    }

    fn check_access(fd: &OwnedFd, dir: bool) -> io::Result<()> {
        let info = rustix::fs::fstat(fd)?;
        let typ = FileType::from_raw_mode(info.st_mode);
        let mode = Mode::from_raw_mode(info.st_mode);
        let valid = if dir {
            typ == FileType::Directory && mode == OWNER_DIR
        } else {
            typ == FileType::RegularFile && mode == OWNER_FILE && info.st_nlink == 1
        };
        if !valid || info.st_uid != geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "token path is not private and owner-controlled",
            ));
        }
        Ok(())
    }

    fn decode(bytes: &[u8]) -> io::Result<Token> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid("malformed token"))?;
        let v = value
            .as_object()
            .ok_or_else(|| invalid("malformed token"))?;
        if v.len() != 6 || v.get("schema_version").and_then(Value::as_u64) != Some(1) {
            return Err(invalid("unexpected token version or fields"));
        }
        let string = |key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned)
        };
        let optional = |key: &str| match v.get(key) {
            Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() && !s.chars().any(char::is_control) => {
                Ok(Some(s.clone()))
            }
            _ => Err(invalid("malformed token field")),
        };
        let expires_at = match v.get("expires_at") {
            Some(Value::Null) => None,
            Some(Value::Number(n)) => {
                let epoch = n.as_u64().ok_or_else(|| invalid("bad expiry"))?;
                let now_epoch = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                // Re-anchor the absolute expiry onto the monotonic
                // clock: past expiries stay in the past.
                Some(if epoch > now_epoch {
                    Instant::now() + Duration::from_secs(epoch - now_epoch)
                } else {
                    Instant::now()
                })
            }
            // Legacy relative format: it was written as a duration
            // from save time, so on load it cannot be trusted as
            // fresh. Treat as expired and let the refresh grant run.
            Some(_) | None if v.get("expires_in").is_some() => Some(Instant::now()),
            _ => return Err(invalid("bad expiry")),
        };
        Ok(Token {
            access: string("access").ok_or_else(|| invalid("missing access token"))?,
            refresh: optional("refresh")?,
            expires_at,
            scope: string("scope").ok_or_else(|| invalid("missing scope"))?,
            account: optional("account")?,
        })
    }

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }
}

pub fn profile_dir(home: &Path, profile: &str) -> PathBuf {
    home.join(".gcsf").join("profiles").join(profile)
}

fn percent_decode(text: &str) -> Result<String, AuthError> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = |b: Option<u8>| {
                    b.and_then(|b| char::from(b).to_digit(16).map(|n| n as u8))
                        .ok_or(AuthError::Callback)
                };
                out.push(hex(bytes.next())? * 16 + hex(bytes.next())?);
            }
            _ => out.push(b),
        }
    }
    String::from_utf8(out).map_err(|_| AuthError::Callback)
}

fn parse_query(query: &str) -> Result<Vec<(String, String)>, AuthError> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').ok_or(AuthError::Callback)?;
            Ok((percent_decode(k)?, percent_decode(v)?))
        })
        .collect()
}

/// Serve the loopback callback on an already-bound listener (bind only
/// to 127.0.0.1). Returns the authorization `code`; validates `state`
/// and rejects error callbacks.
pub fn wait_for_callback(
    listener: &TcpListener,
    state: &str,
    timeout: Duration,
) -> Result<String, AuthError> {
    let deadline = Instant::now() + timeout;
    listener.set_nonblocking(true).map_err(AuthError::from)?;
    loop {
        if Instant::now() > deadline {
            return Err(AuthError::Timeout);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                // Accepted sockets inherit O_NONBLOCK from the listener
                // on some platforms; poll reads until the deadline
                // instead of failing on the first WouldBlock.
                let mut buf = [0u8; 4096];
                let mut filled = 0usize;
                loop {
                    if Instant::now() > deadline {
                        return Err(AuthError::Timeout);
                    }
                    match stream.read(&mut buf[filled..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            filled += n;
                            if filled >= buf.len()
                                || buf[..filled].windows(4).any(|w| w == b"\r\n\r\n")
                            {
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) => return Err(AuthError::from(e)),
                    }
                }
                let request = String::from_utf8_lossy(&buf[..filled]);
                let first_line = request.lines().next().unwrap_or("");
                let Some(target) = first_line.split_whitespace().nth(1) else {
                    continue;
                };
                let Some(query) = target.split_once('?').map(|(_, q)| q) else {
                    continue;
                };
                let params = parse_query(query).map_err(|_| AuthError::Callback)?;
                let find = |key: &str| {
                    params
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.as_str())
                };
                if let Some(error) = find("error") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\nlogin failed\n",
                    );
                    return Err(if error == "access_denied" {
                        AuthError::Denied
                    } else {
                        AuthError::Callback
                    });
                }
                if find("state") != Some(state) {
                    let _ = stream.write_all(
                        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return Err(AuthError::StateMismatch);
                }
                let Some(code) = find("code").filter(|c| !c.is_empty()) else {
                    return Err(AuthError::Callback);
                };
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
                return Ok(code.to_owned());
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(AuthError::from(e)),
        }
    }
}

/// Refresh a stored token via the token endpoint. Sends the client
/// secret whenever one is configured (Desktop clients may omit it, but
/// confidential clients require it — sending it unconditionally when
/// present is the only behavior that works for both).
pub fn refresh_token(
    transport: &mut impl crate::http::Exchange,
    token_url: &str,
    creds: &ClientCreds,
    refresh: &str,
    previous_account: Option<String>,
) -> Result<Token, AuthError> {
    let mut params: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".into()),
        ("client_id", creds.client_id.clone()),
        ("refresh_token", refresh.to_owned()),
    ];
    if let Some(secret) = &creds.client_secret {
        params.push(("client_secret", secret.clone()));
    }
    let body = params
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::http::encode_query(v)))
        .collect::<Vec<_>>()
        .join("&");
    let reply = transport
        .post_form(token_url, &body)
        .map_err(|_| AuthError::RefreshFailed)?;
    let parsed: Value =
        serde_json::from_slice(&reply.body).map_err(|_| AuthError::RefreshFailed)?;
    let mut token = parse_token_response(&parsed, Some(refresh.to_owned()))?;
    // The refresh grant returns no id_token; keep the previous
    // verified account identity.
    if token.account.is_none() {
        token.account = previous_account;
    }
    Ok(token)
}

/// Decode a token-endpoint response into a `Token`. Account identity
/// comes only from a signed `id_token`'s email claim; callers merge
/// the previous account when a grant does not return one (refresh
/// grants do not return an `id_token`).
fn parse_token_response(
    parsed: &Value,
    fallback_refresh: Option<String>,
) -> Result<Token, AuthError> {
    let access = parsed
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(AuthError::RefreshFailed)?;
    Ok(Token {
        access: access.to_owned(),
        refresh: parsed
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(fallback_refresh),
        expires_at: parsed
            .get("expires_in")
            .and_then(Value::as_u64)
            .map(|s| Instant::now() + Duration::from_secs(s)),
        scope: parsed
            .get("scope")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(SCOPE)
            .to_owned(),
        account: parsed
            .get("id_token")
            .and_then(|v| v.as_str())
            .and_then(|jwt| {
                let payload = jwt.split('.').nth(1)?;
                let decoded = decode_b64url(payload);
                let value: Value = serde_json::from_slice(&decoded).ok()?;
                value
                    .get("email")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            }),
    })
}

pub fn exchange_code(
    transport: &mut impl crate::http::Exchange,
    token_url: &str,
    creds: &ClientCreds,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<Token, AuthError> {
    let mut params: Vec<(&str, String)> = vec![
        ("code", code.to_owned()),
        ("grant_type", "authorization_code".into()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("code_verifier", verifier.to_owned()),
        ("client_id", creds.client_id.clone()),
    ];
    if let Some(secret) = &creds.client_secret {
        params.push(("client_secret", secret.clone()));
    }
    let body = params
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::http::encode_query(v)))
        .collect::<Vec<_>>()
        .join("&");
    let reply = transport
        .post_form(token_url, &body)
        .map_err(|_| AuthError::Invalid)?;
    let parsed: Value = serde_json::from_slice(&reply.body).map_err(|_| AuthError::Invalid)?;
    parse_token_response(&parsed, None)
}

fn decode_b64url(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => return Vec::new(),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn pkce_pair_is_s256_and_unpadded() {
        let (verifier, challenge) = pkce_pair().unwrap();
        assert!(verifier.len() >= 43 && !verifier.contains('='));
        assert_eq!(challenge.len(), 43);
        let expected = base64url(Sha256::digest(verifier.as_bytes()).as_slice());
        assert_eq!(challenge, expected);
    }

    #[test]
    fn token_response_extracts_account_from_id_token() {
        let payload = base64url(b"{\"email\":\"joshua.r.li.98@gmail.com\",\"aud\":\"cid\"}");
        let parsed: Value = serde_json::from_str(&format!(
            r#"{{"access_token":"ya29.x","refresh_token":"1//r","expires_in":3600,"scope":"{SCOPE}","id_token":"h.{payload}.s"}}"#
        ))
        .unwrap();
        let token = parse_token_response(&parsed, None).unwrap();
        assert_eq!(token.account.as_deref(), Some("joshua.r.li.98@gmail.com"));
        assert_eq!(token.refresh.as_deref(), Some("1//r"));
    }

    #[test]
    fn refresh_preserves_previous_refresh_token_when_response_omits_it() {
        let parsed: Value =
            serde_json::from_str(r#"{"access_token":"ya29.y","expires_in":1800}"#).unwrap();
        let token = parse_token_response(&parsed, Some("1//keep-me".to_owned())).unwrap();
        assert_eq!(token.refresh.as_deref(), Some("1//keep-me"));
        assert_eq!(token.account, None);
    }

    #[test]
    fn authorization_url_carries_pkce_and_state() {
        let url = authorization_url("client id", "http://127.0.0.1:9/", SCOPE, "chal", "state-1");
        assert!(url.contains("client_id=client%20id"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state-1"));
        assert!(url.contains("prompt=consent"));
    }

    #[test]
    fn client_json_parses_installed_and_web() {
        let creds = ClientCreds::from_client_json(
            r#"{"installed":{"client_id":"id1","client_secret":"sec","project_id":"p"}}"#,
        )
        .unwrap();
        assert_eq!(creds.client_id, "id1");
        assert_eq!(creds.client_secret.as_deref(), Some("sec"));
        let creds =
            ClientCreds::from_client_json(r#"{"web":{"client_id":"id2","auth_uri":"x"}}"#).unwrap();
        assert_eq!(creds.client_id, "id2");
        assert!(creds.client_secret.is_none());
        assert!(ClientCreds::from_client_json("{}").is_err());
    }

    #[test]
    fn query_parsing_decodes_plus_and_percent() {
        let params = parse_query("code=abc&state=expected&scope=x%20y+z").unwrap();
        assert_eq!(params[0].1, "abc");
        assert_eq!(params[2].1, "x y z");
        assert!(parse_query("code=%zz").is_err());
        assert!(parse_query("bare").is_err());
    }

    fn drive_callback(path: &str, state: &str) -> AuthError {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = state.to_owned();
        let waiter = std::thread::spawn(move || {
            wait_for_callback(&listener, &expected, Duration::from_secs(5))
        });
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
            .unwrap();
        let mut buf = [0u8; 64];
        let _ = client.read(&mut buf);
        waiter.join().unwrap().unwrap_err()
    }

    #[test]
    fn callback_rejects_wrong_state_and_denial() {
        assert_eq!(
            drive_callback("/?code=abc&state=wrong", "expected"),
            AuthError::StateMismatch
        );
        assert_eq!(
            drive_callback("/?error=access_denied&state=expected", "expected"),
            AuthError::Denied
        );
    }

    #[test]
    fn callback_returns_code_on_matching_state() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiter = std::thread::spawn(move || {
            wait_for_callback(&listener, "expected", Duration::from_secs(5))
        });
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .write_all(b"GET /?code=auth-code&state=expected HTTP/1.1\r\nHost: x\r\n\r\n")
            .unwrap();
        let mut buf = [0u8; 64];
        let _ = client.read(&mut buf);
        assert_eq!(waiter.join().unwrap().unwrap(), "auth-code");
    }
}
