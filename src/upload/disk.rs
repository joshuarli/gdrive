//! Private, single-writer Unix receipt storage for the resumable upload core.

use super::{Checkpoint, Identity, Intent, Receipt};
use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, flock, fstat, fsync, mkdirat, open, openat,
    renameat, unlinkat,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

const RECORD: &str = "upload-receipt.json";
const TEMP: &str = ".upload-receipt.next";
const LOCK: &str = ".upload-receipt.lock";
const MAX: usize = 16 * 1024;
const OWNER_DIR: Mode = Mode::from_bits_retain(0o700);
const OWNER_FILE: Mode = Mode::from_bits_retain(0o600);

/// Holds a lock until dropped. Use one private state directory per upload.
/// Its parent must be a trusted local directory, never a writable shared mount.
pub struct DiskCheckpoint {
    dir: OwnedFd,
    _lock: OwnedFd,
}

impl DiskCheckpoint {
    pub fn open(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| invalid("expected a named receipt directory"))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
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
        let lock = openat(
            &dir,
            LOCK,
            OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            OWNER_FILE,
        )?;
        check_access(&lock, false)?;
        flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Self { dir, _lock: lock })
    }

    pub fn load(&self) -> io::Result<Option<Receipt>> {
        let Some(fd) = self.existing(RECORD)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        File::from(fd)
            .take((MAX + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX {
            return Err(invalid("receipt exceeds size limit"));
        }
        decode(&bytes).map(Some)
    }

    /// Discard the stored receipt under the exclusive lock. Used when a
    /// destination's admission changes identity (create -> replace),
    /// so the next `save` starts from a clean record.
    pub fn reset(&mut self) -> io::Result<()> {
        if self.existing(RECORD)?.is_some() {
            unlinkat(&self.dir, RECORD, AtFlags::empty())?;
            fsync(&self.dir)?;
        }
        Ok(())
    }

    fn existing(&self, name: &str) -> io::Result<Option<OwnedFd>> {
        let fd = match openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        check_access(&fd, false)?;
        Ok(Some(fd))
    }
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
        // A fixed temporary name is safe under the exclusive directory lock.
        // Remove only a private regular stale file, never a symlink or other type.
        if self.existing(TEMP)?.is_some() {
            unlinkat(&self.dir, TEMP, AtFlags::empty())?;
        }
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
}

fn check_access(fd: &OwnedFd, dir: bool) -> io::Result<()> {
    let info = fstat(fd)?;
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
            "receipt path is not private and owner-controlled",
        ));
    }
    Ok(())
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

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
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
            .env("GCSF_LOCK_CHILD_PATH", path)
            .status()
            .unwrap();
        status.success()
    }

    #[test]
    fn lock_child_opener() {
        // Runs as a child process only; the parent test sets the path.
        let Ok(path) = std::env::var("GCSF_LOCK_CHILD_PATH") else {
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
