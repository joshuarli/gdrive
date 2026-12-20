//! Atomic local publication of a verified download.

use rustix::fs::{CWD, OFlags, RenameFlags, renameat_with};
use rustix::process::geteuid;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// What to do when the destination already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Fail with `AlreadyExists` and leave it untouched.
    Keep,
    Replace,
}

/// Stream into an owner-only temporary file beside `dest`, fsync it, and move
/// it into place. On any error the destination is untouched and the temporary
/// file is removed. A process killed midway leaves the temporary file, which
/// the next publish to the same destination reuses.
///
/// Fails with `WouldBlock` while another process publishes to `dest`.
pub fn publish(
    dest: &Path,
    existing: Existing,
    write_stage: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let name = dest.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let hash: String = Sha256::digest(name.as_encoded_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    let tmp = parent.join(format!(".gdrive-{hash}.partial"));
    let mut stage = open_stage(&tmp)?;
    let result = (|| -> io::Result<()> {
        write_stage(&mut stage)?;
        stage.sync_all()?;
        match existing {
            Existing::Replace => std::fs::rename(&tmp, dest)?,
            Existing::Keep => renameat_with(CWD, &tmp, CWD, dest, RenameFlags::NOREPLACE)?,
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result?;
    sync_dir(parent)
}

/// Open and lock the staging file. Its name is predictable, so it is used only
/// if it is an unshared file of this user.
fn open_stage(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
        std::fs::TryLockError::Error(error) => error,
    })?;
    let held = file.metadata()?;
    if !held.is_file() || held.uid() != geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // The previous holder may have published this very file before releasing it.
    let current = std::fs::symlink_metadata(path).map_err(|_| io::ErrorKind::WouldBlock)?;
    if held.nlink() != 1 || (held.dev(), held.ino()) != (current.dev(), current.ino()) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.set_len(0)?;
    Ok(file)
}

fn sync_dir(path: &Path) -> io::Result<()> {
    let dir = std::fs::File::open(path)?;
    dir.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_once_and_preserves_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        publish(&dest, Existing::Keep, |stage| stage.write_all(b"first")).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        let error = publish(&dest, Existing::Keep, |stage| stage.write_all(b"second")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        publish(&dest, Existing::Replace, |stage| stage.write_all(b"third")).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"third");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn leftover_stage_is_reused_and_a_live_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        publish(&dest, Existing::Keep, |stage| {
            stage.write_all(b"whole")?;
            let busy = publish(&dest, Existing::Replace, |_| Ok(())).unwrap_err();
            assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
            let tmp = std::fs::read_dir(dir.path())?.next().unwrap()?.path();
            std::fs::copy(&tmp, dir.path().join("crashed"))?;
            Ok(())
        })
        .unwrap();
        let tmp = {
            let mut name = None;
            publish(&dest, Existing::Replace, |_| {
                name = std::fs::read_dir(dir.path())?
                    .map(|entry| entry.unwrap().path())
                    .find(|path| path.extension().is_some_and(|e| e == "partial"));
                Err(io::Error::other("stop"))
            })
            .unwrap_err();
            name.unwrap()
        };
        std::fs::rename(dir.path().join("crashed"), &tmp).unwrap();
        publish(&dest, Existing::Replace, |stage| stage.write_all(b"new")).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_stage_leaves_no_destination_or_temp() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        let error = publish(&dest, Existing::Keep, |stage| {
            stage.write_all(b"partial")?;
            Err(io::Error::other("boom"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(!dest.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
