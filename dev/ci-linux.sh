#!/bin/sh
# Runs inside the pinned musl toolchain image; see the Makefile's test-ci target.
set -eu

arch=$(uname -m)
target="$arch-unknown-linux-musl"
host=$(rustc --print host-tuple)
test "$host" = "$target"

export CARGO_NET_OFFLINE=true MUSL_TARGET="$target"
make rust-fmt
MUSL_BUILD_MODE="test" make rust-lint rust-test CARGO=musl-cargo RUST_TARGET="$target"
MUSL_BUILD_MODE=release-static make rust-build CARGO=musl-cargo RUST_TARGET="$target"

binary="$CARGO_TARGET_DIR/$target/release/gcsf"
digest=$(sha256sum "$binary")
verify-static-elf --machine "$arch" --sha256 "${digest%% *}" "$binary"
"$binary" --version
