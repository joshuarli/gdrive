# Offline Rust CLI groundwork

The new Rust binary is named `gcsf`. It has no live Drive transport, network or
credential access yet. It recognizes `cp`, `ls`, and `stat`, checks their operands,
then returns a typed `backend_unavailable` error. It does not simulate a
successful upload or a dry-run plan. Help and version return success.

```sh
make rust-test
make rust-build RUST_TARGET=x86_64-unknown-linux-musl
target/x86_64-unknown-linux-musl/release/gcsf --help
target/x86_64-unknown-linux-musl/release/gcsf cp ./archive.sqlite.zst drive://archives/letterboxd/ --dryrun --json
```

Local paths and Drive URIs are distinct operands. `cp` takes exactly one of
each; a trailing slash or bare alias marks a directory operand, and a download
requires an exact remote object. `--` permits local paths that begin with a dash.
No recursive copy, streaming, remote-to-remote copy, aliases configured on Drive,
or actual provider I/O ships here.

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
the session before sending media, and uses 256 KiB chunks. On retry it matches
the original intent and source digest, asks the provider for the actual offset,
and verifies the exact ID, size and SHA-256 separately before reporting success.
The offline suite loses the first or final acknowledgment, reloads a saved
receipt, resumes once with the same ID, and independently restores the original
bytes through the read adapter. It also tests expired sessions, bad offsets,
changed scope or source, failed receipt saves, and a mismatched provider digest.

This is a fixture roundtrip for a nonempty immutable archive, not a live or
disk-durable result. Empty uploads fail explicitly, upload acknowledgments are
typed by the injected provider, and the receipt store in tests is in memory.
No OAuth, production HTTP transport, filesystem publication, overwrite or
batch sync is implemented. CLI operations that need a backend still fail closed.
