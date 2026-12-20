# Continue the Rust Drive CLI

Start in the draft branch from a clean checkout:

```sh
git fetch origin dot/gdrive-fuse-offline-groundwork
git switch --detach FETCH_HEAD
make rust-fmt rust-lint rust-test rust-build
```

See the [roadmap](roadmap.md) and [offline CLI contract](cli-contract.md). The
new Rust targets never run Swift. Do not replace your legacy client with this
preview: production `cp`, `ls`, and `stat` still fail closed without a Drive
adapter. No fault fixture or fallback mount is enabled in the shipped binary.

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

## Next offline mile

1. Wire the tested read adapter to a single bounded HTTP transport after
   choosing the fleet TLS posture. It already specifies exact Drive v3 GETs
   and offline fixtures verify complete pagination, scope, duplicates, stat
   and staged download bytes. It is not connected to the CLI's live commands.
   Support SHA-256 from Drive metadata, and determine the compatibility path
   if a real binary archive only reports MD5; never skip or verify on size alone.
2. Connect the fixture-tested write codec to h12tiny behind `upload::google::Wire`.
   The scripted exchange already tests pre-generated IDs, initiation and
   chunk requests, strict Google resumable-session Location validation,
   308/Range offsets, known 403 quota reasons, and verified exact-ID lookup.
   Qualify the actual transport adapter separately with a loopback fake:
   proper query escaping, bounded headers and response reads, deadlines,
   no following redirects, and no replay by the HTTP layer. Use the existing private disk store;
   independently exercise recovery on the actual target filesystem. Never
   log session locators or accept an unverified destination. The current
   test-only CLI backend proves argument-to-receipt and no-clobber output;
   keep the same dispatcher and build the production atomic publisher against
   a real caller. Preserve old destinations on failure. This is not Google
   login, live transfer, or power-loss proof.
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
