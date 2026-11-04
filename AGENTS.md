# GCSF

GCSF is a Swift 6 FUSE filesystem for Google Drive on macOS 27. It mounts through macFUSE's FSKit backend.

- `make build` builds debug artifacts. `make release` builds optimized unsigned artifacts; `make install` copies the signed CLI to `.work/tmp/f1-install/`. `make test` runs the Swift tests. `make doctor` checks the toolchain and macFUSE.
- [Runtime contract](docs/runtime-contract.md): process boundaries, credentials, storage, signing, and writeback.
- [Testing](tests/integration/README.md): offline suites and the live filesystem test.
