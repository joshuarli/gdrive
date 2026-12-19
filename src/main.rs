#![forbid(unsafe_code)]

use gcsf::Command;
use gcsf::uri::{DriveUri, valid_alias};
use lexopt::prelude::*;
use serde_json::json;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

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
    Operation(Command),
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
    mode: &mut Output,
    dry_run: &mut bool,
    overwrite: &mut bool,
) -> Result<Entry, &'static str> {
    let mut parser = lexopt::Parser::from_env();
    let mut words = Vec::new();
    let mut output_seen = None;
    let mut profile_seen = false;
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
                if profile_seen || !value.to_str().is_some_and(valid_alias) {
                    usage_error =
                        Some("expected one --profile name starting with an ASCII letter or digit");
                }
                profile_seen = true;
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
        return if !words.is_empty() || *dry_run || *overwrite || profile_seen {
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
    Ok(Entry::Operation(command))
}

fn run(stdout: impl Write, mut output: Output) -> io::Result<u8> {
    let mut stdout = stdout;
    let mut dry_run = false;
    let mut overwrite = false;
    let result = parse(&mut output, &mut dry_run, &mut overwrite);
    let (code, category, message, command) = match result {
        Ok(Entry::Help) => {
            write!(stdout, "{HELP}")?;
            return Ok(0);
        }
        Ok(Entry::Version) => {
            writeln!(stdout, "gcsf {}", env!("CARGO_PKG_VERSION"))?;
            return Ok(0);
        }
        Ok(Entry::Operation(command)) => (
            3,
            "backend_unavailable",
            "Drive backend not implemented; no plan or I/O performed",
            Some(command),
        ),
        Err(message) => (2, "usage", message, None),
    };

    match output {
        Output::Json => {
            let operation = command.as_ref().map(Command::name);
            let request = command.as_ref().map(|cmd| json!({
                "direction": cmd.direction(),
                "remote_operand": if cmd.remote().is_directory() { "directory" } else { "exact" },
                "dry_run": dry_run,
                "overwrite": overwrite
            }));
            serde_json::to_writer(
                &mut stdout,
                &json!({
                    "schema_version": 1,
                    "operation": operation,
                    "outcome": "failed",
                    "request": request,
                    "error": { "category": category, "message": message, "retryable": false }
                }),
            )?;
            writeln!(stdout)?;
        }
        Output::Text => writeln!(io::stderr().lock(), "gcsf: {message}")?,
    }
    Ok(code)
}

fn main() -> ExitCode {
    let stdout = io::stdout();
    let mode = if stdout.is_terminal() {
        Output::Text
    } else {
        Output::Json
    };
    match run(stdout.lock(), mode) {
        Ok(code) => ExitCode::from(code),
        Err(_) => {
            let _ = writeln!(io::stderr().lock(), "gcsf: could not write output");
            ExitCode::FAILURE
        }
    }
}
