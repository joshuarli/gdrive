# Rust CLI contract (live vertical slice)

The new Rust binary is named `gcsf`. It implements `login`, `auth status`,
`mb`, `ls`, `stat`, and single-file `cp` (both directions) against real
Drive v3 through a bounded `h12tiny-client-sync` transport. It fails closed
before any mutation when the profile has no bound root, no stored token, or
an ambiguous destination. Help and version return success.

Commands that have no live backend yet (recursive copy, sync, mv, rm)
are rejected at parse time; nothing simulates a successful transfer.

```sh
make rust-test
make rust-build RUST_TARGET=x86_64-unknown-linux-musl
target/x86_64-unknown-linux-musl/release/gcsf --help
target/x86_64-unknown-linux-musl/release/gcsf cp ./archive.sqlite.zst drive://archives/letterboxd/ --dryrun --json
```

Local paths and Drive URIs are distinct operands. `cp` takes exactly one of
each; a trailing slash or bare alias marks a directory operand, and a download
requires an exact remote object. `--` permits local paths that begin with a dash.
No recursive copy, remote-to-remote copy, or batch sync ships here. Uploads
use pre-generated IDs and a private disk checkpoint; downloads are verified
against Drive SHA-256 metadata before atomic publication.

URI aliases start with an ASCII alphanumeric and contain only ASCII
alphanumerics, dots, hyphens, and underscores. Each remote path segment is
UTF-8; canonical encoding percent-encodes all but ASCII letters, digits, and
`-._~` exactly once. A usable name containing a literal question mark or hash
must escape it. Reject invalid escapes, empty or relative segments, ASCII and
Unicode control characters, encoded slashes, backslashes, query strings, and
fragments. Encoded percent is decoded just once. No case or Unicode
normalization, no resolution to Drive IDs, and no numeric bucket semantics.

Exit 2 means usage error, 3 means the backend is not implemented. JSON from
non-TTY stdout or explicit `--output json` / `--json` contains one
schema-version-1 failed result, with stable error category, message and
retryability. It does not echo raw argument values or output secrets. Human
text errors go to stderr, and help/version are human-readable in any mode.
`--output text` overrides the non-TTY default.

The Rust library also contains a pure single-copy admission decision: create
only with a known source digest, skip only when bytes and like-algorithm
digests match, require explicit overwrite otherwise, and refuse ambiguous,
unsupported or unverifiable destinations even with overwrite. It consumes
verified digest values supplied by a future adapter; it computes no digest and
makes no statement about remote writes, race protection or current Drive state.
Offline tests exercise this decision directly, separately from the CLI's fail-
closed path.


## Fake Drive qualification

The library's injected transport exercises actual Drive v3 request paths and
field/query parameters without opening a socket: scoped parent traversal and
pagination, stable IDs after name lookup, and fixed-buffer binary media
streaming into caller-owned staging. It checks exact size and an established
SHA-256 implementation against provider metadata. Reject missing SHA-256,
unexpected identities, unapproved parents, duplicate names on resolution,
non-binary objects, malformed pagination, and corrupt or partial media.
A caller must discard staging on error and publish only on success; there is
no disk publisher or live transport.

The provider-injected write core reserves an ID before opening a session, saves
the session before sending media, and uses 8 MiB chunks (a multiple of
Google's 256 KiB alignment requirement). On retry it matches
the original intent and source digest, asks the provider for the actual offset,
and verifies the exact ID, size and SHA-256 separately before reporting success.
The offline suite loses the first or final acknowledgment, reloads a saved
receipt, resumes once with the same ID, and independently restores the original
bytes through the read adapter. It also tests expired sessions, bad offsets,
changed scope or source, failed receipt saves, and a mismatched provider digest.

The Unix receipt store uses a 0700 owner directory, 0600 owner files, no-follow
opens, an exclusive lock, file sync, atomic replacement, and directory sync.
A separate fixture child exits without unwinding after the fake server accepts
more than it acknowledged locally. The resumed invocation reopens the real disk
receipt and continues from the provider offset. This is process-exit recovery
on the tested filesystems, not a power-loss or any filesystem guarantee.
Use only a user-controlled local parent with no ACL delegating access.

The production backend is exercised end to end against a loopback fake
Drive server: `mb` binds or creates a root, resumable upload lands the
bytes, `ls`/`stat` report them, and a reverse `cp` verifies SHA-256 before
atomic publication (a second `cp` preserves the existing destination).
`--dryrun` is proven to make no remote mutation. Empty uploads, recursive
copy, batch sync, and `mv`/`rm` are not implemented or qualified.

The Drive write codec follows the official
[resumable upload guide](https://developers.google.com/workspace/drive/api/guides/manage-uploads)
and [ID allocation contract](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/generateIds).
A scripted raw exchange independently verifies POST initiation, exact bytes in
the Content-Range, 308 inclusive range recovery, and one exact-ID metadata
lookup after a lost acknowledgment. Only the documented creation-session
origin and path are admitted. Other session URI shapes are deliberately
unqualified; the client refuses them before sending bytes. The HTTP
transport (`src/http.rs`) is compiled into the binary and qualified by
loopback tests for query escaping, header/body bounds, dispatch and read
deadlines, no redirect following, and no replay after a dropped
connection. OAuth uses authorization code with PKCE (S256) over a
127.0.0.1 loopback callback; tokens are stored privately (0700/0600,
atomic replacement) and refreshed without overwriting the previous
token on failure.

## Owner-operated authentication and first transfer

One-time setup (Google Cloud Console, your personal project):

1. Enable the Drive API; create an OAuth client ID of type **Desktop app**.
2. Download the client JSON.

Then, with the Rust binary built (`make rust-build`):

```sh
./target/release/gcsf login --client-json ~/Downloads/client_secret_*.json --profile personal
./target/release/gcsf auth status --json --profile personal
./target/release/gcsf mb drive://gcsf-smoke --json --profile personal
./target/release/gcsf cp ./disposable.txt drive://gcsf-smoke/disposable.txt --json --profile personal
./target/release/gcsf cp drive://gcsf-smoke/disposable.txt ./restored.txt --json --profile personal
cmp ./disposable.txt ./restored.txt
```

The first `login` imports and persists the client under
`~/.gcsf/profiles/personal/` (0600); later invocations refresh
transparently, and bare `gcsf login` re-consents with the saved client.
Trash the smoke folder afterwards (never permanent-delete outside a
disposable test directory).

## Qualification evidence

- Loopback fake-Drive tests (`tests/backend.rs`) drive the real `Live`
  backend end to end: `mb`, resumable upload, `ls`/`stat`, verified
  download, identical no-op, stable-ID overwrite, zero-byte, nested
  auto-create, recursive tree round-trip, and nondeleting sync.
- `tests/fake-upload.rs` covers lost acknowledgments, expired sessions,
  checkpoint faults, and interrupted resumes.
- Native qualification: CI (`rust-groundwork.yml`) builds and tests
  macOS arm64 and both musl targets, verifying static ELF linkage.
- Live qualification is recorded only when a receipt exists in
  `docs/live-receipts/` (see the procedure below). A green offline
  suite is not a live claim.

## Owner-operated qualification procedure

One-time setup (Google Cloud Console, personal project):

1. Enable the Drive API; create an OAuth client ID of type **Desktop app**.
2. Download the client JSON.

Then:

```sh
make rust-build
./target/release/gcsf login --client-json ~/Downloads/client_secret_*.json --profile personal
./target/release/gcsf auth status --json --profile personal   # expect authenticated
./target/release/gcsf mb drive://gcsf-qualification --json --profile personal
printf 'qualification %s\n' "$(date -u +%FT%TZ)" > /tmp/gcsf-qualification.txt
./target/release/gcsf cp /tmp/gcsf-qualification.txt drive://gcsf-qualification/probe.txt --json --profile personal
./target/release/gcsf cp drive://gcsf-qualification/probe.txt /tmp/gcsf-qualification-restored.txt --json --profile personal
cmp /tmp/gcsf-qualification.txt /tmp/gcsf-qualification-restored.txt
```

Record the `--json` receipts (paths, IDs, checksums, timestamps) under
`docs/live-receipts/`. Trash the `gcsf-qualification` folder afterwards
(never permanent-delete outside a disposable test directory). A second
run of the `cp` is an identical no-op; `--overwrite` after editing the
local file keeps the same Drive ID.

## Letterboxd integration (P3, not yet wired)

The consumer lives in `~/repos/extensions/letterboxd-archive-cli` (TypeScript
crawler + shell watchdog). Its watchdog already produces a consistent
SQLite online backup every two hours to `letterboxd.sqlite.backup`.
The intended integration, per the roadmap, is an opt-in transport in
that repo: stage the backup plus a hash manifest in a separate job,
then `gcsf sync <stage> drive://archives/letterboxd/` (reverse `cp -r`
for restore). No gcsf-side change is needed; the CLI contract above is
the whole interface. Wiring it, and any crawl restart, is owner-gated
and out of scope here.

## Legacy retirement (P4, not started)

Swift/C/macFUSE sources, `Package.swift`, signing, and the fixture
server are untouched and remain the recovery oracle. Retirement is
owner-gated: only after a clean-host Rust qualification receipt, a
migration of any pending staged writes, and explicit acceptance.
