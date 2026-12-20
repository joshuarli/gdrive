use crate::Command;
use crate::drive::{Error as DriveError, File, Kind};
use crate::uri::{DriveUri, valid_alias};
use lexopt::prelude::*;
use serde_json::json;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

const HELP: &str = "\
gcsf — Google Drive transfer CLI (groundwork; no backend)\n\n\
Usage:\n  gcsf ls <drive://root/path>\n  gcsf stat <drive://root/path>\n  \
gcsf cp <local> <drive://root/path> [--dryrun] [--overwrite]\n  \
gcsf cp <drive://root/path> <local> [--dryrun] [--overwrite]\n\n\
Global: --profile NAME, --output json|text, --json, --help, --version\n\
No network, account access, local copies, or transfers are implemented.\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Json,
    Text,
}

enum Entry {
    Help,
    Version,
    Operation(Command, Option<String>),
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
) -> Result<Entry, &'static str> {
    let mut words = Vec::new();
    let mut output_seen = None;
    let mut profile = None;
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

    let mut words = words.into_iter();
    let name = words.next().ok_or("expected cp, ls or stat; see --help")?;
    if name != "cp" && (*dry_run || *overwrite) {
        return Err("--dryrun and --overwrite are accepted only for cp");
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
        _ => return Err("unsupported command; expected cp, ls or stat"),
    };
    if words.next().is_some() {
        return Err("unexpected extra operand");
    }
    Ok(Entry::Operation(command, profile))
}

pub struct Request {
    pub command: Command,
    pub profile: Option<String>,
    pub dry_run: bool,
    pub overwrite: bool,
}

pub enum Success {
    List(Vec<File>),
    Stat(File),
    Copy(File),
}

pub enum Failure {
    Unavailable,
    Drive(DriveError),
}

pub trait Backend {
    fn execute(&mut self, request: Request) -> Result<Success, Failure>;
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
    let entry = parse(
        lexopt::Parser::from_args(args),
        &mut output,
        &mut dry_run,
        &mut overwrite,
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
                })
                .map_err(failure);
            (Some(operation), summary, result)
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
                    let result = match success {
                        Success::List(files) => {
                            serde_json::Value::Array(files.into_iter().map(file_receipt).collect())
                        }
                        Success::Stat(file) | Success::Copy(file) => file_receipt(file),
                    };
                    serde_json::to_writer(
                        &mut stdout,
                        &json!({
                            "schema_version":1, "operation":operation, "outcome":"verified", "result":result,
                        }),
                    )?;
                    writeln!(stdout)?;
                }
                Output::Text => {
                    let files = match success {
                        Success::List(files) => files,
                        Success::Stat(file) | Success::Copy(file) => vec![file],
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
