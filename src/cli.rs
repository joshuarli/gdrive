use crate::Command;
use crate::drive::{Error as DriveError, File, Kind};
use crate::uri::{DriveUri, valid_alias};
use lexopt::prelude::*;
use serde_json::json;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

const HELP: &str = "\
gcsf — Google Drive transfer CLI (S3-shaped)\n\n\
Usage:\n  gcsf login --client-json FILE [--profile NAME]\n  \
gcsf auth status [--profile NAME]\n  \
gcsf mb drive://alias [--dryrun]\n  \
gcsf ls <drive://root/path>\n  gcsf stat <drive://root/path>\n  \
gcsf cp <local> <drive://root/path> [--dryrun] [--overwrite] [--recursive]\n  \
gcsf cp <drive://root/path> <local> [--dryrun] [--overwrite] [--recursive]\n  \
gcsf sync <local-dir> <drive://root/path> [--dryrun]\n\n\
Global: --profile NAME, --output json|text, --json, --help, --version\n\
Mounting is not supported. Interactive login is explicit; all other\n\
commands are noninteractive.\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Json,
    Text,
}

enum Entry {
    Help,
    Version,
    Operation(Command, Option<String>),
    Login {
        profile: Option<String>,
        client_json: Option<PathBuf>,
    },
    AuthStatus {
        profile: Option<String>,
    },
    MakeBucket {
        alias: String,
        profile: Option<String>,
        dry_run: bool,
    },
}

enum Operand {
    Remote(DriveUri),
    Local(PathBuf),
}

fn operand(text: String) -> Result<Operand, &'static str> {
    if text.starts_with("drive:") {
        return DriveUri::parse(&text)
            .map(Operand::Remote)
            .map_err(|_| "invalid drive:// operand; see --help and docs/cli-contract.md");
    }
    if text.is_empty() || text == "-" || text.contains("://") {
        return Err("expected a local path or drive:// URI; streaming is not supported");
    }
    Ok(Operand::Local(text.into()))
}

fn parse(
    mut parser: lexopt::Parser,
    mode: &mut Output,
    dry_run: &mut bool,
    overwrite: &mut bool,
    recursive: &mut bool,
) -> Result<Entry, &'static str> {
    let mut words = Vec::new();
    let mut output_seen = None;
    let mut profile = None;
    let mut client_json: Option<PathBuf> = None;
    let mut meta = None;
    let mut usage_error = None;
    while let Some(arg) = parser.next().map_err(|_| "invalid arguments")? {
        match arg {
            Long("json" | "output") => {
                let selected = if matches!(arg, Long("json")) {
                    Output::Json
                } else {
                    match parser
                        .value()
                        .map_err(|_| "missing --output mode")?
                        .to_str()
                    {
                        Some("json") => Output::Json,
                        Some("text") => Output::Text,
                        _ => return Err("expected --output json or --output text"),
                    }
                };
                if output_seen.is_some_and(|previous| previous != selected) {
                    return Err("conflicting output modes");
                }
                *mode = selected;
                output_seen = Some(selected);
            }
            Long("profile") => {
                let value = parser.value().map_err(|_| "missing --profile name")?;
                if profile.is_some() || !value.to_str().is_some_and(valid_alias) {
                    usage_error =
                        Some("expected one --profile name starting with an ASCII letter or digit");
                } else {
                    profile = value.into_string().ok();
                }
            }
            Long("dryrun") => *dry_run = true,
            Long("overwrite") => *overwrite = true,
            Long("recursive") | Short('r') => *recursive = true,
            Long("client-json") => {
                let value = parser.value().map_err(|_| "missing --client-json path")?;
                if client_json.is_some() {
                    usage_error = Some("expected one --client-json");
                } else {
                    client_json = Some(value.into());
                }
            }
            Long("help") | Short('h') => meta = Some(Entry::Help),
            Long("version") | Short('V') => meta = Some(Entry::Version),
            Value(value) => match value.into_string() {
                Ok(word) => words.push(word),
                Err(_) => usage_error = Some("operands must be UTF-8"),
            },
            _ => usage_error = Some("unsupported option; see --help"),
        }
    }
    if let Some(error) = usage_error {
        return Err(error);
    }
    if let Some(entry) = meta {
        return if !words.is_empty() || *dry_run || *overwrite || profile.is_some() {
            Err("use --help or --version on its own")
        } else {
            Ok(entry)
        };
    }

    if client_json.is_some() && !matches!(words.first().map(String::as_str), Some("login")) {
        return Err("--client-json is accepted only for login");
    }
    let mut words = words.into_iter();
    let name = words
        .next()
        .ok_or("expected login, auth, mb, cp, ls or stat; see --help")?;
    if name == "login" {
        if words.next().is_some() || *dry_run || *overwrite || *recursive {
            return Err("login takes only --client-json and --profile");
        }
        return Ok(Entry::Login {
            profile,
            client_json,
        });
    }
    if name == "auth" {
        let sub = words.next().ok_or("expected `auth status`")?;
        if sub != "status"
            || words.next().is_some()
            || *dry_run
            || *overwrite
            || client_json.is_some()
        {
            return Err("expected `auth status` only");
        }
        return Ok(Entry::AuthStatus { profile });
    }
    if name == "mb" {
        if *overwrite {
            return Err("--overwrite is accepted only for cp");
        }
        let value = words.next().ok_or("expected one drive://alias operand")?;
        let Operand::Remote(remote) = operand(value)? else {
            return Err("mb requires a drive://alias operand");
        };
        if words.next().is_some() {
            return Err("unexpected extra operand");
        }
        if !remote.path().is_empty() {
            return Err("mb takes a bare drive://alias, not a path");
        }
        return Ok(Entry::MakeBucket {
            alias: remote.root().to_owned(),
            profile,
            dry_run: *dry_run,
        });
    }
    if name != "cp" && name != "sync" && name != "ls" && (*dry_run || *overwrite || *recursive) {
        return Err("--dryrun, --overwrite and --recursive are accepted only for cp, sync and ls");
    }
    if name == "ls" && (*dry_run || *overwrite) {
        return Err("--dryrun and --overwrite are not accepted for ls");
    }
    if name == "sync" && (*overwrite || *recursive) {
        return Err("--overwrite and --recursive are not accepted for sync");
    }
    let command = match name.as_str() {
        "ls" | "stat" => {
            let value = words.next().ok_or("expected one drive:// operand")?;
            let Operand::Remote(remote) = operand(value)? else {
                return Err("expected one drive:// operand");
            };
            if name == "ls" {
                Command::List(remote)
            } else {
                Command::Stat(remote)
            }
        }
        "cp" => {
            let error = "cp requires one local path and one drive:// URI";
            let source = operand(words.next().ok_or(error)?)?;
            let target = operand(words.next().ok_or(error)?)?;
            match (source, target) {
                (Operand::Local(local), Operand::Remote(remote)) => Command::Upload(local, remote),
                (Operand::Remote(remote), Operand::Local(local)) if !remote.is_directory() => {
                    Command::Download(remote, local)
                }
                (Operand::Remote(_), Operand::Local(_)) => {
                    return Err("download requires an exact remote object");
                }
                _ => return Err(error),
            }
        }
        "sync" => {
            if *overwrite || *recursive {
                return Err("--overwrite and --recursive are not accepted for sync");
            }
            let error = "sync requires a local directory and a drive:// directory URI";
            let source = operand(words.next().ok_or(error)?)?;
            let target = operand(words.next().ok_or(error)?)?;
            match (source, target) {
                (Operand::Local(local), Operand::Remote(remote)) if remote.is_directory() => {
                    Command::Sync(local, remote)
                }
                _ => return Err(error),
            }
        }
        _ => return Err("unsupported command; expected login, auth, mb, cp, ls, stat or sync"),
    };
    if words.next().is_some() {
        return Err("unexpected extra operand");
    }
    Ok(Entry::Operation(command, profile))
}

#[derive(Clone)]
pub struct Request {
    pub command: Command,
    pub profile: Option<String>,
    pub dry_run: bool,
    pub overwrite: bool,
    pub recursive: bool,
}

impl Request {
    /// Leaf request for recursive walks: same flags, non-recursive.
    pub fn leaf(&self) -> Self {
        Self {
            command: self.command.clone(),
            profile: self.profile.clone(),
            dry_run: self.dry_run,
            overwrite: self.overwrite,
            recursive: false,
        }
    }
}

/// One entry in a recursive batch. `outcome` distinguishes a
/// verified transfer from a no-op (identical content already
/// present) and a dry-run plan.
#[derive(Debug, Clone)]
pub struct BatchEntry {
    pub file: File,
    pub outcome: &'static str,
}

#[derive(Debug)]
pub enum Success {
    List(Vec<File>),
    /// Identical content already present: no media was written.
    Skipped(File),
    /// A batch of files produced by a recursive walk. Each entry
    /// carries its own outcome so agents can tell what was
    /// uploaded, skipped, planned, or left incomplete.
    Batch(Vec<BatchEntry>),
    Stat(File),
    Copy(File),
    Planned {
        file: File,
        /// Intermediate folders that execution would create, in
        /// parent-first order. Empty when the parent already exists.
        create_folders: Vec<String>,
    },
    MakeBucket(File),
    Authenticated {
        account: Option<String>,
        scope: String,
    },
    Status {
        authenticated: bool,
        account: Option<String>,
        scope: Option<String>,
    },
}

#[derive(Debug)]
pub enum Failure {
    Unavailable,
    Drive(DriveError),
    /// Local/config/IO failure not attributable to Drive.
    Local(&'static str),
}

pub trait Backend {
    /// Select the profile for this invocation. `run` calls this
    /// whenever `--profile` was supplied, before dispatch.
    fn set_profile(&mut self, _profile: String) {}

    fn execute(&mut self, request: Request) -> Result<Success, Failure>;

    fn login(
        &mut self,
        profile: Option<String>,
        client_json: Option<PathBuf>,
    ) -> Result<Success, Failure> {
        let _ = (profile, client_json);
        Err(Failure::Unavailable)
    }

    fn auth_status(&mut self, profile: Option<String>) -> Result<Success, Failure> {
        let _ = profile;
        Err(Failure::Unavailable)
    }

    fn make_bucket(
        &mut self,
        alias: String,
        profile: Option<String>,
        dry_run: bool,
    ) -> Result<Success, Failure> {
        let _ = (alias, profile, dry_run);
        Err(Failure::Unavailable)
    }
}

pub struct Unavailable;

impl Backend for Unavailable {
    fn execute(&mut self, _: Request) -> Result<Success, Failure> {
        Err(Failure::Unavailable)
    }
}

fn failure(error: Failure) -> (u8, &'static str, &'static str, bool) {
    match error {
        Failure::Unavailable => (
            3,
            "backend_unavailable",
            "Drive backend not implemented; no plan or I/O performed",
            false,
        ),
        Failure::Drive(DriveError::Auth) => (4, "auth", "Drive authorization required", false),
        Failure::Drive(DriveError::Missing) => (5, "not_found", "Drive object not found", false),
        Failure::Drive(DriveError::Ambiguous(_) | DriveError::Scope) => (
            6,
            "conflict",
            "Drive target is ambiguous or outside its bound root",
            false,
        ),
        Failure::Drive(DriveError::Retryable) => (
            7,
            "retryable_transfer",
            "Drive request failed; retry is permitted",
            true,
        ),
        Failure::Drive(DriveError::Integrity | DriveError::Unverifiable) => {
            (8, "integrity", "Drive bytes cannot be verified", false)
        }
        Failure::Drive(_) => (9, "rejected", "Drive operation rejected", false),
        Failure::Local(message) => (9, "local", message, false),
    }
}

fn file_receipt(file: File) -> serde_json::Value {
    let kind = match file.kind {
        Kind::Folder => "folder",
        Kind::Binary => "binary",
        Kind::Unsupported => "unsupported",
    };
    json!({ "id": file.id, "name": file.name, "kind": kind, "bytes": file.bytes })
}

pub fn run(
    args: impl IntoIterator<Item = OsString>,
    stdout: impl Write,
    stderr: impl Write,
    terminal: bool,
    backend: &mut impl Backend,
) -> io::Result<u8> {
    let mut stdout = stdout;
    let mut stderr = stderr;
    let mut output = if terminal { Output::Text } else { Output::Json };
    let mut dry_run = false;
    let mut overwrite = false;
    let mut recursive = false;
    let entry = parse(
        lexopt::Parser::from_args(args),
        &mut output,
        &mut dry_run,
        &mut overwrite,
        &mut recursive,
    );
    let (operation, request, result) = match entry {
        Ok(Entry::Help) => {
            write!(stdout, "{HELP}")?;
            return Ok(0);
        }
        Ok(Entry::Version) => {
            writeln!(stdout, "gcsf {}", env!("CARGO_PKG_VERSION"))?;
            return Ok(0);
        }
        Ok(Entry::Operation(command, profile)) => {
            if let Some(profile) = &profile {
                backend.set_profile(profile.clone());
            }
            let operation = command.name();
            let summary = json!({
                "direction": command.direction(),
                "remote_operand": if command.remote().is_directory() { "directory" } else { "exact" },
                "dry_run": dry_run,
                "overwrite": overwrite
            });
            let result = backend
                .execute(Request {
                    command,
                    profile,
                    dry_run,
                    overwrite,
                    recursive,
                })
                .map_err(failure);
            (Some(operation), summary, result)
        }
        Ok(Entry::Login {
            profile,
            client_json,
        }) => {
            if let Some(profile) = &profile {
                backend.set_profile(profile.clone());
            }
            let result = backend.login(profile, client_json).map_err(failure);
            (Some("login"), serde_json::Value::Null, result)
        }
        Ok(Entry::AuthStatus { profile }) => {
            if let Some(profile) = &profile {
                backend.set_profile(profile.clone());
            }
            let result = backend.auth_status(profile).map_err(failure);
            (Some("auth"), serde_json::Value::Null, result)
        }
        Ok(Entry::MakeBucket {
            alias,
            profile,
            dry_run,
        }) => {
            if let Some(profile) = &profile {
                backend.set_profile(profile.clone());
            }
            let result = backend
                .make_bucket(alias, profile, dry_run)
                .map_err(failure);
            (Some("mb"), serde_json::Value::Null, result)
        }
        Err(message) => (
            None,
            serde_json::Value::Null,
            Err((2, "usage", message, false)),
        ),
    };
    match result {
        Ok(success) => {
            match output {
                Output::Json => {
                    let (outcome, result) = match success {
                        Success::List(files) => (
                            "verified",
                            serde_json::Value::Array(files.into_iter().map(file_receipt).collect()),
                        ),
                        Success::Batch(entries) => (
                            "verified",
                            serde_json::Value::Array(
                                entries
                                    .into_iter()
                                    .map(|entry| {
                                        let mut receipt = file_receipt(entry.file);
                                        receipt["outcome"] = json!(entry.outcome);
                                        receipt
                                    })
                                    .collect(),
                            ),
                        ),
                        Success::Stat(file) | Success::Copy(file) | Success::Skipped(file) => {
                            ("verified", file_receipt(file))
                        }
                        Success::Planned {
                            file,
                            create_folders,
                        } => (
                            "planned",
                            json!({ "file": file_receipt(file), "create_folders": create_folders }),
                        ),
                        Success::MakeBucket(file) => ("created", file_receipt(file)),
                        Success::Authenticated { account, scope } => (
                            "authenticated",
                            json!({ "account": account, "scope": scope }),
                        ),
                        Success::Status {
                            authenticated,
                            account,
                            scope,
                        } => (
                            "status",
                            json!({
                                "authenticated": authenticated,
                                "account": account,
                                "scope": scope,
                            }),
                        ),
                    };
                    serde_json::to_writer(
                        &mut stdout,
                        &json!({
                            "schema_version":1, "operation":operation, "outcome":outcome, "result":result,
                        }),
                    )?;
                    writeln!(stdout)?;
                }
                Output::Text => {
                    let files = match success {
                        Success::List(files) => files,
                        Success::Batch(entries) => entries.into_iter().map(|e| e.file).collect(),
                        Success::Stat(file)
                        | Success::Copy(file)
                        | Success::Skipped(file)
                        | Success::MakeBucket(file) => vec![file],
                        Success::Planned { file, .. } => vec![file],
                        Success::Authenticated { .. } | Success::Status { .. } => Vec::new(),
                    };
                    for file in files {
                        writeln!(stdout, "{}\t{}", file.id, file.name.escape_debug())?;
                    }
                }
            }
            Ok(0)
        }
        Err((code, category, message, retryable)) => {
            match output {
                Output::Json => {
                    serde_json::to_writer(
                        &mut stdout,
                        &json!({
                            "schema_version":1, "operation":operation, "outcome":"failed", "request":request,
                            "error":{ "category":category, "message":message, "retryable":retryable },
                        }),
                    )?;
                    writeln!(stdout)?;
                }
                Output::Text => writeln!(stderr, "gcsf: {message}")?,
            }
            Ok(code)
        }
    }
}
