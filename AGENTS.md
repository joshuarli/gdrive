# GCSF

**Agent-first Drive CLI, S3-shaped. Mounting is a permanent non-goal.** Read the [Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md) and [active roadmap](docs/roadmap.md) before design or campaign work. GCSF is transitioning from a Swift/C macOS FUSE implementation to a minimal Rust direct-transfer CLI. The current implementation remains legacy until the roadmap's migration and recovery gates pass.

- Rust groundwork: use `make rust-test`, `make rust-lint` and `make rust-build`. See the [offline CLI contract](docs/cli-contract.md) and [resumption notes](docs/continue-rust-transfer.md).
- Existing baseline: make build, make release, make install, make test, make doctor. These still operate on the Swift implementation; do not claim Rust parity yet.
- [Legacy runtime contract](docs/runtime-contract.md), [macFUSE campaign](docs/CAMPAIGN-MACFUSE.md), [testing](tests/integration/README.md).
- Preserve old credentials and pending writeback data until explicit safe recovery or migration. No SIP changes, kernel extension, paid Apple team, shared third-party OAuth identity, credentials in logs, or live SQLite on a cloud mount.
- Do not port, maintain, replace or investigate FUSE, NFS/SMB, FSKit, File Provider or any filesystem mount. Use the roadmap's high-level S3-style cp/ls/sync URI contract, typed JSON, noninteractive operation and safe defaults. Legacy mount code is only a temporary recovery/migration oracle. Use fleet XSH for new substantial automation, and prove real native targets. Follow roadmap authority and qualification boundaries; no automatic live crawl restart or release.
