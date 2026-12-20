#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
if [[ $# != 2 ]]; then
    echo "usage: $0 <session> <mount_point>" >&2
    exit 2
fi
session=$1
mountpoint=$2
gcsf=${GCSF_BIN:-"$root/.build/debug/gcsf"}
name="gcsf-live-$(date +%Y%m%d-%H%M%S)-$$"
pid=
fresh_home="$root/.work/tmp/lv"
rm -rf "$fresh_home"
mkdir -p "$mountpoint"

mounted() {
    /sbin/mount | grep -Fq " on $mountpoint ("
}

prepare_fresh() {
    rm -rf "$fresh_home"
    mkdir -p "$fresh_home/Library/Group Containers/group.com.joshuarli.gcsf"
    cp "$HOME/Library/Group Containers/group.com.joshuarli.gcsf/config.json" \
        "$fresh_home/Library/Group Containers/group.com.joshuarli.gcsf/config.json"
}

start() {
    local user_home=${1:-$HOME}
    CFFIXED_USER_HOME="$user_home" "$gcsf" mount -s "$session" "$mountpoint" &
    pid=$!
    for _ in $(seq 1 480); do
        if mounted; then
            return 0
        fi
        if ! kill -0 "$pid" 2>/dev/null; then
            break
        fi
        sleep 0.25
    done
    echo "mount did not start" >&2
    if kill -0 "$pid" 2>/dev/null; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    pid=
    return 1
}

stop() {
    if mounted; then
        /usr/sbin/diskutil unmount "$mountpoint" >/dev/null 2>&1 || /sbin/umount -f "$mountpoint"
    fi
    if [[ -n "$pid" ]]; then
        local status=0
        wait "$pid" || status=$?
        pid=
        return "$status"
    fi
}

stop_forced() {
    if mounted; then
        /sbin/umount -f "$mountpoint"
    fi
    if [[ -n "$pid" ]]; then
        local status=0
        wait "$pid" || status=$?
        pid=
        return "$status"
    fi
}

cleanup() {
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        pid=
    fi
    if mounted; then
        if [[ -d "$mountpoint/$name" ]]; then
            rm -rf "$mountpoint/$name" 2>/dev/null || true
        fi
        /sbin/umount -f "$mountpoint" >/dev/null 2>&1 || true
    fi
    rm -rf "$fresh_home"
}
trap cleanup EXIT

start
directory="$mountpoint/$name"
mkdir "$directory"
printf 'gcsf live round trip' > "$directory/note.txt"
expected='gcsf live round trip'
[[ $(cat "$directory/note.txt") == "$expected" ]]
"$gcsf" status | grep -Eq '^pending: [1-9]'
"$gcsf" sync
"$gcsf" status | grep -q '^state: clean$'
touch -t 202601010101.01 "$directory/note.txt"
[[ $(python3 -c "import os,datetime,sys; print(datetime.datetime.fromtimestamp(os.stat(sys.argv[1]).st_mtime).strftime('%Y-%m-%d %H:%M:%S'))" "$directory/note.txt") == '2026-01-01 01:01:01' ]]
printf 'replacement' > "$directory/victim.txt"
mv "$directory/note.txt" "$directory/victim.txt"
[[ $(cat "$directory/victim.txt") == "$expected" ]]
[[ ! -e "$directory/note.txt" ]]
stop

prepare_fresh
start "$fresh_home"
ls "$mountpoint" >/dev/null
[[ $(cat "$directory/victim.txt") == "$expected" ]]
[[ $(python3 -c "import os,datetime,sys; print(datetime.datetime.fromtimestamp(os.stat(sys.argv[1]).st_mtime).strftime('%Y-%m-%d %H:%M:%S'))" "$directory/victim.txt") == '2026-01-01 01:01:01' ]]
stop
rm -rf "$fresh_home"

start
[[ $(cat "$directory/victim.txt") == "$expected" ]]
[[ $(python3 -c "import os,datetime,sys; print(datetime.datetime.fromtimestamp(os.stat(sys.argv[1]).st_mtime).strftime('%Y-%m-%d %H:%M:%S'))" "$directory/victim.txt") == '2026-01-01 01:01:01' ]]
printf 'second write' > "$directory/added.txt"
[[ $(cat "$directory/added.txt") == 'second write' ]]
stop_forced

prepare_fresh
start "$fresh_home"
ls "$mountpoint" >/dev/null
[[ $(cat "$directory/victim.txt") == "$expected" ]]
[[ $(cat "$directory/added.txt") == 'second write' ]]
stop
rm -rf "$fresh_home"

start
"$gcsf" status | grep -q '^state: clean$'
rm -rf "$directory"
[[ ! -e "$directory" ]]
stop

echo "mounted read, write, status, sync, mtime, replacement rename, fresh-import restart, forced-unmount sync, and removal passed for $name"
