#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
if [[ ( "${1:-}" != "basic" && "${1:-}" != "failure" ) || "$#" != 1 ]]; then
    echo "usage: $0 basic|failure" >&2
    exit 2
fi
mkdir -p "$root/.work/tmp"
export TMPDIR="$root/.work/tmp"
cd "$root"
swift build --product gcsf-fuse-fixture
exec python3 - "$root" "$1" <<'PY'
import errno
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

root = Path(sys.argv[1])
mode = sys.argv[2]
work = Path(tempfile.mkdtemp(prefix='fuse-mounted-', dir=root / '.work/tmp'))
mountpoint = work / 'mount'
container = work / 'state'
mountpoint.mkdir()
container.mkdir()
process = None
succeeded = False
log = (work / 'fixture.log').open('w+')

def terminated(signum, frame):
    raise SystemExit(128 + signum)

signal.signal(signal.SIGTERM, terminated)
signal.signal(signal.SIGHUP, terminated)

def mounted():
    result = subprocess.run(['/sbin/mount'], check=True, capture_output=True, text=True)
    return any(f' on {mountpoint} (' in line and ', fskit,' in line for line in result.stdout.splitlines())

try:
    process = subprocess.Popen([str(root / '.build/debug/gcsf-fuse-fixture'), str(mountpoint), str(container), mode], stdout=log, stderr=log)
    deadline = time.monotonic() + 20
    while not mounted():
        if process.poll() is not None or time.monotonic() >= deadline:
            log.flush()
            log.seek(0)
            raise RuntimeError(f'fixture did not mount: {log.read()}')
        time.sleep(0.05)
    if mode == 'failure':
        target = mountpoint / 'existing.txt'
        assert target.read_bytes() == b'hello remote'
        (container / 'fail-write').touch()
        try:
            fd = os.open(target, os.O_RDWR)
            try:
                try:
                    os.pwrite(fd, b'bad', 0)
                    raise AssertionError('failed write unexpectedly succeeded')
                except OSError as error:
                    assert error.errno == errno.EIO, error
            finally:
                os.close(fd)
        finally:
            (container / 'fail-write').unlink()
        fd = os.open(target, os.O_RDWR)
        try:
            try:
                os.pwrite(fd, b'new', 0)
                raise AssertionError('write after staging failure unexpectedly succeeded')
            except OSError as error:
                assert error.errno == errno.EIO, error
        finally:
            os.close(fd)
        subprocess.run(['/sbin/umount', '-f', str(mountpoint)], check=True, timeout=15)
    else:
        assert 'existing.txt' in os.listdir(mountpoint)
        assert (mountpoint / 'existing.txt').read_bytes() == b'hello remote'
        attribute = subprocess.run(['/usr/bin/xattr', '-p', 'user.gcsf.id', str(mountpoint / 'existing.txt')], check=True, capture_output=True)
        assert attribute.stdout == b'f1\n'
        try:
            (mountpoint / 'missing').stat()
            raise AssertionError('missing path unexpectedly exists')
        except OSError as error:
            assert error.errno == errno.ENOENT, error
        temporary = mountpoint / 'temporary.txt'
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'hello local') == 11
        finally:
            os.close(fd)
        assert temporary.read_bytes() == b'hello local'
        os.rename(temporary, mountpoint / 'created.txt')
        assert (mountpoint / 'created.txt').read_bytes() == b'hello local'
        replacement = mountpoint / 'replacement.txt'
        fd = os.open(replacement, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        os.close(fd)
        os.rename(mountpoint / 'created.txt', replacement)
        assert replacement.read_bytes() == b'hello local'
        os.rename(replacement, mountpoint / 'created.txt')
        removed = mountpoint / 'removed.txt'
        fd = os.open(removed, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        os.close(fd)
        removed.unlink()
        directory = mountpoint / 'empty-dir'
        directory.mkdir()
        directory.rmdir()

    if mode == 'basic':
        unmount = subprocess.run(['/usr/sbin/diskutil', 'unmount', str(mountpoint)], capture_output=True, text=True, timeout=15)
        if unmount.returncode:
            holders = subprocess.run(['/usr/sbin/lsof', str(mountpoint)], capture_output=True, text=True, timeout=10)
            raise RuntimeError(f'unmount failed: {unmount.stderr}; holders: {holders.stdout} {holders.stderr}')
    if process.wait(timeout=20) != 0:
        log.flush()
        log.seek(0)
        raise RuntimeError(f'fixture failed to verify remote state: {log.read()}')
    if mounted():
        raise RuntimeError('fixture remains mounted')
    succeeded = True
    print('failed staging rejects later writes and preserves remote bytes' if mode == 'failure' else 'mounted read, create, write, rename, remove, and fake Drive upload passed')
except BaseException:
    log.flush()
    log.seek(0)
    print(log.read(), file=sys.stderr)
    raise
finally:
    if mounted():
        subprocess.run(['/sbin/umount', '-f', str(mountpoint)], check=False, timeout=15)
    if process is not None and process.poll() is None:
        process.kill()
        process.wait(timeout=5)
    log.close()
    if not mounted() and succeeded:
        shutil.rmtree(work)
    else:
        print(f'fixture preserved at {work}', file=sys.stderr)
PY
