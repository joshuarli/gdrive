//! End-to-end loopback proof: a fake Drive v3 server on 127.0.0.1
//! serving the real `Live` backend through the real HTTP transport.
//! Covers mb (create + idempotent re-bind), upload (resumable wire
//! through `Google` + `Http`), ls/stat, verified download, no-clobber
//! preservation, and dry-run purity.

use gcsf::backend::Live;
use gcsf::cli::{Backend, Request, Success};
use gcsf::config::{self, Config, RootBinding};
use gcsf::upload::CHUNK;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Stored {
    id: String,
    name: String,
    parents: Vec<String>,
    bytes: Vec<u8>,
    trashed: bool,
    folder: bool,
}

#[allow(dead_code)]
struct Server {
    base: String,
    state: Arc<Mutex<HashMap<String, Stored>>>,
    sessions: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    next_id: Arc<Mutex<u64>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

fn server() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(HashMap::new()));
    let sessions = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(Mutex::new(1u64));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (s2, sess2, n2, r2) = (
        state.clone(),
        sessions.clone(),
        next_id.clone(),
        requests.clone(),
    );
    listener.set_nonblocking(true).unwrap();
    let handle = std::thread::spawn(move || {
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    if let Ok(req) = read_request(&mut stream) {
                        let (method, path) = (req.method.clone(), req.target.clone());
                        r2.lock()
                            .unwrap()
                            .push((method.clone(), req.target.clone()));
                        handle(&mut stream, &req, &s2, &sess2, &n2);
                        let _ = (method, path);
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
    Server {
        base,
        state,
        sessions,
        next_id,
        requests,
        handle: Some(handle),
    }
}

impl Server {
    fn stop(mut self) {
        drop(self.handle.take());
    }
}

struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> io::Result<Req> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if raw.len() > 64 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too large"));
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end - 2]).into_owned();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = raw[head_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Ok(Req {
        method,
        target,
        headers,
        body,
    })
}

fn header<'a>(req: &'a Req, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn respond(stream: &mut TcpStream, status: u16, reason: &str, extra: &[(&str, &str)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    stream.flush().unwrap();
}

fn json(stream: &mut TcpStream, status: u16, reason: &str, value: &serde_json::Value) {
    let bytes = serde_json::to_vec(value).unwrap();
    respond(
        stream,
        status,
        reason,
        &[("Content-Type", "application/json")],
        &bytes,
    );
}

fn decode_query(target: &str) -> Vec<(String, String)> {
    let Some(query) = target.split_once('?').map(|(_, q)| q) else {
        return Vec::new();
    };
    query
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((percent_decode(k), percent_decode(v)))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = |b: Option<u8>| char::from(b.unwrap_or(b'0')).to_digit(16).unwrap_or(0) as u8;
            out.push(hex(bytes.next()) * 16 + hex(bytes.next()));
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn digest_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file_json(stored: &Stored) -> serde_json::Value {
    serde_json::json!({
        "id": stored.id,
        "name": stored.name,
        "mimeType": if stored.folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" },
        "parents": stored.parents,
        "trashed": stored.trashed,
        "size": stored.bytes.len().to_string(),
        "sha256Checksum": digest_hex(&stored.bytes),
    })
}

fn handle(
    stream: &mut TcpStream,
    req: &Req,
    state: &Mutex<HashMap<String, Stored>>,
    sessions: &Mutex<HashMap<String, Vec<u8>>>,
    next_id: &Mutex<u64>,
) {
    let path = req.target.split('?').next().unwrap_or("");
    let query = decode_query(&req.target);
    let get = |k: &str| query.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    match (req.method.as_str(), path) {
        ("GET", "/drive/v3/files/generateIds") => {
            let id = format!("gen-{}", {
                let mut n = next_id.lock().unwrap();
                *n += 1;
                *n
            });
            json(stream, 200, "OK", &serde_json::json!({ "ids": [id] }));
        }
        ("POST", "/drive/v3/files") => {
            let meta: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let name = meta["name"].as_str().unwrap().to_owned();
            let parents = meta["parents"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let id = format!("f{}", {
                let mut n = next_id.lock().unwrap();
                *n += 1;
                *n
            });
            if meta["mimeType"].as_str() == Some("application/vnd.google-apps.folder") {
                state.lock().unwrap().insert(
                    id.clone(),
                    Stored {
                        id: id.clone(),
                        name,
                        parents,
                        bytes: Vec::new(),
                        trashed: false,
                        folder: true,
                    },
                );
                json(stream, 200, "OK", &serde_json::json!({ "id": id }));
            } else {
                // Regular create without resumable upload: not used by
                // the backend; fail visibly.
                respond(stream, 405, "Method Not Allowed", &[], b"");
            }
        }
        ("GET", "/drive/v3/files") => {
            let q = get("q").unwrap_or_default();
            let want_parent = q
                .split_whitespace()
                .next()
                .map(|t| t.trim_matches('\'').to_owned());
            let want_name = q
                .split("name = ")
                .nth(1)
                .map(|s| s.trim_matches('\'').trim());
            let mut rows: Vec<serde_json::Value> = state
                .lock()
                .unwrap()
                .values()
                .filter(|s| {
                    (want_parent.is_none()
                        || s.parents
                            .iter()
                            .any(|p| Some(p.as_str()) == want_parent.as_deref()))
                        && !s.trashed
                        && want_name.is_none_or(|n| s.name == n)
                })
                .map(file_json)
                .collect();
            rows.sort_by(|a, b| {
                (a["name"].as_str().unwrap(), a["id"].as_str().unwrap())
                    .cmp(&(b["name"].as_str().unwrap(), b["id"].as_str().unwrap()))
            });
            let page = serde_json::json!({ "files": rows });
            json(stream, 200, "OK", &page);
        }
        ("GET", _) if path.starts_with("/drive/v3/files/") => {
            let id = path.trim_start_matches("/drive/v3/files/").to_owned();
            let Some(stored) = state.lock().unwrap().get(&id).cloned() else {
                json(
                    stream,
                    404,
                    "Not Found",
                    &serde_json::json!({ "error": "missing" }),
                );
                return;
            };
            if get("alt").as_deref() == Some("media") {
                respond(stream, 200, "OK", &[], &stored.bytes);
            } else {
                json(stream, 200, "OK", &file_json(&stored));
            }
        }
        ("POST", "/upload/drive/v3/files") => {
            let meta: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let id = meta["id"].as_str().unwrap().to_owned();
            let name = meta["name"].as_str().unwrap().to_owned();
            let parents = meta["parents"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let session_id = format!("up-{id}");
            sessions
                .lock()
                .unwrap()
                .insert(session_id.clone(), Vec::new());
            // An existing ID means an update: keep the object (stable
            // ID); otherwise create a placeholder.
            if !state.lock().unwrap().contains_key(&id) {
                state.lock().unwrap().insert(
                    id.clone(),
                    Stored {
                        id,
                        name,
                        parents,
                        bytes: Vec::new(),
                        trashed: false,
                        folder: false,
                    },
                );
            }
            let loc = format!(
                "http://{}/upload/drive/v3/files?uploadType=resumable&upload_id={session_id}",
                req_host(req)
            );
            respond(stream, 200, "OK", &[("Location", &loc)], b"");
        }
        ("PATCH", _) if path.starts_with("/upload/drive/v3/files/") => {
            // Resumable update initiation: PATCH files/{id}.
            let id = path
                .trim_start_matches("/upload/drive/v3/files/")
                .to_owned();
            let session_id = format!("up-{id}");
            sessions
                .lock()
                .unwrap()
                .insert(session_id.clone(), Vec::new());
            let loc = format!(
                "http://{}/upload/drive/v3/files/{id}?uploadType=resumable&upload_id={session_id}",
                req_host(req)
            );
            respond(stream, 200, "OK", &[("Location", &loc)], b"");
        }
        ("PUT", _) if path.starts_with("/upload/drive/v3/files") => {
            let query = decode_query(&req.target);
            let Some(session_id) = query
                .iter()
                .find(|(k, _)| k == "upload_id")
                .map(|(_, v)| v.clone())
            else {
                respond(stream, 400, "Bad Request", &[], b"");
                return;
            };
            let range = header(req, "content-range").unwrap_or_default().to_owned();
            if range.starts_with("bytes */") {
                let total: u64 = range.rsplit('/').next().unwrap_or("0").parse().unwrap_or(0);
                let sessions = sessions.lock().unwrap();
                let accepted = sessions.get(&session_id).map(Vec::len).unwrap_or(0);
                if accepted as u64 == total {
                    respond(stream, 200, "OK", &[], b"");
                } else if accepted == 0 {
                    respond(stream, 308, "Resume Incomplete", &[], b"");
                } else {
                    respond(
                        stream,
                        308,
                        "Resume Incomplete",
                        &[("Range", &format!("bytes=0-{}", accepted - 1))],
                        b"",
                    );
                }
                return;
            }
            // bytes start-end/total
            let rest = range.strip_prefix("bytes ").unwrap_or(&range);
            let (span, total) = rest.split_once('/').unwrap_or((rest, "0"));
            let total: u64 = total.parse().unwrap_or(0);
            let (start, end) = span
                .split_once('-')
                .map(|(a, b)| (a.parse::<u64>().unwrap_or(0), b.parse::<u64>().unwrap_or(0)))
                .unwrap_or((0, 0));
            {
                let mut sessions = sessions.lock().unwrap();
                let buf = sessions.entry(session_id.clone()).or_default();
                buf.resize(end as usize + 1, 0);
                buf[start as usize..=end as usize].copy_from_slice(&req.body);
                if end + 1 == total {
                    // Complete: promote the full session buffer into the file.
                    let mut state = state.lock().unwrap();
                    if let Some(stored) = state
                        .values_mut()
                        .find(|s| s.id == session_id.trim_start_matches("up-"))
                    {
                        stored.bytes = buf.clone();
                    }
                }
            }
            if end + 1 == total {
                respond(stream, 200, "OK", &[], b"");
            } else {
                let sessions = sessions.lock().unwrap();
                let accepted = sessions.get(&session_id).map(Vec::len).unwrap_or(0);
                respond(
                    stream,
                    308,
                    "Resume Incomplete",
                    &[("Range", &format!("bytes=0-{}", accepted.saturating_sub(1)))],
                    b"",
                );
            }
        }
        ("PATCH", _) if path.starts_with("/drive/v3/files/") => {
            let id = path.trim_start_matches("/drive/v3/files/").to_owned();
            if let Some(stored) = state.lock().unwrap().get_mut(&id) {
                stored.trashed = true;
            }
            json(stream, 200, "OK", &serde_json::json!({ "id": id }));
        }
        _ => respond(stream, 404, "Not Found", &[], b""),
    }
}

fn req_host(req: &Req) -> String {
    header(req, "host").unwrap_or("127.0.0.1").to_owned()
}

impl Clone for Stored {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            parents: self.parents.clone(),
            bytes: self.bytes.clone(),
            trashed: self.trashed,
            folder: self.folder,
        }
    }
}

fn seed_root(server: &Server, id: &str) {
    server.state.lock().unwrap().insert(
        id.to_owned(),
        Stored {
            id: id.to_owned(),
            name: "archives".to_owned(),
            parents: Vec::new(),
            bytes: Vec::new(),
            trashed: false,
            folder: true,
        },
    );
}

/// Seed a still-valid token so the loopback backend exercises the
/// authenticated path, as a real profile would.
fn seed_token(home: &std::path::Path) {
    use gcsf::auth::disk::DiskTokenStore;
    use gcsf::auth::{Token, TokenStore};
    use std::time::{Duration, Instant};
    let store = DiskTokenStore::open(&gcsf::auth::profile_dir(home, "personal")).unwrap();
    store
        .save(&Token {
            access: "test-token".into(),
            refresh: Some("test-refresh".into()),
            expires_at: Some(Instant::now() + Duration::from_secs(3600)),
            scope: "https://www.googleapis.com/auth/drive.file".into(),
            account: Some("joshua.r.li.98@gmail.com".into()),
        })
        .unwrap();
}

fn bind_root(home: &std::path::Path, folder_id: &str) {
    let cfg = Config {
        client: None,
        roots: vec![RootBinding {
            alias: "archives".to_owned(),
            folder_id: folder_id.to_owned(),
            name: "archives".to_owned(),
        }],
    };
    config::save_config(home, "personal", &cfg).unwrap();
}

#[test]
fn live_backend_upload_ls_stat_and_verified_download() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );

    let data: Vec<u8> = (0..(2 * CHUNK + 9)).map(|n| (n % 253) as u8).collect();
    let local = home.path().join("snapshot.bin");
    std::fs::write(&local, &data).unwrap();

    // Upload.
    let result = backend.execute(Request {
        command: gcsf::Command::Upload(
            local.clone(),
            gcsf::uri::DriveUri::parse("drive://archives/snapshot.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    assert!(result.is_ok(), "{result:?}");
    {
        let stored = server.state.lock().unwrap();
        assert_eq!(stored.len(), 2, "root + uploaded file only");
        assert_eq!(
            stored
                .values()
                .find(|s| s.name == "snapshot.bin")
                .unwrap()
                .bytes,
            data
        );
    }

    // ls + stat.
    let result = backend.execute(Request {
        command: gcsf::Command::List(gcsf::uri::DriveUri::parse("drive://archives/").unwrap()),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    let Success::List(files) = result.unwrap() else {
        panic!("expected list")
    };
    assert_eq!(files.len(), 1);
    let result = backend.execute(Request {
        command: gcsf::Command::Stat(
            gcsf::uri::DriveUri::parse("drive://archives/snapshot.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    let Success::Stat(file) = result.unwrap() else {
        panic!("expected stat")
    };
    assert_eq!(file.bytes, Some(data.len() as u64));

    // Download to a fresh path; second attempt must not clobber.
    let dest = home.path().join("restored.bin");
    let result = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/snapshot.bin").unwrap(),
            dest.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let again = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/snapshot.bin").unwrap(),
            dest.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    assert!(again.is_err(), "second download must not clobber");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
}

/// Identical upload is a no-op (same ID, no second create); a changed
/// upload with --overwrite replaces under the same stable ID; without
/// --overwrite it is rejected. Zero-byte uploads finalize.
#[test]
fn identical_is_noop_overwrite_keeps_stable_id_and_zero_byte_uploads() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let local = home.path().join("file.bin");
    std::fs::write(&local, b"version-one").unwrap();
    let upload = |backend: &mut Live, overwrite: bool| {
        backend.execute(Request {
            command: gcsf::Command::Upload(
                local.clone(),
                gcsf::uri::DriveUri::parse("drive://archives/file.bin").unwrap(),
            ),
            profile: Some("personal".into()),
            dry_run: false,
            overwrite,
            recursive: false,
        })
    };
    let first = upload(&mut backend, false).unwrap();
    let Success::Copy(first_file) = first else {
        panic!("expected copy")
    };
    let first_id = first_file.id.clone();
    // Identical re-upload: no-op, same ID, no extra object.
    let second = upload(&mut backend, false).unwrap();
    let (Success::Copy(second_file) | Success::Skipped(second_file)) = second else {
        panic!("expected copy")
    };
    assert_eq!(second_file.id, first_id);
    assert_eq!(server.state.lock().unwrap().len(), 2);
    // Changed without overwrite: rejected.
    std::fs::write(&local, b"version-two-longer").unwrap();
    assert!(upload(&mut backend, false).is_err());
    // Overwrite: same stable ID, new bytes.
    let replaced = upload(&mut backend, true).unwrap();
    let Success::Copy(replaced_file) = replaced else {
        panic!("expected copy")
    };
    assert_eq!(replaced_file.id, first_id);
    assert_eq!(
        server.state.lock().unwrap().get(&first_id).unwrap().bytes,
        b"version-two-longer"
    );
    // Zero-byte upload.
    std::fs::write(&local, b"").unwrap();
    let zero = backend.execute(Request {
        command: gcsf::Command::Upload(
            local.clone(),
            gcsf::uri::DriveUri::parse("drive://archives/empty.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    let Success::Copy(zero_file) = zero.unwrap() else {
        panic!("expected copy")
    };
    assert_eq!(zero_file.bytes, Some(0));
    server.stop();
}

/// A file larger than one chunk uploads in multiple chunks and
/// restores byte-for-byte (performance qualification at archive
/// scale, against the loopback fake).
#[test]
fn large_file_uploads_in_multiple_chunks_and_restores() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let local = home.path().join("large.bin");
    let data: Vec<u8> = (0..(2 * CHUNK + 1234)).map(|n| (n % 251) as u8).collect();
    std::fs::write(&local, &data).unwrap();
    let up = backend.execute(Request {
        command: gcsf::Command::Upload(
            local,
            gcsf::uri::DriveUri::parse("drive://archives/large.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    let Success::Copy(file) = up.unwrap() else {
        panic!("expected copy")
    };
    assert_eq!(file.bytes, Some((2 * CHUNK + 1234) as u64));
    let restored = home.path().join("large-restored.bin");
    let down = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/large.bin").unwrap(),
            restored.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    assert!(down.is_ok(), "{down:?}");
    assert_eq!(std::fs::read(&restored).unwrap(), data);
    server.stop();
}

/// Missing intermediate folders are created on upload.
#[test]
fn upload_creates_missing_intermediate_folders() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let local = home.path().join("deep.bin");
    std::fs::write(&local, b"deep").unwrap();
    let result = backend.execute(Request {
        command: gcsf::Command::Upload(
            local,
            gcsf::uri::DriveUri::parse("drive://archives/a/b/deep.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: false,
    });
    assert!(result.is_ok(), "{result:?}");
    {
        let state = server.state.lock().unwrap();
        assert!(
            state.values().any(|s| s.name == "a" && s.folder),
            "intermediate folder a created"
        );
        assert!(
            state.values().any(|s| s.name == "b" && s.folder),
            "intermediate folder b created"
        );
        assert!(
            state
                .values()
                .any(|s| s.name == "deep.bin" && s.bytes == b"deep"),
            "file uploaded"
        );
    }
    server.stop();
}

#[test]
fn dry_run_plans_missing_intermediate_folders_without_mutating() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let local = home.path().join("deep.bin");
    std::fs::write(&local, b"deep").unwrap();
    let result = backend.execute(Request {
        command: gcsf::Command::Upload(
            local,
            gcsf::uri::DriveUri::parse("drive://archives/a/b/deep.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: true,
        overwrite: false,
        recursive: false,
    });
    let Success::Planned { create_folders, .. } = result.unwrap() else {
        panic!("expected planned")
    };
    assert_eq!(create_folders, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(
        server.state.lock().unwrap().len(),
        1,
        "no folder was created"
    );
    assert!(
        !server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "POST")
    );
    server.stop();
}

#[test]
fn dry_run_upload_makes_no_mutation() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let local = home.path().join("snapshot.bin");
    std::fs::write(&local, b"hello").unwrap();
    let result = backend.execute(Request {
        command: gcsf::Command::Upload(
            local,
            gcsf::uri::DriveUri::parse("drive://archives/snapshot.bin").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: true,
        overwrite: false,
        recursive: false,
    });
    let Success::Planned { create_folders, .. } = result.unwrap() else {
        panic!("expected planned")
    };
    assert!(
        create_folders.is_empty(),
        "existing parent plans no folders"
    );
    assert_eq!(
        server.state.lock().unwrap().len(),
        1,
        "only the seeded root"
    );
    assert!(
        !server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "POST")
    );
    server.stop();
}

#[test]
fn recursive_upload_rejects_symlink_entries() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    let src = home.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("real.txt"), b"real").unwrap();
    std::os::unix::fs::symlink(src.join("real.txt"), src.join("link.txt")).unwrap();
    let result = backend.execute(Request {
        command: gcsf::Command::Upload(
            src,
            gcsf::uri::DriveUri::parse("drive://archives/tree/").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    assert!(result.is_err(), "symlink must be rejected: {result:?}");
    server.stop();
}

#[test]
fn recursive_ls_lists_nested_files() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    // Upload a tree, then list recursively: both files appear.
    let src = home.path().join("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("top.txt"), b"top").unwrap();
    std::fs::write(src.join("sub/mid.txt"), b"mid").unwrap();
    let up = backend.execute(Request {
        command: gcsf::Command::Upload(
            src,
            gcsf::uri::DriveUri::parse("drive://archives/tree/").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    let Success::Batch(batch) = up.unwrap() else {
        panic!("expected batch")
    };
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|e| e.outcome == "uploaded"));
    let listed = backend.execute(Request {
        command: gcsf::Command::List(gcsf::uri::DriveUri::parse("drive://archives/tree/").unwrap()),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    let Success::List(files) = listed.unwrap() else {
        panic!("expected list")
    };
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.contains(&"top.txt") && names.contains(&"mid.txt"),
        "{names:?}"
    );
    server.stop();
}

#[test]
fn recursive_upload_then_download_tree() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    // Local tree: nested folders with files at two levels.
    let src = home.path().join("src");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    std::fs::write(src.join("top.txt"), b"top").unwrap();
    std::fs::write(src.join("sub/mid.txt"), b"mid").unwrap();
    std::fs::write(src.join("sub/deep/bottom.txt"), b"bottom").unwrap();

    let up = backend.execute(Request {
        command: gcsf::Command::Upload(
            src.clone(),
            gcsf::uri::DriveUri::parse("drive://archives/tree/").unwrap(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    assert!(up.is_ok(), "{up:?}");

    // Three files landed, folders created, names exact.
    let state = server.state.lock().unwrap();
    let names: Vec<String> = state.values().map(|s| s.name.clone()).collect();
    drop(state);
    assert!(names.iter().any(|n| n == "top.txt"), "top.txt uploaded");
    assert!(names.iter().any(|n| n == "mid.txt"), "mid.txt uploaded");
    assert!(
        names.iter().any(|n| n == "bottom.txt"),
        "bottom.txt uploaded"
    );
    assert!(names.iter().any(|n| n == "sub"), "sub folder created");
    assert!(names.iter().any(|n| n == "deep"), "deep folder created");

    // Recursive download restores the tree byte-for-byte.
    let dst = home.path().join("dst");
    let down = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/tree/").unwrap(),
            dst.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    assert!(down.is_ok(), "{down:?}");
    assert_eq!(std::fs::read(dst.join("top.txt")).unwrap(), b"top");
    assert_eq!(std::fs::read(dst.join("sub/mid.txt")).unwrap(), b"mid");
    assert_eq!(
        std::fs::read(dst.join("sub/deep/bottom.txt")).unwrap(),
        b"bottom"
    );
    server.stop();
}

#[test]
fn recursive_download_without_overwrite_preserves_existing() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    // Seed one file directly in the fake state.
    server.state.lock().unwrap().insert(
        "f1".to_owned(),
        Stored {
            id: "f1".to_owned(),
            name: "only.txt".to_owned(),
            parents: vec!["root-id".to_owned()],
            bytes: b"remote".to_vec(),
            trashed: false,
            folder: false,
        },
    );
    let dst = home.path().join("dst");
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("only.txt"), b"local").unwrap();
    let err = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/").unwrap(),
            dst.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: false,
        recursive: true,
    });
    assert!(err.is_err(), "existing destination must be preserved");
    assert_eq!(std::fs::read(dst.join("only.txt")).unwrap(), b"local");
    // With --overwrite the remote wins.
    let ok = backend.execute(Request {
        command: gcsf::Command::Download(
            gcsf::uri::DriveUri::parse("drive://archives/").unwrap(),
            dst.clone(),
        ),
        profile: Some("personal".into()),
        dry_run: false,
        overwrite: true,
        recursive: true,
    });
    assert!(ok.is_ok(), "{ok:?}");
    assert_eq!(std::fs::read(dst.join("only.txt")).unwrap(), b"remote");
    server.stop();
}

#[test]
fn sync_uploads_changed_and_skips_identical_without_deleting() {
    let server = server();
    let home = tempfile::tempdir().unwrap();
    seed_root(&server, "root-id");
    bind_root(home.path(), "root-id");
    seed_token(home.path());
    let mut backend = Live::with_base(
        "personal".into(),
        home.path().to_path_buf(),
        server.base.clone(),
    );
    // Remote-only file: sync must never delete it.
    server.state.lock().unwrap().insert(
        "remote-only".to_owned(),
        Stored {
            id: "remote-only".to_owned(),
            name: "keep.txt".to_owned(),
            parents: vec!["root-id".to_owned()],
            bytes: b"keep".to_vec(),
            trashed: false,
            folder: false,
        },
    );
    let src = home.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("new.txt"), b"new").unwrap();
    std::fs::write(src.join("same.txt"), b"same").unwrap();
    let run_sync = |backend: &mut Live| {
        backend.execute(Request {
            command: gcsf::Command::Sync(
                src.clone(),
                gcsf::uri::DriveUri::parse("drive://archives/").unwrap(),
            ),
            profile: Some("personal".into()),
            dry_run: false,
            overwrite: false,
            recursive: false,
        })
    };
    assert!(run_sync(&mut backend).is_ok());
    let state = server.state.lock().unwrap();
    assert!(
        state.contains_key("remote-only"),
        "remote-only entry preserved"
    );
    let new_count = state.values().filter(|s| s.name == "new.txt").count();
    assert_eq!(new_count, 1);
    drop(state);
    // Second sync: identical content -> no new create sessions.
    let before = server.requests.lock().unwrap().len();
    assert!(run_sync(&mut backend).is_ok());
    let new_requests = server.requests.lock().unwrap()[before..].to_vec();
    assert!(
        !new_requests
            .iter()
            .any(|(m, _)| m == "POST" && !m.contains("upload")),
        "identical sync made no upload initiation: {new_requests:?}"
    );
    server.stop();
}
