# GCSF

GCSF is an agent-first Google Drive transfer CLI with high-level
S3-style commands. Filesystem mounts are not part of the product.
See the [roadmap](docs/roadmap.md), [CLI contract](docs/cli-contract.md)
and [resumption notes](docs/continue-rust-transfer.md).

## Rust product (primary)

The Rust binary (`gcsf`) implements `login`, `auth status`, `mb`,
`ls`, `stat`, `cp` (single-file and `--recursive`, both directions)
and nondeleting `sync` against real Drive v3.

```sh
make build          # cargo build --release (native or musl on Linux)
make test           # cargo test --all-targets
make lint           # clippy -D warnings
make install INSTALL="$HOME/.local/bin"
```

Login uses OAuth with PKCE over a loopback callback; tokens and
client config live privately under `~/.gcsf/profiles/<name>/`.
No Swift, Xcode, macFUSE, or filesystem adapter is involved.

Live qualification evidence lives in
[`docs/live-receipts/`](docs/live-receipts/).

## Historical macFUSE recovery reference

The Swift/C implementation below is retained only as a recovery
oracle for any pending staged writes. It is not the product; use
the `legacy-*` Make targets (`legacy-build`, `legacy-test`,
`legacy-install`) if you ever need it. Do not depend on the mount.

## Requirements

- macOS 27 on Apple Silicon.
- macFUSE 5.5 or later with its FSKit backend available. Install macFUSE normally; do not enable the kernel extension.
- Xcode 27 and Swift 6.4 to build.
- `pkg-config` and macFUSE's libfuse3. `pkg-config --modversion fuse3` should report 3.18 or later.

## Build and install

```sh
make doctor
make release
make install INSTALL="$HOME/.local/bin"
```

`make install` copies `gcsf`, signs it with the local `GCSF Local Signing` identity, and prints the installed path. Set `SIGN_IDENTITY` to use another identity, or `SIGN_IDENTITY=-` for ad-hoc signing. Keep the binary on your `PATH`.

macOS authorizes keychain items by code signature, so rebuilding with a different signature asks for keychain access again. Signing every build with the same identity avoids that. `make sign` signs the debug binary for local tests.

## Set up and mount

```sh
gcsf setup
gcsf setup ~/Downloads/client_secret_....json
gcsf login
mkdir -p "$HOME/Volumes/gcsf-default"
gcsf mount -s default "$HOME/Volumes/gcsf-default"
```

`gcsf setup` opens the Google Drive API page and prints the steps that create a Desktop OAuth client. Google expires refresh tokens after seven days while an OAuth app is in Testing; run `gcsf login` again when needed.

`gcsf mount` stays in the foreground until unmount. From another terminal:

```sh
gcsf status
gcsf sync
gcsf umount -s default
```

`gcsf status` reports pending, committed, conflicted, and failed uploads. `gcsf sync` waits for the writes accepted before it started and exits nonzero while a failed or conflicted upload remains. Unmounting also synchronizes pending writes. A busy unmount may need `umount -f`; a forced unmount still synchronizes pending writes before the CLI exits.

`fsync` and `close` can succeed while an upload is still pending; neither promises remote completion. Use `gcsf sync` when you need Drive to acknowledge the data.

## Data and security

GCSF stores configuration, the metadata index, the writeback journal, staged bytes, and the control socket in `~/Library/Group Containers/group.com.joshuarli.gcsf`. Refresh tokens live in your login keychain; `gcsf logout <session>` removes one. The CLI runs unsandboxed as you and requires no entitlements.

The CLI migrates settings and sessions from `~/.config/gcsf` on `gcsf login` when the new configuration is absent. A refresh token stored by the removed FSKit extension in the group keychain is left untouched; run `gcsf login` to store an ordinary-process token.

Google Docs, Sheets, Slides, Drawings, and Sites are read-only. When a remote revision changes, writeback keeps the staged bytes and uploads a conflict copy instead of overwriting the original. Revision checks do not guarantee race-free overwrites. The live session does not run the change-feed loop, so remote changes may not appear automatically.

## Troubleshooting

- `mount: macFUSE mount failed ...` — install macFUSE 5.5 or later, enable its FSKit backend, and run `make doctor`.
- `status: not mounted` — no mounted process is serving the control socket. Start `gcsf mount`.
- `umount: no stored URL for <session>` — this CLI did not start that mount, or its ledger entry is gone. Unmount by path with `/sbin/umount` or `diskutil unmount`.
- Repeated keychain prompts — sign the binary with the same identity each time (`make sign` or `make install`).
- `Operation not supported` for chmod, hard links, or FIFOs; `Operation not permitted` for unsupported extended-attribute writes — the engine does not implement those operations, and the macFUSE FSKit backend maps an xattr `ENOTSUP` reply to `EPERM`.

## Testing

```sh
make test
tests/fuse/test_mounted.sh all
make test-live SESSION=default MOUNTPOINT="$HOME/Volumes/gcsf-default"
```

`test_mounted.sh all` uses a fake Drive for the mounted `basic`, `failure`, `parity`, and `durability` suites and the installed-CLI checks. `make test-live` signs the debug CLI and runs the live script, which modifies only a uniquely named directory on the owner's Drive and removes it before unmounting. `tests/fuse/test_probe.sh` checks the macFUSE mount foundation.

## License

GCSF is available under the [MIT license](LICENSE). macFUSE is a separate external component and is not bundled or redistributed; see its license before redistributing it.
