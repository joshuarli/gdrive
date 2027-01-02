# Development

Rust is pinned in `rust-toolchain.toml`. A macOS build also needs Zig on `PATH`, pinned in
`.github/tools.lock.json`, to compile the C of `ring`. It needs neither Xcode nor the command line
tools: it links against the stubs in `sdk/`, which Buildlib's
[darwin-sdk](https://github.com/laputa-systems/buildlib/blob/main/docs/darwin-sdk.md) writes.

```sh
make lint test
make install            # release build to ~/.local/bin
```

The suite needs no network or credentials. `tests/e2e` runs the real binary against a Drive and
token server on 127.0.0.1, with a fresh home directory per test.

CI tests static binaries on native x86_64 and aarch64 Linux. Reproduce it with Docker using
`make fetch-ci test-ci`. Dispatch the `ci` workflow to add macOS.

## Release

Dispatch the `release` workflow on `master` once CI is green for that commit:

```sh
gh workflow run release.yml --repo joshuarli/gdrive --ref master
```

It tests and builds all three targets, then publishes the prerelease `release-<commit>` with an
archive per target, the source and `SHA256SUMS`. It refuses to reuse an existing tag. Deploy it
with `sh sync tools gdrive` from [usr](https://github.com/joshuarli/usr).

## Live qualification

This writes to a real Drive account, so the owner runs or approves it:

```sh
gdrive auth status
gdrive mb drive://gdrive-qualification
head -c 20000000 /dev/urandom > probe
gdrive cp probe drive://gdrive-qualification/nested/
gdrive cp probe drive://gdrive-qualification/nested/    # action: skip
gdrive cp drive://gdrive-qualification/nested/probe restored
cmp probe restored
```

Then move the folder to the trash with `gdrive rb -r drive://gdrive-qualification`.

| Date | Revision | Result |
| --- | --- | --- |
| 2026-12-19 | before the rename, `master` | Sign-in and token refresh, `mb`, a 48-byte upload, an identical repeat without a new object, an overwrite that kept the object ID, automatic nested folders, and a byte-identical restore |
| 2026-12-20 | before the rename, `ddbf45b` | A 20,971,520-byte upload in three chunks, 2.9 s, and a byte-identical restore |
| 2026-12-20 | `release-40673b90` | The procedure above, an empty file both ways, a 160,000,000-byte upload killed at 16,777,216 bytes that resumed from that offset and kept its object ID, and Letterboxd snapshot publish, verify and restore with a synthetic archive, plain and compressed |
