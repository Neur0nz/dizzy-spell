#!/usr/bin/env bash
# A slow or failing disk on Linux, for the benchmark examples: an ext4 file system on a loop
# file under two device-mapper targets, dm-dust (chosen blocks fail their reads) and
# dm-delay (every read waits). Both sit below the page cache and the file system, so caching,
# O_DIRECT and read-ahead behave as on a real slow disk, unlike `SIM_US`, which delays only
# the pager's own reads. See docs/perf/benches.md.
#
# Needs root, the dm_dust and dm_delay modules (Ubuntu: linux-modules-extra-$(uname -r)),
# dmsetup, losetup, mkfs.ext4, filefrag (e2fsprogs) and python3. One disk at a time.
#
#   sudo scripts/slowdisk.sh up <mount dir> [size, default 2G] [read delay ms, default 0]
#   sudo scripts/slowdisk.sh delay <ms>                 # change the read delay; 0 turns it off
#   sudo scripts/slowdisk.sh bad <file> <offset> [len]  # fail reads of these bytes of a file
#   sudo scripts/slowdisk.sh clear                      # no bad blocks
#   sudo scripts/slowdisk.sh drop <path>                # drop a file or folder from the page cache
#   sudo scripts/slowdisk.sh down
#   sudo scripts/slowdisk.sh faults <examples dir> <source> [entries, default 200000]
#
# `faults` is the whole read-error test: a disk, a store saved on it by `perf save`, the reads
# its queries make (`disk_faults trace`), one of them made to fail, and `disk_faults check
# damaged`, which passes when every query finishes with the pager marked damaged (or the
# store refuses to open with an error) and nothing panics. `disk_faults check clean` runs
# first, on the healthy disk. Exit code 0 when both hold.
set -euo pipefail

IMG="${TMPDIR:-/var/tmp}/dizzy-slowdisk.img"
STATE=/run/dizzy-slowdisk
DUST=dizzy-dust
TOP=dizzy-slow
BLOCK=4096

die() { echo "slowdisk: $*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "run as root (sudo)"

sectors() { blockdev --getsz "$1"; }

# The top device: dm-delay on reads over the dust device, or a plain linear map.
top_table() {
    local ms=$1 dev=/dev/mapper/$DUST n
    n=$(sectors "$dev")
    if [ "$ms" -gt 0 ]; then
        echo "0 $n delay $dev 0 $ms $dev 0 0"
    else
        echo "0 $n linear $dev 0"
    fi
}

up() {
    local dir=$1 size=${2:-2G} ms=${3:-0} loop
    if [ -e "$STATE" ]; then die "a disk is already up ($(cat "$STATE")); run: $0 down"; fi
    modprobe dm_dust
    if [ "$ms" -gt 0 ]; then modprobe dm_delay; fi
    truncate -s "$size" "$IMG"
    loop=$(losetup -f --show "$IMG")
    dmsetup create "$DUST" --table "0 $(sectors "$loop") dust $loop 0 $BLOCK"
    dmsetup create "$TOP" --table "$(top_table "$ms")"
    mkfs.ext4 -q -b "$BLOCK" -O ^has_journal "/dev/mapper/$TOP"
    mkdir -p "$dir"
    mount "/dev/mapper/$TOP" "$dir"
    if [ -n "${SUDO_USER:-}" ]; then chown "$SUDO_USER" "$dir"; fi
    echo "$loop $dir" > "$STATE"
    echo "slowdisk: $dir is up ($size, reads delayed $ms ms)"
}

delay() {
    local ms=$1
    if [ "$ms" -gt 0 ]; then modprobe dm_delay; fi
    dmsetup suspend "$TOP"
    dmsetup reload "$TOP" --table "$(top_table "$ms")"
    dmsetup resume "$TOP"
    echo "slowdisk: reads delayed $ms ms"
}

# Drop a file, or every file in a folder, from the page cache (dirty pages written first).
drop() {
    sync
    python3 -I -c '
import os, sys
p = sys.argv[1]
for f in ([os.path.join(p, n) for n in os.listdir(p)] if os.path.isdir(p) else [p]):
    if os.path.isfile(f):
        fd = os.open(f, os.O_RDONLY)
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        os.close(fd)
' "$1"
}

# The device blocks under bytes [offset, offset + len) of a file, from its extents.
blocks_of() {
    filefrag -v -b"$BLOCK" "$1" | python3 -I -c '
import re, sys
first, last = int(sys.argv[1]) // 4096, (int(sys.argv[1]) + int(sys.argv[2]) - 1) // 4096
for line in sys.stdin:
    m = re.match(r"\s*\d+:\s*(\d+)\.\.\s*(\d+):\s*(\d+)\.\.\s*\d+:", line)
    if m:
        lo, hi, phys = map(int, m.groups())
        for b in range(max(lo, first), min(hi, last) + 1):
            print(phys + b - lo)
' "$2" "$3"
}

bad() {
    local file=$1 offset=$2 len=${3:-$BLOCK} b n=0
    sync
    for b in $(blocks_of "$file" "$offset" "$len"); do
        dmsetup message "$DUST" 0 addbadblock "$b" >/dev/null
        n=$((n + 1))
    done
    [ "$n" -gt 0 ] || die "no blocks found under $file at $offset"
    dmsetup message "$DUST" 0 enable >/dev/null
    drop "$file"
    echo "slowdisk: $n block(s) of $(basename "$file") at $offset now fail their reads"
}

clear_bad() {
    dmsetup message "$DUST" 0 disable >/dev/null
    dmsetup message "$DUST" 0 clearbadblocks >/dev/null || true
    echo "slowdisk: no bad blocks"
}

down() {
    [ -e "$STATE" ] || { echo "slowdisk: nothing is up"; return 0; }
    local loop dir
    read -r loop dir < "$STATE"
    umount "$dir" 2>/dev/null || true
    dmsetup remove "$TOP" 2>/dev/null || true
    dmsetup remove "$DUST" 2>/dev/null || true
    losetup -d "$loop" 2>/dev/null || true
    rm -f "$IMG" "$STATE"
    echo "slowdisk: down"
}

# The folder `faults` works in. Global, not local: the EXIT trap that removes it runs after
# `faults` has returned, where a local is unset (and `set -u` would fail the run).
FAULTS_DIR=

faults() {
    local ex=$1 source=$2 entries=${3:-200000} dir pick file at len
    FAULTS_DIR=$(mktemp -d /tmp/dizzy-faults.XXXX)
    dir=$FAULTS_DIR
    trap 'down; rm -rf "$FAULTS_DIR"' EXIT
    up "$dir/disk" 2G 0
    "$ex/perf" save "$source" "$entries" "$dir/disk" > "$dir/save.txt"
    local store="$dir/disk/store"
    drop "$store"
    echo "--- healthy disk"
    "$ex/disk_faults" "$store" check clean
    "$ex/disk_faults" "$store" trace > "$dir/trace.txt"
    # A read the queries make after opening, from the middle of the trace.
    pick=$(awk -F '\t' '$1 == "read" { r[++n] = $0 } END { if (n) print r[int((n + 1) / 2)] }' "$dir/trace.txt")
    [ -n "$pick" ] || die "the queries read nothing after opening"
    read -r _ file at len <<< "$pick"
    echo "--- failing the read of $file at $at ($len bytes)"
    bad "$store/$file" "$at" "$len"
    "$ex/disk_faults" "$store" check damaged
    clear_bad
    echo "slowdisk: faults test passed"
}

case "${1:-}" in
    up) shift; up "$@" ;;
    delay) delay "$2" ;;
    bad) shift; bad "$@" ;;
    clear) clear_bad ;;
    drop) drop "$2" ;;
    down) down ;;
    faults) shift; faults "$@" ;;
    *) sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
