#![forbid(unsafe_code)]

pub mod auth;
pub mod backend;
pub mod cli;
pub mod copy;
pub mod drive;
pub mod http;
mod migrate;
mod private;
pub mod profile;
pub mod publish;
mod transfer;
pub mod upload;
pub mod uri;

use std::path::PathBuf;
use uri::DriveUri;

#[derive(Clone)]
pub enum Command {
    List(DriveUri),
    Stat(DriveUri),
    Upload(PathBuf, DriveUri),
    Download(DriveUri, PathBuf),
    /// Nondeleting local-to-Drive tree sync: every local file ends
    /// present with matching content; remote-only entries are kept.
    Sync(PathBuf, DriveUri),
    /// Move to Drive's trash. Nothing is deleted permanently.
    Trash(DriveUri),
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Self::List(_) => "ls",
            Self::Stat(_) => "stat",
            Self::Upload(..) | Self::Download(..) => "cp",
            Self::Sync(..) => "sync",
            Self::Trash(_) => "rm",
        }
    }

    pub fn direction(&self) -> Option<&'static str> {
        match self {
            Self::Upload(..) => Some("upload"),
            Self::Download(..) => Some("download"),
            Self::Sync(..) => Some("sync"),
            _ => None,
        }
    }

    pub fn remote(&self) -> &DriveUri {
        match self {
            Self::List(remote)
            | Self::Stat(remote)
            | Self::Trash(remote)
            | Self::Upload(_, remote)
            | Self::Download(remote, _)
            | Self::Sync(_, remote) => remote,
        }
    }
}
