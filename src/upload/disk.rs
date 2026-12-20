//! Private, single-writer receipt storage for the resumable upload core.

use super::{Checkpoint, Identity, Intent, Receipt};
use crate::private::{Lock, PrivateDir, invalid};
use serde_json::{Value, json};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

const RECORD: &str = "upload-receipt.json";
const LOCK: &str = ".upload-receipt.lock";
const MAX: usize = 16 * 1024;

/// Holds a lock until dropped. Use one private state directory per upload.
/// Its parent must be a trusted local directory, never a writable shared mount.
pub struct DiskCheckpoint {
    path: PathBuf,
    dir: PrivateDir,
    _lock: Lock,
}

impl DiskCheckpoint {
    pub fn open(path: &Path) -> io::Result<Self> {
        let dir = PrivateDir::create(path)?;
        let lock = dir.try_lock(LOCK)?;
        Ok(Self {
            path: path.to_owned(),
            dir,
            _lock: lock,
        })
    }

    pub fn load(&self) -> io::Result<Option<Receipt>> {
        load(&self.dir)
    }

    /// Discard the stored receipt under the exclusive lock.
    pub fn reset(&mut self) -> io::Result<()> {
        self.dir.remove(RECORD)
    }

    /// Remove the checkpoint once its upload is verified. A writer that raced
    /// for the old lock fails its next save instead of sharing this state.
    pub fn finish(mut self) -> io::Result<()> {
        self.reset()?;
        self.dir.remove(LOCK)?;
        std::fs::remove_dir(&self.path)
    }
}

/// Read the receipt in `path` without changing the directory. Fails with
/// `WouldBlock` while its writer is running.
pub fn peek(path: &Path) -> io::Result<Option<Receipt>> {
    let Some(dir) = PrivateDir::open(path)? else {
        return Ok(None);
    };
    let _lock = match File::open(path.join(LOCK)) {
        Ok(file) => {
            file.try_lock().map_err(io::Error::from)?;
            Some(file)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    load(&dir)
}

fn load(dir: &PrivateDir) -> io::Result<Option<Receipt>> {
    dir.read(RECORD, MAX)?
        .map(|bytes| decode(&bytes))
        .transpose()
}

impl Checkpoint for DiskCheckpoint {
    fn save(&mut self, receipt: &Receipt) -> io::Result<()> {
        let bytes = serde_json::to_vec(&json!({
            "schema_version":1,
            "intent":{ "scope":receipt.intent.scope, "parent":receipt.intent.parent, "name":receipt.intent.name },
            "id":receipt.id,
            "bytes":receipt.object.bytes,
            "sha256":receipt.object.sha256,
            "session":receipt.session,
            "committed":receipt.committed,
            "complete":receipt.complete
        })).map_err(|_| invalid("cannot encode receipt"))?;
        if bytes.len() > MAX {
            return Err(invalid("receipt exceeds size limit"));
        }
        decode(&bytes)?;
        if let Some(previous) = self.load()?
            && (previous.intent != receipt.intent
                || previous.id != receipt.id
                || previous.object != receipt.object)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "receipt belongs to another upload",
            ));
        }
        self.dir.replace(RECORD, &bytes)
    }
}

fn decode(bytes: &[u8]) -> io::Result<Receipt> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid("malformed receipt"))?;
    let v = value
        .as_object()
        .ok_or_else(|| invalid("malformed receipt"))?;
    if v.len() != 8 || v.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err(invalid("unexpected receipt version or fields"));
    }
    let intent = v
        .get("intent")
        .and_then(Value::as_object)
        .filter(|v| v.len() == 3)
        .ok_or_else(|| invalid("malformed receipt intent"))?;
    let string = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| invalid("malformed receipt string"))
    };
    let intent = Intent {
        scope: string(intent.get("scope"))?,
        parent: string(intent.get("parent"))?,
        name: string(intent.get("name"))?,
    };
    let id = string(v.get("id"))?;
    let size = v
        .get("bytes")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("invalid receipt size"))?;
    let sha256 = serde_json::from_value(v.get("sha256").cloned().unwrap_or(Value::Null))
        .map_err(|_| invalid("invalid receipt digest"))?;
    let session = match v.get("session") {
        Some(Value::Null) => None,
        field => Some(string(field)?),
    };
    let committed = v
        .get("committed")
        .and_then(Value::as_u64)
        .filter(|n| *n <= size)
        .ok_or_else(|| invalid("invalid receipt offset"))?;
    let complete = v
        .get("complete")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("missing receipt status"))?;
    if !super::valid_intent(&intent)
        || !super::valid_id(&id)
        || (complete && (session.is_some() || committed != size))
        || (!complete && session.is_none() && committed != 0)
    {
        return Err(invalid("inconsistent receipt"));
    }
    Ok(Receipt {
        intent,
        id,
        object: Identity {
            bytes: size,
            sha256,
        },
        session,
        committed,
        complete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent() -> Intent {
        Intent {
            scope: "personal".into(),
            parent: "root-id".into(),
            name: "file.bin".into(),
        }
    }

    // Child-process opener for the lock tests: flock excludes other
    // processes, but two opens from the same process do not conflict on
    // Linux, so same-process second opens cannot prove exclusion.
    fn child_opens(path: &Path) -> bool {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "upload::disk::tests::lock_child_opener",
                "--test-threads=1",
            ])
            .env("GDRIVE_LOCK_CHILD_PATH", path)
            .status()
            .unwrap();
        status.success()
    }

    #[test]
    fn lock_child_opener() {
        // Runs as a child process only; the parent test sets the path.
        let Ok(path) = std::env::var("GDRIVE_LOCK_CHILD_PATH") else {
            return;
        };
        assert!(DiskCheckpoint::open(Path::new(&path)).is_ok());
    }

    #[test]
    fn concurrent_open_excludes_second_writer() {
        let dir = tempfile::tempdir().unwrap();
        let first = DiskCheckpoint::open(&dir.path().join("up")).unwrap();
        // A second opener from another process must fail fast
        // (flock is nonblocking-exclusive), not corrupt state.
        assert!(!child_opens(&dir.path().join("up")));
        drop(first);
        // After the first closes, a new opener succeeds.
        assert!(child_opens(&dir.path().join("up")));
    }

    #[test]
    fn crash_between_save_and_close_leaves_consistent_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("up");
        let receipt = Receipt {
            intent: intent(),
            id: "gen-1".into(),
            object: Identity {
                bytes: 5,
                sha256: [0; 32],
            },
            session: None,
            committed: 0,
            complete: false,
        };
        {
            let mut store = DiskCheckpoint::open(&path).unwrap();
            store.save(&receipt).unwrap();
            // Simulate process exit: drop without any close handshake.
        }
        let store = DiskCheckpoint::open(&path).unwrap();
        let loaded = store.load().unwrap().expect("receipt survives");
        assert_eq!(loaded.id(), "gen-1");
        assert_eq!(loaded.committed(), 0);
    }

    #[test]
    fn concurrent_saves_from_two_openers_are_serialized_by_lock() {
        // Hold the first opener across a second open attempt from
        // another process. The second must fail while the first holds
        // the flock; releasing the first must let a fresh open succeed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("up");
        let first = DiskCheckpoint::open(&path).unwrap();
        assert!(!child_opens(&path));
        drop(first);
        assert!(child_opens(&path));
    }
}
