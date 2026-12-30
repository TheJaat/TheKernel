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
# after each - the file service's handles the same after both: it let
# its end of each watch go when it was closed, not at a change that
# never comes. (The first `ps`, before any program from the disk, is not
# compared: the first such program costs a channel, once - on the PC,
# 99 then 100 then 100.)
#
# The service hears of a closed end as an event of its own, after the
# program has ended - and `ps` may come first: under load on AArch64
# (TCG), fs still held the second watch's end at the `ps` straight
# after it, 1 run in 3 to 6, and had let it go a moment later
# (batch1-watch-fix; MaK-WSL's "watch64 on aarch64: a channel released
# late", 2026-12-27). So three `ps` after each watch: the service's
# handles after the first are the last of its three (settled), and the
# second watch let go if any of its three shows the same handles. An end kept for good shows in
# all three.
PS3="$(keys 'ps') ret ~ $(keys 'ps') ret ~ $(keys 'ps') ret ~"
KEYS="$(keys 'ps') ret ~ $(keys 'with files watchcheck quiet') ret ~~ $PS3 $(keys 'with files watchcheck quiet') ret ~~ $PS3 $(keys 'with files watchcheck') ret ~~ $(keys 'echo == end ==') ret ~"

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
    # The file service's own handles (both fs processes' HANDLES) at
    # each of the seven `ps` (the first before any program from the
    # disk): an end it kept shows there. They alone decide: the totals
    # change with other programs (stack-night-5's full test64: net,
    # still answering its router at the second `ps`, held one channel
    # more than at the third - 257 then 256, fs's 32 and 10 the same at
    # both), and another's channel let go could hide one fs kept.
    #
    # Which `ps` a row is in is told by the row itself: the k-th row of
    # an fs process is from the k-th `ps`, and each fs process must have
    # a row in all seven. Not by counting headers or totals lines: on
    # AArch64 the log's lines share the serial terminal with ps, and one
    # breaks a line of ps's now and then (stack-batch-1, the boot of
    # 06:03Z on 2026-12-30, under eight host busy loops: seven totals
    # lines, but a header broken - "did not list the processes seven
    # times"; the passing run of 07:09 has "taaj:/> with[serial] 8
    # interrupts taken: ..." in the middle of a typed line). A header or
    # totals line broken now costs nothing; a broken fs row still fails,
    # saying so, as it is the very thing measured.
    rows=$(tr -d '\r' < "$log" | grep -aE '^ +[0-9]+ +fs +[a-z]+( \(-?[0-9]+\))? +[0-9]+\.[0-9]+ s +[0-9]+$' | awk '{print $1, $NF}')
    pids=$(echo "$rows" | awk 'NF && !seen[$1]++ {print $1}')
    [ -n "$pids" ] || fail "$arch: ps showed no file service (log: $log)"
    for pid in $pids; do
        n=$(echo "$rows" | awk -v p="$pid" '$1 == p' | grep -c .)
        [ "$n" = 7 ] || fail "$arch: the file service's process $pid has $n rows in the seven ps, not 7 - a ps did not run, or a line of the log broke a row (log: $log)"
    done
    fs_handles() { for pid in $pids; do printf ' %s' "$(echo "$rows" | awk -v p="$pid" '$1 == p {k++} $1 == p && k == '"$1"' {print $2}')"; done; }
    # The totals only for the message, when all seven are whole.
    counts=$(tr -d '\r' < "$log" | grep -aoE "^[0-9]+ processes, [0-9]+ threads, [0-9]+ channels" | sed 's/.* \([0-9]*\) channels/\1/')
    [ "$(echo "$counts" | grep -c .)" = 7 ] || counts=$(printf '?\n?\n?\n?\n?\n?\n?')
    first=$(echo "$counts" | sed -n 4p)
    fs_first=$(fs_handles 4)
    settled=""
    seen=""
    for n in 5 6 7; do
        total=$(echo "$counts" | sed -n ${n}p)
        fs_now=$(fs_handles $n)
        seen="$seen; $total channels, fs's$fs_now"
        if [ "$fs_now" = "$fs_first" ]; then
            settled="(the file service's handles$fs_first before and after, at the $n. ps; $first then $total channels in all)"
            break
        fi
    done
    [ -n "$settled" ] \
        || fail "$arch: after a second closed watch on a quiet directory, at three ps$seen - after the first, $first channels, fs's$fs_first: the service kept its end"
    echo "change notification ($arch): $line; a closed watch let go $settled"
done
