use gcsf::drive::{Drive, Error, Get, Kind, Response, Root, Transport};
use gcsf::uri::DriveUri;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, Cursor, Read};

const BYTES: &[u8] = b"synthetic archive\x00\xff\n";
const SHA: &str = "25dc31dae71bf152beeba3b49a7f4e2ac347d366531e1e2b99bb9c7ed530015a";

struct Exchange {
    path: &'static str,
    query: Vec<(&'static str, &'static str)>,
    status: u16,
    bytes: Vec<u8>,
}

struct Fake(VecDeque<Exchange>);

impl Drop for Fake {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.0.is_empty(), "fixture has unconsumed requests");
        }
    }
}

impl Transport for Fake {
    type Body = Cursor<Vec<u8>>;

    fn get(&mut self, request: Get) -> io::Result<Response<Self::Body>> {
        let next = self.0.pop_front().expect("unexpected fake Drive request");
        assert_eq!(request.path, next.path);
        for key in ["q", "alt", "pageToken"] {
            let value = request.query.iter().find(|(k, _)| *k == key);
            let expected = next.query.iter().find(|(k, _)| *k == key);
            assert_eq!(value.map(|(_, v)| v.as_str()), expected.map(|(_, v)| *v));
        }
        if request.path == "/drive/v3/files" {
            assert!(
                request
                    .query
                    .iter()
                    .any(|(k, v)| *k == "fields" && v.starts_with("nextPageToken,files("))
            );
            assert!(
                request
                    .query
                    .iter()
                    .any(|(k, v)| *k == "pageSize" && v == "1000")
            );
        } else if !next.query.iter().any(|(k, _)| *k == "alt") {
            assert!(
                request
                    .query
                    .iter()
                    .any(|(k, v)| *k == "fields" && v.contains("sha256Checksum"))
            );
        }
        Ok(Response {
            status: next.status,
            body: Cursor::new(next.bytes),
        })
    }
}

fn receipt(path: &'static str, query: Vec<(&'static str, &'static str)>, value: Value) -> Exchange {
    Exchange {
        path,
        query,
        status: 200,
        bytes: serde_json::to_vec(&value).unwrap(),
    }
}

fn folder() -> Value {
    json!({
        "id":"root-id", "name":"archives", "trashed":false,
        "mimeType":"application/vnd.google-apps.folder"
    })
}

fn archive() -> Value {
    json!({
        "id":"archive-id", "name":"josh's archive", "parents":["root-id"], "trashed":false,
        "mimeType":"application/octet-stream", "size":BYTES.len().to_string(), "sha256Checksum":SHA
    })
}

fn root() -> Root {
    Root::new("archives".into(), "root-id".into()).unwrap()
}

fn root_metadata() -> Exchange {
    receipt("/drive/v3/files/root-id", vec![], folder())
}

fn archive_uri() -> DriveUri {
    DriveUri::parse("drive://archives/josh%27s%20archive").unwrap()
}

fn select(value: Value) -> Exchange {
    receipt(
        "/drive/v3/files",
        vec![(
            "q",
            "'root-id' in parents and trashed = false and name = 'josh\\'s archive'",
        )],
        value,
    )
}

#[test]
fn list_consumes_empty_intermediate_page_and_orders_by_name() {
    let mut other = archive();
    other["id"] = json!("other-id");
    other["name"] = json!("a first archive");
    let q = ("q", "'root-id' in parents and trashed = false");
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        receipt(
            "/drive/v3/files",
            vec![q],
            json!({"files": [archive()], "nextPageToken":"page-a"}),
        ),
        receipt(
            "/drive/v3/files",
            vec![q, ("pageToken", "page-a")],
            json!({"nextPageToken":"page-b"}),
        ),
        receipt(
            "/drive/v3/files",
            vec![q, ("pageToken", "page-b")],
            json!({"files":[other]}),
        ),
    ])));
    let result = drive
        .list(&root(), &DriveUri::parse("drive://archives/").unwrap())
        .unwrap();
    assert_eq!(
        result.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
        ["other-id", "archive-id"]
    );
}

#[test]
fn missing_duplicate_and_out_of_scope_paths_fail_before_media() {
    let mut duplicate = archive();
    duplicate["id"] = json!("second-id");
    let mut wrong_parent = archive();
    wrong_parent["parents"] = json!(["unapproved-folder"]);
    for (list, expected) in [
        (json!({}), Error::Missing),
        (
            json!({"files":[archive(), duplicate]}),
            Error::Ambiguous(vec!["archive-id".into(), "second-id".into()]),
        ),
        (json!({"files":[wrong_parent]}), Error::Scope),
    ] {
        let mut drive = Drive::new(Fake(VecDeque::from([root_metadata(), select(list)])));
        assert_eq!(drive.stat(&root(), &archive_uri()), Err(expected));
    }
    let mut drive = Drive::new(Fake(VecDeque::new()));
    assert_eq!(
        drive.stat(&root(), &DriveUri::parse("drive://other/file").unwrap()),
        Err(Error::Scope)
    );
}

#[test]
fn stat_rejects_remote_that_moved_after_path_lookup() {
    let mut moved = archive();
    moved["parents"] = json!(["unapproved-folder"]);
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        select(json!({"files":[archive()]})),
        receipt("/drive/v3/files/archive-id", vec![], moved),
    ])));
    assert_eq!(drive.stat(&root(), &archive_uri()), Err(Error::Scope));
}

#[test]
fn download_verifies_complete_media_and_refuses_wrong_bytes_size_and_status() {
    let mut corrupt = BYTES.to_vec();
    corrupt[2] ^= 1;
    let mut too_long = BYTES.to_vec();
    too_long.push(0);
    for (body, status, expected) in [
        (BYTES.to_vec(), 200, Ok(())),
        (corrupt, 200, Err(Error::Integrity)),
        (BYTES[..1].to_vec(), 200, Err(Error::Integrity)),
        (too_long, 200, Err(Error::Integrity)),
        (vec![], 429, Err(Error::Retryable)),
        (vec![], 302, Err(Error::Rejected)),
    ] {
        let mut drive = Drive::new(Fake(VecDeque::from([
            root_metadata(),
            select(json!({"files":[archive()]})),
            receipt("/drive/v3/files/archive-id", vec![], archive()),
            Exchange {
                path: "/drive/v3/files/archive-id",
                query: vec![("alt", "media")],
                status,
                bytes: body,
            },
        ])));
        let mut stage = Cursor::new(Vec::new());
        let result = drive.download(&root(), &archive_uri(), &mut stage);
        assert_eq!(result.as_ref().map(|_| ()).map_err(Clone::clone), expected);
        if let Ok(file) = result {
            assert_eq!(file.kind, Kind::Binary);
            assert_eq!(file.bytes, Some(BYTES.len() as u64));
            assert_eq!(stage.into_inner(), BYTES);
        }
    }
}

/// MD5-only objects (legacy uploads that predate SHA-256 reporting)
/// verify against MD5 when no SHA-256 is reported. Adapting rclone's
/// `partialFields` handling, which requests `md5Checksum` alongside
/// `sha256Checksum` and falls back when the latter is absent.
#[test]
fn md5_only_object_downloads_verified_by_md5() {
    let mut metadata = archive();
    let object = metadata.as_object_mut().unwrap();
    object.remove("sha256Checksum");
    object.insert(
        "md5Checksum".into(),
        json!("729cbf923b2a3d15fc396dbb25c75959"),
    );
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        select(json!({"files": [metadata.clone()]})),
        receipt("/drive/v3/files/archive-id", vec![], metadata),
        Exchange {
            path: "/drive/v3/files/archive-id",
            query: vec![("alt", "media")],
            status: 200,
            bytes: BYTES.to_vec(),
        },
    ])));
    let mut stage = Cursor::new(Vec::new());
    let file = drive.download(&root(), &archive_uri(), &mut stage).unwrap();
    assert_eq!(
        file.md5,
        Some([
            0x72, 0x9c, 0xbf, 0x92, 0x3b, 0x2a, 0x3d, 0x15, 0xfc, 0x39, 0x6d, 0xbb, 0x25, 0xc7,
            0x59, 0x59
        ])
    );
    assert_eq!(stage.into_inner(), BYTES);
}

#[test]
fn md5_fallback_rejects_wrong_bytes_and_sha256_wins_when_present() {
    // MD5-only with a wrong digest fails; SHA-256 present with a
    // bogus MD5 still verifies (SHA-256 is authoritative).
    let mut wrong = archive();
    let obj = wrong.as_object_mut().unwrap();
    obj.remove("sha256Checksum");
    obj.insert(
        "md5Checksum".into(),
        json!("00000000000000000000000000000000"),
    );
    let mut corrupt = BYTES.to_vec();
    corrupt[2] ^= 1;
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        select(json!({"files": [wrong.clone()]})),
        receipt("/drive/v3/files/archive-id", vec![], wrong),
        Exchange {
            path: "/drive/v3/files/archive-id",
            query: vec![("alt", "media")],
            status: 200,
            bytes: corrupt,
        },
    ])));
    let mut stage = Cursor::new(Vec::new());
    assert_eq!(
        drive.download(&root(), &archive_uri(), &mut stage),
        Err(Error::Integrity)
    );

    let mut both = archive();
    both.as_object_mut().unwrap().insert(
        "md5Checksum".into(),
        json!("00000000000000000000000000000000"),
    );
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        select(json!({"files": [both.clone()]})),
        receipt("/drive/v3/files/archive-id", vec![], both),
        Exchange {
            path: "/drive/v3/files/archive-id",
            query: vec![("alt", "media")],
            status: 200,
            bytes: BYTES.to_vec(),
        },
    ])));
    let mut stage = Cursor::new(Vec::new());
    assert!(drive.download(&root(), &archive_uri(), &mut stage).is_ok());
    assert_eq!(stage.into_inner(), BYTES);
}

#[test]
fn no_download_without_a_strong_digest_or_for_native_docs() {
    let mut metadata = archive();
    metadata.as_object_mut().unwrap().remove("sha256Checksum");
    let mut document = archive();
    document["mimeType"] = json!("application/vnd.google-apps.document");
    for (metadata, expected) in [
        (metadata, Error::Unverifiable),
        (document, Error::Unsupported),
    ] {
        let mut drive = Drive::new(Fake(VecDeque::from([
            root_metadata(),
            select(json!({"files":[metadata]})),
            receipt("/drive/v3/files/archive-id", vec![], metadata),
        ])));
        let mut stage = Cursor::new(Vec::new());
        assert_eq!(
            drive.download(&root(), &archive_uri(), &mut stage),
            Err(expected)
        );
        assert_eq!(stage.read(&mut [0]).unwrap(), 0);
    }
}

#[test]
fn pagination_that_cycles_is_a_failure_not_a_partial_success() {
    let q = ("q", "'root-id' in parents and trashed = false");
    let mut drive = Drive::new(Fake(VecDeque::from([
        root_metadata(),
        receipt(
            "/drive/v3/files",
            vec![q],
            json!({"files":[archive()], "nextPageToken":"page-a"}),
        ),
        receipt(
            "/drive/v3/files",
            vec![q, ("pageToken", "page-a")],
            json!({"nextPageToken":"page-a"}),
        ),
    ])));
    assert_eq!(
        drive.list(&root(), &DriveUri::parse("drive://archives/").unwrap()),
        Err(Error::Malformed)
    );
}
