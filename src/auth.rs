//! OAuth 2.0 authorization code flow with PKCE (S256) against a loopback
//! callback, and token refresh. No credential value is ever printed.

use getrandom::fill as getrandom_fill;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// `drive.file` is the only Drive access. `openid email` makes the
/// token endpoint return an `id_token` so the account email can be
/// verified instead of guessed from the profile name.
pub const SCOPE: &str = "openid email https://www.googleapis.com/auth/drive.file";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    Io(io::ErrorKind),
    /// The OAuth client document is missing or is not a client document.
    Client,
    Timeout,
    Callback,
    StateMismatch,
    Denied,
    /// Google could not be reached, or asked for a later retry.
    Network,
    /// Google refused the grant.
    Refused,
    /// Google returned no verified account identity or no refresh token.
    Unidentified,
    /// The profile belongs to another Google account.
    AccountMismatch,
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

/// A refreshable Google authorization.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub access: String,
    pub refresh: String,
    /// Unix seconds. `None` means unknown, and forces a refresh.
    pub expires_at: Option<u64>,
    pub scope: String,
}

impl Token {
    pub fn is_fresh(&self) -> bool {
        self.expires_at
            .is_some_and(|expires| expires > unix_now() + 30)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[derive(Clone, PartialEq, Eq)]
pub struct ClientCreds {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub project_id: Option<String>,
}

impl fmt::Debug for ClientCreds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCreds").finish_non_exhaustive()
    }
}

impl ClientCreds {
    /// Parse a downloaded Desktop-app OAuth client JSON. Installers use
    /// `installed`, web/CI use `web`.
    pub fn from_client_json(text: &str) -> Result<Self, AuthError> {
        let value: Value = serde_json::from_str(text).map_err(|_| AuthError::Client)?;
        let node = ["installed", "web"]
            .iter()
            .find_map(|k| value.get(*k))
            .ok_or(AuthError::Client)?;
        let str_field = |key: &str| {
            node.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Ok(Self {
            client_id: str_field("client_id").ok_or(AuthError::Client)?,
            client_secret: str_field("client_secret"),
            project_id: str_field("project_id"),
        })
    }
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

/// Exchange the refresh token for a new access token. Google may omit the
/// refresh token and scope, in which case the previous values still apply.
pub fn refresh_token(
    transport: &mut impl crate::http::Exchange,
    token_url: &str,
    creds: &ClientCreds,
    previous: &Token,
) -> Result<Token, AuthError> {
    let parsed = grant(
        transport,
        token_url,
        creds,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &previous.refresh),
        ],
    )?;
    decode_token(&parsed, Some(previous))
}

/// Exchange an authorization code for a token and the verified account email.
pub fn exchange_code(
    transport: &mut impl crate::http::Exchange,
    token_url: &str,
    creds: &ClientCreds,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<(Token, String), AuthError> {
    let parsed = grant(
        transport,
        token_url,
        creds,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ],
    )?;
    let account = verified_account(&parsed, &creds.client_id).ok_or(AuthError::Unidentified)?;
    Ok((decode_token(&parsed, None)?, account))
}

fn grant(
    transport: &mut impl crate::http::Exchange,
    token_url: &str,
    creds: &ClientCreds,
    params: &[(&str, &str)],
) -> Result<Value, AuthError> {
    let mut fields = params.to_vec();
    fields.push(("client_id", &creds.client_id));
    if let Some(secret) = &creds.client_secret {
        fields.push(("client_secret", secret));
    }
    let body = fields
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::http::encode_query(v)))
        .collect::<Vec<_>>()
        .join("&");
    let reply = transport
        .post_form(token_url, &body)
        .map_err(|_| AuthError::Network)?;
    match reply.status {
        200 => serde_json::from_slice(&reply.body).map_err(|_| AuthError::Refused),
        408 | 429 | 500..=599 => Err(AuthError::Network),
        _ => Err(AuthError::Refused),
    }
}

fn decode_token(parsed: &Value, previous: Option<&Token>) -> Result<Token, AuthError> {
    let field = |key: &str| {
        parsed[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(Token {
        access: field("access_token").ok_or(AuthError::Refused)?,
        refresh: field("refresh_token")
            .or_else(|| previous.map(|token| token.refresh.clone()))
            .ok_or(AuthError::Unidentified)?,
        expires_at: parsed["expires_in"]
            .as_u64()
            .map(|seconds| unix_now().saturating_add(seconds)),
        scope: field("scope")
            .or_else(|| previous.map(|token| token.scope.clone()))
            .unwrap_or_else(|| SCOPE.to_owned()),
    })
}

/// The email claim of an `id_token` received directly from the token endpoint
/// over TLS, which is what lets its signature go unchecked. The claim counts
/// only when Google issued it to this client and verified the address.
fn verified_account(parsed: &Value, client_id: &str) -> Option<String> {
    let payload = parsed["id_token"].as_str()?.split('.').nth(1)?;
    let claims: Value = serde_json::from_slice(&decode_b64url(payload)).ok()?;
    let issued = matches!(
        claims["iss"].as_str(),
        Some("https://accounts.google.com" | "accounts.google.com")
    );
    if !issued || claims["aud"].as_str() != Some(client_id) || claims["email_verified"] != true {
        return None;
    }
    claims["email"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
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

    fn identity_response(claims: &str) -> Value {
        let payload = base64url(claims.as_bytes());
        serde_json::json!({
            "access_token": "access", "refresh_token": "refresh", "expires_in": 3600,
            "id_token": format!("h.{payload}.s"),
        })
    }

    #[test]
    fn account_requires_a_verified_google_identity_for_this_client() {
        let good = r#"{"iss":"https://accounts.google.com","aud":"cid","email":"user@example.com","email_verified":true}"#;
        assert_eq!(
            verified_account(&identity_response(good), "cid").as_deref(),
            Some("user@example.com")
        );
        for (claims, client) in [
            (good.to_owned(), "other-client"),
            (good.replace("accounts.google.com", "evil.example"), "cid"),
            (good.replace("true", "false"), "cid"),
            (good.replace("user@example.com", ""), "cid"),
        ] {
            assert_eq!(verified_account(&identity_response(&claims), client), None);
        }
        assert_eq!(verified_account(&serde_json::json!({}), "cid"), None);
    }

    #[test]
    fn refresh_keeps_the_previous_refresh_token_and_scope_when_omitted() {
        let previous = Token {
            access: "old".into(),
            refresh: "keep-me".into(),
            expires_at: None,
            scope: "granted".into(),
        };
        let parsed = serde_json::json!({"access_token": "new", "expires_in": 1800});
        let token = decode_token(&parsed, Some(&previous)).unwrap();
        assert_eq!(
            (token.access.as_str(), token.refresh.as_str(), token.scope.as_str()),
            ("new", "keep-me", "granted")
        );
        assert!(token.is_fresh() && !previous.is_fresh());
        assert_eq!(decode_token(&parsed, None), Err(AuthError::Unidentified));
        assert!(!format!("{token:?}").contains("keep-me"));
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
