#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
if [[ ( "${1:-}" != "basic" && "${1:-}" != "failure" && "${1:-}" != "parity" && "${1:-}" != "durability" && "${1:-}" != "cli" && "${1:-}" != "all" ) || "$#" != 1 ]]; then
    echo "usage: $0 basic|failure|parity|durability|cli|all" >&2
    exit 2
fi
mkdir -p "$root/.work/tmp"
export TMPDIR="$root/.work/tmp"
cd "$root"
if [[ "$1" == "cli" ]]; then
    exec bash "$root/tests/fuse/test_cli.sh"
fi
if [[ "$1" == "all" ]]; then
    for mode in basic failure parity durability cli; do
        "$0" "$mode"
    done
    echo "all mounted and CLI checks passed"
    exit 0
fi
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
    elif mode == 'parity':
        assert (mountpoint / 'existing.txt').read_bytes() == b'hello remote'
        many = sorted(os.listdir(mountpoint / 'many'))
        assert len(many) == 120, len(many)
        assert (mountpoint / 'same.txt').exists()
        assert (mountpoint / 'same.txt.1').exists()
        assert {(mountpoint / 'same.txt').read_bytes(), (mountpoint / 'same.txt.1').read_bytes()} == {b'first', b'second'}
        attribute = subprocess.run(['/usr/bin/xattr', '-p', 'user.gcsf.id', str(mountpoint / 'same.txt')], check=True, capture_output=True)
        assert attribute.stdout.strip()
        import ctypes
        library = ctypes.CDLL(None, use_errno=True)
        library.setxattr.argtypes = [
            ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p,
            ctypes.c_size_t, ctypes.c_uint32, ctypes.c_int,
        ]
        library.setxattr.restype = ctypes.c_int
        for name in [b'user.test', b'user.gcsf.id', b'com.apple.test']:
            ctypes.set_errno(0)
            result = library.setxattr(os.fsencode(mountpoint / 'same.txt'), name, b'value', 5, 0, 0)
            assert result == -1 and ctypes.get_errno() == errno.EPERM, (name, ctypes.get_errno())
        truncated = mountpoint / 'truncate.txt'
        fd = os.open(truncated, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'0123456789') == 10
        finally:
            os.close(fd)
        os.truncate(truncated, 4)
        assert truncated.read_bytes() == b'0123'
        os.truncate(truncated, 8)
        assert truncated.read_bytes() == b'0123' + bytes(4)
        def write_one(index):
            path = mountpoint / f'parallel-{index}.txt'
            body = f'parallel-{index}'.encode()
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
            try:
                assert os.write(fd, body) == len(body)
            finally:
                os.close(fd)
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=8) as pool:
            list(pool.map(write_one, range(8)))
        for operation, expected in [
            (lambda: os.link(mountpoint / 'same.txt', mountpoint / 'hard.txt'), (errno.ENOTSUP, errno.EPERM, errno.ENOSYS)),
            (lambda: os.mkfifo(mountpoint / 'fifo'), (errno.ENOTSUP, errno.EPERM, errno.ENOSYS)),
            (lambda: os.chmod(mountpoint / 'same.txt', 0o600), (errno.ENOTSUP,)),
        ]:
            try:
                operation()
                raise AssertionError('unsupported operation succeeded')
            except OSError as error:
                assert error.errno in expected, error.errno
    elif mode == 'durability':
        target = mountpoint / 'durable.txt'
        fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'local durable bytes') == len(b'local durable bytes')
            os.fsync(fd)
        finally:
            os.close(fd)
        draft = mountpoint / 'draft.txt'
        fd = os.open(draft, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'first draft') == 11
        finally:
            os.close(fd)
        temporary = mountpoint / 'draft.txt.tmp'
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'second draft') == 12
            os.fsync(fd)
        finally:
            os.close(fd)
        os.rename(temporary, draft)
        assert draft.read_bytes() == b'second draft'
        first = os.open(target, os.O_RDWR)
        second = os.open(target, os.O_RDWR)
        try:
            assert os.pwrite(first, b'ONE', 0) == 3
            assert os.pwrite(second, b'TWO', 3) == 3
        finally:
            os.close(first)
            os.close(second)
        assert target.read_bytes() == b'ONETWOdurable bytes'
        stamped = mountpoint / 'stamped.txt'
        fd = os.open(stamped, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        try:
            assert os.write(fd, b'stamp') == 5
        finally:
            os.close(fd)
        os.utime(stamped, (1767225661, 1767225661))
        assert int(stamped.stat().st_mtime) == 1767225661
        def write_concurrent(index):
            path = mountpoint / f'concurrent-{index}.txt'
            body = f'concurrent-{index}'.encode()
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
            try:
                assert os.write(fd, body) == len(body)
            finally:
                os.close(fd)
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=4) as pool:
            list(pool.map(write_concurrent, range(4)))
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

    if mode != 'failure':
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
    description = {
        'failure': 'failed staging rejects later writes and preserves remote bytes',
        'parity': 'mounted xattr errors, truncation, pagination, duplicates, and concurrent writes passed',
        'durability': 'mounted write, timestamps, multiple handles, replacement rename, concurrent files, and conflict copy passed',
    }.get(mode, 'mounted read, create, write, rename, remove, and fake Drive upload passed')
    print(description)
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
