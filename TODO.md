Prefix: GDRV
Next: 12

### GDRV-4 · P4 · Clear the remaining fleet lint findings

- **Area:** CI
- **Where:** .github/workflows; Makefile; README.md; docs/development.md
- **Problem:** `repomod lint --repo joshuarli/gdrive` still reports no shared compile cache, macOS tests that run with network access, and a release contract it does not recognize because the build runs inside `make`.
- **Recommendation:** Apply the fleet fixers one rule at a time. Check the result with a dispatched release, because the release workflow does not run on pull requests.
- **Fix with:** none
- **Effort:** M

## Handoff, 2026-12-27

The fleet mission stopped on 2026-12-27, on the owner's word. No work on gdrive is open and nothing is running.

- **Done:** [PR 16](https://github.com/joshuarli/gdrive/pull/16) at `7922acf86f2db05f2a9f3c9aaa64ad0ce0691802`, merged as `82983ee7a53b1ed15f65843eace132d3d31fecca`. A file that changes during its upload no longer replaces the good copy on Drive, an upload goes on when Drive refuses its old session, two commands no longer create one new root twice, and the exit code survives a closed standard error (GDRV-5 to GDRV-8). The fleet's coordinator, a Claude session, read it. No person has.
- **Tested:** `make test` and `make lint` with the locked crates, about 2,950 random runs against a stand-in Drive with no fault but the double folder below, and GitHub's Linux jobs on x86-64 and arm64.
- **Not tested:** macOS, whose job runs only when `ci` is started by hand, and a real Drive account.
- **Not released:** the newest release is older than these fixes.
- **Next step:** start `ci` by hand for macOS, then the owner decides on a release and runs the [live qualification](docs/development.md#live-qualification). GDRV-4 is the only open ticket.

Seen and not fixed:

- A new folder can appear twice on Drive when a command is killed while it creates the folder and another command starts at that moment (1 of 700 random runs). Later commands report `conflict` until one of the two is in the trash.
- By reading only: an upload that is killed after the file changed, and resumed after the file went back to its first content, could store a mix of both. The command that was killed had not reported success.
- By reading only: two profiles for one Google account on one machine don't share the upload lock, so both can create the same file.

Open choices for the owner:

- `gdrive cp LINK drive://...` uploads the file that a symbolic link points to, though the README says that copying refuses links. Trees do refuse them.
- `gdrive sync` uploads a `.gdrive-*.partial` file that a killed download left in the folder.

### GDRV-9 · P4 · Decide direct symbolic link copy semantics

- **Area:** Copy
- **Where:** README.md; copy implementation
- **Blocked by:** owner: decision:GDRV-9/symlink
- **Problem:** A direct symbolic link is followed even though the documented copy contract refuses links. The handoff records the choice; the fleet mission remains stopped.
- **Recommendation:** Keep the existing stop until the owner decides.
- **Fix with:** none
- **Effort:** S

### GDRV-10 · P4 · Decide whether sync uploads interrupted download files

- **Area:** Sync
- **Where:** sync implementation
- **Blocked by:** owner: decision:GDRV-10/partial
- **Problem:** Sync uploads `.gdrive-*.partial` files left by killed downloads. The handoff records the choice; the fleet mission remains stopped.
- **Recommendation:** Keep the existing stop until the owner decides.
- **Fix with:** none
- **Effort:** S

### GDRV-11 · P4 · Decide release after macOS qualification

- **Area:** Release
- **Where:** docs/development.md
- **Blocked by:** owner: decision:GDRV-11/release
- **Problem:** The handoff reserves the release choice to the owner after macOS qualification. A real Drive qualification requires separate approval.
- **Recommendation:** Qualify the exact candidate before requesting a release decision.
- **Fix with:** none
- **Effort:** S
