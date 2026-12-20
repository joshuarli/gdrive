# gdrive

A command-line tool that copies files to and from Google Drive, built for agents and
unattended jobs. Every upload and download is verified against Drive's checksum, an
interrupted upload resumes, and nothing is ever deleted permanently.

## Install

Hosts managed by [usr](https://github.com/joshuarli/usr) install it with
`sh sync tools gdrive`. Otherwise download the archive for your platform and
`SHA256SUMS` from the [latest prerelease](https://github.com/joshuarli/gdrive/releases).
Builds exist for macOS on Apple silicon and for Linux on x86_64 and aarch64 (static).

## Sign in

Create a Desktop app OAuth client in Google Cloud with the Drive API enabled, then sign in
once per Google account:

```sh
gdrive login --client-json client_secret.json
gdrive auth status
```

Only `login` opens a browser. gdrive asks for the `drive.file` scope, so it sees only files
and folders it created itself.

## Copy files

A root alias such as `archives` names one top-level Drive folder:

```sh
gdrive mb drive://archives
gdrive cp backup.sqlite.zst drive://archives/letterboxd/
gdrive ls drive://archives/letterboxd/
gdrive stat drive://archives/letterboxd/backup.sqlite.zst
gdrive cp drive://archives/letterboxd/backup.sqlite.zst ./restored.sqlite.zst
gdrive cp -r drive://archives/letterboxd/ ./letterboxd/
gdrive sync ./export drive://archives/export/
gdrive rm drive://archives/letterboxd/backup.sqlite.zst
```

`gdrive --help` is the complete reference. Use `--profile NAME` or `GDRIVE_PROFILE` to
choose between accounts, and `--dryrun` to see what a command would do.

## Use it from scripts

When output is not a terminal, each command prints one JSON document. The exit code says
whether to sign in, retry, or stop. The [CLI contract](docs/cli-contract.md) defines both.

## Safety and limits

- A file whose content differs is replaced only by `sync` or with `--overwrite`. Drive keeps
  its ID.
- `sync` uploads only and never removes anything from Drive.
- `rm` and `rb` move things to Drive's trash, where you can restore them until Drive purges
  them after 30 days. gdrive cannot delete permanently or empty the trash.
- Copying refuses Google Docs, shortcuts and symbolic links.
- Drive has no compare-and-swap. If another program changes a file while gdrive replaces it,
  the last write wins.
- Back up a database from a snapshot, never from its live files.
- It does not mount Drive, run in the background, or support other storage services.

See [development](docs/development.md) to build it. [MIT license](LICENSE).
