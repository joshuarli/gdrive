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
import threading
import time

root = Path(sys.argv[1])
work = Path(tempfile.mkdtemp(prefix='fuse-stage-', dir=root / '.work/tmp'))
mountpoint = work / 'mount'
control = work / 'control'
mountpoint.mkdir()
control.mkdir()
binary = work / 'probe'
process = None
writer = None
sync = None
log = (work / 'probe.log').open('w+')

def terminated(signum, frame):
    raise SystemExit(128 + signum)

signal.signal(signal.SIGTERM, terminated)
signal.signal(signal.SIGHUP, terminated)

def mounted():
    result = subprocess.run(['/sbin/mount'], check=True, capture_output=True, text=True)
    return any(f' on {mountpoint} (' in line and ', fskit,' in line for line in result.stdout.splitlines())

def start():
    global process
    process = subprocess.Popen([str(binary), str(mountpoint), str(control)], stdout=log, stderr=log)
    deadline = time.monotonic() + 20
    while not mounted():
        if process.poll() is not None or time.monotonic() >= deadline:
            log.flush()
            log.seek(0)
            raise RuntimeError(f'probe did not mount: {log.read()}')
        time.sleep(0.05)

def stop(crash=False, force=False):
    global process
    if crash:
        process.kill()
        process.wait(timeout=5)
    if mounted():
        subprocess.run(['/sbin/umount', *(['-f'] if crash or force else []), str(mountpoint)], check=True, timeout=15)
    if process.poll() is None:
        if process.wait(timeout=15) != 0:
            raise RuntimeError('probe exited unsuccessfully')
    process = None
    if mounted():
        raise RuntimeError('probe remains mounted')

def tool(command, check=True):
    return subprocess.run([str(binary), command, str(control)], check=check, capture_output=True, text=True, timeout=10)

def write_at(value, offset=0):
    fd = os.open(mountpoint / 'data', os.O_RDWR)
    try:
        return os.pwrite(fd, value, offset)
    finally:
        os.close(fd)

try:
    flags = subprocess.run(['pkg-config', '--cflags', '--libs', 'fuse3'], check=True, capture_output=True, text=True)
    subprocess.run(['clang', '-DFUSE_DARWIN_ENABLE_EXTENSIONS=0', '-Wall', '-Wextra', '-Werror', str(root / 'tests/fuse/probe/staging.c'), *shlex.split(flags.stdout), '-o', str(binary)], check=True)
    (control / 'staged').write_bytes(b'baseline\n')
    (control / 'remote').write_bytes(b'baseline\n')
    start()
    assert write_at(b'hello') == 5
    assert (control / 'staged').read_bytes() == b'helloine\n'
    assert tool('status').stdout == 'pending\n'
    fd = os.open(mountpoint / 'data', os.O_RDWR)
    os.fsync(fd)
    os.close(fd)
    assert (control / 'remote').read_bytes() == b'baseline\n'
    stop(crash=True)
    start()
    assert (mountpoint / 'data').read_bytes() == b'helloine\n'
    assert tool('status').stdout == 'pending\n'
    (control / 'hold-sync').touch()
    sync = subprocess.Popen([str(binary), 'sync', str(control)])
    deadline = time.monotonic() + 10
    while not (control / 'sync-entered').exists():
        if sync.poll() is not None or time.monotonic() >= deadline:
            sync.kill()
            sync.wait(timeout=5)
            raise RuntimeError('sync did not capture its snapshot')
        time.sleep(0.05)
    assert write_at(b'new') == 3
    (control / 'hold-sync').unlink()
    assert sync.wait(timeout=10) == 0
    sync = None
    assert (control / 'remote').read_bytes() == b'helloine\n'
    assert (control / 'staged').read_bytes() == b'newloine\n'
    assert tool('status').stdout == 'pending\n'
    (control / 'offline').touch()
    assert tool('sync', check=False).returncode != 0
    assert tool('status').stdout == 'failed\n'
    assert (control / 'staged').read_bytes() == b'newloine\n'
    (control / 'offline').unlink()
    tool('sync')
    assert (control / 'remote').read_bytes() == b'newloine\n'
    assert tool('status').stdout == 'committed\n'
    (control / 'fail-staging').touch()
    try:
        write_at(b'bad', 3)
        raise AssertionError('failed local staging returned success')
    except OSError as error:
        assert error.errno == errno.EIO, error
    (control / 'fail-staging').unlink()
    try:
        write_at(b'xyz')
        raise AssertionError('write succeeded on poisoned mount')
    except OSError as error:
        assert error.errno == errno.EIO, error
    assert (control / 'staged').read_bytes() == b'newloine\n'
    stop(force=True)
    start()
    assert (mountpoint / 'data').read_bytes() == b'newloine\n'
    assert write_at(b'xyz') == 3
    assert (control / 'staged').read_bytes() == b'xyzloine\n'
    errors = []
    def parallel(value, offset):
        try:
            if write_at(value, offset) != len(value):
                errors.append('short write')
        except OSError as error:
            errors.append(str(error))
    threads = [threading.Thread(target=parallel, args=(b'ABC', 0)), threading.Thread(target=parallel, args=(b'123', 4))]
    for thread in threads: thread.start()
    for thread in threads: thread.join(10)
    if any(thread.is_alive() for thread in threads) or errors:
        raise AssertionError(f'concurrent writes failed: {errors}')
    assert (control / 'staged').read_bytes() == b'ABCl123e\n'
    (control / 'hold-staging').touch()
    writer = subprocess.Popen([sys.executable, '-c', 'import os,sys; f=os.open(sys.argv[1], os.O_RDWR); os.pwrite(f,b"die",0); os.close(f)', str(mountpoint / 'data')], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    deadline = time.monotonic() + 10
    while not (control / 'staging-entered').exists():
        if writer.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError('in-flight write did not reach staging')
        time.sleep(0.05)
    stop(crash=True)
    try:
        writer.wait(timeout=10)
    except subprocess.TimeoutExpired:
        writer.kill()
        writer.wait(timeout=5)
        raise RuntimeError('in-flight write remained blocked after forced unmount')
    if writer.returncode == 0:
        raise AssertionError('in-flight write reported success after daemon death')
    writer = None
    (control / 'hold-staging').unlink()
    start()
    assert (mountpoint / 'data').read_bytes() == (control / 'staged').read_bytes()
    stop()
    print('local staging, crash recovery, failed-write isolation, sync status, and forced-unmount recovery passed')
finally:
    if process is not None:
        if mounted():
            subprocess.run(['/sbin/umount', '-f', str(mountpoint)], check=False, timeout=15)
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)
    if sync is not None and sync.poll() is None:
        sync.kill()
        sync.wait(timeout=5)
    if writer is not None and writer.poll() is None:
        writer.kill()
        writer.wait(timeout=5)
    log.close()
    if not mounted():
        shutil.rmtree(work)
    else:
        print(f'mount cleanup failed; preserved {work}', file=sys.stderr)
PY
