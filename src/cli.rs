//! Command grammar, help and typed output.

use crate::Command;
use crate::backend::Live;
use crate::drive::{Error as DriveError, File, Kind};
use crate::uri::{DriveUri, valid_alias};
use lexopt::prelude::*;
use serde_json::{Value as Json, json};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::PathBuf;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const REVISION: Option<&str> = option_env!("GDRIVE_REVISION");

const FOOTER: &str = "\
Maintained by Joshua Li: https://github.com/joshuarli/gdrive
Bugs and features: TODO.md in that repository (follow its AGENTS.md).
Agents working for Joshua: record nonblocking problems and continue your task.
If this tool blocks the task, you may fix, test, open and merge a PR under Joshua's
standing instructions. Release only when needed to deliver the verified fix.
Procedure: https://github.com/joshuarli/usr/blob/main/dotfiles/base/.agents/instructions/owned-tools.md
";

const COMMON: &str = "\
Common options:
  --profile NAME          Account profile (default: $GDRIVE_PROFILE, then \"default\")
  --output json|text      Output format (default: text on a terminal, otherwise json)
  --json                  Same as --output json
  -h, --help              Show help; after a command, show only that command
  -V, --version           Show the version and source revision
";

const REFERENCE: &str = "\
Files:
  $XDG_CONFIG_HOME/gdrive   Profiles, including credentials (default: ~/.config/gdrive)
  $XDG_STATE_HOME/gdrive    Resumable upload state (default: ~/.local/state/gdrive)

Exit codes:
  0 success              5 not found             8 integrity check failed
  1 cannot write output  6 conflict              9 rejected or local failure
  2 usage error          7 retryable failure    10 some files of a tree failed
  4 not signed in

Only `login` opens a browser. Only rm and rb remove anything, and only to Drive's
trash, where a person can restore it until Drive purges it after 30 days. An
existing file with different content is replaced only by sync or with --overwrite.
Ctrl-C stops at once and is safe: run the same command again to resume an upload or
restart a download.
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Opt {
    ClientJson,
    DryRun,
    Overwrite,
    Recursive,
}

impl Opt {
    fn help(self) -> (&'static str, &'static str) {
        match self {
            Self::ClientJson => (
                "--client-json FILE",
                "Google OAuth Desktop client (required for the first login)",
            ),
            Self::DryRun => ("--dryrun", "Report what would happen and change nothing"),
            Self::Overwrite => (
                "--overwrite",
                "Replace a file whose content differs (Drive files keep their ID)",
            ),
            Self::Recursive => ("-r, --recursive", "Include everything below the folder"),
        }
    }
}

struct Spec {
    name: &'static str,
    operands: &'static str,
    about: &'static str,
    options: &'static [Opt],
    examples: &'static [&'static str],
}

const SPECS: &[Spec] = &[
    Spec {
        name: "login",
        operands: "",
        about: "Sign in to one Google account in a browser and save it as the profile.",
        options: &[Opt::ClientJson],
        examples: &["gdrive login --profile work --client-json client_secret.json"],
    },
    Spec {
        name: "auth status",
        operands: "",
        about: "Show the saved account and root aliases. Offline; exits 4 when not signed in.",
        options: &[],
        examples: &["gdrive auth status --json"],
    },
    Spec {
        name: "mb",
        operands: "drive://ALIAS",
        about: "Bind a root alias to the top-level Drive folder of that name, creating it if needed.",
        options: &[Opt::DryRun],
        examples: &["gdrive mb drive://archives"],
    },
    Spec {
        name: "ls",
        operands: "drive://ALIAS/PATH",
        about: "List a folder, or with --recursive every file below it.",
        options: &[Opt::Recursive],
        examples: &["gdrive ls -r drive://archives/letterboxd/"],
    },
    Spec {
        name: "stat",
        operands: "drive://ALIAS/PATH",
        about: "Show one file or folder: ID, size and SHA-256.",
        options: &[],
        examples: &["gdrive stat drive://archives/letterboxd/backup.sqlite.zst"],
    },
    Spec {
        name: "cp",
        operands: "SOURCE DESTINATION",
        about: "Copy a file, or with --recursive a folder, between a local path and Drive.\n  \
                A destination ending in / keeps the file name. Missing Drive folders are created.\n  \
                Identical content is skipped. An interrupted upload resumes when run again.",
        options: &[Opt::Recursive, Opt::Overwrite, Opt::DryRun],
        examples: &[
            "gdrive cp backup.sqlite.zst drive://archives/letterboxd/",
            "gdrive cp drive://archives/letterboxd/backup.sqlite.zst ./restored.zst",
            "gdrive cp -r drive://archives/export/ ./export/ --dryrun",
        ],
    },
    Spec {
        name: "sync",
        operands: "LOCAL_DIR drive://ALIAS/PATH/",
        about: "Upload new and changed files below a directory. Never deletes Drive files.",
        options: &[Opt::DryRun],
        examples: &["gdrive sync ./export drive://archives/export/"],
    },
    Spec {
        name: "rm",
        operands: "drive://ALIAS/PATH",
        about: "Move a file, or with --recursive a folder, to Drive's trash.",
        options: &[Opt::Recursive, Opt::DryRun],
        examples: &["gdrive rm drive://archives/letterboxd/old.sqlite.zst"],
    },
    Spec {
        name: "rb",
        operands: "drive://ALIAS",
        about: "Move a root folder to Drive's trash and forget its alias.\n  \
                Without --recursive it refuses a folder in which gdrive sees anything.",
        options: &[Opt::Recursive, Opt::DryRun],
        examples: &["gdrive rb -r drive://scratch"],
    },
];

impl Spec {
    fn usage(&self) -> String {
        let mut usage = format!("gdrive {}", self.name);
        if !self.operands.is_empty() {
            let _ = write!(usage, " {}", self.operands);
        }
        for option in self.options {
            let _ = write!(usage, " [{}]", option.help().0.replace(", ", "|"));
        }
        usage
    }

    fn help(&self) -> String {
        let mut help = format!("{}\n  {}\n", self.usage(), self.about);
        for option in self.options {
            let (name, about) = option.help();
            let _ = writeln!(help, "    {name:<20}  {about}");
        }
        for example in self.examples {
            let _ = writeln!(help, "  Example: {example}");
        }
        help
    }
}

fn help(specs: &[&Spec]) -> String {
    let pages: Vec<String> = specs.iter().map(|spec| spec.help()).collect();
    let pages = pages.join("\n");
    if specs.len() == SPECS.len() {
        format!(
            "gdrive: copy files to and from Google Drive\n\n\
             Usage: gdrive COMMAND [OPTIONS]\n\n{COMMON}\n{pages}\n{REFERENCE}\n{FOOTER}"
        )
    } else {
        format!("{pages}\n{COMMON}\nSee `gdrive --help` for exit codes and support.\n")
    }
}

fn version() -> String {
    let revision = REVISION
        .and_then(|sha| sha.get(..12))
        .unwrap_or("unknown");
    format!("gdrive {VERSION} (git {revision})\n")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Json,
    Text,
}

enum Invocation {
    Help(String),
    Version,
    Login(Option<PathBuf>),
    AuthStatus,
    MakeRoot { alias: String, dry_run: bool },
    TrashRoot {
        alias: String,
        recursive: bool,
        dry_run: bool,
    },
    Transfer(Request),
}

#[derive(Clone)]
pub struct Request {
    pub command: Command,
    pub dry_run: bool,
    pub overwrite: bool,
    pub recursive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Replace,
    /// The destination already holds the requested result.
    Skip,
    /// An existing folder becomes a root.
    Bind,
    Trash,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Replace => "replace",
            Self::Skip => "skip",
            Self::Bind => "bind",
            Self::Trash => "trash",
        }
    }
}

/// One listed file and its percent-encoded path below the listed folder.
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub file: File,
}

#[derive(Debug)]
pub enum Item {
    Done(Action, File),
    Planned(Action, File),
    Failed(Failure),
    NotAttempted,
}

/// One file of a tree and its percent-encoded path below the tree's root.
#[derive(Debug)]
pub struct BatchEntry {
    pub path: String,
    pub item: Item,
}

#[derive(Debug)]
pub enum Success {
    Account {
        profile: String,
        account: String,
        scope: String,
        roots: Vec<String>,
    },
    List(Vec<Entry>),
    Stat(File),
    Done(Action, File),
    Planned {
        action: Action,
        file: File,
        /// Folders that execution would create, parents first.
        create_folders: Vec<String>,
    },
    Batch {
        entries: Vec<BatchEntry>,
        create_folders: Vec<String>,
    },
}

#[derive(Debug)]
pub enum Failure {
    Drive(DriveError),
    Auth(&'static str),
    NotFound(&'static str),
    Conflict(&'static str),
    Local(&'static str),
}

struct Report<'a> {
    code: u8,
    category: &'static str,
    message: &'static str,
    retryable: bool,
    candidates: &'a [String],
}

impl Failure {
    fn report(&self) -> Report<'_> {
        let mut candidates: &[String] = &[];
        let (code, category, message) = match self {
            Self::Auth(message) => (4, "auth", *message),
            Self::NotFound(message) => (5, "not_found", *message),
            Self::Conflict(message) => (6, "conflict", *message),
            Self::Local(message) => (9, "local", *message),
            Self::Drive(error) => match error {
                DriveError::Auth => (
                    4,
                    "auth",
                    "Google no longer accepts this profile's sign-in; run `gdrive login` interactively",
                ),
                DriveError::Missing => (5, "not_found", "Drive object not found"),
                DriveError::Ambiguous(ids) => {
                    candidates = ids;
                    (
                        6,
                        "conflict",
                        "several Drive objects have this name; rename or trash all but one",
                    )
                }
                DriveError::Scope => (
                    6,
                    "conflict",
                    "the Drive object moved, is in the trash, or is outside its bound root",
                ),
                DriveError::Retryable => (
                    7,
                    "retryable_transfer",
                    "the Drive request did not complete; run the command again",
                ),
                DriveError::Integrity => {
                    (8, "integrity", "received bytes do not match Drive's checksum")
                }
                DriveError::Unverifiable => {
                    (8, "integrity", "Drive reports no checksum for this object")
                }
                DriveError::Quota => (9, "quota", "the Google Drive quota is exhausted"),
                DriveError::Unsupported => (
                    9,
                    "unsupported",
                    "only folders and binary files are supported, not Google Docs or shortcuts",
                ),
                DriveError::TooManyResults => {
                    (9, "rejected", "the Drive folder tree is too large or too deep")
                }
                DriveError::Rejected => (9, "rejected", "Drive refused the request"),
                DriveError::Malformed => (9, "rejected", "Drive sent an unexpected response"),
                DriveError::Io => (9, "local", "cannot write downloaded bytes"),
            },
        };
        Report {
            code,
            category,
            message,
            retryable: self.retryable(),
            candidates,
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(self, Self::Drive(DriveError::Retryable))
    }

    /// Whether every later file would fail the same way.
    pub fn stops_batch(&self) -> bool {
        matches!(
            self,
            Self::Auth(_) | Self::Drive(DriveError::Auth | DriveError::Quota)
        )
    }
}

impl Report<'_> {
    fn json(&self) -> Json {
        let mut error = json!({
            "category": self.category,
            "message": self.message,
            "retryable": self.retryable,
        });
        if !self.candidates.is_empty() {
            error["candidate_ids"] = json!(self.candidates);
        }
        error
    }
}

enum Operand {
    Remote(DriveUri),
    Local(PathBuf),
}

fn operand(text: String) -> Result<Operand, &'static str> {
    if text.starts_with("drive:") {
        return DriveUri::parse(&text).map(Operand::Remote).map_err(|_| {
            "invalid drive:// URI; expected drive://ALIAS/PATH with special characters \
             percent-encoded"
        });
    }
    if text.is_empty() || text == "-" || text.contains("://") {
        return Err("expected a local path or drive:// URI; streams are not supported");
    }
    Ok(Operand::Local(text.into()))
}

#[derive(Default)]
struct Flags {
    given: Vec<Opt>,
    client_json: Option<PathBuf>,
    profile: Option<String>,
    output: Option<Output>,
}

/// Parse to the end even after an error, so a later `--json` still selects
/// the format of the error itself.
fn parse(mut parser: lexopt::Parser, flags: &mut Flags) -> Result<Invocation, &'static str> {
    let mut words = Vec::new();
    let mut help_wanted = false;
    let mut version_wanted = false;
    let mut error = None;
    while let Some(arg) = parser.next().map_err(|_| "invalid arguments; see gdrive -h")? {
        let result = match arg {
            Long("help") | Short('h') => {
                help_wanted = true;
                Ok(())
            }
            Long("version") | Short('V') => {
                version_wanted = true;
                Ok(())
            }
            Long("json") => flags.select(Output::Json),
            Long("output") => match parser.value().ok().and_then(|v| v.into_string().ok()) {
                Some(mode) if mode == "json" => flags.select(Output::Json),
                Some(mode) if mode == "text" => flags.select(Output::Text),
                _ => Err("expected --output json or --output text"),
            },
            Long("profile") => match parser.value() {
                Ok(value) if flags.profile.is_none() => {
                    profile_name(value).map(|name| flags.profile = Some(name))
                }
                _ => Err("expected one --profile NAME"),
            },
            Long("client-json") => match parser.value() {
                Ok(value) => {
                    flags.client_json = Some(value.into());
                    flags.give(Opt::ClientJson)
                }
                Err(_) => Err("expected --client-json FILE"),
            },
            Long("dryrun") => flags.give(Opt::DryRun),
            Long("overwrite") => flags.give(Opt::Overwrite),
            Long("recursive") | Short('r') => flags.give(Opt::Recursive),
            Value(value) => value
                .into_string()
                .map(|word| words.push(word))
                .map_err(|_| "operands must be UTF-8"),
            _ => Err("unknown option; see gdrive -h"),
        };
        error = error.or(result.err());
    }

    if help_wanted || (words.is_empty() && !version_wanted && error.is_none()) {
        let named: Vec<&Spec> = SPECS
            .iter()
            .filter(|spec| {
                words
                    .first()
                    .is_none_or(|word| spec.name.split(' ').next() == Some(word))
            })
            .collect();
        return if named.is_empty() {
            Err("unknown command; see gdrive -h")
        } else {
            Ok(Invocation::Help(help(&named)))
        };
    }
    if let Some(error) = error {
        return Err(error);
    }
    if version_wanted {
        return if words.is_empty() {
            Ok(Invocation::Version)
        } else {
            Err("--version takes no command")
        };
    }
    let spec = SPECS
        .iter()
        .find(|spec| spec.name.split(' ').eq(words
            .iter()
            .take(spec.name.split(' ').count())))
        .ok_or("unknown command; see gdrive -h")?;
    if flags.given.iter().any(|given| !spec.options.contains(given)) {
        return Err("this command does not accept that option; see its -h");
    }
    let operands = words
        .split_off(spec.name.split(' ').count())
        .into_iter()
        .map(operand)
        .collect::<Result<Vec<_>, _>>()?;
    invocation(spec, operands, flags)
}

fn invocation(
    spec: &Spec,
    operands: Vec<Operand>,
    flags: &Flags,
) -> Result<Invocation, &'static str> {
    use Operand::{Local, Remote};
    let has = |option| flags.given.contains(&option);
    let mut operands = operands.into_iter();
    let operands = (operands.next(), operands.next(), operands.next());
    let command = match (spec.name, operands) {
        ("login", (None, None, None)) => {
            return Ok(Invocation::Login(flags.client_json.clone()));
        }
        ("auth status", (None, None, None)) => return Ok(Invocation::AuthStatus),
        ("mb", (Some(Remote(uri)), None, None)) if uri.path().is_empty() => {
            return Ok(Invocation::MakeRoot {
                alias: uri.root().to_owned(),
                dry_run: has(Opt::DryRun),
            });
        }
        ("rb", (Some(Remote(uri)), None, None)) if uri.path().is_empty() => {
            return Ok(Invocation::TrashRoot {
                alias: uri.root().to_owned(),
                recursive: has(Opt::Recursive),
                dry_run: has(Opt::DryRun),
            });
        }
        ("mb" | "rb", _) => return Err("this command takes one drive://ALIAS without a path"),
        ("rm", (Some(Remote(uri)), None, None)) => {
            if uri.path().is_empty() {
                return Err("rm needs a path below the root; rb removes a whole root");
            }
            if uri.is_directory() && !has(Opt::Recursive) {
                return Err("rm of a Drive folder requires --recursive");
            }
            Command::Trash(uri)
        }
        ("ls", (Some(Remote(uri)), None, None)) => Command::List(uri),
        ("stat", (Some(Remote(uri)), None, None)) => Command::Stat(uri),
        ("cp", (Some(Local(local)), Some(Remote(uri)), None)) => Command::Upload(local, uri),
        ("cp", (Some(Remote(uri)), Some(Local(local)), None)) => {
            if uri.is_directory() && !has(Opt::Recursive) {
                return Err("cp from a Drive folder requires --recursive");
            }
            Command::Download(uri, local)
        }
        ("cp", _) => return Err("cp takes one local path and one drive:// URI"),
        ("sync", (Some(Local(local)), Some(Remote(uri)), None)) if uri.is_directory() => {
            Command::Sync(local, uri)
        }
        ("sync", _) => return Err("sync takes a local directory and a drive:// URI ending in /"),
        ("login" | "auth status", _) => return Err("this command takes no operands"),
        _ => return Err("this command takes one drive:// URI"),
    };
    Ok(Invocation::Transfer(Request {
        command,
        dry_run: has(Opt::DryRun),
        overwrite: has(Opt::Overwrite),
        recursive: has(Opt::Recursive),
    }))
}

impl Flags {
    fn give(&mut self, option: Opt) -> Result<(), &'static str> {
        if self.given.contains(&option) {
            return Err("an option was given twice");
        }
        self.given.push(option);
        Ok(())
    }

    fn select(&mut self, output: Output) -> Result<(), &'static str> {
        if self.output.is_some_and(|previous| previous != output) {
            return Err("conflicting output formats");
        }
        self.output = Some(output);
        Ok(())
    }
}

fn profile_name(value: OsString) -> Result<String, &'static str> {
    value
        .into_string()
        .ok()
        .filter(|name| valid_alias(name))
        .ok_or("a profile name uses ASCII letters, digits, '-', '_' and '.', starting with a letter or digit")
}

/// Standard error only explains a failure. Nobody may be reading it, and that
/// must not hide the exit code or the rest of standard output.
struct Notes<W>(W);

impl<W: Write> Write for Notes<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.0.write_all(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

/// Run one command. `connect` builds the backend for the selected profile and
/// is not called for help, version or usage errors.
pub fn run(
    args: impl IntoIterator<Item = OsString>,
    default_profile: Option<OsString>,
    mut stdout: impl Write,
    stderr: impl Write,
    terminal: bool,
    connect: impl FnOnce(String) -> Result<Live, Failure>,
) -> io::Result<u8> {
    let mut stderr = Notes(stderr);
    let mut flags = Flags::default();
    let parsed = parse(lexopt::Parser::from_args(args), &mut flags);
    let output = flags.output.unwrap_or(if terminal {
        Output::Text
    } else {
        Output::Json
    });
    let parsed = match parsed {
        Ok(Invocation::Help(text)) => {
            stdout.write_all(text.as_bytes())?;
            return Ok(0);
        }
        Ok(Invocation::Version) => {
            stdout.write_all(version().as_bytes())?;
            if terminal {
                write!(stdout, "\n{FOOTER}")?;
            }
            return Ok(0);
        }
        parsed => parsed,
    };
    let parsed = parsed.and_then(|invocation| {
        let profile = match (flags.profile, default_profile) {
            (Some(name), _) => name,
            (None, Some(name)) if !name.is_empty() => profile_name(name)?,
            _ => "default".to_owned(),
        };
        Ok((invocation, profile))
    });
    let (invocation, profile) = match parsed {
        Ok(parsed) => parsed,
        Err(message) => {
            let usage = Report {
                code: 2,
                category: "usage",
                message,
                retryable: false,
                candidates: &[],
            };
            return fail(&mut stdout, &mut stderr, output, &Json::Null, &Json::Null, &usage);
        }
    };

    let (operation, request) = match &invocation {
        Invocation::Login(_) => ("login", Json::Null),
        Invocation::AuthStatus => ("auth", Json::Null),
        Invocation::MakeRoot { dry_run, .. } => ("mb", json!({ "dry_run": dry_run })),
        Invocation::TrashRoot {
            recursive, dry_run, ..
        } => ("rb", json!({ "dry_run": dry_run, "recursive": recursive })),
        Invocation::Transfer(request) => (request.command.name(), request.summary()),
        Invocation::Help(_) | Invocation::Version => return Ok(0),
    };
    let operation = json!(operation);
    let result = connect(profile).and_then(|mut backend| match invocation {
        Invocation::Login(client_json) => backend.login(client_json),
        Invocation::AuthStatus => backend.auth_status(),
        Invocation::MakeRoot { alias, dry_run } => backend.make_root(alias, dry_run),
        Invocation::TrashRoot {
            alias,
            recursive,
            dry_run,
        } => backend.trash_root(&alias, recursive, dry_run),
        Invocation::Transfer(request) => backend.execute(&request),
        Invocation::Help(_) | Invocation::Version => {
            Err(Failure::Local("no operation was requested"))
        }
    });
    match result {
        Ok(success) => {
            let code = if success.partial() { 10 } else { 0 };
            match output {
                Output::Json => {
                    let (outcome, result) = success.json();
                    let document = json!({
                        "schema_version": 1,
                        "operation": operation,
                        "outcome": outcome,
                        "result": result,
                    });
                    writeln!(stdout, "{document}")?;
                }
                Output::Text => success.text(&mut stdout, &mut stderr)?,
            }
            Ok(code)
        }
        Err(failure) => fail(
            &mut stdout,
            &mut stderr,
            output,
            &operation,
            &request,
            &failure.report(),
        ),
    }
}

fn fail(
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    output: Output,
    operation: &Json,
    request: &Json,
    report: &Report<'_>,
) -> io::Result<u8> {
    match output {
        Output::Json => {
            let document = json!({
                "schema_version": 1,
                "operation": operation,
                "outcome": "failed",
                "request": request,
                "error": report.json(),
            });
            writeln!(stdout, "{document}")?;
        }
        Output::Text => {
            writeln!(stderr, "gdrive: {}", report.message)?;
            for id in report.candidates {
                writeln!(stderr, "  candidate ID: {id}")?;
            }
        }
    }
    Ok(report.code)
}

impl Request {
    /// What was asked, without names or paths.
    fn summary(&self) -> Json {
        json!({
            "direction": self.command.direction(),
            "remote_operand": if self.command.remote().is_directory() {
                "directory"
            } else {
                "exact"
            },
            "dry_run": self.dry_run,
            "overwrite": self.overwrite,
            "recursive": self.recursive,
        })
    }
}

impl Success {
    fn partial(&self) -> bool {
        match self {
            Self::Batch { entries, .. } => entries
                .iter()
                .any(|entry| matches!(entry.item, Item::Failed(_) | Item::NotAttempted)),
            _ => false,
        }
    }

    fn json(&self) -> (&'static str, Json) {
        match self {
            Self::Account {
                profile,
                account,
                scope,
                roots,
            } => (
                "authenticated",
                json!({ "profile": profile, "account": account, "scope": scope, "roots": roots }),
            ),
            Self::List(entries) => {
                let rows = entries.iter().map(|entry| {
                    let mut row = receipt(&entry.file);
                    row["path"] = json!(entry.path);
                    row
                });
                ("verified", rows.collect())
            }
            Self::Stat(file) => ("verified", receipt(file)),
            Self::Done(action, file) => ("verified", acted(*action, file)),
            Self::Planned {
                action,
                file,
                create_folders,
            } => {
                let mut plan = acted(*action, file);
                plan["create_folders"] = json!(create_folders);
                ("planned", plan)
            }
            Self::Batch {
                entries,
                create_folders,
            } => {
                let outcome = if self.partial() {
                    "partial"
                } else if entries
                    .iter()
                    .any(|entry| matches!(entry.item, Item::Planned(..)))
                {
                    "planned"
                } else {
                    "verified"
                };
                let count = |wanted: &str| {
                    entries
                        .iter()
                        .filter(|entry| entry.item.name() == wanted)
                        .count()
                };
                let summary = json!({
                    "total": entries.len(),
                    "create": count("create"),
                    "replace": count("replace"),
                    "skip": count("skip"),
                    "failed": count("failed"),
                    "not_attempted": count("not_attempted"),
                });
                let rows: Vec<Json> = entries.iter().map(BatchEntry::json).collect();
                (
                    outcome,
                    json!({
                        "summary": summary, "create_folders": create_folders, "entries": rows,
                    }),
                )
            }
        }
    }

    fn text(&self, stdout: &mut impl Write, stderr: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Account {
                profile,
                account,
                roots,
                ..
            } => {
                writeln!(stdout, "profile\t{profile}")?;
                writeln!(stdout, "account\t{account}")?;
                for alias in roots {
                    writeln!(stdout, "root\tdrive://{alias}/")?;
                }
                Ok(())
            }
            Self::List(entries) => entries.iter().try_for_each(|entry| {
                let folder = if entry.file.kind == Kind::Folder { "/" } else { "" };
                writeln!(stdout, "{}\t{}{folder}", entry.file.id, entry.path)
            }),
            Self::Stat(file) => {
                let bytes = file.bytes.map_or("-".to_owned(), |bytes| bytes.to_string());
                writeln!(stdout, "{}\t{bytes}\t{}", file.id, file.name.escape_debug())
            }
            Self::Done(action, file) => {
                writeln!(stdout, "{}\t{}", action.name(), file.name.escape_debug())
            }
            Self::Planned {
                action,
                file,
                create_folders,
            } => {
                planned_folders(stdout, create_folders)?;
                writeln!(stdout, "would {}\t{}", action.name(), file.name.escape_debug())
            }
            Self::Batch {
                entries,
                create_folders,
            } => {
                planned_folders(stdout, create_folders)?;
                for entry in entries {
                    let (name, path) = (entry.item.name(), &entry.path);
                    match &entry.item {
                        Item::Done(..) => writeln!(stdout, "{name}\t{path}")?,
                        Item::Planned(..) => writeln!(stdout, "would {name}\t{path}")?,
                        Item::Failed(failure) => {
                            writeln!(stderr, "gdrive: {path}: {}", failure.report().message)?;
                        }
                        Item::NotAttempted => {
                            writeln!(stderr, "gdrive: {path}: not attempted")?;
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

fn planned_folders(stdout: &mut impl Write, folders: &[String]) -> io::Result<()> {
    folders
        .iter()
        .try_for_each(|folder| writeln!(stdout, "would create folder\t{folder}"))
}

impl Item {
    fn name(&self) -> &'static str {
        match self {
            Self::Done(action, _) | Self::Planned(action, _) => action.name(),
            Self::Failed(_) => "failed",
            Self::NotAttempted => "not_attempted",
        }
    }
}

impl BatchEntry {
    fn json(&self) -> Json {
        let (outcome, mut row) = match &self.item {
            Item::Done(action, file) => ("verified", acted(*action, file)),
            Item::Planned(action, file) => ("planned", acted(*action, file)),
            Item::Failed(failure) => ("failed", json!({ "error": failure.report().json() })),
            Item::NotAttempted => ("not_attempted", json!({})),
        };
        row["path"] = json!(self.path);
        row["outcome"] = json!(outcome);
        row
    }
}

fn acted(action: Action, file: &File) -> Json {
    let mut row = receipt(file);
    row["action"] = json!(action.name());
    row
}

fn receipt(file: &File) -> Json {
    let kind = match file.kind {
        Kind::Folder => "folder",
        Kind::Binary => "binary",
        Kind::Unsupported => "unsupported",
    };
    let sha256 = file.sha256.map(|digest| {
        digest.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    });
    json!({
        "id": (!file.id.is_empty()).then_some(&file.id),
        "name": file.name,
        "kind": kind,
        "bytes": file.bytes,
        "sha256": sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_example_parses() {
        for spec in SPECS {
            assert!(!spec.examples.is_empty(), "{}", spec.name);
            for example in spec.examples {
                let args = example.split(' ').skip(1).map(OsString::from);
                let parsed = parse(lexopt::Parser::from_args(args), &mut Flags::default());
                assert!(parsed.is_ok(), "{example}: {:?}", parsed.err());
            }
        }
    }
}
