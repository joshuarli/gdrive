#!/bin/sh
# Check that a macOS release binary runs natively and needs only the system.
set -eu

binary=$1
test "$(lipo -archs "$binary")" = arm64
linked=$(otool -L "$binary" | tail -n +2)
printf '%s\n' "$linked"
if printf '%s\n' "$linked" | grep -Ev '^[[:space:]]+(/usr/lib/|/System/Library/)'; then
  echo "links a library that macOS does not provide" >&2
  exit 1
fi
if printf '%s\n' "$linked" | grep -Eiq 'swift|fuse'; then
  echo "links Swift or a filesystem adapter" >&2
  exit 1
fi
"$binary" --version
