//! Production backend: binds an authenticated `Http` transport to the
//! tested `Drive` and `Google` codecs, with a private disk checkpoint
//! for resumable uploads and atomic publication for downloads.
//!
//! Safety rules enforced here:
//! - `dry_run` makes no remote mutation and writes no upload session.
//! - An upload to an existing exact name fails unless `--overwrite`;
//!   the new create is a fresh ID, so the old object is never touched.
//! - A download is verified by `Drive::download` before publication;
//!   `publish` never clobbers an existing destination.
//! - Upload checkpoint state lives under the profile's private state
//!   directory, keyed by the destination's resolved folder ID.

use crate::auth::{AuthError, ClientCreds, Token, TokenStore, disk::DiskTokenStore, profile_dir};
use crate::cli::{Backend, Failure, Request, Success};
use crate::config::{self, Config, RootBinding};
use crate::drive::{Drive, Error as DriveError, File, Kind, Root};
use crate::http::{Http, TokenSource};
use crate::publish;
use crate::upload::disk::DiskCheckpoint;
use crate::upload::google::Google;
use crate::upload::{Intent, Verified, prepare_with, resume};
use crate::uri::DriveUri;
use std::fs::File as StdFile;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Live {
    home: PathBuf,
    profile: String,
    /// Override base for loopback tests; production uses Google.
    base: Option<String>,
}

impl Live {
    pub fn new(profile: String, home: PathBuf) -> Self {
        Self {
            home,
            profile,
            base: None,
        }
    }

    /// Loopback test constructor: all Google endpoints point at `base`.
    pub fn with_base(profile: String, home: PathBuf, base: String) -> Self {
        Self {
            home,
            profile,
            base: Some(base),
        }
    }

    fn token_store(&self) -> io::Result<DiskTokenStore> {
        DiskTokenStore::open(&profile_dir(&self.home, &self.profile))
    }

    fn config(&self) -> io::Result<Config> {
        config::load_config(&self.home, &self.profile)
    }

    fn root_binding(&self, uri: &DriveUri) -> Result<RootBinding, Failure> {
        self.config()
            .map_err(|_| Failure::Drive(DriveError::Io))?
            .root(uri.root())
            .cloned()
            .ok_or(Failure::Drive(DriveError::Scope))
    }

    fn root(&self, uri: &DriveUri) -> Result<Root, Failure> {
        let binding = self.root_binding(uri)?;
        Root::new(binding.alias, binding.folder_id).map_err(|_| Failure::Drive(DriveError::Scope))
    }

    fn plain_http(&self) -> io::Result<Http> {
        match &self.base {
            Some(base) => Http::with_base(base, Default::default()),
            None => Http::new(),
        }
    }

    fn make_http(&self) -> io::Result<Http> {
        let mut http = self.plain_http()?;
        if let Ok(store) = self.token_store() {
            let creds = self
                .config()
                .ok()
                .and_then(|c| c.client)
                .unwrap_or_else(|| ClientCreds {
                    client_id: String::new(),
                    client_secret: None,
                    project_id: None,
                });
            let refresher = Refresher {
                store,
                creds,
                refresh_http: self.plain_http()?,
                token_url: self
                    .base
                    .as_deref()
                    .map(|b| format!("{b}/token"))
                    .unwrap_or_else(|| crate::auth::TOKEN_URL.to_owned()),
            };
            http = http.with_auth(Box::new(refresher));
        }
        Ok(http)
    }

    fn drive(&self) -> io::Result<Drive<Http>> {
        Ok(Drive::new(self.make_http()?))
    }

    fn google(&self) -> io::Result<Google<Http>> {
        Ok(Google::with_origin(
            self.make_http()?,
            self.profile.clone(),
            self.base.as_deref().unwrap_or("https://www.googleapis.com"),
        ))
    }
}

/// Refreshes an expired stored token via the token endpoint, then
/// yields the access token. A stored token that is still valid is
/// returned without any network call.
struct Refresher {
    store: DiskTokenStore,
    creds: ClientCreds,
    refresh_http: Http,
    token_url: String,
}

impl TokenSource for Refresher {
    fn token(&mut self) -> io::Result<String> {
        let token = self.store.load()?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no stored token; run `gcsf login`")
        })?;
        if token
            .expires_at
            .is_some_and(|expires| expires > Instant::now() + Duration::from_secs(30))
        {
            return Ok(token.access.clone());
        }
        let Some(refresh) = token.refresh.clone() else {
            return Ok(token.access.clone());
        };
        if self.creds.client_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no stored OAuth client; run `gcsf login --client-json <path>`",
            ));
        }
        let refreshed = crate::auth::refresh_token(
            &mut self.refresh_http,
            &self.token_url,
            &self.creds,
            &refresh,
            token.account.clone(),
        )
        .map_err(|_| io::Error::other("token refresh failed"))?;
        self.store.save(&refreshed)?;
        Ok(refreshed.access.clone())
    }
}

fn map_drive(error: DriveError) -> Failure {
    Failure::Drive(error)
}

fn map_auth(error: AuthError) -> Failure {
    match error {
        AuthError::Usage => Failure::Local("usage"),
        AuthError::Io(_) => Failure::Local("local I/O failed"),
        AuthError::Timeout | AuthError::Callback | AuthError::StateMismatch => {
            Failure::Local("login callback failed")
        }
        AuthError::Denied => Failure::Local("login was denied"),
        AuthError::Invalid | AuthError::RefreshFailed | AuthError::NoToken => {
            Failure::Local("authentication required")
        }
    }
}

impl Backend for Live {
    fn set_profile(&mut self, profile: String) {
        self.profile = profile;
    }

    fn execute(&mut self, request: Request) -> Result<Success, Failure> {
        match request.command {
            crate::Command::List(ref uri) => self.list(&request, uri),
            crate::Command::Stat(uri) => self.stat(&uri),
            crate::Command::Download(ref uri, ref dest) => {
                if request.recursive {
                    self.download_recursive(&request, uri, dest)
                } else {
                    self.download(&request, uri, dest)
                }
            }
            crate::Command::Upload(ref local, ref uri) => {
                if request.recursive {
                    self.upload_recursive(&request, local, uri)
                } else {
                    self.upload(&request, local, uri)
                }
            }
            crate::Command::Sync(ref local, ref uri) => self.sync(&request, local, uri),
        }
    }

    fn login(
        &mut self,
        profile: Option<String>,
        client_json: Option<PathBuf>,
    ) -> Result<Success, Failure> {
        let profile = profile.unwrap_or_else(|| "default".to_owned());
        let client_json = match client_json {
            Some(path) => path,
            None => {
                // Re-consent with the persisted client, or guide the
                // first-time Personal Mode setup.
                let Some(client) = self
                    .config()
                    .ok()
                    .and_then(|c| c.client)
                    .filter(|c| !c.client_id.is_empty())
                else {
                    return Err(Failure::Local(
                        "no OAuth client saved; create a Desktop OAuth client \
                         in Google Cloud Console (project of your choice, \
                         Drive API enabled) and run: \
                         gcsf login --client-json <downloaded.json>",
                    ));
                };
                let token = reauthorize(
                    &self.home,
                    &profile,
                    &client,
                    &mut |url| {
                        open_url(url);
                    },
                    self.base.as_deref(),
                )
                .map_err(map_auth)?;
                return Ok(Success::Authenticated {
                    account: token.account,
                    scope: token.scope,
                });
            }
        };
        let token = login(
            &self.home,
            &profile,
            &client_json,
            &mut |url| {
                open_url(url);
            },
            self.base.as_deref(),
        )
        .map_err(map_auth)?;
        Ok(Success::Authenticated {
            account: token.account,
            scope: token.scope,
        })
    }

    fn auth_status(&mut self, profile: Option<String>) -> Result<Success, Failure> {
        let profile = profile.unwrap_or_else(|| "default".to_owned());
        match auth_status(&self.home, &profile).map_err(map_auth)? {
            Some(token) => Ok(Success::Status {
                authenticated: true,
                account: token.account,
                scope: Some(token.scope),
            }),
            None => Ok(Success::Status {
                authenticated: false,
                account: None,
                scope: None,
            }),
        }
    }

    fn make_bucket(
        &mut self,
        alias: String,
        profile: Option<String>,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let profile = profile.unwrap_or_else(|| "default".to_owned());
        // mb binds or creates a top-level folder named after the alias.
        // Re-binding to the same folder ID is idempotent; a different
        // existing folder is a conflict, never silently adopted.
        let mut config = self.config().map_err(|_| Failure::Local("config"))?;
        let mut drive = self.drive().map_err(|_| Failure::Local("backend"))?;
        if let Some(binding) = config.root(&alias) {
            let file = drive.stat_by_id(&binding.folder_id).map_err(map_drive)?;
            if file.kind != Kind::Folder {
                return Err(Failure::Drive(DriveError::Scope));
            }
            return Ok(Success::MakeBucket(file));
        }
        let existing = drive.find_root_folder(&alias).map_err(map_drive)?;
        match existing {
            Some(file) => {
                if dry_run {
                    return Ok(Success::Planned {
                        file,
                        create_folders: Vec::new(),
                    });
                }
                config.roots.push(crate::config::RootBinding {
                    alias,
                    folder_id: file.id.clone(),
                    name: file.name.clone(),
                });
                config::save_config(&self.home, &self.profile, &config)
                    .map_err(|_| Failure::Local("config save failed"))?;
                Ok(Success::MakeBucket(file))
            }
            None => {
                if dry_run {
                    return Ok(Success::Planned {
                        file: crate::drive::File {
                            id: String::new(),
                            name: alias.clone(),
                            kind: Kind::Folder,
                            bytes: None,
                            sha256: None,
                            md5: None,
                            parents: Vec::new(),
                            trashed: false,
                        },
                        create_folders: vec![alias.clone()],
                    });
                }
                let mut google = self.google().map_err(|_| Failure::Local("backend"))?;
                let id = google
                    .create_folder(&profile, &alias, "")
                    .map_err(map_upload)?;
                let file = drive.stat_by_id(&id).map_err(map_drive)?;
                if file.kind != Kind::Folder {
                    return Err(Failure::Drive(DriveError::Scope));
                }
                config.roots.push(crate::config::RootBinding {
                    alias,
                    folder_id: id,
                    name: file.name.clone(),
                });
                config::save_config(&self.home, &self.profile, &config)
                    .map_err(|_| Failure::Local("config save failed"))?;
                Ok(Success::MakeBucket(file))
            }
        }
    }
}

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = url;
    }
}

impl Live {
    /// Nondeleting local-to-Drive sync: every local file ends present
    /// with matching content. Leaves reuse the single-file upload
    /// path with overwrite forced, so identical files no-op via
    /// admission and changed files replace in place. Remote-only
    /// entries are never touched or deleted.
    fn sync(&self, request: &Request, local: &Path, uri: &DriveUri) -> Result<Success, Failure> {
        // Lstat the root itself too: a symlinked source root must
        // never be followed into an unintended tree.
        let meta = std::fs::symlink_metadata(local).map_err(|_| Failure::Drive(DriveError::Io))?;
        if meta.file_type().is_symlink() {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        if !meta.is_dir() || !uri.is_directory() {
            return Err(Failure::Drive(DriveError::Scope));
        }
        let sync_request = Request {
            overwrite: true,
            recursive: true,
            ..request.clone()
        };
        self.upload_recursive(&sync_request, local, uri)
    }

    fn list(&self, request: &Request, uri: &DriveUri) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        let mut drive = self.drive().map_err(|_| Failure::Drive(DriveError::Io))?;
        let folder = drive.stat(&root, uri).map_err(map_drive)?;
        if folder.kind != Kind::Folder {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        if !request.recursive {
            return drive
                .children_of(&folder.id)
                .map(Success::List)
                .map_err(map_drive);
        }
        let mut entries = Vec::new();
        self.collect_tree(&mut drive, &folder.id, &mut entries)?;
        Ok(Success::List(entries))
    }

    fn collect_tree(
        &self,
        drive: &mut Drive<Http>,
        folder_id: &str,
        out: &mut Vec<File>,
    ) -> Result<(), Failure> {
        for child in drive.children_of(folder_id).map_err(map_drive)? {
            match child.kind {
                Kind::Folder => self.collect_tree(drive, &child.id, out)?,
                Kind::Binary => out.push(child),
                Kind::Unsupported => return Err(Failure::Drive(DriveError::Unsupported)),
            }
        }
        Ok(())
    }

    fn stat(&self, uri: &DriveUri) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        self.drive()
            .map_err(|_| Failure::Drive(DriveError::Io))?
            .stat(&root, uri)
            .map(Success::Stat)
            .map_err(map_drive)
    }

    fn download(&self, request: &Request, uri: &DriveUri, dest: &Path) -> Result<Success, Failure> {
        if request.dry_run {
            // Plan only: verify the remote object exists and is
            // downloadable; write nothing locally.
            let root = self.root(uri)?;
            let file = self
                .drive()
                .map_err(|_| Failure::Drive(DriveError::Io))?
                .stat(&root, uri)
                .map_err(map_drive)?;
            if file.kind != Kind::Binary || uri.is_directory() {
                return Err(Failure::Drive(DriveError::Unsupported));
            }
            return Ok(Success::Planned {
                file,
                create_folders: Vec::new(),
            });
        }
        let root = self.root(uri)?;
        let mut drive = self.drive().map_err(|_| Failure::Drive(DriveError::Io))?;
        // Overwrite replaces atomically; without it, an existing
        // destination is never clobbered. Same rule as recursive
        // downloads.
        let result = if request.overwrite {
            publish::publish_overwrite(dest, |stage| {
                drive
                    .download(&root, uri, stage)
                    .map(|_| ())
                    .map_err(|_| io::Error::other("download failed"))
            })
        } else {
            publish::publish(dest, |stage| {
                drive
                    .download(&root, uri, stage)
                    .map(|_| ())
                    .map_err(|_| io::Error::other("download failed"))
            })
        };
        result.map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Failure::Drive(DriveError::Scope)
            } else {
                Failure::Drive(DriveError::Io)
            }
        })?;
        drive.stat(&root, uri).map(Success::Copy).map_err(map_drive)
    }

    /// Recursive upload: a local directory's tree into a Drive folder
    /// (the target is a directory operand). Each leaf reuses the
    /// single-file `upload` path, so admission, checkpointing, and
    /// digest verification are identical. Dry-run reports the plan
    /// for the tree root and makes no mutation.
    fn upload_recursive(
        &self,
        request: &Request,
        local: &Path,
        uri: &DriveUri,
    ) -> Result<Success, Failure> {
        // Lstat the root itself too: a symlinked source root must
        // never be followed into an unintended tree.
        let meta = std::fs::symlink_metadata(local).map_err(|_| Failure::Drive(DriveError::Io))?;
        if meta.file_type().is_symlink() {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        if !meta.is_dir() {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        if !uri.is_directory() {
            return Err(Failure::Drive(DriveError::Scope));
        }
        let root = self.root(uri)?;
        if request.dry_run {
            let planned = self.plan_parent(
                &mut self.drive().map_err(|_| Failure::Drive(DriveError::Io))?,
                &root,
                uri,
            )?;
            return Ok(Success::Planned {
                file: File {
                    id: planned.parent.id.clone(),
                    name: uri.file_name().unwrap_or("").to_owned(),
                    kind: Kind::Folder,
                    bytes: None,
                    sha256: None,
                    md5: None,
                    parents: Vec::new(),
                    trashed: false,
                },
                create_folders: planned.create_folders,
            });
        }
        let mut batch: Vec<crate::cli::BatchEntry> = Vec::new();
        let mut stack: Vec<(PathBuf, DriveUri)> = vec![(local.to_path_buf(), uri.clone())];
        while let Some((dir, remote)) = stack.pop() {
            let mut entries: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(&dir).map_err(|_| Failure::Drive(DriveError::Io))? {
                entries.push(entry.map_err(|_| Failure::Drive(DriveError::Io))?.path());
            }
            entries.sort();
            let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            for entry in entries {
                let name = entry
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(Failure::Drive(DriveError::Scope))?;
                // Duplicate remote names in one directory would make
                // admission and checkpointing ambiguous; reject them.
                if !seen.insert(name.to_owned()) {
                    return Err(Failure::Drive(DriveError::Ambiguous(vec![name.to_owned()])));
                }
                // Lstat, never follow: a symlink (file, directory, or
                // dangling) is rejected outright, so a walk can never
                // escape the source tree into unintended files.
                let meta = std::fs::symlink_metadata(&entry)
                    .map_err(|_| Failure::Drive(DriveError::Io))?;
                if meta.file_type().is_symlink() {
                    return Err(Failure::Drive(DriveError::Unsupported));
                }
                let mut child_remote = remote.clone();
                child_remote.push(name.to_owned());
                if meta.is_dir() {
                    child_remote.mark_directory();
                    stack.push((entry, child_remote));
                } else if meta.is_file() {
                    // File operands are exact, even when the parent
                    // URI is a directory operand.
                    child_remote = {
                        let mut exact = child_remote;
                        exact.mark_exact();
                        exact
                    };
                    let leaf = self.upload(&request.leaf(), &entry, &child_remote)?;
                    match leaf {
                        Success::Copy(file) => {
                            batch.push(crate::cli::BatchEntry {
                                file,
                                outcome: "uploaded",
                            });
                        }
                        Success::Skipped(file) => {
                            batch.push(crate::cli::BatchEntry {
                                file,
                                outcome: "skipped",
                            });
                        }
                        Success::Planned { file, .. } => {
                            batch.push(crate::cli::BatchEntry {
                                file,
                                outcome: "planned",
                            });
                        }
                        _ => {}
                    }
                } else {
                    return Err(Failure::Drive(DriveError::Unsupported));
                }
            }
        }
        let _ = root;
        Ok(Success::Batch(batch))
    }

    /// Recursive download: a Drive folder's tree into a local directory.
    /// Leaves are verified by `download_by_id` and published atomically;
    /// an existing destination is replaced only with `--overwrite`.
    /// Dry-run lists the remote tree and writes nothing.
    fn download_recursive(
        &self,
        request: &Request,
        uri: &DriveUri,
        dest: &Path,
    ) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        let mut drive = self.drive().map_err(|_| Failure::Drive(DriveError::Io))?;
        let folder = drive.stat(&root, uri).map_err(map_drive)?;
        if folder.kind != Kind::Folder {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        // A local destination that already exists as a file must
        // never be treated as a directory.
        match std::fs::symlink_metadata(dest) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(Failure::Drive(DriveError::Unsupported)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(Failure::Drive(DriveError::Io)),
        }
        if request.dry_run {
            let mut batch = Vec::new();
            self.plan_download_tree(&mut drive, &folder.id, &mut batch)?;
            return Ok(Success::Batch(batch));
        }
        std::fs::create_dir_all(dest).map_err(|_| Failure::Drive(DriveError::Io))?;
        let mut batch = Vec::new();
        self.download_tree(&mut drive, &folder.id, dest, request.overwrite, &mut batch)?;
        Ok(Success::Batch(batch))
    }

    /// Read-only twin of `download_tree`: same walk, no writes.
    fn plan_download_tree(
        &self,
        drive: &mut Drive<Http>,
        folder_id: &str,
        batch: &mut Vec<crate::cli::BatchEntry>,
    ) -> Result<(), Failure> {
        for child in drive.children_of(folder_id).map_err(map_drive)? {
            match child.kind {
                Kind::Folder => self.plan_download_tree(drive, &child.id, batch)?,
                Kind::Binary => {
                    batch.push(crate::cli::BatchEntry {
                        file: child,
                        outcome: "planned",
                    });
                }
                Kind::Unsupported => return Err(Failure::Drive(DriveError::Unsupported)),
            }
        }
        Ok(())
    }

    fn download_tree(
        &self,
        drive: &mut Drive<Http>,
        folder_id: &str,
        dir: &Path,
        overwrite: bool,
        batch: &mut Vec<crate::cli::BatchEntry>,
    ) -> Result<(), Failure> {
        for child in drive.children_of(folder_id).map_err(map_drive)? {
            match child.kind {
                Kind::Folder => {
                    let sub = dir.join(&child.name);
                    std::fs::create_dir_all(&sub).map_err(|_| Failure::Drive(DriveError::Io))?;
                    self.download_tree(drive, &child.id, &sub, overwrite, batch)?;
                }
                Kind::Binary => {
                    let target = dir.join(&child.name);
                    let result = if overwrite {
                        publish::publish_overwrite(&target, |stage| {
                            drive
                                .download_by_id(&child.id, stage)
                                .map(|_| ())
                                .map_err(|_| io::Error::other("download failed"))
                        })
                    } else {
                        publish::publish(&target, |stage| {
                            drive
                                .download_by_id(&child.id, stage)
                                .map(|_| ())
                                .map_err(|_| io::Error::other("download failed"))
                        })
                    };
                    result.map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            Failure::Drive(DriveError::Scope)
                        } else {
                            Failure::Drive(DriveError::Io)
                        }
                    })?;
                    batch.push(crate::cli::BatchEntry {
                        file: child,
                        outcome: "downloaded",
                    });
                }
                Kind::Unsupported => return Err(Failure::Drive(DriveError::Unsupported)),
            }
        }
        Ok(())
    }

    fn upload(&self, request: &Request, local: &Path, uri: &DriveUri) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        // Directory operand: upload into that folder under the local
        // file's basename. Exact operand: the last segment is the name.
        let (parent_uri, name) = if uri.is_directory() {
            let file_name = local
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(Failure::Drive(DriveError::Scope))?;
            (uri.clone(), file_name.to_owned())
        } else {
            let name = uri
                .file_name()
                .ok_or(Failure::Drive(DriveError::Scope))?
                .to_owned();
            (uri.parent(), name)
        };
        // Hash the source once; admission is decided from this digest
        // and shared by dry-run and execution.
        let mut source = StdFile::open(local).map_err(|_| Failure::Drive(DriveError::Io))?;
        let identity = crate::upload::identity(&mut source).map_err(map_upload)?;
        let mut drive = self.drive().map_err(|_| Failure::Drive(DriveError::Io))?;
        // Resolve the parent, creating missing intermediate folders
        // (unless dry-run, which must make no mutation).
        let (parent, planned_folders) = if request.dry_run {
            let planned = self.plan_parent(&mut drive, &root, &parent_uri)?;
            (planned.parent, planned.create_folders)
        } else {
            (
                self.ensure_parent(&mut drive, &root, &parent_uri)?,
                Vec::new(),
            )
        };
        if parent.kind != Kind::Folder {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        // A synthetic dry-run parent (folders to be created) has no
        // real ID yet; the destination cannot exist inside it.
        let existing = if parent.id.is_empty() {
            None
        } else {
            drive.find_in(&parent.id, &name).map_err(map_drive)?
        };
        let destination = match &existing {
            Some(file) if file.kind == Kind::Folder => {
                return Err(Failure::Drive(DriveError::Unsupported));
            }
            Some(file) if file.kind != Kind::Binary => {
                return Err(Failure::Drive(DriveError::Unsupported));
            }
            Some(file) => crate::copy::Destination::Binary(crate::copy::Binary {
                bytes: file.bytes.unwrap_or(0),
                digest: file.sha256.map(crate::copy::Digest::Sha256),
            }),
            None => crate::copy::Destination::Missing,
        };
        let admission = crate::copy::admit(
            crate::copy::Binary {
                bytes: identity.bytes,
                digest: Some(crate::copy::Digest::Sha256(identity.sha256)),
            },
            destination,
            request.overwrite,
        )
        .map_err(map_admission)?;
        if request.dry_run {
            return Ok(Success::Planned {
                file: File {
                    id: existing.map_or(parent.id.clone(), |f| f.id),
                    name,
                    kind: Kind::Binary,
                    bytes: Some(identity.bytes),
                    sha256: Some(identity.sha256),
                    md5: None,
                    parents: vec![parent.id.clone()],
                    trashed: false,
                },
                create_folders: planned_folders,
            });
        }
        let mut provider = self.google().map_err(|_| Failure::Drive(DriveError::Io))?;
        let state_dir = profile_dir(&self.home, &self.profile)
            .join("uploads")
            .join(checkpoint_name(&parent.id, &name));
        if let Some(dir) = state_dir.parent() {
            std::fs::create_dir_all(dir).map_err(|_| Failure::Drive(DriveError::Io))?;
        }
        let mut store =
            DiskCheckpoint::open(&state_dir).map_err(|_| Failure::Drive(DriveError::Io))?;
        let intent = Intent {
            scope: self.profile.clone(),
            parent: parent.id.clone(),
            name,
        };
        let verified = match admission {
            crate::copy::Admission::SkipIdentical => {
                // `admit` returns SkipIdentical only with an existing
                // file; treat a violation as a conflict, not a panic.
                let Some(existing) = existing else {
                    return Err(Failure::Drive(DriveError::Rejected));
                };
                return Ok(Success::Skipped(existing));
            }
            crate::copy::Admission::Create => {
                // A stored checkpoint for this destination resumes
                // instead of starting a second create.
                match store.load().map_err(|_| Failure::Drive(DriveError::Io))? {
                    Some(mut receipt) => resume(
                        &mut provider,
                        &mut store,
                        &mut receipt,
                        &intent,
                        &mut source,
                    )
                    .map_err(map_upload)?,
                    None => {
                        let mut receipt =
                            prepare_with(&mut provider, &mut store, intent.clone(), identity)
                                .map_err(map_upload)?;
                        resume(
                            &mut provider,
                            &mut store,
                            &mut receipt,
                            &intent,
                            &mut source,
                        )
                        .map_err(map_upload)?
                    }
                }
            }
            crate::copy::Admission::Replace => {
                let Some(existing) = existing else {
                    return Err(Failure::Drive(DriveError::Rejected));
                };
                let existing_id = existing.id;
                // Resume an in-flight replacement only when the
                // checkpoint pins this destination to the same
                // object; a stale checkpoint from a previous create
                // (or a different source) is discarded.
                let mut receipt = match store.load().map_err(|_| Failure::Drive(DriveError::Io))? {
                    Some(receipt)
                        if receipt.id() == existing_id && receipt.object() == identity =>
                    {
                        receipt
                    }
                    _ => {
                        store.reset().map_err(|_| Failure::Drive(DriveError::Io))?;
                        crate::upload::prepare_update_with(
                            &mut store,
                            intent.clone(),
                            existing_id,
                            identity,
                        )
                        .map_err(map_upload)?
                    }
                };
                crate::upload::resume_update(
                    &mut provider,
                    &mut store,
                    &mut receipt,
                    &intent,
                    &mut source,
                )
                .map_err(map_upload)?
            }
        };
        Ok(Success::Copy(file_from(&verified)))
    }

    /// Read-only twin of `ensure_parent`: walk the same segments and
    /// report which would be created, without any mutation. Once a
    /// segment is missing, every deeper segment is planned too —
    /// execution would create them top-down in the same order.
    fn plan_parent(
        &self,
        drive: &mut Drive<Http>,
        root: &Root,
        parent_uri: &DriveUri,
    ) -> Result<Plan, Failure> {
        if parent_uri.path().is_empty() {
            let parent = drive.stat(root, parent_uri).map_err(map_drive)?;
            return Ok(Plan {
                parent,
                create_folders: Vec::new(),
            });
        }
        let mut parent_id = root.id().to_owned();
        let mut create_folders = Vec::new();
        for segment in parent_uri.path() {
            if !create_folders.is_empty() {
                create_folders.push(segment.to_owned());
                continue;
            }
            match drive.find_in(&parent_id, segment).map_err(map_drive)? {
                Some(file) if file.kind == Kind::Folder => parent_id = file.id,
                Some(_) => return Err(Failure::Drive(DriveError::Unsupported)),
                None => create_folders.push(segment.to_owned()),
            }
        }
        let parent = if create_folders.is_empty() {
            drive.stat_by_id(&parent_id).map_err(map_drive)?
        } else {
            // The final folder would be created; report the planned
            // leaf as a synthetic folder record so admission still
            // runs against a stable parent reference.
            File {
                id: String::new(),
                name: parent_uri
                    .path()
                    .last()
                    .map(|s| s.to_owned())
                    .unwrap_or_default(),
                kind: Kind::Folder,
                bytes: None,
                sha256: None,
                md5: None,
                parents: vec![parent_id],
                trashed: false,
            }
        };
        Ok(Plan {
            parent,
            create_folders,
        })
    }

    /// Resolve `parent_uri` to a folder, creating each missing
    /// intermediate folder under its resolved parent. A missing leaf
    /// is created too. Existing non-folder segments are `Unsupported`.
    fn ensure_parent(
        &self,
        drive: &mut Drive<Http>,
        root: &Root,
        parent_uri: &DriveUri,
    ) -> Result<File, Failure> {
        if parent_uri.path().is_empty() {
            return drive.stat(root, parent_uri).map_err(map_drive);
        }
        let mut parent_id = root.id().to_owned();
        for segment in parent_uri.path() {
            match drive.find_in(&parent_id, segment).map_err(map_drive)? {
                Some(file) if file.kind == Kind::Folder => parent_id = file.id,
                Some(_) => return Err(Failure::Drive(DriveError::Unsupported)),
                None => {
                    let mut google = self.google().map_err(|_| Failure::Drive(DriveError::Io))?;
                    let id = google
                        .create_folder(&self.profile, segment, &parent_id)
                        .map_err(map_upload)?;
                    parent_id = drive.stat_by_id(&id).map_err(map_drive)?.id;
                }
            }
        }
        drive.stat_by_id(&parent_id).map_err(map_drive)
    }
}

struct Plan {
    parent: File,
    create_folders: Vec<String>,
}

fn file_from(verified: &Verified) -> File {
    File {
        id: verified.id.clone(),
        name: verified.intent.name.clone(),
        kind: Kind::Binary,
        bytes: Some(verified.object.bytes),
        sha256: Some(verified.object.sha256),
        md5: None,
        parents: vec![verified.intent.parent.clone()],
        trashed: false,
    }
}

/// Collision-resistant checkpoint directory name: a short hash of the
/// full destination identity, so names that sanitize to the same text
/// (`a/b` vs `a-b`, unicode look-alikes) never share a receipt.
fn checkpoint_name(parent_id: &str, name: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(parent_id.as_bytes());
    hash.update([0u8]);
    hash.update(name.as_bytes());
    let digest = hash.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{hex}-{name}")
}

fn map_upload(error: crate::upload::Error) -> Failure {
    use crate::upload::Error::*;
    match error {
        Retryable => Failure::Drive(DriveError::Retryable),
        ChangedSource => Failure::Local("source changed during upload; re-run cp"),
        InvalidIntent | Checkpoint | Io => Failure::Drive(DriveError::Io),
        EmptyUnsupported | Unverified => Failure::Drive(DriveError::Unverifiable),
        InvalidReply => Failure::Drive(DriveError::Malformed),
        AuthorizationRequired => Failure::Drive(DriveError::Auth),
        QuotaExceeded => {
            Failure::Local("Drive quota exceeded; retry later or use a different account")
        }
        Conflict => Failure::Drive(DriveError::Ambiguous(Vec::new())),
    }
}

/// Admission conflicts map to the same typed categories as the
/// corresponding Drive errors, so dry-run and execution agree.
fn map_admission(error: crate::copy::Conflict) -> Failure {
    use crate::copy::Conflict::*;
    Failure::Drive(match error {
        Ambiguous => DriveError::Ambiguous(Vec::new()),
        Unsupported => DriveError::Unsupported,
        Unverifiable => DriveError::Unverifiable,
        OverwriteRequired => DriveError::Scope,
    })
}

fn run_flow(
    home: &Path,
    profile: &str,
    creds: &crate::auth::ClientCreds,
    opener: &mut dyn FnMut(&str),
    base_override: Option<&str>,
) -> Result<Token, AuthError> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(AuthError::from)?;
    let port = listener.local_addr().map_err(AuthError::from)?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/");
    let (verifier, challenge) = crate::auth::pkce_pair()?;
    let state = crate::auth::state_token()?;
    let url = crate::auth::authorization_url(
        &creds.client_id,
        &redirect_uri,
        crate::auth::SCOPE,
        &challenge,
        &state,
    );
    opener(&url);
    let code = crate::auth::wait_for_callback(&listener, &state, Duration::from_secs(300))?;
    let mut http = match base_override {
        Some(base) => Http::with_base(base, Default::default()).map_err(|_| AuthError::Invalid)?,
        None => Http::new().map_err(|_| AuthError::Invalid)?,
    };
    let token_url = base_override
        .map(|b| format!("{b}/token"))
        .unwrap_or_else(|| crate::auth::TOKEN_URL.to_owned());
    let token = crate::auth::exchange_code(
        &mut http,
        &token_url,
        creds,
        &code,
        &redirect_uri,
        &verifier,
    )?;
    let store = crate::auth::disk::DiskTokenStore::open(&profile_dir(home, profile))
        .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    store.save(&token)?;
    Ok(token)
}

/// Interactive login: import the client document, run the flow, and
/// persist the client so later refreshes need no `--client-json`.
/// The client is persisted only AFTER a successful token save, so an
/// interrupted or different-account flow never leaves a client/token
/// mismatch on disk. A previous token survives a failed flow.
pub fn login(
    home: &Path,
    profile: &str,
    client_json: &Path,
    opener: &mut dyn FnMut(&str),
    base_override: Option<&str>,
) -> Result<Token, AuthError> {
    let text = std::fs::read_to_string(client_json).map_err(|_| AuthError::Usage)?;
    let creds = crate::auth::ClientCreds::from_client_json(&text)?;
    let token = run_flow(home, profile, &creds, opener, base_override)?;
    let mut config = crate::config::load_config(home, profile)
        .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    if config.client.as_ref() != Some(&creds) {
        config.client = Some(creds);
        crate::config::save_config(home, profile, &config)
            .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    }
    Ok(token)
}

/// Re-consent with a previously persisted client (bare `gcsf login`).
pub fn reauthorize(
    home: &Path,
    profile: &str,
    creds: &crate::auth::ClientCreds,
    opener: &mut dyn FnMut(&str),
    base_override: Option<&str>,
) -> Result<Token, AuthError> {
    run_flow(home, profile, creds, opener, base_override)
}

/// `auth status`: report whether a usable token exists, without network
/// I/O when the stored token is still valid.
pub fn auth_status(home: &Path, profile: &str) -> Result<Option<Token>, AuthError> {
    let store = crate::auth::disk::DiskTokenStore::open(&profile_dir(home, profile))
        .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    let token = store
        .load()
        .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
    Ok(token.filter(|t| {
        t.expires_at
            .is_none_or(|expires| expires > Instant::now() + Duration::from_secs(30))
    }))
}
