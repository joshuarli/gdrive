Prefix: GDRV
Next: 7

### GDRV-4 · P4 · Clear the remaining fleet lint findings

- **Area:** CI
- **Where:** .github/workflows; Makefile; README.md; docs/development.md
- **Problem:** `repomod lint --repo joshuarli/gdrive` still reports no shared compile cache, macOS tests that run with network access, and a release contract it does not recognize because the build runs inside `make`.
- **Recommendation:** Apply the fleet fixers one rule at a time. Check the result with a dispatched release, because the release workflow does not run on pull requests.
- **Fix with:** none
- **Effort:** M
