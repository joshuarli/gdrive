#!/bin/sh
# Test, build and verify the static Linux binary inside the pinned musl
# toolchain image. Run by `make test-ci`.
set -eu

arch=$(uname -m)
target="$arch-unknown-linux-musl"
test "$(rustc --print host-tuple)" = "$target"

export CARGO_NET_OFFLINE=true MUSL_TARGET="$target" TMPDIR=/tmp
MUSL_BUILD_MODE="test" musl-cargo test --locked --target "$target" --all-targets
MUSL_BUILD_MODE=release-static musl-cargo build --locked --target "$target" --profile dist

binary="$CARGO_TARGET_DIR/$target/dist/gdrive"
digest=$(sha256sum "$binary")
verify-static-elf --machine "$arch" --sha256 "${digest%% *}" "$binary"
"$binary" --version
install -m 755 "$binary" "/out/gdrive-$target-static"
