# Testing GCSF

`make test` runs the Swift tests, including the engine against FakeDrive and the Drive client against HTTP fixtures. The mounted tests use the real macFUSE frontend with fake Drive data; the live test uses the owner's Drive.

## Test a mounted filesystem

The fake-Drive mounted tests use the real macFUSE frontend without touching Drive:

```sh
tests/fuse/test_mounted.sh all
```

`all` runs `basic`, `failure`, `parity`, `durability`, and `cli` sequentially. `basic` covers read, create, write, rename, remove, and upload. `failure` checks the staging-error path. `parity` covers xattrs, truncation, pagination, duplicate names, and concurrent writes. `durability` covers timestamps, multiple handles, replacement rename, concurrent files, and conflict copies. `cli` checks the installed CLI, preflight errors, the status/sync control surface, and the signed install layout.

The live script mounts the owner's Drive, exercises a uniquely named test directory, and verifies the upload before unmounting:

```sh
tests/fuse/test_live.sh default /Users/josh/Volumes/gcsf-default
```

A mounted session answers `gcsf status` and `gcsf sync`. `gcsf sync` returns failure while uploads are failed or conflicted; `gcsf status` shows pending, committed, conflicted, and failed counts.

The older integration script also modifies files on the mounted Drive. Use an isolated folder and an already mounted volume:

```sh
tests/integration/test_filesystem_operations.sh --accept-risk /path/to/mount
```

The script creates a `gcsf_ops_test_*` directory, exercises file operations, metadata, and a 64 MiB sequential read, then attempts to remove the directory. Check the mount for leftover test data if cleanup fails. The sequential-read test guards against copying the entire cached file on each read.

`make test-live SESSION=default MOUNTPOINT="$HOME/Volumes/gcsf-default"` signs the debug CLI and runs the live script. It modifies only a uniquely named test directory on the Drive and removes it before unmounting.
