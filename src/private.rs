//! Owner-only directories and files. Everything is created 0700 or 0600,
//! opened without following a final symlink, and replaced atomically.

use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, FileType, FlockOperation, Mode, OFlags, flock, fstat, fsync, open, openat, renameat,
    unlinkat,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fs::{DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

const OWNER_DIR: Mode = Mode::from_bits_retain(0o700);
const OWNER_FILE: Mode = Mode::from_bits_retain(0o600);

pub struct PrivateDir {
    fd: OwnedFd,
}

/// Released when dropped.
pub struct Lock {
    _fd: OwnedFd,
}

impl PrivateDir {
    /// Create the directory and any missing parents, all owner-only.
    pub fn create(path: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            File::open(parent)?.sync_all()?;
        }
        Self::open(path)?.ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// Open an existing directory. Returns `None` when it does not exist.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let name = path
            .components()
            .collect::<std::path::PathBuf>();
        let fd = match open(
            &name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        check_access(&fd, true)?;
        Ok(Some(Self { fd }))
    }

    pub fn read(&self, name: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
        let Some(fd) = self.existing(name)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        File::from(fd)
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > max {
            return Err(invalid("private file exceeds its size limit"));
        }
        Ok(Some(bytes))
    }

    /// Atomically replace `name`. The caller must hold this directory's lock,
    /// because the staging name is fixed.
    pub fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let staging = format!(".{name}.next");
        if self.existing(&staging)?.is_some() {
            unlinkat(&self.fd, &staging, AtFlags::empty())?;
        }
        let fd = openat(
            &self.fd,
            &staging,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            OWNER_FILE,
        )?;
        check_access(&fd, false)?;
        let mut file = File::from(fd);
        file.write_all(bytes)?;
        file.sync_all()?;
        renameat(&self.fd, &staging, &self.fd, name)?;
        fsync(&self.fd)?;
        Ok(())
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        if self.existing(name)?.is_some() {
            unlinkat(&self.fd, name, AtFlags::empty())?;
            fsync(&self.fd)?;
        }
        Ok(())
    }

    /// Wait for the exclusive lock.
    pub fn lock(&self, name: &str) -> io::Result<Lock> {
        self.acquire(name, FlockOperation::LockExclusive)
    }

    /// Take the exclusive lock, or fail with `WouldBlock` when another process holds it.
    pub fn try_lock(&self, name: &str) -> io::Result<Lock> {
        self.acquire(name, FlockOperation::NonBlockingLockExclusive)
    }

    fn acquire(&self, name: &str, operation: FlockOperation) -> io::Result<Lock> {
        let open = || {
            openat(
                &self.fd,
                name,
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NONBLOCK
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC,
                OWNER_FILE,
            )
        };
        // macOS reports that the file does not exist when another process creates it at
        // the same moment. A removed directory reports the same, so stop after a few.
        let mut fd = open();
        for _ in 0..8 {
            if !matches!(fd, Err(Errno::NOENT)) {
                break;
            }
            fd = open();
        }
        let fd = fd?;
        check_access(&fd, false)?;
        loop {
            match flock(&fd, operation) {
                Ok(()) => return Ok(Lock { _fd: fd }),
                Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn existing(&self, name: &str) -> io::Result<Option<OwnedFd>> {
        match openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                check_access(&fd, false)?;
                Ok(Some(fd))
            }
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

fn check_access(fd: &OwnedFd, dir: bool) -> io::Result<()> {
    let info = fstat(fd)?;
    let typ = FileType::from_raw_mode(info.st_mode);
    let mode = Mode::from_raw_mode(info.st_mode);
    let valid = if dir {
        // Directories created below a setgid home inherit that bit. It grants no access.
        typ == FileType::Directory && mode.difference(Mode::SGID) == OWNER_DIR
    } else {
        // No link at all means another process replaced the file after it was opened.
        typ == FileType::RegularFile && mode == OWNER_FILE && info.st_nlink <= 1
    };
    if !valid || info.st_uid != geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "path is not private and owner-controlled",
        ));
    }
    Ok(())
}

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setgid_directory_is_private_but_a_group_readable_one_is_not() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("private");
        PrivateDir::create(&path).unwrap();
        for (mode, private) in [(0o2700, true), (0o2750, false), (0o1700, false)] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let set = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(set & 0o7777, mode);
            assert_eq!(PrivateDir::open(&path).is_ok(), private, "{mode:o}");
        }
    }

    #[test]
    fn a_reader_survives_a_concurrent_replacement_but_not_a_shared_file() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("private");
        let dir = PrivateDir::create(&path).unwrap();
        dir.replace("record", b"old").unwrap();
        let open = File::open(path.join("record")).unwrap().into();
        dir.replace("record", b"new").unwrap();
        check_access(&open, false).unwrap();
        assert_eq!(dir.read("record", 8).unwrap().unwrap(), b"new");

        std::fs::hard_link(path.join("record"), path.join("shared")).unwrap();
        let error = dir.read("record", 8).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
}
