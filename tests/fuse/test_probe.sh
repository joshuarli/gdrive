#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$root/.work/tmp"
export TMPDIR="$root/.work/tmp"
exec python3 - "$root" <<'PY'
import errno
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time

root = Path(sys.argv[1])
work = Path(tempfile.mkdtemp(prefix='fuse-mount-', dir=root / '.work/tmp'))
mountpoint = work / 'mount'
mountpoint.mkdir()
binary = work / 'probe'
process = None

def terminated(signum, frame):
    raise SystemExit(128 + signum)

signal.signal(signal.SIGTERM, terminated)
signal.signal(signal.SIGHUP, terminated)

def mount_line():
    result = subprocess.run(['/sbin/mount'], check=True, capture_output=True, text=True)
    return next((line for line in result.stdout.splitlines() if f' on {mountpoint} (' in line), None)

try:
    flags = subprocess.run(['pkg-config', '--cflags', '--libs', 'fuse3'], check=True, capture_output=True, text=True)
    subprocess.run(['clang', '-DFUSE_DARWIN_ENABLE_EXTENSIONS=0', '-Wall', '-Wextra', '-Werror', str(root / 'tests/fuse/probe/mount.c'), *shlex.split(flags.stdout), '-o', str(binary)], check=True)
    signature = subprocess.run(['codesign', '-dv', '--verbose=2', str(binary)], check=True, capture_output=True, text=True).stderr
    if 'Signature=adhoc' not in signature or 'TeamIdentifier=not set' not in signature:
        raise RuntimeError('probe is not signed ad hoc without a developer team')
    entitlements = subprocess.run(['codesign', '-d', '--entitlements', '-', str(binary)], check=True, capture_output=True)
    if entitlements.stdout.strip():
        raise RuntimeError('probe unexpectedly contains entitlements')
    with (work / 'probe.log').open('w+') as log:
        process = subprocess.Popen([str(binary), str(mountpoint)], stdout=log, stderr=log)
        deadline = time.monotonic() + 20
        while (line := mount_line()) is None:
            if process.poll() is not None or time.monotonic() >= deadline:
                log.flush()
                log.seek(0)
                raise RuntimeError(f'probe did not mount: {log.read()}')
            time.sleep(0.05)
        if ', fskit,' not in line:
            raise RuntimeError(f'mount did not use FSKit: {line}')
        data = (mountpoint / 'probe').read_bytes()
        if data != b'gcsf macfuse probe\n':
            raise AssertionError(f'unexpected file bytes: {data!r}')
        try:
            (mountpoint / 'missing').stat()
        except OSError as error:
            if error.errno != errno.ENOENT:
                raise
        else:
            raise AssertionError('missing file did not return ENOENT')
        subprocess.run(['/sbin/umount', str(mountpoint)], check=True, timeout=15)
        if mount_line() is not None:
            raise RuntimeError('probe mount remains after unmount')
        if process.wait(timeout=15) != 0:
            log.flush()
            log.seek(0)
            raise RuntimeError(f'probe failed after unmount: {log.read()}')
        print('FSKit mount, exact read, ENOENT, and unmount passed without developer-team signing')
finally:
    if mount_line() is not None:
        subprocess.run(['/sbin/umount', '-f', str(mountpoint)], check=False, timeout=15)
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    if mount_line() is None:
        shutil.rmtree(work)
    else:
        print(f'mount cleanup failed; preserved {work}', file=sys.stderr)
PY
