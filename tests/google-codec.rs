use gdrive::upload::google::{Google, Method, Reply, Request, Wire};
use gdrive::upload::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{self, Cursor};

const SESSION: &str =
    "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=fixture";
const CREATE: &str = "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable";
const GEN: &str =
    "https://www.googleapis.com/drive/v3/files/generateIds?count=1&space=drive&type=files";
const META: &str = "https://www.googleapis.com/drive/v3/files/reserved-id?fields=id,name,mimeType,parents,trashed,size,sha256Checksum,md5Checksum";

struct Step {
    method: Method,
    url: &'static str,
    range: Option<String>,
    len: Option<usize>,
    reply: io::Result<Reply>,
}
struct Script(VecDeque<Step>);
impl Drop for Script {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.0.is_empty(), "missing expected Drive request");
        }
    }
}
impl Wire for Script {
    fn exchange(&mut self, request: Request<'_>) -> io::Result<Reply> {
        let step = self.0.pop_front().expect("unexpected Drive request");
        assert_eq!(request.method, step.method);
        assert_eq!(request.url, step.url);
        let header = |name| {
            request
                .headers
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("content-range"), step.range.as_deref());
        if let Some(len) = step.len {
            assert_eq!(request.body.len(), len);
            assert_eq!(header("content-length"), Some(len.to_string().as_str()));
        }
        if request.method == Method::Post {
            let metadata: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(
                metadata,
                json!({"id":"reserved-id","name":"snapshot.zip","parents":["root-id"],"mimeType":"application/octet-stream"})
            );
            assert_eq!(
                header("x-upload-content-length"),
                Some((CHUNK + 9).to_string().as_str())
            );
            assert_eq!(
                header("x-upload-content-type"),
                Some("application/octet-stream")
            );
        }
        step.reply
    }
}
fn reply(status: u16, headers: &[(&str, &str)], body: Value) -> io::Result<Reply> {
    Ok(Reply {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        body: if body.is_null() {
            Vec::new()
        } else {
            serde_json::to_vec(&body).unwrap()
        },
    })
}
fn step(method: Method, url: &'static str, reply: io::Result<Reply>) -> Step {
    Step {
        method,
        url,
        reply,
        range: None,
        len: None,
    }
}
fn put(range: String, len: usize, reply: io::Result<Reply>) -> Step {
    Step {
        method: Method::Put,
        url: SESSION,
        reply,
        range: Some(range),
        len: Some(len),
    }
}
fn intent() -> Intent {
    Intent {
        scope: "personal".into(),
        parent: "root-id".into(),
        name: "snapshot.zip".into(),
    }
}
#[derive(Default)]
struct Store(Option<Receipt>);
impl Checkpoint for Store {
    fn save(&mut self, receipt: &Receipt) -> io::Result<()> {
        self.0 = Some(receipt.clone());
        Ok(())
    }
}

#[test]
fn google_wire_records_lost_ack_then_resumes_from_inclusive_308_range() {
    let bytes = vec![0xAB; CHUNK + 9];
    let total = bytes.len();
    let digest = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let exact = json!({
        "id":"reserved-id","name":"snapshot.zip","mimeType":"application/octet-stream","parents":["root-id"],
        "trashed":false,"size":total.to_string(),"sha256Checksum":digest,
    });
    let mut google = Google::new(
        Script(VecDeque::from([
            step(
                Method::Get,
                GEN,
                reply(200, &[], json!({"ids":["reserved-id"]})),
            ),
            step(Method::Get, META, reply(404, &[], Value::Null)),
            step(
                Method::Post,
                CREATE,
                reply(200, &[("Location", SESSION)], Value::Null),
            ),
            put(
                format!("bytes 0-{}/{total}", CHUNK - 1),
                CHUNK,
                Err(io::Error::other("lost upload acknowledgment")),
            ),
            step(Method::Get, META, reply(404, &[], Value::Null)),
            put(
                format!("bytes */{total}"),
                0,
                reply(
                    308,
                    &[("Range", &format!("bytes=0-{}", CHUNK - 1))],
                    Value::Null,
                ),
            ),
            put(
                format!("bytes {CHUNK}-{}/{total}", total - 1),
                9,
                reply(201, &[], Value::Null),
            ),
            step(Method::Get, META, reply(200, &[], exact.clone())),
            step(Method::Get, META, reply(200, &[], exact)),
        ])),
        "personal".into(),
    );
    let mut store = Store::default();
    let mut file = Cursor::new(bytes);
    let intent = intent();
    let mut receipt = prepare(&mut google, &mut store, intent.clone(), &mut file).unwrap();
    assert_eq!(
        resume(&mut google, &mut store, &mut receipt, &intent, &mut file),
        Err(Error::Retryable)
    );
    let mut restarted = store.0.clone().unwrap();
    let value = resume(&mut google, &mut store, &mut restarted, &intent, &mut file).unwrap();
    assert_eq!(value.id, "reserved-id");
    assert_eq!(value.object.bytes, total as u64);
    assert_eq!(
        resume(&mut google, &mut store, &mut restarted, &intent, &mut file).unwrap(),
        value
    );
}

/// 403 reason taxonomy adapted from rclone's `shouldRetry`: rate-limit
/// reasons retry, quota reasons are fatal (never retryable), and an
/// unrecognized 403 is an authorization failure.
#[test]
fn distinguishes_rate_limit_quota_and_denial_403s() {
    fn error_reply(reason: &str) -> Reply {
        Reply {
            status: 403,
            headers: Vec::new(),
            body: serde_json::to_vec(&serde_json::json!({
                "error": { "errors": [{ "reason": reason, "message": "x" }] }
            }))
            .unwrap(),
        }
    }
    let cases = [
        ("rateLimitExceeded", Error::Retryable),
        ("userRateLimitExceeded", Error::Retryable),
        ("downloadQuotaExceeded", Error::QuotaExceeded),
        ("quotaExceeded", Error::QuotaExceeded),
        ("storageQuotaExceeded", Error::QuotaExceeded),
        ("teamDriveFileLimitExceeded", Error::QuotaExceeded),
        ("insufficientFileSpace", Error::AuthorizationRequired),
        ("authNotEnabled", Error::AuthorizationRequired),
    ];
    for (reason, expected) in cases {
        let mut google = Google::new(
            Script(VecDeque::from([step(
                Method::Post,
                CREATE,
                Ok(error_reply(reason)),
            )])),
            "personal".into(),
        );
        let id = Identity {
            bytes: (CHUNK + 9) as u64,
            sha256: [0; 32],
        };
        assert_eq!(
            google.begin(&intent(), "reserved-id", id),
            Err(expected),
            "reason {reason} must map to {expected:?}"
        );
    }
    // A 403 with no JSON error body is still authorization, not a retry.
    let mut google = Google::new(
        Script(VecDeque::from([step(
            Method::Post,
            CREATE,
            Ok(Reply {
                status: 403,
                headers: Vec::new(),
                body: Vec::new(),
            }),
        )])),
        "personal".into(),
    );
    let id = Identity {
        bytes: (CHUNK + 9) as u64,
        sha256: [0; 32],
    };
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Err(Error::AuthorizationRequired)
    );
}

/// Real Google `Location` values append `session_crd` alongside
/// `upload_id`; the validator must admit it (same safe charset) and
/// still reject duplicates and unknown keys.
#[test]
fn session_location_admits_session_crd_and_rejects_unknown_keys() {
    let real = "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=AEM5jnGSGrvE7yII5_lXO6ZYh-67eh3gn75OJ6I-i99xUr4eUlFMTz1R0mH2gOmRE7krfHsZcmwKwKnYSwBWD4h3rB86dzB31IsThRquOwNzxg&session_crd=AHSoBRWgWlYKJeqpzxqGNZ5v9-TE8sf63KD51_tHGkK1R_S4s9OXAMEcC-STDEpgXFcgu79gwWCxkrpaOlY";
    let unknown = "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=fixture&session_crd=abc&extra=1";
    let duplicate = "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=a&upload_id=b";
    let id = Identity {
        bytes: (CHUNK + 9) as u64,
        sha256: [0; 32],
    };
    let mut google = Google::new(
        Script(VecDeque::from([
            step(
                Method::Post,
                CREATE,
                reply(200, &[("location", real)], Value::Null),
            ),
            step(
                Method::Post,
                CREATE,
                reply(200, &[("location", unknown)], Value::Null),
            ),
            step(
                Method::Post,
                CREATE,
                reply(200, &[("location", duplicate)], Value::Null),
            ),
        ])),
        "personal".into(),
    );
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Ok(real.to_owned())
    );
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Err(Error::InvalidReply)
    );
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Err(Error::InvalidReply)
    );
}

#[test]
fn invalid_session_origin_or_duplicate_locations_are_rejected_before_media() {
    let wrong = "https://www.googleapis.com.other.example/upload/drive/v3/files?uploadType=resumable&upload_id=fixture";
    let mut google = Google::new(Script(VecDeque::new()), "personal".into());
    for bad in [
        wrong,
        "https://www.googleapis.com@other.example/upload/drive/v3/files?uploadType=resumable&upload_id=fixture",
        "http://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&upload_id=fixture",
    ] {
        assert!(matches!(google.probe(bad, 9), Err(Error::InvalidReply)));
    }
    let mut google = Google::new(
        Script(VecDeque::from([
            step(
                Method::Post,
                CREATE,
                reply(
                    200,
                    &[("location", SESSION), ("Location", wrong)],
                    Value::Null,
                ),
            ),
            step(Method::Post, CREATE, reply(409, &[], Value::Null)),
        ])),
        "personal".into(),
    );
    let id = Identity {
        bytes: (CHUNK + 9) as u64,
        sha256: [0; 32],
    };
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Err(Error::InvalidReply)
    );
    assert_eq!(
        google.begin(&intent(), "reserved-id", id),
        Err(Error::Retryable)
    );
}

#[test]
fn rejects_malformed_overlong_duplicate_and_redirect_308_headers() {
    let invalid = [
        vec![("Range", "bytes=0-10")],
        vec![("Range", "bytes=5-9")],
        vec![("Range", "bytes=0-18446744073709551615")],
        vec![("Range", "bytes=0-+1")],
        vec![("Range", "bytes=0-2"), ("range", "bytes=0-3")],
        vec![("Location", SESSION)],
    ];
    let script = invalid
        .iter()
        .map(|headers| put("bytes */10".into(), 0, reply(308, headers, Value::Null)))
        .chain([
            put("bytes */10".into(), 0, reply(308, &[], Value::Null)),
            put("bytes */10".into(), 0, reply(404, &[], Value::Null)),
        ])
        .collect();
    let mut google = Google::new(Script(script), "personal".into());
    for _ in 0..invalid.len() {
        assert!(matches!(
            google.probe(SESSION, 10),
            Err(Error::InvalidReply)
        ));
    }
    assert!(matches!(google.probe(SESSION, 10), Ok(Ack::Pending(0))));
    assert!(matches!(google.probe(SESSION, 10), Ok(Ack::Expired)));
}

#[test]
fn distinguishes_google_rate_limit_from_scope_denial() {
    let replies = VecDeque::from([
        put(
            "bytes */10".into(),
            0,
            reply(
                403,
                &[],
                json!({"error":{"errors":[{"reason":"rateLimitExceeded"}]}}),
            ),
        ),
        put(
            "bytes */10".into(),
            0,
            reply(
                403,
                &[],
                json!({"error":{"errors":[{"reason":"insufficientPermissions"}]}}),
            ),
        ),
    ]);
    let mut google = Google::new(Script(replies), "personal".into());
    assert!(matches!(google.probe(SESSION, 10), Err(Error::Retryable)));
    assert!(matches!(
        google.probe(SESSION, 10),
        Err(Error::AuthorizationRequired)
    ));
}
