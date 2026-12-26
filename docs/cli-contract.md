# CLI contract

`gdrive --help` lists every command and option. This page defines what callers can rely on.

## Operands

A remote operand is `drive://ALIAS/PATH`. `ALIAS` is a root that `gdrive mb` bound to one Drive
folder ID in the selected profile. Percent-encode everything in a path segment except ASCII
letters, digits and `-._~`. Names are compared exactly, with no case or Unicode folding. Empty
segments, `.`, `..`, control characters, slashes and backslashes are invalid.

A bare alias or a trailing `/` means a folder. Copying a file to a folder keeps its name. A
local operand is a folder when it exists as a directory or ends in `/`. `--` ends options.

The profile is `--profile`, then `GDRIVE_PROFILE`, then `default`.

## Output

Standard output is JSON unless it is a terminal. `--json` and `--output json|text` override
that. JSON mode prints exactly one document on standard output, also on failure, and nothing on
standard error.

```json
{"schema_version":1,"operation":"cp","outcome":"verified","result":{"action":"create","id":"...","name":"backup.zst","kind":"binary","bytes":1024,"sha256":"..."}}
```

| `outcome` | Meaning |
| --- | --- |
| `authenticated` | `login` or `auth status`: `result` has `profile`, `account`, `scope` and `roots` |
| `verified` | Done, and checked against Drive |
| `planned` | `--dryrun`: nothing changed. `id` is null for an object that does not exist yet |
| `partial` | Some files of a tree failed; exit code 10 |
| `failed` | Nothing to report but `error` |

`action` is `create`, `replace`, `skip` (nothing was left to do), `bind` (`mb` adopted an existing
folder) or `trash` (`rm` and `rb`). A successful copy always carries the Drive object's `id`,
`bytes` and `sha256`. `sha256` is null for folders and for old objects that only have an MD5.

`ls` returns an array of objects with a percent-encoded `path` relative to the listed folder.
Recursive `ls` lists files, not folders.

`cp --recursive` and `sync` return `summary` counts, `create_folders` (dry runs only) and
`entries`. Each entry has `path` and `outcome`: `verified`, `planned`, `failed` with an
`error`, or `not_attempted`.

A failure's `error` has `category`, `message` and `retryable`, and `candidate_ids` when several
Drive objects share a name. `request` repeats the direction and options without names or paths.
Messages may change; match on `category` or the exit code.

| Exit code | `category` | What to do |
| --- | --- | --- |
| 0 | | |
| 1 | | Standard output could not be written |
| 2 | `usage` | Fix the command |
| 4 | `auth` | A person must run `gdrive login` |
| 5 | `not_found` | The object, or the root alias, does not exist |
| 6 | `conflict` | Content differs, a name is ambiguous, a root is not empty, or another process is copying the same file |
| 7 | `retryable_transfer` | Run the same command again |
| 8 | `integrity` | Bytes do not match, or Drive has no checksum |
| 9 | `local`, `quota`, `unsupported`, `rejected` | Read the message |
| 10 | | Inspect `entries`; running the command again skips what succeeded |

An interrupted process dies by the signal and prints nothing.

## Guarantees

- `verified` is reported only after Drive returned the expected size and SHA-256 for that exact
  object ID.
- Repeating a successful copy writes nothing. Repeating an interrupted upload continues after the
  last byte Drive confirmed, unless the source changed.
- An upload stores the content the source had when the command read it first. When the source loses
  that content while it is sent, the command fails with `local` and the Drive file stays as it
  was. Run it again to send the new content.
- A download appears at its destination only once verified, with mode 0600.
- A tree is enumerated completely before its first write. Unreadable directories, symbolic links
  and names that cannot be represented fail the command with nothing changed.
- A tree copy transfers files. A folder without any files is not created at the destination, and
  the result does not mention it.
- A tree copy continues past a failed file. It stops early after an authentication or quota
  failure, or three retryable failures in a row.
- `rm` and `rb` only move objects to Drive's trash. `verified` then means Drive reported that exact
  object ID as trashed. Drive purges the trash after 30 days.
- A trashed folder takes everything below it along. That includes files added by people or other
  programs, which gdrive cannot see and does not count when `rb` checks for an empty folder.
- A failed `rm` or `rb` may still have reached Drive, and both are safe to repeat. If the first
  `rm` took effect, the repeat exits 5. `rb` unbinds every alias of the folder, and only once the
  folder is in the trash.
- `auth status` is offline. It proves that credentials are saved, not that Google still accepts
  them.

## Testing a consumer

`GDRIVE_LOOPBACK_PORT` sends every request to a test server on that port of 127.0.0.1. It works
only with a profile whose OAuth client ID is `loopback`, so it cannot redirect real credentials.
