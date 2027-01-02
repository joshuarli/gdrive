#!/bin/sh
# Check that a macOS release binary is for arm64 and starts. It can only need libraries that
# have a stub in sdk/, because the link fails for any other.
set -eu

binary=$1
file -b "$binary" | grep -qx 'Mach-O 64-bit executable arm64'
"$binary" --version
