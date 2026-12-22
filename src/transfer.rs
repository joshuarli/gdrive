//! File and tree transfers. A tree is enumerated completely before its first
//! write, so an unreadable directory or unsafe name fails with nothing changed.
//! After that, each file reports its own outcome.

use crate::backend::{Connection, upload_failure};
use crate::cli::{Action, BatchEntry, Failure, Item, Success};
use crate::copy::{self, Admission};
use crate::drive::{self, Error as DriveError, File, Kind, Root, Verifier};
use crate::publish;
use crate::upload::disk::DiskCheckpoint;
use crate::upload::google::Google;
use crate::upload::{self, Identity, Intent, Provider, Verified};
use crate::uri::{self, DriveUri};
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// A tree stops after this many retryable failures in a row: the network is down.
const MAX_CONSECUTIVE_RETRYABLE: usize = 3;

const OVERWRITE_REQUIRED: &str =
    "the destination exists with different content; pass --overwrite to replace it";

/// A destination folder. While `missing` is nonempty, `folder` is its nearest
/// existing ancestor.
struct Parent {
    folder: File,
    missing: Vec<String>,
}

struct Upload {
    action: Action,
    file: File,
    create_folders: Vec<String>,
}

struct LocalFile {
    source: PathBuf,
    path: Vec<String>,
}

impl Connection {
    pub(crate) fn upload(
        &mut self,
        local: &Path,
        uri: &DriveUri,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let target = if uri.is_directory() {
            uri.child(&file_name(local)?)
        } else {
            uri.clone()
        };
        let Upload {
            action,
            file,
            create_folders,
        } = self.upload_file(local, &target, overwrite, dry_run)?;
        Ok(if dry_run {
            Success::Planned {
                action,
                file,
                create_folders,
            }
        } else {
            Success::Done(action, file)
        })
    }

    pub(crate) fn upload_tree(
        &mut self,
        local: &Path,
        uri: &DriveUri,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        self.root(uri)?;
        let files = local_tree(local)?;
        let mut create_folders = Vec::new();
        let entries = run_batch(files, |file| {
            let target = file
                .path
                .iter()
                .fold(uri.clone(), |parent, name| parent.child(name));
            let upload = self.upload_file(&file.source, &target, overwrite, dry_run)?;
            for folder in upload.create_folders {
                if !create_folders.contains(&folder) {
                    create_folders.push(folder);
                }
            }
            Ok(if dry_run {
                Item::Planned(upload.action, upload.file)
            } else {
                Item::Done(upload.action, upload.file)
            })
        });
        Ok(Success::Batch {
            entries,
            create_folders,
        })
    }

    /// Upload one regular file to the exact object `uri`.
    fn upload_file(
        &mut self,
        local: &Path,
        uri: &DriveUri,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Upload, Failure> {
        let root = self.root(uri)?;
        let name = uri
            .file_name()
            .ok_or(Failure::Local("expected a file name in the destination"))?
            .to_owned();
        match fs::metadata(local) {
            Ok(meta) if meta.is_file() => {}
            Ok(meta) if meta.is_dir() => {
                return Err(Failure::Local("the source is a directory; pass --recursive"));
            }
            Ok(_) => return Err(Failure::Local("the source is not a regular file")),
            Err(error) => return Err(source_failure(&error)),
        }
        let mut source = fs::File::open(local).map_err(|error| source_failure(&error))?;
        let object = upload::identity(&mut source).map_err(upload_failure)?;

        let parent = self.parent(&root, &uri.parent(), dry_run)?;
        // Locked before the lookup, so concurrent uploads cannot both find the
        // destination missing and create it twice.
        let checkpoint = if dry_run {
            None
        } else {
            let path = self.store.checkpoint(&parent.folder.id, &name);
            Some(open_checkpoint(&path)?)
        };
        let existing = if parent.missing.is_empty() {
            self.drive
                .find_in(&parent.folder.id, &name)
                .map_err(Failure::Drive)?
        } else {
            None
        };
        let admission = copy::admit(
            copy::Binary {
                bytes: object.bytes,
                digest: Some(copy::Digest::Sha256(object.sha256)),
            },
            destination(existing.as_ref()),
            overwrite,
        )
        .map_err(admission_failure)?;
        let action = match admission {
            Admission::Create => Action::Create,
            Admission::Replace => Action::Replace,
            Admission::SkipIdentical => Action::Skip,
        };
        let Some(mut checkpoint) = checkpoint else {
            let planned = File::planned_binary(&name, object.bytes, object.sha256);
            return Ok(Upload {
                action,
                file: existing.map_or(planned.clone(), |file| File {
                    id: file.id,
                    ..planned
                }),
                create_folders: parent.missing,
            });
        };
        let intent = Intent {
            scope: self.store.name().to_owned(),
            parent: parent.folder.id,
            name,
        };
        let file = match (admission, existing) {
            (Admission::SkipIdentical, Some(file)) => file,
            (Admission::Create, None) => uploaded(create(
                &mut self.google,
                &mut checkpoint,
                &intent,
                object,
                &mut source,
            )?),
            (Admission::Replace, Some(file)) => uploaded(replace(
                &mut self.google,
                &mut checkpoint,
                &intent,
                file.id,
                object,
                &mut source,
            )?),
            _ => return Err(Failure::Drive(DriveError::Malformed)),
        };
        // The file is verified on Drive. A leftover checkpoint is only clutter.
        let _ = checkpoint.finish();
        Ok(Upload {
            action,
            file,
            create_folders: Vec::new(),
        })
    }

    /// Resolve a destination folder, creating missing folders unless this is
    /// a dry run.
    fn parent(&mut self, root: &Root, uri: &DriveUri, dry_run: bool) -> Result<Parent, Failure> {
        if let Some((cached, folder)) = &self.folder
            && cached == uri
        {
            return Ok(Parent {
                folder: folder.clone(),
                missing: Vec::new(),
            });
        }
        let mut folder = self.drive.stat_by_id(root.id()).map_err(Failure::Drive)?;
        if folder.kind != Kind::Folder || folder.trashed() {
            return Err(Failure::Conflict(
                "the folder bound to this root alias is in the trash or is not a folder",
            ));
        }
        let mut missing: Vec<String> = Vec::new();
        for (depth, name) in uri.path().iter().enumerate() {
            if !missing.is_empty() {
                missing.push(uri::encode_path(&uri.path()[..=depth]));
                continue;
            }
            match self.drive.find_in(&folder.id, name).map_err(Failure::Drive)? {
                Some(child) if child.kind == Kind::Folder => folder = child,
                Some(_) => {
                    return Err(Failure::Conflict(
                        "a file is in the way of a destination folder",
                    ));
                }
                None if dry_run => missing.push(uri::encode_path(&uri.path()[..=depth])),
                None => {
                    let _lock = self
                        .store
                        .folder_lock(&folder.id, name)
                        .map_err(folder_lock_failure)?;
                    // Another process may have created it while this one waited.
                    match self.drive.find_in(&folder.id, name).map_err(Failure::Drive)? {
                        Some(child) if child.kind == Kind::Folder => folder = child,
                        Some(_) => {
                            return Err(Failure::Conflict(
                                "a file is in the way of a destination folder",
                            ));
                        }
                        None => {
                            let id = self
                                .google
                                .create_folder(name, &folder.id)
                                .map_err(upload_failure)?;
                            folder = self.drive.stat_by_id(&id).map_err(Failure::Drive)?;
                        }
                    }
                }
            }
        }
        if missing.is_empty() {
            self.folder = Some((uri.clone(), folder.clone()));
        }
        Ok(Parent { folder, missing })
    }

    pub(crate) fn download(
        &mut self,
        uri: &DriveUri,
        local: &Path,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        let file = self.drive.stat(&root, uri).map_err(Failure::Drive)?;
        match file.kind {
            Kind::Binary => {}
            Kind::Folder => {
                return Err(Failure::Local("the source is a folder; pass --recursive"));
            }
            Kind::Unsupported => return Err(Failure::Drive(DriveError::Unsupported)),
        }
        let into_directory = local.as_os_str().as_encoded_bytes().ends_with(b"/")
            || fs::metadata(local).is_ok_and(|meta| meta.is_dir());
        let target = if into_directory {
            local.join(&file.name)
        } else {
            local.to_owned()
        };
        let action = plan_download(&file, &target, overwrite)?;
        if dry_run {
            return Ok(Success::Planned {
                action,
                file,
                create_folders: Vec::new(),
            });
        }
        self.fetch(&file, &target, action)?;
        Ok(Success::Done(action, file))
    }

    pub(crate) fn download_tree(
        &mut self,
        uri: &DriveUri,
        local: &Path,
        overwrite: bool,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        let folder = self.drive.stat(&root, uri).map_err(Failure::Drive)?;
        if folder.kind != Kind::Folder {
            return Err(Failure::Local("the source is not a folder"));
        }
        let nodes = self
            .drive
            .tree(&folder.id, drive::SameNames::Refuse)
            .map_err(Failure::Drive)?;
        check_remote_tree(&nodes)?;
        match fs::metadata(local) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(Failure::Local("the destination is not a directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(Failure::Local("cannot read the destination directory")),
        }
        let mut written = Written::default();
        let entries = run_batch(nodes, |node| {
            let mut directory = local.to_owned();
            if let Some((_, folders)) = node.path.split_last() {
                for name in folders {
                    directory.push(name);
                    check_directory(&directory)?;
                }
            }
            let target = directory.join(&node.file.name);
            let action = plan_download(&node.file, &target, overwrite)?;
            if dry_run {
                return Ok(Item::Planned(action, node.file.clone()));
            }
            if action == Action::Replace && written.contains(&target) {
                return Err(Failure::Conflict(
                    "another file in this copy has the same name on this filesystem",
                ));
            }
            fs::create_dir_all(&directory)
                .map_err(|_| Failure::Local("cannot create the destination directory"))?;
            self.fetch(&node.file, &target, action)?;
            written.insert(&target);
            Ok(Item::Done(action, node.file.clone()))
        });
        Ok(Success::Batch {
            entries,
            create_folders: Vec::new(),
        })
    }

    fn fetch(&mut self, file: &File, target: &Path, action: Action) -> Result<(), Failure> {
        let mode = match action {
            Action::Skip => return Ok(()),
            Action::Replace => publish::Existing::Replace,
            _ => publish::Existing::Keep,
        };
        let mut failure = None;
        publish::publish(target, mode, |stage| {
            self.drive.download_file(file, stage).map_err(|error| {
                failure = Some(error);
                io::Error::other("download failed")
            })
        })
        .map_err(|error| match failure {
            Some(DriveError::Io) | None if error.kind() == io::ErrorKind::AlreadyExists => {
                Failure::Conflict(OVERWRITE_REQUIRED)
            }
            None if error.kind() == io::ErrorKind::WouldBlock => {
                Failure::Conflict("another gdrive process is writing this destination")
            }
            Some(DriveError::Io) | None => Failure::Local("cannot write the destination file"),
            Some(error) => Failure::Drive(error),
        })
    }
}

/// Run `step` for every path in order. A failure is recorded and the batch
/// continues, unless no later step could succeed either.
fn run_batch<T: HasPath>(
    items: Vec<T>,
    mut step: impl FnMut(&T) -> Result<Item, Failure>,
) -> Vec<BatchEntry> {
    let mut retryable = 0;
    let mut stopped = false;
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let outcome = if stopped {
            Item::NotAttempted
        } else {
            match step(&item) {
                Ok(outcome) => {
                    retryable = 0;
                    outcome
                }
                Err(failure) => {
                    retryable = if failure.retryable() { retryable + 1 } else { 0 };
                    stopped = retryable == MAX_CONSECUTIVE_RETRYABLE || failure.stops_batch();
                    Item::Failed(failure)
                }
            }
        };
        entries.push(BatchEntry {
            path: uri::encode_path(item.path()),
            item: outcome,
        });
    }
    entries
}

trait HasPath {
    fn path(&self) -> &[String];
}

impl HasPath for LocalFile {
    fn path(&self) -> &[String] {
        &self.path
    }
}

impl HasPath for drive::Node {
    fn path(&self) -> &[String] {
        &self.path
    }
}

/// Every regular file below `root`, in name order. Symbolic links, special
/// files and names Drive paths cannot express are refused.
fn local_tree(root: &Path) -> Result<Vec<LocalFile>, Failure> {
    // `lstat("link/")` follows the link, so drop any trailing slash first.
    let root: PathBuf = root.components().collect::<PathBuf>();
    let root = if root.as_os_str().is_empty() {
        PathBuf::from(Component::CurDir.as_os_str())
    } else {
        root
    };
    let meta = fs::symlink_metadata(&root).map_err(|error| source_failure(&error))?;
    if !meta.is_dir() {
        return Err(Failure::Local("the source is not a directory, or is a symbolic link"));
    }
    let mut files = Vec::new();
    walk_local(&root, &mut Vec::new(), &mut files)?;
    Ok(files)
}

fn walk_local(
    directory: &Path,
    path: &mut Vec<String>,
    files: &mut Vec<LocalFile>,
) -> Result<(), Failure> {
    let unreadable = |_| Failure::Local("cannot read a source directory; nothing was copied");
    let mut entries = fs::read_dir(directory)
        .map_err(unreadable)?
        .collect::<io::Result<Vec<_>>>()
        .map_err(unreadable)?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = file_name(&entry.path())?;
        let kind = entry.file_type().map_err(unreadable)?;
        path.push(name);
        if kind.is_dir() {
            walk_local(&entry.path(), path, files)?;
        } else if kind.is_file() {
            files.push(LocalFile {
                source: entry.path(),
                path: path.clone(),
            });
        } else {
            return Err(Failure::Local(
                "the source tree contains a symbolic link or special file; nothing was copied",
            ));
        }
        path.pop();
    }
    Ok(())
}

/// Drive allows names that are unsafe or ambiguous as local paths.
fn check_remote_tree(nodes: &[drive::Node]) -> Result<(), Failure> {
    for node in nodes {
        if node.path.iter().any(|name| !uri::valid_segment(name)) {
            return Err(Failure::Conflict(
                "a Drive name in this folder is not a safe file name; nothing was copied",
            ));
        }
        if node.file.kind != Kind::Binary {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
    }
    Ok(())
}

/// A destination subdirectory may be missing, but must not be a file or a link
/// that leads outside the destination.
fn check_directory(path: &Path) -> Result<(), Failure> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(Failure::Conflict(
            "a file or symbolic link is in the way of a destination directory",
        )),
        Err(_) => Err(Failure::Local("cannot read the destination directory")),
    }
}

/// Files this copy has written, by identity, so that names which differ on
/// Drive but not on a case-insensitive filesystem cannot replace each other.
#[derive(Default)]
struct Written(Vec<(u64, u64)>);

impl Written {
    fn identity(path: &Path) -> Option<(u64, u64)> {
        fs::symlink_metadata(path)
            .ok()
            .map(|meta: Metadata| (meta.dev(), meta.ino()))
    }

    fn contains(&self, path: &Path) -> bool {
        Self::identity(path).is_some_and(|id| self.0.binary_search(&id).is_ok())
    }

    fn insert(&mut self, path: &Path) {
        if let Some(id) = Self::identity(path)
            && let Err(index) = self.0.binary_search(&id)
        {
            self.0.insert(index, id);
        }
    }
}

fn plan_download(file: &File, target: &Path, overwrite: bool) -> Result<Action, Failure> {
    let meta = match fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Action::Create),
        Err(_) => return Err(Failure::Local("cannot read the destination")),
    };
    if meta.is_dir() {
        return Err(Failure::Conflict("a directory is in the way of the destination file"));
    }
    if meta.is_file() && Some(meta.len()) == file.bytes && holds(file, target)? {
        return Ok(Action::Skip);
    }
    if overwrite {
        Ok(Action::Replace)
    } else {
        Err(Failure::Conflict(OVERWRITE_REQUIRED))
    }
}

fn holds(file: &File, target: &Path) -> Result<bool, Failure> {
    let mut verifier = Verifier::new(file).map_err(Failure::Drive)?;
    let unreadable = |_| Failure::Local("cannot read the existing destination file");
    let mut source = fs::File::open(target).map_err(unreadable)?;
    io::copy(&mut source, &mut verifier).map_err(unreadable)?;
    Ok(verifier.matches())
}

fn create(
    google: &mut Google<crate::http::Http>,
    store: &mut DiskCheckpoint,
    intent: &Intent,
    object: Identity,
    source: &mut fs::File,
) -> Result<Verified, Failure> {
    if let Some(mut receipt) = store
        .load()
        .map_err(checkpoint_failure)?
        .filter(|receipt| receipt.continues(intent, object))
    {
        match upload::resume(google, store, &mut receipt, intent, source) {
            // The reserved object was trashed, moved or renamed, so it no
            // longer occupies this destination. Start over with a new ID.
            Err(upload::Error::Conflict) => {}
            result => return result.map_err(upload_failure),
        }
    }
    store.reset().map_err(checkpoint_failure)?;
    let mut receipt = upload::prepare_with(google, store, intent.clone(), object)
        .map_err(upload_failure)?;
    upload::resume(google, store, &mut receipt, intent, source).map_err(upload_failure)
}

fn replace(
    google: &mut impl Provider,
    store: &mut DiskCheckpoint,
    intent: &Intent,
    id: String,
    object: Identity,
    source: &mut fs::File,
) -> Result<Verified, Failure> {
    let stored = store
        .load()
        .map_err(checkpoint_failure)?
        .filter(|receipt| receipt.id() == id && receipt.continues(intent, object));
    let mut receipt = match stored {
        Some(receipt) => receipt,
        None => {
            store.reset().map_err(checkpoint_failure)?;
            upload::prepare_update_with(store, intent.clone(), id, object)
                .map_err(upload_failure)?
        }
    };
    upload::resume_update(google, store, &mut receipt, intent, source).map_err(upload_failure)
}

fn open_checkpoint(path: &Path) -> Result<DiskCheckpoint, Failure> {
    DiskCheckpoint::open(path).map_err(|error| {
        // A finishing upload removes its directory, so it can vanish mid-open.
        if matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::NotFound
        ) {
            Failure::Conflict("another gdrive process is uploading to this destination")
        } else {
            checkpoint_failure(error)
        }
    })
}

fn folder_lock_failure(_: io::Error) -> Failure {
    Failure::Local("cannot lock folder creation in the local state directory")
}

fn checkpoint_failure(_: io::Error) -> Failure {
    Failure::Local("cannot read or write the upload checkpoint")
}

fn source_failure(error: &io::Error) -> Failure {
    Failure::Local(if error.kind() == io::ErrorKind::NotFound {
        "the source does not exist"
    } else {
        "cannot read the source"
    })
}

fn file_name(path: &Path) -> Result<String, Failure> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| uri::valid_segment(name))
        .map(str::to_owned)
        .ok_or(Failure::Local(
            "a source name cannot be expressed as a Drive path; nothing was copied",
        ))
}

fn destination(existing: Option<&File>) -> copy::Destination {
    match existing {
        None => copy::Destination::Missing,
        Some(file) => match (&file.kind, file.bytes) {
            (Kind::Binary, Some(bytes)) => copy::Destination::Binary(copy::Binary {
                bytes,
                digest: file.sha256.map(copy::Digest::Sha256),
            }),
            _ => copy::Destination::Unsupported,
        },
    }
}

fn admission_failure(conflict: copy::Conflict) -> Failure {
    use crate::copy::Conflict;
    match conflict {
        Conflict::OverwriteRequired => Failure::Conflict(OVERWRITE_REQUIRED),
        Conflict::Ambiguous => Failure::Drive(DriveError::Ambiguous(Vec::new())),
        Conflict::Unsupported => Failure::Drive(DriveError::Unsupported),
        Conflict::Unverifiable => Failure::Drive(DriveError::Unverifiable),
    }
}

fn uploaded(verified: Verified) -> File {
    File {
        id: verified.id,
        ..File::planned_binary(
            &verified.intent.name,
            verified.object.bytes,
            verified.object.sha256,
        )
    }
}
