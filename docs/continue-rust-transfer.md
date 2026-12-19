# Continue the Rust Drive CLI

Start with [roadmap](roadmap.md), [offline CLI contract](cli-contract.md) and
`make rust-test`. The Rust build, lint and test targets are explicit for now;
none run the legacy Swift code.

## Old macFUSE recovery boundary

Known-good source reference before the Rust split:
`fa32524b1cdbea846b67322f5d8adc592aa7d6e6`. Recover the source via a detached
checkout of that exact commit; do not substitute a newer branch. The cloud
lane did not access local mounts, Keychain, staged state, tokens or journals.
This is a source reference, not a promise that any legacy client can be rebuilt
on a clean host or that pending writes are safe to discard. Keep the existing
binary and state intact; defer source removal and any destructive local action
until the owner verifies all required legacy recovery is done or a usable
recovery artifact exists. See [legacy runtime contract](runtime-contract.md).

## Next offline mile

1. Reuse the HTTP/resume cases and expected Drive status semantics in the
   legacy Swift `DriveClientTests`/fake before adding new cases. Add a real
   injected Drive transport with fake-only tests, not a second public backend.
   Exercise list pagination, duplicate names, and wrong-root/unsupported
   objects before using a result to start transfer.
2. Route the same single-file planner through fake Drive with preserved
   copies on failed verification, uncertain create retries that reconcile by
   ID, and bounded resume/fresh-download cleanup. Exercise CLI receipt output
   against fake responses before plumbing authentication. Keep dry run
   non-mutating; never accept "backend unavailable" as a successful plan.
3. Verify the native Linux x86-64/aarch64 static musl and macOS arm64 build
   gates, including no Swift, FUSE or local credential dependencies in the
   new binary. Run the owner-operated credentials/consent and disposable
   Drive restore gate only after approval; don't restart the crawler.
4. After owner recovery and P3 acceptance, remove the legacy Swift/C and
   macFUSE from the product, retire their Make targets and preserve the exact
   source/artifact for recovery. Do not add a replacement mount.
