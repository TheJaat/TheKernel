#!/bin/sh
# watch-test.sh - change notification (TheTaaJ J69), through the file
# service: watchcheck, on a disk of its own, on both CPUs. It watches a
# directory and a file, changes them every way there is, and checks what
# each watch hears - and what it hears when it is not read fast enough.
#
#   usage: watch-test.sh ISO A64_IMAGE DISK LOG WATCHCHECK A64_WATCHCHECK

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
disk() { # disk FILE PROGRAM: 2048 blocks of 4 KiB, the program in /bin
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" && "$TFSTOOL" mkdir "$1" bin > /dev/null \
        && "$TFSTOOL" put "$1" bin/watchcheck "$2" > /dev/null || fail "cannot make $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}
# First (watch-sweep-1, MaK-WSL's finding): a watch on a quiet
# directory made and closed with nothing changed after it, twice, `ps`
# after each - the same number of channels: the file service let its
# end of each watch go when it was closed, not at a change that never
# comes. (The first `ps`, before any program from the disk, is not
# compared: the first such program costs a channel, once - on the PC,
# 99 then 100 then 100.)
KEYS="$(keys 'ps') ret ~ $(keys 'with files watchcheck quiet') ret ~~ $(keys 'ps') ret ~ $(keys 'with files watchcheck quiet') ret ~~ $(keys 'ps') ret ~ $(keys 'with files watchcheck') ret ~~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 and AArch64 to check change notification (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5"
disk "$DISK.aarch64" "$6"
DISK="$DISK.x86_64" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 120 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 300 > /dev/null 2>&1
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    grep -aq "== end ==" "$log" || fail "$arch: the check did not finish (log: $log)"
    grep -aq "watchcheck: FAILED" "$log" && fail "$arch: $(grep -a 'watchcheck: FAILED' "$log" | head -1)"
    line=$(grep -aoE "watchcheck: [0-9]+ checks passed" "$log" | head -1)
    [ -n "$line" ] || fail "$arch: no 'watchcheck: N checks passed' (log: $log)"
    grep -aq "watchcheck: a watch on wquiet made and closed" "$log" || fail "$arch: the quiet watch was not made and closed (log: $log)"
    counts=$(tr -d '\r' < "$log" | grep -aoE "^[0-9]+ processes, [0-9]+ threads, [0-9]+ channels" | head -3 | sed 's/.* \([0-9]*\) channels/\1/')
    first=$(echo "$counts" | sed -n 2p)
    second=$(echo "$counts" | sed -n 3p)
    [ -n "$first" ] && [ -n "$second" ] || fail "$arch: ps did not count channels three times (log: $log)"
    # The file service's own handles (both fs processes' HANDLES in `ps`)
    # at the same two `ps`: an end it kept shows there. Where the totals
    # differ, the service's handles decide: another program still
    # starting meanwhile changes the total and nothing of the watch's
    # (stack-night-5's full test64: net, still answering its router at
    # the second `ps`, held one channel more than at the third - 257
    # then 256, fs's 32 and 10 the same at both).
    fs_handles() { tr -d '\r' < "$log" | awk -v want="$1" '/^ *PID +NAME +STATE/ {n++} n == want && $2 == "fs" {s = s " " $NF} END {print s}'; }
    if [ "$first" = "$second" ]; then
        echo "change notification ($arch): $line; a closed watch let go at once ($first channels before and after)"
    else
        fs_first=$(fs_handles 2)
        fs_second=$(fs_handles 3)
        [ -n "$fs_first" ] && [ "$fs_first" = "$fs_second" ] \
            || fail "$arch: $second channels after a second closed watch on a quiet directory, $first after the first, the file service's handles$fs_first then$fs_second: the service kept its end"
        echo "change notification ($arch): $line; a closed watch let go at once (the file service's handles$fs_first before and after; $first then $second channels in all - another program's)"
    fi
done
