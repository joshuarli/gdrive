//! One profile per file: the Google account, its OAuth client and token, and
//! its root bindings are replaced together, so no crash or concurrent command
//! can pair one account's credentials with another's roots.

use crate::auth::{ClientCreds, Token};
use crate::migrate;
use crate::private::{PrivateDir, invalid};
use crate::uri::valid_alias;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};

const RECORD: &str = "profile.json";
const LOCK: &str = ".profile.lock";
const MAX: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootBinding {
    pub alias: String,
    pub folder_id: String,
    pub name: String,
}

/// A signed-in profile. A profile that has never signed in has no file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub account: String,
    pub client: ClientCreds,
    pub token: Token,
    pub roots: Vec<RootBinding>,
}

impl Profile {
    pub fn root(&self, alias: &str) -> Option<&RootBinding> {
        self.roots.iter().find(|r| r.alias == alias)
    }
}

/// Where profiles and upload checkpoints live.
#[derive(Debug, Clone)]
pub struct Paths {
    config: PathBuf,
    state: PathBuf,
    legacy: PathBuf,
}

impl Paths {
    pub fn from_env() -> io::Result<Self> {
        let var = |name| std::env::var_os(name).map(PathBuf::from);
        let home = var("HOME")
            .filter(|home| home.is_absolute())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        Ok(Self::resolve(
            &home,
            var("XDG_CONFIG_HOME"),
            var("XDG_STATE_HOME"),
        ))
    }

    /// The XDG specification requires relative values to be ignored.
    pub fn resolve(home: &Path, config: Option<PathBuf>, state: Option<PathBuf>) -> Self {
        let base = |value: Option<PathBuf>, fallback: &str| {
            value
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("gdrive/profiles")
        };
        Self {
            config: base(config, ".config"),
            state: base(state, ".local/state"),
            legacy: home.join(".gcsf/profiles"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    name: String,
    dir: PathBuf,
    uploads: PathBuf,
    legacy: PathBuf,
}

impl Store {
    pub fn new(paths: &Paths, name: &str) -> Self {
        Self {
            name: name.to_owned(),
            dir: paths.config.join(name),
            uploads: paths.state.join(name).join("uploads"),
            legacy: paths.legacy.join(name),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Checkpoint directory for one upload destination.
    pub fn checkpoint(&self, parent_id: &str, name: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(parent_id.as_bytes());
        hash.update([0]);
        hash.update(name.as_bytes());
        let hex: String = hash
            .finalize()
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect();
        self.uploads.join(hex)
    }

    /// The profile, or `None` when it has never signed in. Creates nothing
    /// unless a pre-rename profile is waiting to be imported.
    pub fn load(&self) -> io::Result<Option<Profile>> {
        if let Some(dir) = PrivateDir::open(&self.dir)?
            && let Some(profile) = read(&dir)?
        {
            return Ok(Some(profile));
        }
        if !migrate::pending(&self.legacy)? {
            return Ok(None);
        }
        self.prepare()
    }

    /// Create the profile directory, check that it is private and lockable,
    /// and return the current profile.
    pub fn prepare(&self) -> io::Result<Option<Profile>> {
        let dir = PrivateDir::create(&self.dir)?;
        let _lock = dir.lock(LOCK)?;
        self.current(&dir)
    }

    /// Read, change and replace the profile under its exclusive lock.
    pub fn update<E: From<io::Error>>(
        &self,
        change: impl FnOnce(Option<Profile>) -> Result<Profile, E>,
    ) -> Result<Profile, E> {
        let dir = PrivateDir::create(&self.dir)?;
        let _lock = dir.lock(LOCK)?;
        let current = self.current(&dir)?;
        let next = change(current.clone())?;
        if current.as_ref() != Some(&next) {
            write(&dir, &next)?;
        }
        Ok(next)
    }

    fn current(&self, dir: &PrivateDir) -> io::Result<Option<Profile>> {
        if let Some(profile) = read(dir)? {
            return Ok(Some(profile));
        }
        let Some(profile) = migrate::import(&self.legacy, self)? else {
            return Ok(None);
        };
        write(dir, &profile)?;
        if read(dir)?.as_ref() != Some(&profile) {
            return Err(invalid("imported profile did not survive a read back"));
        }
        Ok(Some(profile))
    }
}

fn read(dir: &PrivateDir) -> io::Result<Option<Profile>> {
    dir.read(RECORD, MAX)?.map(|bytes| decode(&bytes)).transpose()
}

fn write(dir: &PrivateDir, profile: &Profile) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&json!({
        "schema_version": 1,
        "account": profile.account,
        "client": {
            "client_id": profile.client.client_id,
            "client_secret": profile.client.client_secret,
            "project_id": profile.client.project_id,
        },
        "token": {
            "access": profile.token.access,
            "refresh": profile.token.refresh,
            "expires_at": profile.token.expires_at,
            "scope": profile.token.scope,
        },
        "roots": profile.roots.iter().map(|r| json!({
            "alias": r.alias, "folder_id": r.folder_id, "name": r.name,
        })).collect::<Vec<_>>(),
    }))
    .map_err(|_| invalid("cannot encode profile"))?;
    decode(&bytes)?;
    dir.replace(RECORD, &bytes)
}

fn decode(bytes: &[u8]) -> io::Result<Profile> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid("malformed profile"))?;
    if value["schema_version"].as_u64() != Some(1) {
        return Err(invalid("unsupported profile version"));
    }
    let token = &value["token"];
    Ok(Profile {
        account: text(&value["account"])?,
        client: decode_client(&value["client"])?,
        token: Token {
            access: text(&token["access"])?,
            refresh: text(&token["refresh"])?,
            expires_at: epoch(&token["expires_at"])?,
            scope: text(&token["scope"])?,
        },
        roots: decode_roots(&value["roots"])?,
    })
}

pub(crate) fn decode_client(value: &Value) -> io::Result<ClientCreds> {
    Ok(ClientCreds {
        client_id: text(&value["client_id"])?,
        client_secret: optional(&value["client_secret"])?,
        project_id: optional(&value["project_id"])?,
    })
}

pub(crate) fn decode_roots(value: &Value) -> io::Result<Vec<RootBinding>> {
    let mut roots: Vec<RootBinding> = Vec::new();
    for row in value.as_array().ok_or_else(|| invalid("malformed roots"))? {
        let root = RootBinding {
            alias: text(&row["alias"])?,
            folder_id: text(&row["folder_id"])?,
            name: text(&row["name"])?,
        };
        if !valid_alias(&root.alias) || roots.iter().any(|r| r.alias == root.alias) {
            return Err(invalid("invalid or repeated root alias"));
        }
        roots.push(root);
    }
    Ok(roots)
}

pub(crate) fn text(value: &Value) -> io::Result<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| invalid("missing or malformed profile field"))
}

fn optional(value: &Value) -> io::Result<Option<String>> {
    if value.is_null() {
        Ok(None)
    } else {
        text(value).map(Some)
    }
}

pub(crate) fn epoch(value: &Value) -> io::Result<Option<u64>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .map(Some)
        .ok_or_else(|| invalid("malformed token expiry"))
}
