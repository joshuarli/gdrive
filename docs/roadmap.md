# Roadmap

No campaign is active. Open work is in [work/tickets](../work/tickets).

## Handoff, 2026-12-27

The owner stopped the fleet mission on 2026-12-27.

- **Done:** [PR 16](https://github.com/joshuarli/gdrive/pull/16), merged as `82983ee7a53b1ed15f65843eace132d3d31fecca` (GDRV-5 to GDRV-8). No person has reviewed it.
- **Tested:** `make test` and `make lint`, about 2,950 random runs against a stand-in Drive, and GitHub's Linux jobs on x86-64 and arm64.
- **Not tested:** macOS, whose job runs only when `ci` is started by hand, and a real Drive account.
- **Not released:** the newest release is older than these fixes.
- **Next:** start `ci` by hand for macOS. Then the owner decides on a release ([GDRV-11](../work/tickets/GDRV-11.json)) and runs the [live qualification](development.md#live-qualification).
