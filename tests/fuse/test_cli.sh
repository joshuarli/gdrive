#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$root/.work/tmp"
export TMPDIR="$root/.work/tmp"
cd "$root"
swift build --product gcsf
exec python3 - "$root" <<'PY'
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading

root = Path(sys.argv[1])
work = Path(tempfile.mkdtemp(prefix='cli-', dir=root / '.work/tmp'))
home = root / '.work/tmp/h'
shutil.rmtree(home, ignore_errors=True)
home.mkdir()
container = home / 'Library/Group Containers/group.com.joshuarli.gcsf'
cli = root / '.build/debug/gcsf'
environment = dict(os.environ, CFFIXED_USER_HOME=str(home))
succeeded = False


def run(*args):
    return subprocess.run([str(cli), *args], capture_output=True, text=True, env=environment, timeout=60)


def expect(args, code, *needles, stream='out'):
    result = run(*args)
    text = result.stdout if stream == 'out' else result.stderr
    if result.returncode != code:
        raise AssertionError((args, result.returncode, result.stdout, result.stderr))
    for needle in needles:
        if needle not in text:
            raise AssertionError((args, needle, text))
    return result


def serve_once(socket_path, response):
    socket_path.unlink(missing_ok=True)
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(socket_path))
    listener.listen(1)

    def worker():
        client, _ = listener.accept()
        with client:
            client.recv(4096)
            client.sendall(json.dumps(response).encode())
        listener.close()

    thread = threading.Thread(target=worker, daemon=True)
    thread.start()
    return thread


try:
    expect(['--help'], 0, 'mount -s <session> <mountpoint>', 'status', 'sync')
    expect(['bogus'], 2, 'usage: gcsf', stream='err')
    expect(['status'], 1, 'not mounted', stream='err')
    expect(['sync'], 1, 'not mounted', stream='err')
    expect(['umount', '-s', 'default'], 1, 'no stored URL', stream='err')
    expect(['mount', '-s', 'default'], 2, 'usage: gcsf mount', stream='err')

    missing = work / 'missing'
    expect(['mount', '-s', 'default', str(missing)], 1, 'existing directory', stream='err')
    mountpoint = work / 'mount'
    mountpoint.mkdir()
    expect(['mount', '-s', 'nostore', str(mountpoint)], 1, 'run gcsf login nostore', stream='err')
    ledger = container / 'mount-urls.json'
    assert not ledger.exists() or 'nostore' not in ledger.read_text()

    container.mkdir(parents=True, exist_ok=True)
    (container / 'config.json').write_text(json.dumps({'sessions': ['fake']}))
    expect(['mount', '-s', 'fake', str(mountpoint)], 1, 'run gcsf login fake', stream='err')
    assert not ledger.exists() or 'fake' not in ledger.read_text()

    container.mkdir(parents=True, exist_ok=True)
    server = serve_once(container / 'control.sock', {
        'ok': True,
        'status': {'pending': 2, 'committed': 1, 'conflicted': 0, 'failed': 0, 'lastError': None},
    })
    expect(['status'], 0, 'pending: 2', 'committed: 1', 'conflicted: 0', 'state: pending')
    server.join(10)

    server = serve_once(container / 'control.sock', {
        'ok': True,
        'status': {'pending': 0, 'committed': 3, 'conflicted': 0, 'failed': 0, 'lastError': None},
    })
    expect(['sync'], 0, 'synchronized')
    server.join(10)

    server = serve_once(container / 'control.sock', {
        'ok': True,
        'status': {'pending': 1, 'committed': 0, 'conflicted': 1, 'failed': 0, 'lastError': None},
    })
    expect(['sync'], 1, '1 conflicted', stream='err')
    server.join(10)

    install = work / 'install'
    subprocess.run(
        ['make', 'install', f'INSTALL={install}'],
        cwd=root,
        check=True,
        env=environment,
        timeout=900,
    )
    installed = install / 'gcsf'
    assert installed.exists() and os.access(installed, os.X_OK)
    assert not (install / 'GCSFHost.app').exists()
    signature = subprocess.run(['codesign', '-dv', '--verbose=2', str(installed)], capture_output=True, text=True)
    assert 'Identifier=com.joshuarli.gcsf.cli' in signature.stderr, signature.stderr
    assert 'Authority=GCSF Local Signing' in signature.stderr, signature.stderr
    installed_help = subprocess.run([str(installed), '--help'], capture_output=True, text=True, timeout=30)
    assert installed_help.returncode == 0
    succeeded = True
    print('CLI usage, preflight, control surface, and signed install passed')
finally:
    if succeeded:
        shutil.rmtree(work)
        shutil.rmtree(home)
    else:
        print(f'cli fixture preserved at {work} and {home}', file=sys.stderr)
PY
