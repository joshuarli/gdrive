# GCSF

GCSF is a Swift 6 FSKit filesystem for Google Drive on macOS 27.

- `make build` builds the Swift package and unsigned host extension. `make test` runs the Swift tests. `make doctor` checks the toolchain and entitlements.
- [Runtime contract](docs/runtime-contract.md): process boundaries, credentials, storage, signing, and writeback.
- [Testing](tests/integration/README.md): offline suites and the live filesystem test.
