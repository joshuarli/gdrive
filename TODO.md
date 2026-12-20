Prefix: GDRV
Next: 5

### GDRV-1 · P2 · Run the live qualification on a released gdrive

- **Area:** Release
- **Where:** docs/development.md, "Live qualification"
- **Problem:** The live runs on record predate the rename and the rewritten profile store. The loopback suite covers the same behavior, but not Google's real endpoints.
- **Recommendation:** The owner runs the procedure with an installed release and adds a row to the table, without account or object identifiers.
- **Fix with:** none
- **Effort:** S

### GDRV-2 · P3 · Remove the pre-rename profile import

- **Area:** Profiles
- **Where:** src/migrate.rs; src/profile.rs; tests/e2e/profile.rs; docs/design.md
- **Problem:** The import of `~/.gcsf` is a one-time path that stays in the product.
- **Recommendation:** Delete it, and the old directories, once no host has a `~/.gcsf` profile that was not imported.
- **Fix with:** delete
- **Effort:** S

### GDRV-3 · P3 · Create one folder when two uploads need the same missing one

- **Area:** Transfers
- **Where:** src/transfer.rs, `parent()`
- **Problem:** Missing Drive folders are created before any lock is taken. Two processes uploading into the same missing folder can each create it. Later commands then fail with `conflict` until a person trashes one.
- **Recommendation:** Hold a local lock for the profile, parent and folder name across the lookup and the creation. Cover it in `tests/e2e` with two processes.
- **Fix with:** none
- **Effort:** S

### GDRV-4 · P4 · Clear the remaining fleet lint findings

- **Area:** CI
- **Where:** .github/workflows; Makefile; README.md; docs/development.md
- **Problem:** `repomod lint --repo joshuarli/gdrive` still reports no shared compile cache, macOS tests that run with network access, and a release contract it does not recognize because the build runs inside `make`.
- **Recommendation:** Apply the fleet fixers one rule at a time. Check the result with a dispatched release, because the release workflow does not run on pull requests.
- **Fix with:** none
- **Effort:** M
