#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$root/.work/tmp"
export TMPDIR="$root/.work/tmp"
cd "$root"
swift build --product gcsf-fuse-fixture
exec python3 - "$root" <<'PY'
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(sys.argv[1])
with tempfile.TemporaryDirectory(prefix='journal-failure-', dir=root / '.work/tmp') as directory:
    state = Path(directory) / 'state'
    mount = Path(directory) / 'mount'
    state.mkdir()
    mount.mkdir()
    subprocess.run([str(root / '.build/debug/gcsf-fuse-fixture'), str(mount), str(state), 'journal-failure'], check=True, timeout=20)
print('a partially failed staging write preserved the previously accepted bytes')
PY
