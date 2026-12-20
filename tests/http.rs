//! Loopback witnesses for the real HTTP adapter: proper query escaping,
//! bounded headers and response reads, dispatch/read deadlines, no
//! redirect following, and no replay after a dropped connection.

use gdrive::drive::{Get, Transport};
use gdrive::http::{Http, Timeouts};
use gdrive::upload::google::{Method, Request, Wire};
use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Recorded {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> io::Result<Recorded> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed"));
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if raw.len() > 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
    };
    let head = std::str::from_utf8(&raw[..head_end - 2]).expect("head is ASCII");
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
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
    Ok(Recorded {
        request_line,
        headers,
        body,
    })
}

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
    connections: Arc<Mutex<usize>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

fn spawn(script: impl FnMut(&Recorded, &mut TcpStream) + Send + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(Mutex::new(0usize));
    let (requests2, connections2) = (requests.clone(), connections.clone());
    listener.set_nonblocking(true).unwrap();
    let handle = std::thread::spawn(move || {
        let mut script = script;
        // Linger after the first request so a redirect-following or
        // retrying client would be counted as an extra connection.
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    *connections2.lock().unwrap() += 1;
                    let _ = stream.set_nonblocking(false);
                    if let Ok(recorded) = read_request(&mut stream) {
                        script(&recorded, &mut stream);
                        requests2.lock().unwrap().push(recorded);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    Server {
        base,
        requests,
        connections,
        handle: Some(handle),
    }
}

impl Server {
    fn join(self) -> (Vec<Recorded>, usize) {
        if let Some(handle) = self.handle {
            handle.join().unwrap();
        }
        (
            self.requests.lock().unwrap().clone(),
            *self.connections.lock().unwrap(),
        )
    }
}

fn header<'a>(recorded: &'a Recorded, name: &str) -> Option<&'a str> {
    recorded
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn respond(stream: &mut TcpStream, raw: &str) {
    stream.write_all(raw.as_bytes()).unwrap();
    stream.flush().unwrap();
}

#[test]
fn get_escapes_query_and_streams_body() {
    let server = spawn(|_, stream| {
        respond(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
        )
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let mut response = http
        .get(Get {
            path: "/drive/v3/files".into(),
            query: vec![
                ("q", "'root-id' in parents and trashed = false".into()),
                ("fields", "nextPageToken,files(id)".into()),
                ("pageSize", "1000".into()),
            ],
        })
        .unwrap();
    assert_eq!(response.status, 200);
    let mut body = Vec::new();
    response.body.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"{\"ok\":true}");

    let authority = server.base.strip_prefix("http://").unwrap().to_owned();
    let (requests, connections) = server.join();
    assert_eq!(connections, 1);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].request_line,
        "GET /drive/v3/files?q=%27root-id%27%20in%20parents%20and%20trashed%20%3D%20false&fields=nextPageToken%2Cfiles%28id%29&pageSize=1000 HTTP/1.1"
    );
    assert_eq!(header(&requests[0], "host"), Some(authority.as_str()));
}

#[test]
fn get_does_not_follow_redirect() {
    let server = spawn(|_, stream| {
        respond(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0\r\n\r\n",
        )
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let mut response = http
        .get(Get {
            path: "/drive/v3/files/x".into(),
            query: vec![("fields", "id".into())],
        })
        .unwrap();
    assert_eq!(response.status, 302);
    let mut body = Vec::new();
    response.body.read_to_end(&mut body).unwrap();
    assert!(body.is_empty());
    let (_, connections) = server.join();
    assert_eq!(connections, 1, "redirect target must never be contacted");
}

#[test]
fn get_body_read_timeout_fires() {
    let server = spawn(|_, stream| {
        respond(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n",
        );
        std::thread::sleep(Duration::from_millis(600));
        let _ = stream.write_all(b"hello");
    });
    let timeouts = Timeouts {
        read: Duration::from_millis(100),
        ..Default::default()
    };
    let mut http = Http::with_base(&server.base, timeouts).unwrap();
    let mut response = http
        .get(Get {
            path: "/drive/v3/files/x".into(),
            query: vec![],
        })
        .unwrap();
    let mut buf = [0u8; 8];
    let error = response.body.read(&mut buf).unwrap_err();
    // Unix socket read timeouts surface as WouldBlock; the point is the
    // read was bounded, not that the kind is portable.
    assert!(matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ));
    drop(http);
    let _ = server.join();
}

#[test]
fn dispatch_deadline_bounds_header_wait() {
    let server = spawn(|_, stream| {
        std::thread::sleep(Duration::from_millis(800));
        respond(stream, "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    let timeouts = Timeouts {
        dispatch: Duration::from_millis(100),
        ..Default::default()
    };
    let mut http = Http::with_base(&server.base, timeouts).unwrap();
    let error = http
        .get(Get {
            path: "/drive/v3/files/x".into(),
            query: vec![],
        })
        .err()
        .expect("dispatch deadline must fire");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let (_, connections) = server.join();
    assert_eq!(connections, 1);
}

#[test]
fn exchange_preserves_headers_and_body() {
    let server = spawn(|_, stream| {
        respond(
            stream,
            "HTTP/1.1 200 OK\r\nLocation: https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=abc\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n{\"id\":\"x\"}",
        )
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let reply = http
        .exchange(Request {
            method: Method::Put,
            url: Cow::Owned(format!(
                "{}/upload/drive/v3/files?uploadType=resumable&upload_id=abc",
                server.base
            )),
            headers: vec![
                ("content-length", "5".into()),
                ("content-range", "bytes 0-4/5".into()),
            ],
            body: Cow::Owned(b"hello".to_vec()),
        })
        .unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, b"{\"id\":\"x\"}");
    let location = reply
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .unwrap()
        .1
        .as_str();
    assert!(location.contains("upload_id=abc"), "{location}");

    let (requests, connections) = server.join();
    assert_eq!(connections, 1);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .request_line
            .starts_with("PUT /upload/drive/v3/files?uploadType=resumable&upload_id=abc HTTP/1.1")
    );
    assert_eq!(header(&requests[0], "content-range"), Some("bytes 0-4/5"));
    assert_eq!(requests[0].body, b"hello");
}

#[test]
fn exchange_passes_through_308_range() {
    let server = spawn(|_, stream| {
        respond(
            stream,
            "HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-255\r\nContent-Length: 0\r\n\r\n",
        )
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let reply = http
        .exchange(Request {
            method: Method::Put,
            url: Cow::Owned(format!(
                "{}/upload/drive/v3/files?uploadType=resumable&upload_id=abc",
                server.base
            )),
            headers: vec![
                ("content-length", "0".into()),
                ("content-range", "bytes */262144".into()),
            ],
            body: Cow::Borrowed(&[]),
        })
        .unwrap();
    assert_eq!(reply.status, 308);
    assert_eq!(
        reply
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("range"))
            .map(|(_, v)| v.as_str()),
        Some("bytes=0-255")
    );
    let _ = server.join();
}

#[test]
fn exchange_rejects_overlong_response_body() {
    let server = spawn(|_, stream| {
        let mut head = String::from("HTTP/1.1 200 OK\r\nContent-Length: 70000\r\n\r\n");
        head.push_str(&"x".repeat(70_000));
        respond(stream, &head);
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let error = http
        .exchange(Request {
            method: Method::Get,
            url: Cow::Owned(format!("{}/drive/v3/files/generateIds", server.base)),
            headers: vec![],
            body: Cow::Borrowed(&[]),
        })
        .err()
        .expect("overlong body must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let _ = server.join();
}

#[test]
fn exchange_rejects_too_many_headers() {
    let server = spawn(|_, stream| {
        let mut head = String::from("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n");
        for i in 0..70 {
            head.push_str(&format!("X-Test-{i}: v\r\n"));
        }
        head.push_str("\r\n");
        respond(stream, &head);
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    let error = http
        .exchange(Request {
            method: Method::Get,
            url: Cow::Owned(format!("{}/drive/v3/files/generateIds", server.base)),
            headers: vec![],
            body: Cow::Borrowed(&[]),
        })
        .err()
        .expect("header flood must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let _ = server.join();
}

#[test]
fn exchange_does_not_replay_after_drop() {
    let server = spawn(|_, stream| {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    });
    let mut http = Http::with_base(&server.base, Timeouts::default()).unwrap();
    http.exchange(Request {
        method: Method::Get,
        url: Cow::Owned(format!("{}/drive/v3/files/generateIds", server.base)),
        headers: vec![],
        body: Cow::Borrowed(&[]),
    })
    .err()
    .expect("dropped connection must surface an error");
    let (_, connections) = server.join();
    assert_eq!(connections, 1, "a dropped connection must not be replayed");
}

#[test]
fn rejects_invalid_base() {
    assert!(Http::with_base("ftp://example.com", Timeouts::default()).is_err());
    assert!(Http::with_base("http://example.com/?x=1", Timeouts::default()).is_err());
    assert!(Http::with_base("not a url", Timeouts::default()).is_err());
}
