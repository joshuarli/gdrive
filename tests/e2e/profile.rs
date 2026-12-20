//! Sign-in, token refresh and the import of pre-rename profiles.

use gdrive::backend::Live;
use gdrive::cli::Failure;
use gdrive::profile::Profile;
use gdrive::upload::CHUNK;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Stdio;
use crate::support::{ACCOUNT, Host, client, field, files, form, parsed, profile};

const CLIENT_JSON: &str =
    r#"{"installed":{"client_id":"loopback","client_secret":"client-secret"}}"#;

/// Play the browser: follow the authorization URL straight to its callback.
fn sign_in(host: &Host, name: &str, client_json: Option<&str>) -> Result<Profile, Failure> {
    let mut browser = None;
    let result = Live::with_loopback(host.paths(), name.to_owned(), host.port).sign_in(
        client_json,
        &mut |url| {
            let query = form(url.split_once('?').unwrap().1);
            assert_eq!(field(&query, "code_challenge_method"), Some("S256"));
            let redirect = field(&query, "redirect_uri").unwrap().to_owned();
            let state = field(&query, "state").unwrap().to_owned();
            browser = Some(std::thread::spawn(move || {
                let address = redirect
                    .strip_prefix("http://")
                    .unwrap()
                    .trim_end_matches('/')
                    .to_owned();
                let mut stream = TcpStream::connect(address).unwrap();
                write!(
                    stream,
                    "GET /?state={state}&code=browser-code HTTP/1.1\r\nHost: x\r\n\r\n"
                )
                .unwrap();
                let _ = stream.read_to_end(&mut Vec::new());
            }));
        },
    );
    if let Some(browser) = browser {
        browser.join().unwrap();
    }
    result
}

#[test]
fn sign_in_binds_the_profile_to_one_account() {
    let host = Host::signed_out();
    assert!(matches!(sign_in(&host, "work", None), Err(Failure::Auth(_))));
    assert_eq!(sign_in(&host, "work", Some(CLIENT_JSON)).unwrap().account, ACCOUNT);
    let status = host.run(&["auth", "status", "--profile", "work"], 0);
    assert_eq!(status["outcome"], "authenticated");
    assert_eq!(status["result"]["profile"], "work");
    assert_eq!(status["result"]["account"], ACCOUNT);
    host.run(&["mb", "drive://media", "--profile", "work"], 0);

    assert_eq!(sign_in(&host, "work", None).unwrap().roots.len(), 1);

    host.state().account = "other@example.com".into();
    assert!(matches!(sign_in(&host, "work", None), Err(Failure::Conflict(_))));
    let saved = host.store("work").load().unwrap().unwrap();
    assert_eq!((saved.account.as_str(), saved.roots.len()), (ACCOUNT, 1));
    let other = sign_in(&host, "other", Some(CLIENT_JSON)).unwrap();
    assert_eq!((other.account.as_str(), other.roots.len()), ("other@example.com", 0));
}

#[test]
fn sign_in_asks_nobody_when_the_profile_cannot_be_saved() {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::signed_out();
    let dir = host.path(".config/gdrive/profiles/work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let result = Live::with_loopback(host.paths(), "work".into(), host.port)
        .sign_in(Some(CLIENT_JSON), &mut |_| panic!("the browser must not open"));
    assert!(matches!(result, Err(Failure::Local(_))));
}

#[test]
fn the_environment_selects_a_profile_and_the_option_overrides_it() {
    let host = Host::new();
    host.save_profile("work", &profile());
    let status = |args: &[&str]| {
        let output = host.command(args).env("GDRIVE_PROFILE", "work").output().unwrap();
        parsed(&output, args, 0)["result"]["profile"].clone()
    };
    assert_eq!(status(&["auth", "status"]), "work");
    assert_eq!(status(&["auth", "status", "--profile", "default"]), "default");
}

#[test]
fn a_loopback_server_never_receives_real_credentials() {
    let host = Host::new();
    let mut real = profile();
    real.client.client_id = "1234.apps.googleusercontent.com".into();
    host.save_profile("real", &real);
    let refused = host.run(&["ls", "drive://archives/", "--profile", "real"], 9);
    assert_eq!(refused["error"]["category"], "local");
    assert!(host.state().requests.is_empty());
}

#[test]
fn an_expired_token_refreshes_once_per_command_and_is_saved() {
    let host = Host::new();
    let mut expired = profile();
    expired.token.expires_at = Some(1);
    host.save_profile("default", &expired);
    assert_eq!(host.run(&["auth", "status"], 0)["outcome"], "authenticated");
    assert!(host.state().requests.is_empty());

    let args = ["mb", "drive://archives"];
    let children: Vec<_> = (0..4)
        .map(|_| {
            host.command(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        parsed(&child.wait_with_output().unwrap(), &args, 0);
    }
    let saved = host.store("default").load().unwrap().unwrap();
    assert_eq!(saved.token.access, "access-refreshed");
    assert_eq!(saved.token.refresh, "refresh-secret");
    assert_eq!(saved.roots, expired.roots);
    host.state().requests.clear();
    host.run(&args, 0);
    assert!(!host.state().requests.iter().any(|r| r == "POST /token"));
}

#[test]
fn a_revoked_grant_asks_for_a_new_sign_in() {
    let host = Host::new();
    let mut expired = profile();
    expired.token.expires_at = Some(1);
    host.save_profile("default", &expired);
    host.state().refresh_error = Some("invalid_grant");
    host.write("file", b"x");
    for args in [&["ls", "drive://archives/"][..], &["cp", "file", "drive://archives/"]] {
        let failed = host.run(args, 4);
        assert!(failed["error"]["message"].as_str().unwrap().contains("gdrive login"));
    }
    assert_eq!(host.store("default").load().unwrap().unwrap(), expired);
}

fn private(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().unwrap())
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn legacy_config() -> Value {
    json!({
        "schema_version": 1,
        "client": {
            "client_id": client().client_id, "client_secret": client().client_secret,
            "project_id": null,
        },
        "roots": [{ "alias": "archives", "folder_id": "root-id", "name": "archives" }],
    })
}

fn legacy_token() -> Value {
    json!({
        "schema_version": 1, "access": "access-0", "refresh": "refresh-secret",
        "expires_at": u32::MAX, "scope": gdrive::auth::SCOPE, "account": ACCOUNT,
    })
}

fn write_legacy(host: &Host, config: &[u8], token: &[u8]) {
    let dir = host.path(".gcsf/profiles/default");
    private(&dir.join("config.json"), config);
    private(&dir.join("token.json"), token);
}

#[test]
fn a_pre_rename_profile_is_imported_once_and_left_untouched() {
    let host = Host::new();
    host.write("large", &vec![5; 2 * CHUNK]);
    host.state().chunk_budget = Some(1);
    host.run(&["cp", "large", "drive://archives/"], 7);
    let (path, receipt) = files(&host.uploads("default"))
        .into_iter()
        .find(|(path, _)| path.ends_with("upload-receipt.json"))
        .unwrap();
    std::fs::remove_dir_all(host.path(".config")).unwrap();
    std::fs::remove_dir_all(host.path(".local")).unwrap();

    write_legacy(
        &host,
        legacy_config().to_string().as_bytes(),
        legacy_token().to_string().as_bytes(),
    );
    let legacy = host.path(".gcsf/profiles/default");
    let lock = Path::new(&path).with_file_name(".upload-receipt.lock");
    private(&legacy.join("uploads").join(path), &receipt);
    let before = files(&legacy);

    let running = legacy.join("uploads").join(lock);
    private(&running, b"");
    let held = std::fs::File::open(&running).unwrap();
    held.lock().unwrap();
    host.run(&["auth", "status"], 9);
    drop(held);
    std::fs::remove_file(running).unwrap();

    let status = host.run(&["auth", "status"], 0);
    assert_eq!(status["result"]["account"], ACCOUNT);
    assert_eq!(status["result"]["roots"], json!(["archives"]));
    assert_eq!(host.store("default").load().unwrap().unwrap(), profile());
    assert_eq!(files(&legacy), before);

    host.state().chunk_budget = None;
    host.run(&["cp", "large", "drive://archives/"], 0);
    assert_eq!(host.state().chunks, [0, CHUNK]);

    host.run(&["mb", "drive://media"], 0);
    host.run(&["auth", "status"], 0);
    assert_eq!(host.store("default").load().unwrap().unwrap().roots.len(), 2);
    std::fs::remove_dir_all(host.path(".gcsf")).unwrap();
    host.run(&["auth", "status"], 0);
}

#[test]
fn an_import_never_replaces_a_profile_or_accepts_a_damaged_one() {
    let host = Host::new();
    write_legacy(&host, b"{ damaged", legacy_token().to_string().as_bytes());
    host.run(&["auth", "status"], 0);

    std::fs::remove_dir_all(host.path(".config")).unwrap();
    let failed = host.run(&["auth", "status"], 9);
    assert_eq!(failed["error"]["category"], "local");
    assert!(!files(&host.path(".config")).iter().any(|f| f.0.ends_with("profile.json")));

    std::fs::remove_dir_all(host.path(".gcsf")).unwrap();
    let mut anonymous = legacy_token();
    anonymous["account"] = Value::Null;
    write_legacy(
        &host,
        legacy_config().to_string().as_bytes(),
        anonymous.to_string().as_bytes(),
    );
    host.run(&["auth", "status"], 9);

    std::fs::remove_dir_all(host.path(".gcsf")).unwrap();
    private(
        &host.path(".gcsf/profiles/default/config.json"),
        legacy_config().to_string().as_bytes(),
    );
    host.run(&["auth", "status"], 4);
}
