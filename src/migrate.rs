//! One-time import of a pre-rename `~/.gcsf/profiles/NAME` profile. Read-only
//! on the old tree. Remove this module once no host has that directory.

use crate::auth::Token;
use crate::private::{PrivateDir, invalid};
use crate::profile::{self, Profile, Store};
use crate::upload::{Checkpoint, disk::DiskCheckpoint};
use serde_json::Value;
use std::io;
use std::path::Path;

const CONFIG: &str = "config.json";
const TOKEN: &str = "token.json";
const MAX: usize = 1024 * 1024;

pub fn pending(legacy: &Path) -> io::Result<bool> {
    let Some(dir) = PrivateDir::open(legacy)? else {
        return Ok(false);
    };
    Ok(dir.read(CONFIG, MAX)?.is_some() && dir.read(TOKEN, MAX)?.is_some())
}

/// Copy unfinished upload checkpoints into `store` and return the profile. The
/// caller commits the profile last, so an interrupted import simply reruns.
pub fn import(legacy: &Path, store: &Store) -> io::Result<Option<Profile>> {
    let Some(dir) = PrivateDir::open(legacy)? else {
        return Ok(None);
    };
    let (Some(config), Some(token)) = (dir.read(CONFIG, MAX)?, dir.read(TOKEN, MAX)?) else {
        return Ok(None);
    };
    let config = decode(&config)?;
    let token = decode(&token)?;
    let profile = Profile {
        account: profile::text(&token["account"])?,
        client: profile::decode_client(&config["client"])?,
        token: Token {
            access: profile::text(&token["access"])?,
            refresh: profile::text(&token["refresh"])?,
            expires_at: profile::epoch(&token["expires_at"])?,
            scope: profile::text(&token["scope"])?,
        },
        roots: profile::decode_roots(&config["roots"])?,
    };
    import_checkpoints(&legacy.join("uploads"), store)?;
    Ok(Some(profile))
}

fn import_checkpoints(uploads: &Path, store: &Store) -> io::Result<()> {
    let entries = match std::fs::read_dir(uploads) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let old = DiskCheckpoint::open(&entry.path())?;
        let receipt = match old.load() {
            Ok(Some(receipt)) => receipt,
            Ok(None) => continue,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
            Err(e) => return Err(e),
        };
        if receipt.is_complete() || receipt.intent().scope != store.name() {
            continue;
        }
        let path = store.checkpoint(&receipt.intent().parent, &receipt.intent().name);
        DiskCheckpoint::open(&path)?.save(&receipt)?;
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> io::Result<Value> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("malformed pre-rename profile"))?;
    if value["schema_version"].as_u64() != Some(1) {
        return Err(invalid("unsupported pre-rename profile version"));
    }
    Ok(value)
}
