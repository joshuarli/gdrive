//! Production backend: profiles, sign-in, root bindings and remote metadata.
//! File transfers are in `transfer`.

use crate::auth::{self, AuthError, ClientCreds, Token};
use crate::cli::{Action, Entry, Failure, Request, Success};
use crate::drive::{Drive, Error as DriveError, File, Kind, Root, SameNames};
use crate::http::{Http, TokenSource};
use crate::profile::{Paths, Profile, RootBinding, Store};
use crate::upload::google::Google;
use crate::uri::{DriveUri, encode_path};
use std::io;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

/// The only OAuth client ID accepted together with a loopback endpoint, so a
/// real credential can never be sent to a test server.
pub const LOOPBACK_CLIENT: &str = "loopback";

const NOT_SIGNED_IN: &str =
    "not signed in for this profile; run `gdrive login --client-json FILE` interactively";
const UNBOUND_ROOT: &str =
    "root alias is not bound in this profile; run `gdrive mb drive://ALIAS` first";

pub struct Live {
    paths: Paths,
    profile: String,
    loopback: Option<String>,
}

/// One signed-in command: its profile, both Drive clients and their state.
pub(crate) struct Connection {
    pub(crate) store: Store,
    pub(crate) profile: Profile,
    pub(crate) drive: Drive<Http>,
    pub(crate) google: Google<Http>,
    /// The last upload folder resolved, so a tree resolves each folder once.
    pub(crate) folder: Option<(DriveUri, File)>,
}

impl Live {
    pub fn new(paths: Paths, profile: String) -> Self {
        Self {
            paths,
            profile,
            loopback: None,
        }
    }

    /// Send every Google request to a test server on 127.0.0.1 instead.
    pub fn with_loopback(paths: Paths, profile: String, port: u16) -> Self {
        Self {
            paths,
            profile,
            loopback: Some(format!("http://127.0.0.1:{port}")),
        }
    }

    fn store(&self) -> Store {
        Store::new(&self.paths, &self.profile)
    }

    fn http(&self) -> io::Result<Http> {
        match &self.loopback {
            Some(base) => Http::with_base(base, Default::default()),
            None => Http::new(),
        }
    }

    fn token_url(&self) -> String {
        match &self.loopback {
            Some(base) => format!("{base}/token"),
            None => auth::TOKEN_URL.to_owned(),
        }
    }

    fn check_client(&self, client: &ClientCreds) -> Result<(), Failure> {
        if self.loopback.is_some() && client.client_id != LOOPBACK_CLIENT {
            return Err(Failure::Local(
                "a loopback endpoint accepts only the loopback test client",
            ));
        }
        Ok(())
    }

    fn connect(&self) -> Result<Connection, Failure> {
        let store = self.store();
        let profile = store
            .load()
            .map_err(profile_failure)?
            .ok_or(Failure::Auth(NOT_SIGNED_IN))?;
        self.check_client(&profile.client)?;
        let transport = || -> Result<Http, Failure> {
            let refresher = Refresher {
                store: store.clone(),
                http: self.http().map_err(client_failure)?,
                token_url: self.token_url(),
            };
            Ok(self
                .http()
                .map_err(client_failure)?
                .with_auth(Box::new(refresher)))
        };
        let drive = Drive::new(transport()?);
        let google = Google::with_origin(
            transport()?,
            store.name().to_owned(),
            self.loopback.as_deref().unwrap_or(crate::http::GOOGLE),
        );
        Ok(Connection {
            store,
            profile,
            drive,
            google,
            folder: None,
        })
    }

    /// Run the browser consent and commit its result to the profile.
    /// `open` receives the authorization URL.
    pub fn sign_in(
        &self,
        client_json: Option<&str>,
        open: &mut dyn FnMut(&str),
    ) -> Result<Profile, Failure> {
        let store = self.store();
        let client = match client_json {
            Some(text) => ClientCreds::from_client_json(text).map_err(auth_failure)?,
            None => {
                store
                    .load()
                    .map_err(profile_failure)?
                    .ok_or(Failure::Auth(
                        "no OAuth client saved for this profile; create a Desktop app client in \
                         Google Cloud with the Drive API enabled, then run \
                         `gdrive login --client-json FILE`",
                    ))?
                    .client
            }
        };
        self.check_client(&client)?;
        store.prepare().map_err(profile_failure)?;
        let (token, account) = self.consent(&client, open).map_err(auth_failure)?;
        store
            .update(|current| {
                let roots = match current {
                    Some(current) if current.account != account => {
                        return Err(LoginError::Auth(AuthError::AccountMismatch));
                    }
                    Some(current) => current.roots,
                    None => Vec::new(),
                };
                Ok(Profile {
                    account,
                    client,
                    token,
                    roots,
                })
            })
            .map_err(|error| match error {
                LoginError::Auth(error) => auth_failure(error),
                LoginError::Io(error) => profile_failure(error),
            })
    }

    fn consent(
        &self,
        client: &ClientCreds,
        open: &mut dyn FnMut(&str),
    ) -> Result<(Token, String), AuthError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let redirect_uri = format!("http://127.0.0.1:{}/", listener.local_addr()?.port());
        let (verifier, challenge) = auth::pkce_pair()?;
        let state = auth::state_token()?;
        open(&auth::authorization_url(
            &client.client_id,
            &redirect_uri,
            auth::SCOPE,
            &challenge,
            &state,
        ));
        let code = auth::wait_for_callback(&listener, &state, Duration::from_secs(300))?;
        auth::exchange_code(
            &mut self.http()?,
            &self.token_url(),
            client,
            &code,
            &redirect_uri,
            &verifier,
        )
    }
}

enum LoginError {
    Auth(AuthError),
    Io(io::Error),
}

impl From<io::Error> for LoginError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Yields the stored access token, refreshing it first when it has expired.
struct Refresher {
    store: Store,
    http: Http,
    token_url: String,
}

impl TokenSource for Refresher {
    /// `PermissionDenied` means only a new sign-in can help. Every other
    /// error is worth retrying.
    fn token(&mut self) -> io::Result<String> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let profile = self.store.load()?.ok_or_else(denied)?;
        if profile.token.is_fresh() {
            return Ok(profile.token.access);
        }
        let refreshed = auth::refresh_token(
            &mut self.http,
            &self.token_url,
            &profile.client,
            &profile.token,
        )
        .map_err(|error| match error {
            AuthError::Network => io::Error::other("token refresh did not complete"),
            _ => denied(),
        })?;
        // The network call runs without the lock. A login or refresh that
        // committed meanwhile is newer than this response and wins.
        let saved = self.store.update(|current| {
            let current = current.ok_or_else(denied)?;
            if current.token != profile.token {
                return Ok::<_, io::Error>(current);
            }
            Ok(Profile {
                token: refreshed,
                ..current
            })
        })?;
        Ok(saved.token.access)
    }
}

impl Live {
    pub fn execute(&mut self, request: &Request) -> Result<Success, Failure> {
        self.connect()?.execute(request)
    }

    pub fn login(&mut self, client_json: Option<PathBuf>) -> Result<Success, Failure> {
        let text = client_json
            .map(std::fs::read_to_string)
            .transpose()
            .map_err(|_| Failure::Local("cannot read the --client-json file"))?;
        let profile = self.sign_in(text.as_deref(), &mut open_browser)?;
        Ok(self.account(profile))
    }

    pub fn auth_status(&mut self) -> Result<Success, Failure> {
        let profile = self
            .store()
            .load()
            .map_err(profile_failure)?
            .ok_or(Failure::Auth(NOT_SIGNED_IN))?;
        Ok(self.account(profile))
    }

    pub fn make_root(&mut self, alias: String, dry_run: bool) -> Result<Success, Failure> {
        let mut connection = self.connect()?;
        if let Some(binding) = connection.profile.root(&alias) {
            let file = bound_folder(&mut connection.drive, &binding.folder_id)?;
            return Ok(unchanged(file, dry_run));
        }
        let existing = connection
            .drive
            .find_root_folder(&alias)
            .map_err(Failure::Drive)?;
        let (file, action) = match existing {
            Some(file) => (file, Action::Bind),
            None if dry_run => (File::planned_folder(&alias), Action::Create),
            None => {
                let _lock = connection
                    .store
                    .folder_lock("root", &alias)
                    .map_err(folder_lock_failure)?;
                // Another process may have created it while this one waited.
                let created = connection
                    .drive
                    .find_root_folder(&alias)
                    .map_err(Failure::Drive)?;
                match created {
                    Some(file) => (file, Action::Bind),
                    None => {
                        let id = connection
                            .google
                            .create_folder(&alias, "")
                            .map_err(upload_failure)?;
                        (bound_folder(&mut connection.drive, &id)?, Action::Create)
                    }
                }
            }
        };
        if !dry_run {
            let binding = RootBinding {
                alias,
                folder_id: file.id.clone(),
                name: file.name.clone(),
            };
            bind(&connection.store, &connection.profile.account, binding)?;
        }
        Ok(if dry_run {
            Success::Planned {
                action,
                file,
                create_folders: Vec::new(),
            }
        } else {
            Success::Done(action, file)
        })
    }

    /// Trash the folder before forgetting every alias bound to it, so an
    /// interrupted run can be repeated.
    pub fn trash_root(
        &mut self,
        alias: &str,
        recursive: bool,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let mut connection = self.connect()?;
        let id = connection
            .profile
            .root(alias)
            .ok_or(Failure::NotFound(
                "root alias is not bound in this profile; there is nothing to trash",
            ))?
            .folder_id
            .clone();
        let folder = connection.drive.stat_by_id(&id).map_err(Failure::Drive)?;
        if !recursive
            && !folder.trashed()
            && !connection
                .drive
                .children_of(&id)
                .map_err(Failure::Drive)?
                .is_empty()
        {
            return Err(Failure::Conflict(
                "the root folder is not empty; pass --recursive to trash it with its contents",
            ));
        }
        let result = if folder.trashed() {
            unchanged(folder, dry_run)
        } else {
            connection.trash(folder, dry_run)?
        };
        if !dry_run {
            change_roots(&connection.store, &connection.profile.account, |roots| {
                roots.retain(|root| root.folder_id != id);
                true
            })?;
        }
        Ok(result)
    }

    fn account(&self, profile: Profile) -> Success {
        Success::Account {
            profile: self.profile.clone(),
            account: profile.account,
            scope: profile.token.scope,
            roots: profile.roots.into_iter().map(|r| r.alias).collect(),
        }
    }
}

fn unchanged(file: File, dry_run: bool) -> Success {
    if dry_run {
        Success::Planned {
            action: Action::Skip,
            file,
            create_folders: Vec::new(),
        }
    } else {
        Success::Done(Action::Skip, file)
    }
}

fn bind(store: &Store, account: &str, binding: RootBinding) -> Result<(), Failure> {
    change_roots(store, account, |roots| {
        match roots.iter().find(|root| root.alias == binding.alias) {
            Some(bound) => bound.folder_id == binding.folder_id,
            None => {
                roots.push(binding);
                true
            }
        }
    })
}

/// Edit the root bindings of the same account's profile, unless `change`
/// finds they no longer allow it.
fn change_roots(
    store: &Store,
    account: &str,
    change: impl FnOnce(&mut Vec<RootBinding>) -> bool,
) -> Result<(), Failure> {
    enum RootsError {
        Changed,
        Io(io::Error),
    }
    impl From<io::Error> for RootsError {
        fn from(error: io::Error) -> Self {
            Self::Io(error)
        }
    }
    let result = store.update(|current| {
        let mut profile = current
            .filter(|profile| profile.account == account)
            .ok_or(RootsError::Changed)?;
        if !change(&mut profile.roots) {
            return Err(RootsError::Changed);
        }
        Ok(profile)
    });
    match result {
        Ok(_) => Ok(()),
        Err(RootsError::Changed) => Err(Failure::Conflict(
            "the profile or this alias changed while the command ran",
        )),
        Err(RootsError::Io(error)) => Err(profile_failure(error)),
    }
}

fn bound_folder(drive: &mut Drive<Http>, id: &str) -> Result<File, Failure> {
    let file = drive.stat_by_id(id).map_err(Failure::Drive)?;
    if file.kind != Kind::Folder || file.trashed() {
        return Err(Failure::Conflict(
            "the folder bound to this root alias is in the trash or is not a folder",
        ));
    }
    Ok(file)
}

/// Best effort: on a host without a browser the user opens the printed URL.
fn open_browser(url: &str) {
    use std::io::IsTerminal;
    if io::stderr().is_terminal() {
        eprintln!("Opening your browser to sign in. If it does not open, visit:\n{url}");
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

impl Connection {
    fn execute(&mut self, request: &Request) -> Result<Success, Failure> {
        use crate::Command;
        match &request.command {
            Command::List(uri) => self.list(uri, request.recursive),
            Command::Stat(uri) => {
                let root = self.root(uri)?;
                self.drive
                    .stat(&root, uri)
                    .map(Success::Stat)
                    .map_err(Failure::Drive)
            }
            Command::Trash(uri) => {
                let root = self.root(uri)?;
                let file = self.drive.stat(&root, uri).map_err(Failure::Drive)?;
                if file.kind == Kind::Folder && !request.recursive {
                    return Err(Failure::Local("this is a folder; pass --recursive"));
                }
                self.trash(file, request.dry_run)
            }
            Command::Upload(local, uri) if request.recursive => {
                self.upload_tree(local, uri, request.overwrite, request.dry_run)
            }
            Command::Sync(local, uri) => self.upload_tree(local, uri, true, request.dry_run),
            Command::Upload(local, uri) => {
                self.upload(local, uri, request.overwrite, request.dry_run)
            }
            Command::Download(uri, local) if request.recursive => {
                self.download_tree(uri, local, request.overwrite, request.dry_run)
            }
            Command::Download(uri, local) => {
                self.download(uri, local, request.overwrite, request.dry_run)
            }
        }
    }

    fn trash(&mut self, file: File, dry_run: bool) -> Result<Success, Failure> {
        if dry_run {
            return Ok(Success::Planned {
                action: Action::Trash,
                file,
                create_folders: Vec::new(),
            });
        }
        self.google
            .trash(&file.id)
            .map(|file| Success::Done(Action::Trash, file))
            .map_err(Failure::Drive)
    }

    pub(crate) fn root(&self, uri: &DriveUri) -> Result<Root, Failure> {
        let binding = self
            .profile
            .root(uri.root())
            .ok_or(Failure::NotFound(UNBOUND_ROOT))?;
        Root::new(binding.alias.clone(), binding.folder_id.clone()).map_err(Failure::Drive)
    }

    fn list(&mut self, uri: &DriveUri, recursive: bool) -> Result<Success, Failure> {
        let root = self.root(uri)?;
        let target = self.drive.stat(&root, uri).map_err(Failure::Drive)?;
        let direct = |file: File| Entry {
            path: encode_path(std::slice::from_ref(&file.name)),
            file,
        };
        if target.kind != Kind::Folder {
            return Ok(Success::List(vec![direct(target)]));
        }
        let entries = if recursive {
            self.drive
                .tree(&target.id, SameNames::Keep)
                .map_err(Failure::Drive)?
                .into_iter()
                .map(|node| Entry {
                    path: encode_path(&node.path),
                    file: node.file,
                })
                .collect()
        } else {
            self.drive
                .children_of(&target.id)
                .map_err(Failure::Drive)?
                .into_iter()
                .map(direct)
                .collect()
        };
        Ok(Success::List(entries))
    }
}

pub(crate) fn folder_lock_failure(_: io::Error) -> Failure {
    Failure::Local("cannot lock folder creation in the local state directory")
}

pub(crate) fn upload_failure(error: crate::upload::Error) -> Failure {
    use crate::upload::Error;
    match error {
        Error::Retryable => Failure::Drive(DriveError::Retryable),
        Error::ChangedSource => Failure::Local("the source changed during the upload; run it again"),
        Error::InvalidIntent | Error::InvalidReply => Failure::Drive(DriveError::Malformed),
        Error::Checkpoint => Failure::Local("cannot save the upload checkpoint"),
        Error::Io => Failure::Local("cannot read the source file"),
        Error::Unverified => Failure::Drive(DriveError::Unverifiable),
        Error::AuthorizationRequired => Failure::Drive(DriveError::Auth),
        Error::QuotaExceeded => Failure::Drive(DriveError::Quota),
        Error::Conflict => Failure::Conflict("the uploaded object was moved, renamed or replaced"),
    }
}

fn client_failure(_: io::Error) -> Failure {
    Failure::Local("cannot start the HTTPS client; check the system trust store")
}

fn profile_failure(error: io::Error) -> Failure {
    Failure::Local(match error.kind() {
        io::ErrorKind::PermissionDenied => {
            "profile files must be owned by you with modes 0700 and 0600"
        }
        io::ErrorKind::InvalidData => "the profile is malformed",
        io::ErrorKind::WouldBlock => "an upload is still running; retry after it finishes",
        _ => "cannot read or write the profile",
    })
}

fn auth_failure(error: AuthError) -> Failure {
    match error {
        AuthError::Io(_) => Failure::Local("local I/O failed during sign-in"),
        AuthError::Client => Failure::Local("--client-json is not a Google OAuth client document"),
        AuthError::Timeout => Failure::Auth("sign-in timed out waiting for the browser"),
        AuthError::Callback => {
            Failure::Auth("the browser returned an invalid sign-in response")
        }
        AuthError::Denied => Failure::Auth("sign-in was denied"),
        AuthError::Network => Failure::Drive(DriveError::Retryable),
        AuthError::Refused => Failure::Auth("Google refused the sign-in"),
        AuthError::Unidentified => {
            Failure::Auth("Google returned no verified account identity or refresh token")
        }
        AuthError::AccountMismatch => Failure::Conflict(
            "this profile belongs to another Google account; sign in with a different --profile",
        ),
    }
}
