use gcsf::drive::{Drive, Get, Response, Root, Transport};
use gcsf::upload::{
    Ack, CHUNK, Checkpoint, Error, Identity, Intent, Provider, Receipt, Verified, prepare, resume,
};
use gcsf::uri::DriveUri;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{self, Cursor};

#[derive(Default)]
struct Memory {
    receipt: Option<Receipt>,
    writes: usize,
    stop_before: Option<usize>,
}

impl Checkpoint for Memory {
    fn save(&mut self, receipt: &Receipt) -> io::Result<()> {
        if self.stop_before == Some(self.writes) {
            return Err(io::Error::other("checkpoint fault"));
        }
        self.writes += 1;
        self.receipt = Some(receipt.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Fake {
    begins: usize,
    generated: usize,
    created: usize,
    pending: Vec<u8>,
    archives: Option<(Verified, Vec<u8>)>,
    upload: Option<Verified>,
    committed_starts: Vec<u64>,
    expire: bool,
    drop_at: Option<u64>,
    corrupt_completed_digest: bool,
    wrong_ack: bool,
}

impl Provider for Fake {
    fn generate_id(&mut self, intent: &Intent) -> Result<String, Error> {
        assert_eq!(intent.scope, "personal");
        self.generated += 1;
        Ok("reserved-id".into())
    }

    fn lookup(&mut self, _: &Intent, id: &str) -> Result<Option<Verified>, Error> {
        Ok(self
            .archives
            .as_ref()
            .filter(|(v, _)| v.id == id)
            .map(|(v, _)| v.clone()))
    }

    fn begin(&mut self, intent: &Intent, id: &str, object: Identity) -> Result<String, Error> {
        assert!(
            self.archives.is_none(),
            "cannot open a second create for the same object"
        );
        assert_eq!(id, "reserved-id");
        self.begins += 1;
        self.upload = Some(Verified {
            intent: intent.clone(),
            id: id.to_owned(),
            object,
        });
        self.pending.clear();
        Ok(format!("session-{}", self.begins))
    }

    fn probe(&mut self, session: &str, _: u64) -> Result<Ack, Error> {
        assert_eq!(session, format!("session-{}", self.begins));
        if std::mem::take(&mut self.expire) {
            Ok(Ack::Expired)
        } else {
            Ok(Ack::Pending(self.pending.len() as u64))
        }
    }

    fn send(&mut self, session: &str, start: u64, total: u64, bytes: &[u8]) -> Result<Ack, Error> {
        assert_eq!(session, format!("session-{}", self.begins));
        assert_eq!(
            start,
            self.pending.len() as u64,
            "client replayed already accepted bytes"
        );
        assert_eq!(total, self.upload.as_ref().unwrap().object.bytes);
        assert!(bytes.len() <= CHUNK && (!bytes.is_empty()));
        self.committed_starts.push(start);
        if self.wrong_ack {
            return Ok(Ack::Pending(start + bytes.len() as u64 + 1));
        }
        self.pending.extend(bytes);
        let end = self.pending.len() as u64;
        if end == total {
            let mut object = self.upload.take().unwrap();
            object.object.sha256 = Sha256::digest(&self.pending).into();
            if self.corrupt_completed_digest {
                object.object.sha256[0] ^= 1;
            }
            self.created += 1;
            self.archives = Some((object, std::mem::take(&mut self.pending)));
        }
        if self.drop_at == Some(start) {
            self.drop_at = None;
            return Err(Error::Retryable);
        }
        Ok(if end == total {
            Ack::Complete
        } else {
            Ack::Pending(end)
        })
    }
}

impl Transport for Fake {
    type Body = Cursor<Vec<u8>>;

    fn get(&mut self, request: Get) -> io::Result<Response<Self::Body>> {
        let (v, bytes) = self.archives.as_ref().expect("nothing uploaded");
        let digest = v
            .object
            .sha256
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let file = json!({
            "id":v.id,"name":v.intent.name,"parents":[v.intent.parent],"trashed":false,
            "mimeType":"application/octet-stream","size":v.object.bytes.to_string(),"sha256Checksum":digest
        });
        let body = match request.path.as_str() {
            "/drive/v3/files/root-id" => json!({
                "id":v.intent.parent,"name":"archive","trashed":false,
                "mimeType":"application/vnd.google-apps.folder"
            })
            .to_string()
            .into_bytes(),
            "/drive/v3/files" => json!({"files":[file]}).to_string().into_bytes(),
            "/drive/v3/files/reserved-id" if request.query == [("alt", "media".into())] => {
                bytes.clone()
            }
            "/drive/v3/files/reserved-id" => file.to_string().into_bytes(),
            _ => panic!("unexpected request {}", request.path),
        };
        Ok(Response {
            status: 200,
            body: Cursor::new(body),
        })
    }
}

fn intent() -> Intent {
    Intent {
        scope: "personal".into(),
        parent: "root-id".into(),
        name: "snapshot.bin".into(),
    }
}

fn snapshot() -> Vec<u8> {
    (0..(2 * CHUNK + 9)).map(|n| (n % 253) as u8).collect()
}

#[test]
fn lost_chunk_resumes_then_verified_readback_restores_original_bytes() {
    let data = snapshot();
    let mut local = Cursor::new(data.clone());
    let mut provider = Fake {
        drop_at: Some(0),
        ..Fake::default()
    };
    let mut store = Memory::default();
    let intent = intent();
    let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
    assert_eq!(
        resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
        Err(Error::Retryable)
    );
    assert_eq!(store.receipt.as_ref().unwrap().committed(), 0);
    let mut reopened = store.receipt.clone().unwrap();
    let mut local = Cursor::new(data.clone());
    let verified = resume(
        &mut provider,
        &mut store,
        &mut reopened,
        &intent,
        &mut local,
    )
    .unwrap();
    assert_eq!(verified.id, "reserved-id");
    assert_eq!(provider.generated, 1);
    assert_eq!(provider.begins, 1);
    assert_eq!(provider.created, 1);
    assert_eq!(
        provider.committed_starts,
        vec![0, CHUNK as u64, (2 * CHUNK) as u64]
    );

    let mut drive = Drive::new(provider);
    let root = Root::new("archives".into(), "root-id".into()).unwrap();
    assert_eq!(
        drive
            .list(&root, &DriveUri::parse("drive://archives/").unwrap())
            .unwrap()[0]
            .id,
        verified.id
    );
    let uri = DriveUri::parse("drive://archives/snapshot.bin").unwrap();
    assert_eq!(
        drive.stat(&root, &uri).unwrap().bytes,
        Some(data.len() as u64)
    );
    let mut restored = Vec::new();
    drive.download(&root, &uri, &mut restored).unwrap();
    assert_eq!(restored, data);
}

#[test]
fn lost_final_ack_reconciles_exact_id_without_second_create() {
    let mut local = Cursor::new(snapshot());
    let mut provider = Fake {
        drop_at: Some((2 * CHUNK) as u64),
        ..Fake::default()
    };
    let mut store = Memory::default();
    let intent = intent();
    let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
    assert_eq!(
        resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
        Err(Error::Retryable)
    );
    let mut reopened = store.receipt.clone().unwrap();
    assert_eq!(
        resume(
            &mut provider,
            &mut store,
            &mut reopened,
            &intent,
            &mut local
        )
        .unwrap()
        .id,
        "reserved-id"
    );
    assert_eq!(provider.created, 1);
    assert_eq!(provider.begins, 1);
    assert_eq!(provider.committed_starts.len(), 3);
}

#[test]
fn expired_session_reuses_reserved_id_only_after_reconciliation() {
    let mut local = Cursor::new(snapshot());
    let mut provider = Fake {
        drop_at: Some(0),
        ..Fake::default()
    };
    let mut store = Memory::default();
    let intent = intent();
    let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
    assert_eq!(
        resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
        Err(Error::Retryable)
    );
    provider.expire = true;
    let mut reopened = store.receipt.clone().unwrap();
    assert!(
        resume(
            &mut provider,
            &mut store,
            &mut reopened,
            &intent,
            &mut local
        )
        .is_ok()
    );
    assert_eq!(
        (provider.generated, provider.begins, provider.created),
        (1, 2, 1)
    );
}

#[test]
fn failed_checkpoint_changed_input_or_wrong_scope_cannot_send_media() {
    let data = snapshot();
    let mut local = Cursor::new(data.clone());
    let mut provider = Fake::default();
    let mut store = Memory {
        stop_before: Some(0),
        ..Memory::default()
    };
    let intent = intent();
    assert!(matches!(
        prepare(&mut provider, &mut store, intent.clone(), &mut local),
        Err(Error::Checkpoint)
    ));
    assert_eq!(provider.begins, 0);

    store.stop_before = None;
    let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
    let mut wrong_scope = intent.clone();
    wrong_scope.scope = "other".into();
    assert_eq!(
        resume(
            &mut provider,
            &mut store,
            &mut receipt,
            &wrong_scope,
            &mut local
        ),
        Err(Error::InvalidIntent)
    );
    let mut changed = data.clone();
    changed[7] ^= 1;
    assert_eq!(
        resume(
            &mut provider,
            &mut store,
            &mut receipt,
            &intent,
            &mut Cursor::new(changed)
        ),
        Err(Error::ChangedSource)
    );
    store.stop_before = Some(1);
    assert_eq!(
        resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
        Err(Error::Checkpoint)
    );
    assert_eq!(provider.begins, 1);
    assert!(provider.committed_starts.is_empty());
}

#[test]
fn impossible_ack_or_mismatched_final_digest_never_reports_success() {
    for (wrong_ack, corrupt_completed_digest, expected) in [
        (true, false, Error::InvalidReply),
        (false, true, Error::Conflict),
    ] {
        let mut local = Cursor::new(snapshot());
        let mut provider = Fake {
            wrong_ack,
            corrupt_completed_digest,
            ..Fake::default()
        };
        let mut store = Memory::default();
        let intent = intent();
        let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
        assert_eq!(
            resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
            Err(expected)
        );
    }
}

#[cfg(unix)]
mod disk {
    use super::*;
    use gcsf::upload::disk::DiskCheckpoint;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
    use std::path::Path;
    use std::process::Command;

    const CHILD_DIR: &str = "GCSF_TEST_CHILD_RECEIPT_DIR";

    #[test]
    fn disk_upload_child() {
        let Some(path) = std::env::var_os(CHILD_DIR) else {
            return;
        };
        let mut store = DiskCheckpoint::open(Path::new(&path)).unwrap();
        let mut provider = Fake {
            drop_at: Some(CHUNK as u64),
            ..Fake::default()
        };
        let mut local = Cursor::new(snapshot());
        let intent = intent();
        let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut local).unwrap();
        assert_eq!(
            resume(&mut provider, &mut store, &mut receipt, &intent, &mut local),
            Err(Error::Retryable)
        );
        assert_eq!(receipt.committed(), CHUNK as u64);
        // Exit without Rust destructors to exercise the real on-disk checkpoint
        // and filesystem lock after the writer disappears.
        std::process::exit(79);
    }

    #[test]
    fn private_disk_checkpoint_survives_writer_exit_and_restarts_other_process() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "disk::disk_upload_child"])
            .env(CHILD_DIR, &state)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(79), "{output:?}");

        let record = state.join("upload-receipt.json");
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&record).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let mut store = DiskCheckpoint::open(&state).unwrap();
        assert!(
            DiskCheckpoint::open(&state).is_err(),
            "second writer opened while lock held"
        );
        let mut receipt = store.load().unwrap().unwrap();
        assert_eq!(receipt.committed(), CHUNK as u64);

        // Independently seed the fake server as if it durably accepted both
        // complete chunks while the child observed only the first ACK.
        let bytes = snapshot();
        let intent = intent();
        let mut provider = Fake {
            begins: 1,
            pending: bytes[..2 * CHUNK].to_vec(),
            upload: Some(Verified {
                id: "reserved-id".into(),
                intent: intent.clone(),
                object: Identity {
                    bytes: bytes.len() as u64,
                    sha256: Sha256::digest(&bytes).into(),
                },
            }),
            ..Fake::default()
        };
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state.join(".upload-receipt.next"))
            .unwrap()
            .write_all(b"unpublished")
            .unwrap();
        let mut local = Cursor::new(bytes.clone());
        assert!(resume(&mut provider, &mut store, &mut receipt, &intent, &mut local).is_ok());
        assert_eq!(provider.committed_starts, vec![(2 * CHUNK) as u64]);
        assert_eq!(provider.archives.unwrap().1, bytes);
        assert!(!state.join(".upload-receipt.next").exists());
        drop(store);
        assert_eq!(
            DiskCheckpoint::open(&state)
                .unwrap()
                .load()
                .unwrap()
                .unwrap()
                .committed(),
            bytes.len() as u64
        );
    }

    #[test]
    fn rejects_symlinks_insecure_permissions_and_corrupt_committed_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let store = DiskCheckpoint::open(&state).unwrap();
        let link_dir = dir.path().join("link");
        symlink(&state, &link_dir).unwrap();
        assert!(DiskCheckpoint::open(&link_dir.join("")).is_err());
        let foreign = dir.path().join("outside");
        fs::write(&foreign, b"outside sentinel").unwrap();
        let record = state.join("upload-receipt.json");
        symlink(&foreign, &record).unwrap();
        assert!(store.load().is_err());
        fs::remove_file(&record).unwrap();
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&record)
            .unwrap()
            .write_all(b"{ damaged")
            .unwrap();
        assert_eq!(
            store.load().err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            store.load().err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(&foreign).unwrap(), b"outside sentinel");
    }
}

#[cfg(unix)]
#[test]
fn cli_dispatch_lists_stats_and_publishes_only_verified_fake_media() {
    use gcsf::Command;
    use gcsf::cli::{Backend, Failure, Request, Success, run};
    use serde_json::Value;
    use std::ffi::OsString;
    use std::fs;

    struct Offline {
        drive: Drive<Fake>,
        root: Root,
    }
    impl Backend for Offline {
        fn execute(&mut self, request: Request) -> Result<Success, Failure> {
            assert_eq!(request.profile.as_deref(), Some("personal"));
            if request.dry_run || request.overwrite {
                return Err(Failure::Drive(gcsf::drive::Error::Rejected));
            }
            let map = Failure::Drive;
            match request.command {
                Command::List(uri) => self
                    .drive
                    .list(&self.root, &uri)
                    .map(Success::List)
                    .map_err(map),
                Command::Stat(uri) => self
                    .drive
                    .stat(&self.root, &uri)
                    .map(Success::Stat)
                    .map_err(map),
                Command::Download(uri, target) => {
                    let local_io = |_| Failure::Drive(gcsf::drive::Error::Io);
                    let parent = target.parent().unwrap();
                    let mut stage = tempfile::NamedTempFile::new_in(parent).map_err(local_io)?;
                    let file = self
                        .drive
                        .download(&self.root, &uri, &mut stage)
                        .map_err(map)?;
                    stage.as_file().sync_all().map_err(local_io)?;
                    stage.persist_noclobber(target).map_err(|error| {
                        if error.error.kind() == io::ErrorKind::AlreadyExists {
                            Failure::Drive(gcsf::drive::Error::Scope)
                        } else {
                            Failure::Drive(gcsf::drive::Error::Io)
                        }
                    })?;
                    Ok(Success::Copy(file))
                }
                Command::Upload(..) | Command::Sync(..) => Err(Failure::Unavailable),
            }
        }
    }

    fn invoke(backend: &mut Offline, args: &[&str], expected: u8) -> Value {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(
            args.iter().map(OsString::from),
            &mut out,
            &mut err,
            false,
            backend,
        )
        .unwrap();
        assert_eq!(
            code,
            expected,
            "{args:?}: {}",
            String::from_utf8_lossy(&out)
        );
        assert!(err.is_empty());
        serde_json::from_slice(&out).unwrap()
    }

    let data = snapshot();
    let mut provider = Fake::default();
    let mut store = Memory::default();
    let mut source = Cursor::new(data.clone());
    let intent = intent();
    let mut receipt = prepare(&mut provider, &mut store, intent.clone(), &mut source).unwrap();
    let verified = resume(
        &mut provider,
        &mut store,
        &mut receipt,
        &intent,
        &mut source,
    )
    .unwrap();

    let root = Root::new("archives".into(), "root-id".into()).unwrap();
    let uri = "drive://archives/snapshot.bin";
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("restored.bin");

    let mut backend = Offline {
        drive: Drive::new(provider),
        root,
    };
    assert_eq!(
        invoke(
            &mut backend,
            &["ls", "drive://archives/", "--profile", "personal"],
            0
        )["result"][0]["id"],
        verified.id
    );
    assert_eq!(
        invoke(&mut backend, &["stat", uri, "--profile", "personal"], 0)["result"]["bytes"],
        data.len()
    );
    let download = ["cp", uri, target.to_str().unwrap(), "--profile", "personal"];
    assert_eq!(invoke(&mut backend, &download, 0)["outcome"], "verified");
    assert_eq!(fs::read(&target).unwrap(), data);
    assert_eq!(invoke(&mut backend, &download, 6)["outcome"], "failed");
    assert_eq!(fs::read(&target).unwrap(), data);
}
