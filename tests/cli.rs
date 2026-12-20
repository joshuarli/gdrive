use serde_json::{Value, json};
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gcsf"))
        .args(args)
        .output()
        .unwrap()
}

fn receipt(args: &[&str], code: i32) -> Value {
    let output = cli(args);
    assert_eq!(output.status.code(), Some(code), "{args:?}");
    assert!(output.stderr.is_empty(), "{args:?}");
    assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn non_tty_copy_has_a_single_typed_failure_and_never_claims_a_plan() {
    let args = [
        "cp",
        "./missing.sqlite.zst",
        "drive://archives/letterboxd/",
        "--dryrun",
    ];
    assert_eq!(
        receipt(&args, 3),
        json!({
            "schema_version": 1,
            "operation": "cp",
            "outcome": "failed",
            "request": { "direction": "upload", "remote_operand": "directory", "dry_run": true, "overwrite": false },
            "error": {
                "category": "backend_unavailable", "retryable": false,
                "message": "Drive backend not implemented; no plan or I/O performed"
            }
        })
    );
    let result = receipt(
        &[
            "--json",
            "cp",
            "drive://archives/a",
            "./candidate",
            "--overwrite",
        ],
        3,
    );
    assert_eq!(
        result["request"],
        json!({"direction":"download","remote_operand":"exact","dry_run":false,"overwrite":true})
    );
    assert!(!result.to_string().contains("candidate"));
}

#[test]
fn syntax_errors_fail_before_any_operation() {
    for args in [
        &["cp", "local", "also-local"][..],
        &["cp", "drive://root/a", "drive://root/b"],
        &["cp", "drive://root/prefix/", "./"],
        &["cp", "local", "drive://root/%2e%2e", "--output", "json"],
        &["sync", "./export", "drive://archives/"],
        &["ls", "drive://archives/", "--dryrun"],
        &["stat", "drive://archives/a", "--recursive", "--json"],
        &["ls", "drive://archives/", "--profile", "invalid/profile"],
        &[
            "ls",
            "drive://archives/",
            "--profile",
            "work",
            "--profile",
            "personal",
        ],
        &["ls", "drive://archives/", "--json", "--output", "text"],
        &["ls", "drive://archives/", "more"],
        &["cp", "-", "drive://archives/stdin"],
        &["cp", "local", "https://invalid.example/shh"],
    ] {
        let result = receipt(args, 2);
        assert_eq!(result["error"]["category"], "usage", "{args:?}");
        assert_eq!(result["operation"], Value::Null);
        assert_eq!(result["request"], Value::Null);
        assert!(!result.to_string().contains("shh"));
    }
}

#[test]
fn read_operands_and_flag_separator() {
    assert_eq!(
        receipt(&["--profile", "personal", "ls", "drive://archives"], 3)["operation"],
        "ls"
    );
    assert_eq!(
        receipt(&["stat", "drive://archives/%E9%9B%AA"], 3)["operation"],
        "stat"
    );
    assert_eq!(
        receipt(&["cp", "--", "-prefix", "drive://archives/archive"], 3)["operation"],
        "cp"
    );
}

#[test]
fn explicit_text_routes_failure_to_stderr() {
    let output = cli(&["stat", "drive://archives/file", "--output", "text"]);
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "gcsf: Drive backend not implemented; no plan or I/O performed\n"
    );
}

#[test]
fn help_and_version_are_successful_without_a_provider() {
    let help = cli(&["--help"]);
    assert!(help.status.success());
    assert!(help.stderr.is_empty());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("drive://root/path"));
    assert!(help.contains("No network"));
    assert_eq!(cli(&["--version"]).stdout, b"gcsf 0.1.0\n");
}
