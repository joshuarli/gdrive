# Continue the Rust Drive CLI

Work on `master`. The live vertical slice is implemented and qualified
against a real Drive account: `login`, `auth status`, `mb`, `ls`, `stat`,
and single-file `cp` in both directions, with resumable uploads, digest
admission, and atomic downloads.

```sh
make rust-fmt rust-lint rust-test rust-build
```

See the [roadmap](roadmap.md) and [CLI contract](cli-contract.md). The
Rust targets never run Swift or any filesystem mount. Legacy state is
retained until the migration gates in the roadmap pass; do not delete
credentials or pending writeback data.

## Old macFUSE recovery boundary

Exact legacy source reference before the Rust split:
`fa32524b1cdbea846b67322f5d8adc592aa7d6e6`. If you need the legacy
recovery source, create a separate worktree via
`git worktree add --detach ../gcsf-legacy-recovery fa32524b1cdbea846b67322f5d8adc592aa7d6e6`.
Do not substitute a newer branch or overwrite the existing signed binary. The cloud
lane did not access local mounts, Keychain, staged state, tokens or journals.
This is a source reference, not a promise that any legacy client can be rebuilt
on a clean host or that pending writes are safe to discard. Keep the existing
binary and state intact; defer source removal and any destructive local action
until the owner verifies all required legacy recovery is done or a usable
recovery artifact exists. See [legacy runtime contract](runtime-contract.md).

The source-defined state inventory is the app group
`~/Library/Group Containers/group.com.joshuarli.gcsf`: preserve `config.json`,
`index.sqlite`, `writeback-journal.sqlite` and its SQLite sidecars, plus the
`staged/` tree. `cache/` and `control.sock` are not acknowledgments of upload.
The Keychain service is `com.joshuarli.gcsf.user`, indexed by session name. Do
not read or copy token values into a handoff. Preserve state while determining
whether staged, journaled, conflicted or failed writes need recovery; a local
journal entry is not remote confirmation. The production workflow no longer
needs the mount; the legacy binary does need its macOS/macFUSE and signing
environment if it is the only surviving recovery reader.

## Next mile — live vertical slice (done in this tree, awaiting owner gate)

1. ✅ Read adapter wired to `h12tiny-client-sync` 0.9.0 (`tls` only, system
   trust, Graviola). Loopback witnesses cover escaping, bounds, deadlines,
   no redirects, no replay. SHA-256 from Drive metadata is enforced on
   download; MD5-only objects are refused as unverifiable, never skipped
   on size alone.
2. ✅ Write codec wired behind `upload::google::Wire` on the same transport,
   with `Google::with_origin` for loopback qualification. Production
   atomic publisher (`src/publish.rs`) links a synced temp file into place
   without clobbering; the end-to-end backend test proves upload → ls →
   stat → verified download → no-clobber.
3. OAuth: authorization code + PKCE (S256), 127.0.0.1 loopback callback,
   private atomic token store, refresh on expiry. `login` / `auth status`
   / `mb` are live. Still unqualified against a real Google account:
   consent, scope, and the disposable-archive restore gate are owner-run.
4. Verify the native Linux x86-64/aarch64 static musl and macOS arm64 build
   gates, including no Swift, FUSE or local credential dependencies in the
   new binary. Run the owner-operated credentials/consent and disposable
   Drive restore gate only after approval; don't restart the crawler.
3. Verify the native Linux x86-64/aarch64 static musl and macOS arm64 build
   gates, including no Swift, FUSE or local credential dependencies in the
   new binary. Run the owner-operated credentials/consent and disposable
   Drive restore gate only after approval; don't restart the crawler.
4. After owner recovery and P3 acceptance, remove the legacy Swift/C and
   macFUSE from the product, retire their Make targets and preserve the exact
   source/artifact for recovery. Do not add a replacement mount.

Only remove the shipped legacy defaults/source after the owner verifies an
unattended new-client upload and independent restore on actual Drive and
confirms pending legacy writes are complete or safely recoverable from the
retained binary/source and local state. The draft does not remove Swift/FUSE
source or switch the default build prematurely.

## First transport candidate and admission check

Use fleet-owned `h12tiny-client-sync` 0.9.0 with only feature `tls`. Reviewed
source at h12tiny `128ceae90b471c25032bc6d5a26eae20ecd70bf6`: blocking
direct-origin HTTP/1.1, streaming bodies, explicit header/body timeouts,
Rustls with Graviola and platform trust, and no automatic redirect handling.
This fits a bounded CLI adapter without Tokio, a proxy service, or a vendored
root bundle. The roadmap's `ureq` candidate stays a fallback: its exact
fleet-aligned TLS/provider resolution was not qualified in this slice. Do not
change crypto providers just to teach the draft to compile.

The isolated Cargo probe for `h12tiny-client-sync = { version = "=0.9.0",
default-features = false, features = ["tls"] }` could not download the owned
registry's `config.json` (zero bytes after 15 seconds); direct index lookups
for h12tiny, Rustls/Graviola and ureq also timed out. This is a connectivity
finding, not evidence that the crates are missing. No dependency was added to
the real lock. Once the registry is reachable, in the feature worktree first run:

```sh
cargo add h12tiny-client-sync@=0.9.0 --no-default-features --features tls
cargo fetch --locked --target x86_64-unknown-linux-musl
cargo tree --locked -e features --target x86_64-unknown-linux-musl
CARGO_NET_OFFLINE=true make rust-lint rust-test RUST_TARGET=x86_64-unknown-linux-musl
```

Confirm a single Graviola Rustls provider, system trust instead of a baked
root list, and no extra TLS stack. Then implement the pinned request adapter
and transport-level loopback witness with no credentials. A real owner
account is only needed after that, for consent, account/scope checks, and the
disposable archive upload/restore gate; no such request ran in this lane.
