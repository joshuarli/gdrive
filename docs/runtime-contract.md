# Runtime contract

The CLI, `GCSFHost.app`, and `GCSFExtension.appex` are separate processes. The existing native frontend is isolated in the `GCSFLegacyFSKit` package target; `GCSFCore` no longer imports FSKit or AppKit. The host embeds the extension. The CLI and extension access Drive and share the group `group.com.joshuarli.gcsf` for the app container and data-protection keychain. The entitlement files are under `Host/`, `Extension/`, and `Sources/gcsf-cli/`; `make doctor` checks their group identifiers against `RuntimeBoundary`. `UserKeychainRefreshTokenStore` provides a separate ordinary-process Keychain service. The CLI uses it; the legacy extension still uses the group store. A token stored only in the group store is left untouched, and the CLI reports a missing refresh token until `gcsf login` stores one for the ordinary process.

The `GCSFFUSE` target mounts through the installed macFUSE FSKit backend. The CLI mounts through this target with `gcsf mount -s <session> <mountpoint>` and stays in the foreground until unmount. The legacy FSKit frontend remains in `GCSFLegacyFSKit`, but the CLI no longer selects it. The mounted fake-Drive test exercises basic reads and writes, but the FUSE adapter is not ready for real data. After the mount loop ends, the CLI synchronizes pending uploads; an upload failure exits nonzero and leaves the staged bytes for the next mount. A mount does not upload while it is running. It rejects unsupported Apple extended-attribute writes rather than creating AppleDouble sidecars. After a write or truncate error, it rejects later mutations until unmount and remount; recovery may require a forced unmount. A partial staged-file write leaves the prior staged file intact. The engine’s separate journal and metadata updates still have crash windows that need to be closed before real-data use.

The extension needs `com.apple.developer.fskit.fsmodule` and the CLI needs `com.apple.developer.fskit.mount`. The checked-in build disables code signing. A signed mount, extension registration, and extension access to the keychain and container have not been verified. `make doctor OPEN_SETTINGS=1` opens the filesystem extensions settings.

## Storage

The shared container is `~/Library/Group Containers/group.com.joshuarli.gcsf`. `RuntimeBoundary` defines the filenames for configuration, metadata index, writeback journal, staging directory, and cache directory. Refresh tokens are generic-password items in the data-protection keychain, keyed by session name. `make clean` does not remove the container or keychain items.

The caller supplies the state directory to `LiveSession.production` and `GCSFCommandEnvironment`; the legacy extension and CLI pass their group container. A live session identifies the Drive root before opening its index and journal. It refuses a state directory bound to another root, or an unbound index that already contains user files. A missing configuration or refresh token fails with `ENXIO`. `FileSystemEngine.refreshDirectory` imports previously unseen Drive children, including paginated results, without replacing pending local writes. It does not update or remove existing index entries. The production session does not attach the disk cache or start a change-feed loop.

## Writeback

The journal records `staged`, `journaled`, `committed`, and `conflicted` states. On a changed remote revision, writeback preserves the staged bytes and uploads a conflict copy instead of overwriting the original. Revalidation does not guarantee race-free overwrites. Synchronization fails while dirty bytes remain unuploaded; a local journal alone is not success.

The engine persists duplicate-name suffixes in the index, so an existing assigned name does not change when an earlier Drive ID appears.
