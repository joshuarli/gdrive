# GCSF

GCSF is a Swift 6 FSKit filesystem for Google Drive on macOS 27.

- `make build` builds debug artifacts. `make release` builds optimized unsigned artifacts; `make install` copies them to `.work/tmp/f1-install/`. `make test` runs the Swift tests. `make doctor` checks the toolchain and entitlements.
- [Runtime contract](docs/runtime-contract.md): process boundaries, credentials, storage, signing, and writeback.
- [Testing](tests/integration/README.md): offline suites and the live filesystem test.
