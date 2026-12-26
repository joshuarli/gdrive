//! Copies, trees, roots and interruption.

use gdrive::upload::CHUNK;
use serde_json::json;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use crate::support::{BINARY, FOLDER, Host, files, parsed, sha256};

#[test]
fn one_file_round_trips_and_repeats_are_no_ops() {
    let host = Host::new();
    host.write("snapshot.zst", b"first");
    let copy = ["cp", "snapshot.zst", "drive://archives/a/b/"];

    let plan = host.run(&["cp", "snapshot.zst", "drive://archives/a/b/", "--dryrun"], 0);
    assert_eq!(plan["outcome"], "planned");
    assert_eq!(plan["result"]["action"], "create");
    assert_eq!(plan["result"]["id"], json!(null));
    assert_eq!(plan["result"]["create_folders"], json!(["a", "a/b"]));
    assert_eq!(host.state().writes(), 0);

    let created = host.run(&copy, 0);
    assert_eq!(created["outcome"], "verified");
    assert_eq!(created["result"]["action"], "create");
    assert_eq!(created["result"]["sha256"], sha256(b"first"));
    let id = created["result"]["id"].as_str().unwrap().to_owned();
    let writes = host.state().writes();
    let repeated = host.run(&copy, 0);
    assert_eq!(repeated["result"]["action"], "skip");
    assert_eq!(repeated["result"]["id"], id.as_str());
    assert_eq!(host.state().writes(), writes);
    assert_eq!(files(&host.uploads("default")), []);

    let uri = "drive://archives/a/b/snapshot.zst";
    let listed = host.run(&["ls", "drive://archives/a/b/"], 0);
    assert_eq!(listed["result"][0]["path"], "snapshot.zst");
    assert_eq!(host.run(&["ls", uri], 0)["result"][0]["id"], id.as_str());
    let stat = host.run(&["stat", uri], 0);
    assert_eq!(stat["result"]["bytes"], 5);
    assert_eq!(stat["result"]["sha256"], sha256(b"first"));

    host.write("snapshot.zst", b"second");
    let refused = host.run(&copy, 6);
    assert_eq!(refused["error"]["category"], "conflict");
    assert_eq!(host.state().object(&id).bytes, b"first");
    let replaced = host.run(&["cp", "snapshot.zst", uri, "--overwrite"], 0);
    assert_eq!(replaced["result"]["action"], "replace");
    assert_eq!(replaced["result"]["id"], id.as_str());
    assert_eq!(host.state().object(&id).bytes, b"second");

    std::fs::create_dir(host.path("restore")).unwrap();
    assert_eq!(host.run(&["cp", uri, "restore"], 0)["result"]["action"], "create");
    let restored = host.path("restore/snapshot.zst");
    assert_eq!(std::fs::read(&restored).unwrap(), b"second");
    assert_eq!(std::fs::metadata(&restored).unwrap().mode() & 0o777, 0o600);
    assert_eq!(host.run(&["cp", uri, "restore/"], 0)["result"]["action"], "skip");
    host.write("restore/snapshot.zst", b"edited");
    host.run(&["cp", uri, "restore/"], 6);
    assert_eq!(std::fs::read(&restored).unwrap(), b"edited");
    let plan = host.run(&["cp", uri, "restore/", "--overwrite", "--dryrun"], 0);
    assert_eq!(plan["result"]["action"], "replace");
    assert_eq!(std::fs::read(&restored).unwrap(), b"edited");
    host.run(&["cp", uri, "restore/", "--overwrite"], 0);
    assert_eq!(std::fs::read(&restored).unwrap(), b"second");
    assert_eq!(files(&host.path("restore")).len(), 1);
}

#[test]
fn empty_and_unusually_named_files_round_trip() {
    let host = Host::new();
    let name = "\u{e9}t\u{e9} 50% + it's #1?";
    host.write(name, b"");
    host.run(&["cp", name, "drive://archives/"], 0);
    let listed = host.run(&["ls", "drive://archives/"], 0);
    let path = listed["result"][0]["path"].as_str().unwrap();
    std::fs::remove_file(host.path(name)).unwrap();
    host.run(&["cp", &format!("drive://archives/{path}"), "./"], 0);
    assert_eq!(std::fs::read(host.path(name)).unwrap(), b"");
}

#[test]
fn a_name_differing_only_in_case_is_a_different_file() {
    let host = Host::new();
    host.state().add("root-id", "README", BINARY, b"upper");
    host.run(&["stat", "drive://archives/readme"], 5);
    host.write("readme", b"lower");
    host.run(&["cp", "readme", "drive://archives/"], 0);
    assert_eq!(host.state().named("README")[0].bytes, b"upper");
    assert_eq!(host.state().named("readme")[0].bytes, b"lower");
}

#[test]
fn interrupted_upload_resumes_after_the_last_acknowledged_chunk() {
    let host = Host::new();
    let bytes: Vec<u8> = (0..2 * CHUNK + 17).map(|i| (i % 251) as u8).collect();
    host.write("large", &bytes);
    host.state().chunk_budget = Some(1);
    let copy = ["cp", "large", "drive://archives/"];
    let failed = host.run(&copy, 7);
    assert_eq!(failed["error"]["retryable"], true);
    assert!(host.state().named("large").is_empty());

    host.state().chunk_budget = None;
    host.run(&copy, 0);
    assert_eq!(host.state().chunks, [0, CHUNK, 2 * CHUNK]);
    assert!(host.state().named("large")[0].bytes == bytes);
    assert_eq!(files(&host.uploads("default")), []);

    host.run(&["cp", "drive://archives/large", "restored"], 0);
    assert!(std::fs::read(host.path("restored")).unwrap() == bytes);
}

#[test]
fn an_interrupted_upload_never_blocks_different_content_or_a_trashed_file() {
    let host = Host::new();
    host.write("large", &vec![1; CHUNK + 1]);
    host.state().chunk_budget = Some(1);
    host.run(&["cp", "large", "drive://archives/"], 7);
    host.state().chunk_budget = None;
    host.write("large", b"now small");
    let copied = host.run(&["cp", "large", "drive://archives/"], 0);
    let id = copied["result"]["id"].as_str().unwrap();
    assert_eq!(host.state().object(id).bytes, b"now small");

    host.state().object(id).trashed = true;
    let again = host.run(&["cp", "large", "drive://archives/"], 0);
    assert_eq!(again["result"]["action"], "create");
    assert_ne!(again["result"]["id"], id);
}

#[test]
fn a_source_that_changes_while_it_is_sent_never_reaches_drive() {
    let host = Host::new();
    let old = host.state().add("root-id", "db", BINARY, b"last good backup");
    let (before, after) = (vec![1; CHUNK + 9], vec![2; CHUNK + 9]);
    for (name, options) in [("db", &["--overwrite"][..]), ("new", &[])] {
        let source = host.write(name, &before);
        host.state().rewrite_source = Some((source, after.clone()));
        let args = [&["cp", name, "drive://archives/"], options].concat();
        let failed = host.run(&args, 9);
        assert_eq!(failed["error"]["category"], "local");
        assert_eq!(host.state().object(&old).bytes, b"last good backup");
        assert!(host.state().named("new").is_empty());
        let copied = host.run(&args, 0);
        let id = copied["result"]["id"].as_str().unwrap();
        assert!(host.state().object(id).bytes == after);
        host.state().object(id).bytes = b"last good backup".to_vec();
    }
}

#[test]
fn an_upload_restarts_when_drive_refuses_its_old_session() {
    for (index, status) in [400, 403, 410, 412].into_iter().enumerate() {
        let host = Host::new();
        let bytes = vec![index as u8; CHUNK + 1];
        host.write("large", &bytes);
        host.state().chunk_budget = Some(1);
        let copy = ["cp", "large", "drive://archives/"];
        host.run(&copy, 7);
        host.state().chunk_budget = None;
        host.state().end_sessions(status);
        host.run(&copy, 0);
        assert!(host.state().named("large")[0].bytes == bytes);
    }
}

#[test]
fn trees_copy_both_ways_and_sync_never_deletes() {
    let host = Host::new();
    host.write("tree/b", b"b");
    host.write("tree/sub dir/a", b"a");
    let plan = host.run(&["cp", "-r", "tree", "drive://archives/t/", "--dryrun"], 0);
    assert_eq!(plan["outcome"], "planned");
    assert_eq!(plan["result"]["create_folders"], json!(["t", "t/sub%20dir"]));
    assert_eq!(host.state().writes(), 0);

    let copied = host.run(&["cp", "-r", "tree", "drive://archives/t/"], 0);
    assert_eq!(copied["outcome"], "verified");
    assert_eq!(copied["result"]["summary"]["create"], 2);
    let paths: Vec<_> = copied["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(paths, ["b", "sub%20dir/a"]);
    let listed = host.run(&["ls", "-r", "drive://archives/"], 0);
    assert_eq!(listed["result"][1]["path"], "t/sub%20dir/a");

    let t = host.state().named("t")[0].id.clone();
    host.state().add(&t, "remote only", BINARY, b"kept");
    host.write("tree/b", b"changed");
    let synced = host.run(&["sync", "tree/", "drive://archives/t/"], 0);
    assert_eq!(synced["result"]["summary"]["replace"], 1);
    assert_eq!(synced["result"]["summary"]["skip"], 1);
    assert_eq!(host.state().named("remote only")[0].bytes, b"kept");

    host.write("out/b", b"mine");
    let partial = host.run(&["cp", "-r", "drive://archives/t", "out"], 10);
    assert_eq!(partial["outcome"], "partial");
    assert_eq!(partial["result"]["summary"]["failed"], 1);
    assert_eq!(partial["result"]["entries"][0]["error"]["category"], "conflict");
    assert_eq!(
        files(&host.path("out")),
        [
            ("b".to_owned(), b"mine".to_vec()),
            ("remote only".to_owned(), b"kept".to_vec()),
            ("sub dir/a".to_owned(), b"a".to_vec()),
        ]
    );
    let all = host.run(&["cp", "-r", "drive://archives/t/", "out", "--overwrite"], 0);
    assert_eq!(all["result"]["summary"]["replace"], 1);
    assert_eq!(std::fs::read(host.path("out/b")).unwrap(), b"changed");
}

#[test]
fn an_unsafe_local_tree_is_refused_before_any_write() {
    let host = Host::new();
    host.write("tree/a", b"a");
    symlink("/etc", host.path("tree/link")).unwrap();
    symlink("tree", host.path("tree-link")).unwrap();
    host.run(&["cp", "-r", "tree", "drive://archives/t/"], 9);
    host.run(&["cp", "-r", "tree-link/", "drive://archives/t/"], 9);
    std::fs::remove_file(host.path("tree/link")).unwrap();
    host.write("tree/back\\slash", b"");
    host.run(&["sync", "tree", "drive://archives/t/"], 9);
    assert_eq!(host.state().writes(), 0);
}

#[test]
fn an_unsafe_remote_tree_is_refused_before_any_write() {
    for name in ["../escaped", "..", "a/b", "nul\0", "/tmp/escaped"] {
        let host = Host::new();
        host.state().add("root-id", "fine", BINARY, b"fine");
        let folder = host.state().add("root-id", name, FOLDER, b"");
        host.state().add(&folder, "payload", BINARY, b"payload");
        host.run(&["cp", "-r", "drive://archives/", "out/in"], 6);
        assert!(!host.path("out").exists(), "{name:?}");
    }
    let host = Host::new();
    let first = host.state().add("root-id", "twice", BINARY, b"1");
    let second = host.state().add("root-id", "twice", BINARY, b"2");
    for args in [
        &["cp", "-r", "drive://archives/", "out"][..],
        &["stat", "drive://archives/twice"],
    ] {
        let result = host.run(args, 6);
        assert_eq!(result["error"]["candidate_ids"], json!([first, second]));
    }
    assert_eq!(host.run(&["ls", "drive://archives/"], 0)["result"].as_array().unwrap().len(), 2);

    let host = Host::new();
    let folder = host.state().add("root-id", "sub", FOLDER, b"");
    host.state().add(&folder, "payload", BINARY, b"payload");
    std::fs::create_dir_all(host.path("out")).unwrap();
    std::fs::create_dir_all(host.path("elsewhere")).unwrap();
    symlink(host.path("elsewhere"), host.path("out/sub")).unwrap();
    host.run(&["cp", "-r", "drive://archives/", "out", "--overwrite"], 10);
    assert_eq!(files(&host.path("elsewhere")), []);
}

#[test]
fn names_that_collide_locally_never_replace_each_other() {
    let host = Host::new();
    host.state().add("root-id", "Name", BINARY, b"upper");
    host.state().add("root-id", "name", BINARY, b"lower");
    let output = host
        .command(&["cp", "-r", "drive://archives/", "out", "--overwrite"])
        .output()
        .unwrap();
    let found = files(&host.path("out"));
    let code = output.status.code().unwrap();
    assert_eq!(code, if found.len() == 2 { 0 } else { 10 });
    assert_eq!(found[0].1, b"upper");
}

#[test]
fn a_tree_stops_early_only_when_nothing_later_can_succeed() {
    let host = Host::new();
    for name in ["a", "bad1", "bad2", "bad3", "c"] {
        host.write(&format!("tree/{name}"), name.as_bytes());
    }
    host.state().broken_prefix = Some("bad");
    let args = ["sync", "tree", "drive://archives/"];
    let result = host.run(&args, 10);
    let outcomes: Vec<_> = result["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(outcomes, ["verified", "failed", "failed", "failed", "not_attempted"]);
    std::fs::remove_file(host.path("tree/bad2")).unwrap();
    let result = host.run(&args, 10);
    assert_eq!(result["result"]["summary"]["create"], 1);
    host.state().broken_prefix = None;
    assert_eq!(host.run(&args, 0)["result"]["summary"]["create"], 2);
}

#[test]
fn unsupported_and_missing_objects_fail_distinctly() {
    let host = Host::new();
    host.state().add("root-id", "doc", "application/vnd.google-apps.document", b"");
    host.state().add("root-id", "folder", FOLDER, b"");
    assert_eq!(
        host.run(&["cp", "drive://archives/doc", "doc"], 9)["error"]["category"],
        "unsupported"
    );
    host.run(&["cp", "drive://archives/folder", "folder"], 9);
    host.run(&["cp", "-r", "drive://archives/", "out"], 9);
    host.run(&["cp", "drive://archives/absent", "x"], 5);
    let unbound = host.run(&["ls", "drive://other/"], 5);
    assert!(unbound["error"]["message"].as_str().unwrap().contains("gdrive mb"));
    host.state().object("root-id").trashed = true;
    host.run(&["ls", "drive://archives/"], 6);
}

#[test]
fn roots_bind_once_and_survive_a_dry_run() {
    let host = Host::new();
    let plan = host.run(&["mb", "drive://media", "--dryrun"], 0);
    assert_eq!(plan["result"]["action"], "create");
    host.run(&["ls", "drive://media/"], 5);
    assert_eq!(host.state().writes(), 0);
    let made = host.run(&["mb", "drive://media"], 0);
    assert_eq!(made["result"]["action"], "create");
    assert_eq!(host.run(&["mb", "drive://media"], 0)["result"]["action"], "skip");
    assert_eq!(host.run(&["mb", "drive://media", "--dryrun"], 0)["outcome"], "planned");
    assert_eq!(host.state().named("media").len(), 1);
    let found = host.state().add("top-id", "existing", FOLDER, b"");
    let bound = host.run(&["mb", "drive://existing"], 0);
    assert_eq!(bound["result"]["action"], "bind");
    assert_eq!(bound["result"]["id"], found.as_str());
    assert_eq!(
        host.run(&["auth", "status"], 0)["result"]["roots"],
        json!(["archives", "media", "existing"])
    );
}

#[test]
fn concurrent_commands_create_one_new_root() {
    let host = Host::new();
    let args = ["mb", "drive://media"];
    for round in 0..10 {
        let alias = format!("drive://media{round}");
        let children: Vec<_> = (0..4)
            .map(|_| {
                host.command(&["mb", &alias])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in children {
            parsed(&child.wait_with_output().unwrap(), &args, 0);
        }
        assert_eq!(host.state().named(&alias["drive://".len()..]).len(), 1);
    }
}

#[test]
fn interrupt_kills_a_download_without_publishing_and_the_rerun_cleans_up() {
    let host = Host::new();
    host.state().add("root-id", "file", BINARY, &[7; 100_000]);
    host.state().stall_downloads = true;
    std::fs::create_dir(host.path("out")).unwrap();
    let args = ["cp", "drive://archives/file", "out/"];
    let child = host
        .command(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let staged = || files(&host.path("out")).iter().map(|f| f.1.len()).sum::<usize>();
    while staged() == 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let busy = host.run(&args, 6);
    assert!(busy["error"]["message"].as_str().unwrap().contains("another gdrive"));
    let pid = child.id().to_string();
    let interrupted = std::process::Command::new("kill").args(["-INT", &pid]).status();
    assert!(interrupted.unwrap().success());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.signal(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!host.path("out/file").exists());
    host.state().stall_downloads = false;
    host.run(&args, 0);
    assert_eq!(files(&host.path("out")), [("file".to_owned(), vec![7; 100_000])]);
}

#[test]
fn concurrent_uploads_of_one_file_create_it_once() {
    let host = Host::new();
    host.write("large", &vec![3; 2 * CHUNK]);
    let args = ["cp", "large", "drive://archives/"];
    let children: Vec<_> = (0..4)
        .map(|_| {
            host.command(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut successes = 0;
    for child in children {
        let output = child.wait_with_output().unwrap();
        let code = output.status.code().unwrap();
        assert!(matches!(code, 0 | 6), "{code}");
        parsed(&output, &args, code);
        successes += usize::from(code == 0);
    }
    assert!(successes >= 1);
    assert_eq!(host.state().named("large").len(), 1);
}

#[test]
fn private_files_stay_private() {
    let host = Host::new();
    host.write("large", &vec![1; CHUNK + 1]);
    host.state().chunk_budget = Some(1);
    host.run(&["cp", "large", "drive://archives/"], 7);
    for root in [".config/gdrive", ".local/state/gdrive"] {
        let mut pending = vec![host.path(root)];
        while let Some(path) = pending.pop() {
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let expected = if meta.is_dir() { 0o700 } else { 0o600 };
            assert_eq!(meta.permissions().mode() & 0o777, expected, "{path:?}");
            if meta.is_dir() {
                pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            }
        }
    }
}

#[test]
fn rm_trashes_exactly_the_named_object() {
    let host = Host::new();
    let file = host.state().add("root-id", "old", BINARY, b"old");
    let folder = host.state().add("root-id", "folder", FOLDER, b"");
    host.state().add(&folder, "inside", BINARY, b"inside");
    host.state().add("root-id", "kept", BINARY, b"kept");

    let plan = host.run(&["rm", "drive://archives/old", "--dryrun"], 0);
    assert_eq!(plan["outcome"], "planned");
    assert_eq!(plan["result"]["action"], "trash");
    host.run(&["rm", "drive://archives/folder"], 9);
    host.run(&["rm", "drive://archives/absent"], 5);
    host.run(&["rm", "-r", "drive://archives/kept/"], 9);
    assert_eq!(host.state().writes(), 0);

    let gone = host.run(&["rm", "drive://archives/old"], 0);
    assert_eq!(gone["outcome"], "verified");
    assert_eq!(gone["result"]["action"], "trash");
    assert_eq!(gone["result"]["id"], file.as_str());
    host.run(&["rm", "drive://archives/old"], 5);
    let gone = host.run(&["rm", "-r", "drive://archives/folder/"], 0);
    assert_eq!(gone["result"]["id"], folder.as_str());
    host.run(&["stat", "drive://archives/folder/inside"], 5);

    assert_eq!(host.state().writes(), 2);
    let listed = host.run(&["ls", "-r", "drive://archives/"], 0);
    assert_eq!(listed["result"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"][0]["path"], "kept");
}

#[test]
fn rm_changes_nothing_when_the_name_is_ambiguous_or_drive_refuses() {
    let host = Host::new();
    let first = host.state().add("root-id", "twin", BINARY, b"1");
    let second = host.state().add("root-id", "twin", BINARY, b"2");
    let failed = host.run(&["rm", "drive://archives/twin"], 6);
    assert_eq!(failed["error"]["candidate_ids"], json!([first, second]));
    assert_eq!(host.state().writes(), 0);

    host.state().add("root-id", "file", BINARY, b"file");
    for (status, code, category) in [(403, 9, "rejected"), (404, 5, "not_found"), (503, 7, "retryable_transfer")] {
        host.state().trash_error = Some(status);
        let failed = host.run(&["rm", "drive://archives/file"], code);
        assert_eq!(failed["error"]["category"], category);
    }
    host.state().trash_error = None;
    host.run(&["rm", "drive://archives/file"], 0);
}

#[test]
fn rb_trashes_a_root_and_forgets_its_alias() {
    let host = Host::new();
    let made = host.run(&["mb", "drive://scratch"], 0);
    let id = made["result"]["id"].as_str().unwrap().to_owned();
    host.state().add(&id, "file", BINARY, b"file");
    host.run(&["rb", "drive://scratch"], 6);
    host.state().object(&id).name = "renamed".into();
    host.run(&["mb", "drive://renamed"], 0);
    let plan = host.run(&["rb", "-r", "drive://scratch", "--dryrun"], 0);
    assert_eq!(plan["outcome"], "planned");
    host.state().trash_error = Some(503);
    host.run(&["rb", "-r", "drive://scratch"], 7);
    host.state().trash_error = None;
    assert!(!host.state().object(&id).trashed);
    host.run(&["ls", "drive://scratch/"], 0);

    let gone = host.run(&["rb", "-r", "drive://scratch"], 0);
    assert_eq!(gone["result"]["action"], "trash");
    assert!(host.state().object(&id).trashed);
    assert!(!host.state().object("root-id").trashed);
    let roots = || host.run(&["auth", "status"], 0)["result"]["roots"].clone();
    assert_eq!(roots(), json!(["archives"]));
    host.run(&["rb", "-r", "drive://scratch"], 5);

    host.run(&["mb", "drive://empty"], 0);
    host.run(&["rb", "drive://empty"], 0);
    assert_eq!(roots(), json!(["archives"]));

    host.state().object("root-id").trashed = true;
    let writes = host.state().writes();
    let plan = host.run(&["rb", "drive://archives", "--dryrun"], 0);
    assert_eq!(plan["outcome"], "planned");
    assert_eq!(plan["result"]["action"], "skip");
    assert_eq!(roots(), json!(["archives"]));
    let gone = host.run(&["rb", "drive://archives"], 0);
    assert_eq!(gone["result"]["action"], "skip");
    assert_eq!(host.state().writes(), writes);
    assert_eq!(roots(), json!([]));
}

#[test]
fn two_processes_create_one_missing_folder() {
    let host = Host::new();
    host.write("one.txt", b"one");
    host.write("two.txt", b"two");
    let mut children = Vec::new();
    for name in ["one.txt", "two.txt"] {
        let args = ["cp", name, "drive://archives/shared/"];
        let child = host
            .command(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        children.push((child, args));
    }
    for (child, args) in children {
        parsed(&child.wait_with_output().unwrap(), &args, 0);
    }
    let folders = {
        let state = host.state();
        state
            .objects
            .iter()
            .filter(|object| object.name == "shared" && object.mime == FOLDER)
            .map(|object| object.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(folders.len(), 1);
    let listed = host.run(&["ls", "drive://archives/shared/"], 0);
    assert_eq!(listed["result"].as_array().unwrap().len(), 2);
}
