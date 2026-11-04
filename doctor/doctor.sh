#!/bin/bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

os=$(sw_vers -productVersion)
xcode=$(xcodebuild -version 2>&1)
swift_ver=$(swift --version 2>&1)
arch=$(uname -m)
fuse_bundle=/Library/Filesystems/macfuse.fs
failure=0

printf 'OS: %s\n' "$os"
printf 'Xcode: %s\n' "$xcode"
printf 'Swift: %s\n' "$swift_ver"
printf 'arch: %s\n' "$arch"

if [[ -f "$fuse_bundle/Contents/version.plist" ]]; then
    fuse_version=$(plutil -extract CFBundleShortVersionString raw "$fuse_bundle/Contents/version.plist" 2>/dev/null || echo unknown)
else
    fuse_version=missing
fi
printf 'macFUSE: %s\n' "$fuse_version"

if modversion=$(pkg-config --modversion fuse3 2>/dev/null); then
    libdir=$(pkg-config --variable=libdir fuse3 2>/dev/null || echo /usr/local/lib)
    printf 'libfuse3: %s (%s)\n' "$modversion" "$libdir"
else
    modversion=
    libdir=
    printf 'libfuse3: missing (pkg-config fuse3 failed)\n'
fi

if [[ "${OPEN_SETTINGS:-}" == "1" ]]; then
    open /Library/PreferencePanes/macFUSE.prefPane 2>/dev/null || {
        open "x-apple.systempreferences:com.apple.ExtensionsPreferences" 2>/dev/null || true
    }
fi

if [[ "$fuse_version" == "missing" ]]; then
    echo "install macFUSE 5.5 or later; its FSKit backend mounts GCSF" >&2
    failure=1
elif ! printf '%s\n' "$fuse_version" | awk -F. '{ exit !($1 > 5 || ($1 == 5 && $2 >= 5)) }'; then
    echo "macFUSE $fuse_version is older than 5.5" >&2
    failure=1
fi

if [[ -z "$modversion" ]]; then
    echo "libfuse3 is missing; install macFUSE 5.5 or later" >&2
    failure=1
elif ! printf '%s\n' "$modversion" | awk -F. '{ exit !($1 > 3 || ($1 == 3 && $2 >= 18)) }'; then
    echo "libfuse3 $modversion is older than 3.18" >&2
    failure=1
elif [[ ! -e "$libdir/libfuse3.dylib" ]]; then
    echo "libfuse3.dylib is missing from $libdir" >&2
    failure=1
fi

boundary="$root/Sources/GCSFCore/Contract/RuntimeBoundary.swift"
constant=$(rg -N -o 'public static let sharedGroupIdentifier = "([^"]+)"' -r '$1' "$boundary")
matches=$(rg -c 'public static let sharedGroupIdentifier = "' "$boundary")
if [[ -z "$constant" || "$matches" != "1" ]]; then
    echo "sharedGroupIdentifier is not one constant" >&2
    failure=1
else
    printf 'state container: ~/Library/Group Containers/%s\n' "$constant"
fi

[[ "$os" == 27* ]] || { echo "macOS 27 is required" >&2; failure=1; }
[[ "$xcode" == *"Xcode 27"* ]] || { echo "Xcode 27 is required to build" >&2; failure=1; }
[[ "$swift_ver" == *"Swift version 6.4"* ]] || { echo "Swift 6.4 is required to build" >&2; failure=1; }
[[ "$arch" == "arm64" ]] || { echo "arm64 is required" >&2; failure=1; }

if [[ "$failure" != "0" ]]; then
    exit 1
fi

echo "toolchain and macFUSE runtime are ready"
