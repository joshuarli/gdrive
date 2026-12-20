# Live qualification receipt — 2026-12-19

Owner-operated against `joshua.r.li.98@gmail.com` (Desktop client
`171410994284…`, project `default-512823`). All commands
`--profile personal` against the release binary built from `master`.

- `login` — `authenticated`, account `joshua.r.li.98@gmail.com`,
  scope `drive.file userinfo.email openid` (id_token account claim
  verified on the first consent; refresh grant re-proven after).
- `auth status` — authenticated, same account and scope.
- `mb drive://gcsf-qual` — created folder `1wQN0UuvIfqMSnLDRk3PP5hSptP0DaPOj`.
- Upload `qual.txt` (48 B) — `verified`, id `1GVZ-5X2mWc3O8ANoXDbluIC2bD16XEbn`.
- Identical re-upload — same ID, no new object.
- `--overwrite` with v2 content (30 B) — same ID, new size.
- Nested `drive://gcsf-qual/deep/deeper/qual.txt` — intermediate folders auto-created.
- Restore — `verified`, `cmp` byte-identical; SHA-256
  `86b5276b7af5fd6b2746f4ea4e82e2305bb273741008bfcc2b1b64e0ada9d9d9`
  (matches the v2 source).

Cleanup: all four objects trashed via the Drive API; the `gcsf-qual`
root binding removed from `~/.gcsf/profiles/personal/config.json`.
