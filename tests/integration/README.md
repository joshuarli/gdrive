# Testing GCSF

`make test` runs the Swift tests, including the engine against FakeDrive and the Drive client against HTTP fixtures. These tests do not exercise a signed FSKit mount.

## Test a mounted filesystem

The integration script modifies files on the mounted Drive. Use an isolated account or folder and an already mounted volume:

```sh
tests/integration/test_filesystem_operations.sh --accept-risk /path/to/mount
```

The script creates a `gcsf_ops_test_*` directory, exercises file operations, metadata, and a 64 MiB sequential read, then attempts to remove the directory. Check the mount for leftover test data if cleanup fails. The sequential-read test guards against copying the entire cached file on each read.

A signed mount has not been verified. `make smoke` and `make test-live` currently exit with a parked message.
