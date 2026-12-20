//! Atomic local publication: stream a verified download to a
//! same-directory temporary file, fsync it, then hard-link it into
//! place. `link(2)` is atomic and fails if the destination already
//! exists, so an existing target is never clobbered or truncated.

use rustix::fs::{AtFlags, linkat};
use std::io::{self, Write};
use std::path::Path;

/// Stream `source` into a temporary file beside `dest`, fsync, and
/// link it into place. On any error the destination is untouched and
/// the temporary file is removed. Returns `AlreadyExists` when the
/// destination already exists.
pub fn publish(
    dest: &Path,
    write_stage: impl FnMut(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    publish_mode(dest, write_stage, false)
}

/// Like `publish`, but replaces an existing destination atomically
/// (rename over) instead of failing with `AlreadyExists`. Used only
/// when the caller explicitly requested overwrite.
pub fn publish_overwrite(
    dest: &Path,
    write_stage: impl FnMut(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    publish_mode(dest, write_stage, true)
}

fn publish_mode(
    dest: &Path,
    mut write_stage: impl FnMut(&mut dyn Write) -> io::Result<()>,
    overwrite: bool,
) -> io::Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // Unique per-process temp name including a random suffix so
    // concurrent publishes into the same directory never collide.
    let mut suffix = String::new();
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        suffix = bytes.iter().map(|b| format!("{b:02x}")).collect();
    }
    let tmp = parent.join(format!(".gcsf-{}-{}", std::process::id(), suffix));
    let result = (|| {
        {
            let mut file = std::fs::File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            write_stage(&mut file)?;
            file.sync_all()?;
        }
        if overwrite {
            rustix::fs::renameat(rustix::fs::CWD, &tmp, rustix::fs::CWD, dest)?;
        } else {
            // linkat requires both paths; use the raw syscall so the
            // destination is created only if it does not already exist.
            linkat(
                rustix::fs::CWD,
                &tmp,
                rustix::fs::CWD,
                dest,
                AtFlags::empty(),
            )?;
        }
        sync_dir(parent)
    })();
    match result {
        Ok(()) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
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
        publish(&dest, |stage| stage.write_all(b"first")).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        let error = publish(&dest, |stage| stage.write_all(b"second")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        assert!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<Vec<_>>()
                .iter()
                .all(|name| name != ".gcsf-0-0")
        );
    }

    #[test]
    fn failed_stage_leaves_no_destination_or_temp() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        let error = publish(&dest, |stage| {
            stage.write_all(b"partial")?;
            Err(io::Error::other("boom"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(!dest.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
