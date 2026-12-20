# GCSF

**Agent-first Drive CLI, S3-shaped. Mounting is a permanent non-goal.** Read the [Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md) and [active roadmap](docs/roadmap.md) before design or campaign work. GCSF is a minimal Rust direct-transfer CLI; the Swift/C macOS FUSE implementation is retained only as a historical recovery oracle.

- Rust product: `make build`, `make test`, `make lint`, `make install` (all Rust). `make rust-*` remains available. See the [CLI contract](docs/cli-contract.md) and [live receipts](docs/live-receipts/).
- Legacy baseline: `make legacy-build`, `legacy-test`, `legacy-install` operate on the Swift implementation only. Do not claim Swift parity for new work; legacy code is a migration oracle, not a target.
- Preserve old credentials and pending writeback data until explicit safe recovery or migration. No SIP changes, kernel extension, paid Apple team, shared third-party OAuth identity, credentials in logs, or live SQLite on a cloud mount.
- Do not port, maintain, replace or investigate FUSE, NFS/SMB, FSKit, File Provider or any filesystem mount. Use the roadmap's high-level S3-style cp/ls/sync URI contract, typed JSON, noninteractive operation and safe defaults. Use fleet XSH for new substantial automation, and prove real native targets. Follow roadmap authority and qualification boundaries; no automatic live crawl restart or release.
