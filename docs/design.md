# Design

gdrive is one synchronous executable over the Drive v3 REST API. It replaced a macFUSE
filesystem, whose last revision is `db40900b600dfc200ff196d44eac3a11ef47a65b`.

## Boundaries

gdrive copies files. It will not mount or emulate a filesystem, watch for changes, run as a
service, speak the S3 protocol, support other clouds, or grow into a backup system. A consumer
that needs a schedule, retention or consistent database snapshots provides them itself. Moving
Drive files and syncing from Drive wait for a consumer that needs them.

Removal goes only to Drive's trash, so a mistaken `rm` can be undone in Drive. gdrive will not
delete permanently or empty the trash. `rm` refuses a bare alias, because
`rm -r "drive://archives/$name"` with an empty variable would otherwise trash the whole root.
Removing a root takes its own command, `rb`.

## State

Profiles live in `$XDG_CONFIG_HOME/gdrive/profiles/NAME/profile.json`. One file holds the account,
its OAuth client, token and root bindings, and is replaced atomically under a lock. No crash or
concurrent command can therefore pair one account's credentials with another's folders. A sign-in
with a different account is refused instead of reusing the profile.

Resumable uploads live in `$XDG_STATE_HOME/gdrive/profiles/NAME/uploads/`, one locked directory
per destination, removed once the upload is verified. They contain upload session URLs, which
grant write access, so they are private like the profile.

Both trees are created with modes 0700 and 0600, plus any setgid bit a directory inherits. gdrive
refuses to read them if another user could have written them. The file modes are the only
protection, which is what lets unattended Linux hosts work without a keyring.

The first command that finds no profile imports one from `~/.gcsf/profiles/NAME`, the layout
used before the project was renamed, including unfinished uploads. It validates and reads back
the copy and leaves the original alone.

## Uploads

Drive allows several files with one name, so a blind retry can create duplicates. gdrive reserves
an object ID and saves it before it opens a resumable session. After any interruption it looks up
that ID first, then asks the session how many bytes arrived. It sends 8 MiB chunks and saves its
position after each. A per-destination lock, taken before looking for an existing file, keeps
concurrent uploads from this host from creating it twice.

Replacing a file uploads new content to the same ID.

## Downloads

Bytes stream into a private temporary file in the destination directory while being hashed. The
file is synced, then linked or renamed into place. A killed download leaves that temporary file,
and the next copy to the same destination reuses it.

Drive names can contain anything, including `../`. Names that are unsafe locally, and siblings with
equal names, fail the whole tree before anything is written. Names that differ on Drive but collide
on a case-insensitive filesystem fail individually.
