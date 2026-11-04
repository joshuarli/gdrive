# GCSF

GCSF is a macOS filesystem for a Google Drive account, implemented with FSKit.

The native mount has not been verified with a signed extension. The checked-in build disables signing, and the repository does not currently provide a signed installer. Mounting requires Apple provisioning for `com.apple.developer.fskit.fsmodule` and `com.apple.developer.fskit.mount`.

## Set up and mount

With a signed CLI and registered extension available on macOS 27, run `gcsf login` before setup if you need to migrate legacy settings and tokens. Then run:

```sh
gcsf setup
gcsf setup ~/Downloads/client_secret.json
gcsf login
gcsf mount -s default
```

`gcsf setup` opens Google Cloud and prints instructions for creating a Desktop OAuth client. Use the downloaded filename in the second command. Google expires refresh tokens after seven days while an OAuth app is in Testing; run `gcsf login` again when needed.

The default session is named `default`. `gcsf mount` prints the URL returned by macOS. Unmount it with `gcsf umount -s default`. Use `gcsf --help` for the other session commands.

## Configuration and data

GCSF stores configuration in `~/Library/Group Containers/group.com.joshuarli.gcsf/config.json` and refresh tokens in the data-protection keychain. Login migrates the legacy `~/.config/gcsf` settings and sessions when the new configuration is absent. Setup creates the new configuration, so it must follow migration.

Google Docs, Sheets, Slides, Drawings, and Sites are read-only. When a remote revision has changed, writeback keeps staged bytes and creates a conflict copy. Revision checking does not guarantee race-free overwrites. The live session does not start the change-feed loop, so remote changes may not appear automatically.

## Help and license

Report problems in the [issue tracker](https://github.com/joshuarli/gcsf/issues). GCSF is available under the [MIT license](LICENSE).
