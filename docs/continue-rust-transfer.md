# Continue the Rust Drive CLI

Start with [roadmap](roadmap.md), [offline CLI contract](cli-contract.md) and
`make rust-test`. The Rust build, lint and test targets are explicit for now;
none run the legacy Swift code.

## Old macFUSE recovery boundary

Exact legacy source reference before the Rust split:
`fa32524b1cdbea846b67322f5d8adc592aa7d6e6`. Recover the source via a detached
checkout of that exact commit; do not substitute a newer branch. The cloud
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
2. Connect the fixture-tested nonempty resumable write core to the real Drive
   request/response codec and a restrictive, atomic local receipt store.
   The tested in-memory provider reserves one ID before bytes, then handles
   lost chunk/final acknowledgment, expired session, wrong source/scope and
   independently verified restore. It is not yet disk-crash safe; preserve
   old destinations, add atomic local publication and receipt serialization,
   and cover actual ENOSPC/process restarts. On the production provider, map
   Drive 308/status ranges explicitly, bind a session to the verified account
   and origin, and never log locators. Test the real adapter against a loopback
   fake before enabling Google OAuth; do not start by testing live accounts.
3. Verify the native Linux x86-64/aarch64 static musl and macOS arm64 build
   gates, including no Swift, FUSE or local credential dependencies in the
   new binary. Run the owner-operated credentials/consent and disposable
   Drive restore gate only after approval; don't restart the crawler.
4. After owner recovery and P3 acceptance, remove the legacy Swift/C and
   macFUSE from the product, retire their Make targets and preserve the exact
   source/artifact for recovery. Do not add a replacement mount.
