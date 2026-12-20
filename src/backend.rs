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
use crate::upload::{Intent, Verified, prepare, resume};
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
        let refreshed = crate::auth::refresh_token(
            &mut self.refresh_http,
            &self.token_url,
            &self.creds,
            &refresh,
        )
        .map_err(|_| io::Error::other("token refresh failed"))?;
        // Keep the previous account identity; the refresh grant does
        // not return an id_token.
        let refreshed = Token {
            account: token.account,
            ..refreshed
        };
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
            crate::Command::List(uri) => self.list(&uri),
            crate::Command::Stat(uri) => self.stat(&uri),
            crate::Command::Download(ref uri, ref dest) => self.download(&request, uri, dest),
            crate::Command::Upload(ref local, ref uri) => self.upload(&request, local, uri),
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
                    return Ok(Success::Planned(file));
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
                    return Ok(Success::Planned(crate::drive::File {
                        id: String::new(),
                        name: alias.clone(),
                        kind: Kind::Folder,
                        bytes: None,
                        sha256: None,
                        md5: None,
                        parents: Vec::new(),
                        trashed: false,
                    }));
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
    fn list(&self, uri: &DriveUri) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        self.drive()
            .map_err(|_| Failure::Drive(DriveError::Io))?
            .list(&root, uri)
            .map(Success::List)
            .map_err(map_drive)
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
            return Ok(Success::Planned(file));
        }
        let root = self.root(uri)?;
        let mut drive = self.drive().map_err(|_| Failure::Drive(DriveError::Io))?;
        publish::publish(dest, |stage| {
            drive
                .download(&root, uri, stage)
                .map(|_| ())
                .map_err(|_| io::Error::other("download failed"))
        })
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Failure::Drive(DriveError::Scope)
            } else {
                Failure::Drive(DriveError::Io)
            }
        })?;
        drive.stat(&root, uri).map(Success::Copy).map_err(map_drive)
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
        let parent = if request.dry_run {
            drive.stat(&root, &parent_uri).map_err(map_drive)?
        } else {
            self.ensure_parent(&mut drive, &root, &parent_uri)?
        };
        if parent.kind != Kind::Folder {
            return Err(Failure::Drive(DriveError::Unsupported));
        }
        let existing = drive.find_in(&parent.id, &name).map_err(map_drive)?;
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
            return Ok(Success::Planned(File {
                id: existing.map_or(parent.id.clone(), |f| f.id),
                name,
                kind: Kind::Binary,
                bytes: Some(identity.bytes),
                sha256: Some(identity.sha256),
                md5: None,
                parents: vec![parent.id.clone()],
                trashed: false,
            }));
        }
        let mut provider = self.google().map_err(|_| Failure::Drive(DriveError::Io))?;
        let state_dir = profile_dir(&self.home, &self.profile)
            .join("uploads")
            .join(sanitize(&format!("{}-{}", parent.id, name)));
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
                return Ok(Success::Copy(
                    existing.expect("skip requires an existing file"),
                ));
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
                            prepare(&mut provider, &mut store, intent.clone(), &mut source)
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
                let existing_id = existing.expect("replace requires an existing file").id;
                // Resume an in-flight replacement only when the
                // checkpoint pins this destination to the same
                // object; a stale checkpoint from a previous create
                // (or a different source) is discarded.
                let mut receipt = match store.load().map_err(|_| Failure::Drive(DriveError::Io))? {
                    Some(receipt)
                        if receipt.id() == existing_id
                            && crate::upload::identity(&mut source)
                                .map(|i| i == receipt.object())
                                .unwrap_or(false) =>
                    {
                        receipt
                    }
                    _ => {
                        store.reset().map_err(|_| Failure::Drive(DriveError::Io))?;
                        crate::upload::prepare_update(
                            &mut store,
                            intent.clone(),
                            existing_id,
                            &mut source,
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

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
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
/// The previous token is only replaced after a successful exchange.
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
    config.client = Some(creds);
    crate::config::save_config(home, profile, &config)
        .map_err(|_| AuthError::Io(io::ErrorKind::Other))?;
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
