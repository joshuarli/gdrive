//! Local configuration: OAuth client documents, named roots, and the
//! home directory layout. Secrets never enter logs or JSON output; the
//! client secret is kept in memory only after an explicit import.

use crate::auth::ClientCreds;
use crate::uri::valid_alias;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootBinding {
    pub alias: String,
    pub folder_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub client: Option<ClientCreds>,
    pub roots: Vec<RootBinding>,
}

impl Config {
    pub fn empty() -> Self {
        Self {
            client: None,
            roots: Vec::new(),
        }
    }

    pub fn root(&self, alias: &str) -> Option<&RootBinding> {
        self.roots.iter().find(|r| r.alias == alias)
    }
}

/// Configuration lives under the profile, never globally: each profile
/// (account) owns its client document and root bindings.
pub fn config_path(home: &Path, profile: &str) -> PathBuf {
    home.join(".gcsf")
        .join("profiles")
        .join(profile)
        .join("config.json")
}

pub fn load_config(home: &Path, profile: &str) -> io::Result<Config> {
    let path = config_path(home, profile);
    let Ok(bytes) = fs::read(&path) else {
        return Ok(Config::empty());
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed config"))?;
    let object = value
        .as_object()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed config"))?;
    let client = match object.get("client") {
        None => None,
        Some(Value::Null) => None,
        Some(node) => {
            let id = node
                .get("client_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad client_id"))?;
            Some(ClientCreds {
                client_id: id.to_owned(),
                client_secret: node
                    .get("client_secret")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                project_id: node
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        }
    };
    let mut roots = Vec::new();
    for entry in object
        .get("roots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let (Some(alias), Some(folder_id), Some(name)) = (
            entry.get("alias").and_then(Value::as_str),
            entry.get("folder_id").and_then(Value::as_str),
            entry.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        if valid_alias(alias) && !folder_id.is_empty() && !name.is_empty() {
            roots.push(RootBinding {
                alias: alias.to_owned(),
                folder_id: folder_id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
    Ok(Config { client, roots })
}

pub fn save_config(home: &Path, profile: &str, config: &Config) -> io::Result<()> {
    let path = config_path(home, profile);
    let Some(dir) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "config path has no parent",
        ));
    };
    let dir = dir.to_path_buf();
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let client = config.client.as_ref().map(|c| {
        serde_json::json!({
            "client_id": c.client_id,
            "client_secret": c.client_secret,
            "project_id": c.project_id,
        })
    });
    let value = serde_json::json!({
        "schema_version": 1,
        "client": client,
        "roots": config.roots.iter().map(|r| serde_json::json!({
            "alias": r.alias, "folder_id": r.folder_id, "name": r.name
        })).collect::<Vec<_>>(),
    });
    let bytes = serde_json::to_vec_pretty(&value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "cannot encode config"))?;
    let path = config_path(home, profile);
    // Unique temp name per process so concurrent invocations never
    // clobber each other's staging file; rename is atomic.
    let mut suffix = String::new();
    let mut rand = [0u8; 8];
    if getrandom::fill(&mut rand).is_ok() {
        suffix = rand.iter().map(|b| format!("{b:02x}")).collect();
    }
    let tmp = path.with_extension(format!("json.{}.{suffix}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &path)?;
    // Sync the directory so the rename itself survives a crash.
    if let Ok(dir_file) = std::fs::File::open(&dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

pub fn home_dir() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
}

use std::io::Write;
