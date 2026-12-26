//! The command surface, without credentials or a network.

use serde_json::{Value, json};
use std::process::{Command, Output};

struct Cli {
    home: tempfile::TempDir,
}

impl Cli {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gdrive"));
        command
            .args(args)
            .env("HOME", self.home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("GDRIVE_PROFILE")
            .env_remove("GDRIVE_LOOPBACK_PORT");
        command
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn receipt(&self, args: &[&str], code: i32) -> Value {
        let output = self.output(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn text(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

const TRANSFERS: &[&[&str]] = &[
    &["login"],
    &["auth", "status"],
    &["mb", "drive://archives"],
    &["ls", "drive://archives"],
    &["stat", "drive://archives/%E9%9B%AA"],
    &["cp", "--", "-prefix", "drive://archives/archive"],
    &["cp", "-r", "drive://archives/a/", "./a"],
    &["sync", "./a", "drive://archives/a/"],
    &["rm", "-r", "drive://archives/a/"],
    &["rb", "drive://archives"],
];

#[test]
fn signed_out_commands_fail_with_a_remedy_and_write_nothing() {
    let cli = Cli::new();
    for args in TRANSFERS {
        let result = cli.receipt(args, 4);
        assert_eq!(result["outcome"], "failed");
        assert_eq!(result["operation"], args[0]);
        assert_eq!(result["error"]["category"], "auth");
        assert_eq!(result["error"]["retryable"], false);
        let message = result["error"]["message"].as_str().unwrap();
        assert!(message.contains("gdrive login --client-json"), "{message}");
    }
    assert_eq!(std::fs::read_dir(cli.home.path()).unwrap().count(), 0);
}

#[test]
fn failure_echoes_the_request_without_names_or_paths() {
    let cli = Cli::new();
    let result = cli.receipt(
        &["cp", "./secret.zst", "drive://archives/letterboxd/", "--dryrun"],
        4,
    );
    assert_eq!(
        result["request"],
        json!({
            "direction": "upload", "remote_operand": "directory",
            "dry_run": true, "overwrite": false, "recursive": false,
        })
    );
    assert!(!result.to_string().contains("secret"));
    let result = cli.receipt(
        &["--json", "cp", "drive://archives/a", "./secret", "--overwrite"],
        4,
    );
    assert_eq!(
        result["request"],
        json!({
            "direction": "download", "remote_operand": "exact",
            "dry_run": false, "overwrite": true, "recursive": false,
        })
    );
    assert!(!result.to_string().contains("secret"));
}

#[test]
fn syntax_errors_fail_before_any_operation() {
    let cli = Cli::new();
    for args in [
        &["cp", "local", "also-local"][..],
        &["cp", "drive://root/a", "drive://root/b"],
        &["cp", "drive://root/prefix/", "./"],
        &["cp", "local", "drive://root/%2e%2e", "--output", "json"],
        &["sync", "./export", "drive://archives/file"],
        &["sync", "drive://archives/", "./local"],
        &["sync", "./export", "drive://archives/", "--overwrite"],
        &["ls", "drive://archives/", "--dryrun"],
        &["stat", "drive://archives/a", "--recursive", "--json"],
        &["ls", "drive://archives/", "--profile", "invalid/profile"],
        &["ls", "drive://archives/", "--profile", "a", "--profile", "b"],
        &["ls", "drive://archives/", "--json", "--output", "text"],
        &["ls", "drive://archives/", "more"],
        &["ls", "drive://archives/", "-r", "-r"],
        &["mb", "drive://archives/folder"],
        &["rb", "drive://archives/folder"],
        &["rm", "-r", "drive://archives/"],
        &["rm", "drive://archives/folder/"],
        &["rm", "./local"],
        &["rm", "drive://archives/a", "drive://archives/b"],
        &["mb", "drive://archives", "--client-json", "x"],
        &["auth"],
        &["auth", "shh"],
        &["auth", "status", "extra"],
        &["login", "extra"],
        &["mount", "drive://archives/"],
        &["--bogus"],
        &["--version", "ls"],
        &["cp", "-", "drive://archives/stdin"],
        &["cp", "local", "https://invalid.example/shh"],
    ] {
        let result = cli.receipt(args, 2);
        assert_eq!(result["error"]["category"], "usage", "{args:?}");
        assert_eq!(result["operation"], Value::Null);
        assert_eq!(result["request"], Value::Null);
        assert!(!result.to_string().contains("shh"));
    }
    let output = cli
        .command(&["ls", "drive://archives/"])
        .env("GDRIVE_PROFILE", "../escape")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn explicit_text_routes_failure_to_stderr() {
    let output = Cli::new().output(&["stat", "drive://archives/file", "--output", "text"]);
    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.starts_with("gdrive: not signed in"), "{message}");
}

#[test]
fn a_reader_that_closed_standard_error_does_not_change_the_exit_code() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = Cli::new()
        .command(&["stat", "drive://archives/file", "--output", "text"])
        .stdout(std::process::Stdio::null())
        .stderr(writer)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(4));
}

#[test]
fn help_is_complete_offline_and_the_same_for_a_bare_invocation() {
    let cli = Cli::new();
    let help = cli.text(&["--help"]);
    assert_eq!(cli.text(&[]), help);
    assert_eq!(cli.text(&["-h"]), help);
    let mut position = 0;
    for command in ["login", "auth status", "mb", "ls", "stat", "cp", "sync", "rm", "rb"] {
        let usage = help[position..]
            .find(&format!("\ngdrive {command}"))
            .unwrap_or_else(|| panic!("{command} is missing or out of order"));
        position += usage + 1;
        let page = cli.text(&[command.split(' ').next().unwrap(), "-h"]);
        assert!(page.contains(&format!("gdrive {command}")));
        assert!(page.contains("  Example: gdrive "));
        assert!(page.contains("--profile NAME"));
        assert!(page.contains("gdrive --help"));
    }
    for common in ["--profile NAME", "--output json|text", "Exit codes:", "GDRIVE_PROFILE"] {
        assert_eq!(help.matches(common).count(), 1, "{common}");
    }
    assert!(help.contains("Maintained by Joshua Li: https://github.com/joshuarli/gdrive\n"));
    assert!(help.ends_with("/instructions/owned-tools.md\n"));
    assert_eq!(std::fs::read_dir(cli.home.path()).unwrap().count(), 0);
}

#[test]
fn redirected_version_is_one_line_naming_the_build() {
    let version = Cli::new().text(&["--version"]);
    let revision = version
        .strip_prefix(&format!("gdrive {} (git ", env!("CARGO_PKG_VERSION")))
        .and_then(|rest| rest.strip_suffix(")\n"))
        .unwrap();
    assert!(
        revision == "unknown"
            || revision.len() == 12 && revision.bytes().all(|b| b.is_ascii_hexdigit())
    );
}

#[test]
fn terminal_version_names_the_owner() {
    let mut stdout = Vec::new();
    let code = gdrive::cli::run(
        ["-V".into()],
        None,
        &mut stdout,
        std::io::sink(),
        true,
        |_| panic!("version must not open a profile"),
    )
    .unwrap();
    assert_eq!(code, 0);
    let version = String::from_utf8(stdout).unwrap();
    assert!(version.contains("\nMaintained by Joshua Li: https://github.com/joshuarli/gdrive\n"));
}
