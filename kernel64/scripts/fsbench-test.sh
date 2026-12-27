#!/bin/sh
# fsbench-test.sh - the file-system benchmark (TheTaaJ J70), on one CPU
# and on two, on a PC (under KVM where there is one) and on AArch64
# (emulated); and, on the host, the blocks each request writes.
#
#   usage: fsbench-test.sh ISO A64_IMAGE DISK LOG FSBENCH A64_FSBENCH
#
# Each machine boots twice, on a disk of 32 MiB of its own:
#   1. `with files fsbench all`, then `with files fsbench fill` - the
#      volume left full;
#   2. nothing typed: fs mounts the full volume and says how long it
#      took ("[fs] ready: ... mounted in N ms"), as it did at the first
#      boot for the empty one.
# Then fileserver's `blocks` example counts, on the host, the blocks each
# kind of request writes and reads - exact, the same on every CPU.
#
# This checks that every measurement ran and that nothing failed - never
# how fast: a busy host or an emulated CPU is slower, and that is not a
# failure. The numbers go to LOG.summary, tables for the journal, printed
# at the end.
set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
FSBENCH=$5
A64_FSBENCH=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
disk() { # disk FILE PROGRAM: 8192 blocks of 4 KiB, the program in /bin
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 8192 > /dev/null && truncate -s 32M "$1" && "$TFSTOOL" mkdir "$1" bin > /dev/null \
        && "$TFSTOOL" put "$1" bin/fsbench "$2" > /dev/null || fail "cannot make $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}
# ~~ waits up to 90 s for the line just entered: each step is seconds
# under KVM, many times that emulated.
FIRST="$(keys 'with files fsbench all') ret ~~ ~~ ~~ $(keys 'with files fsbench fill') ret ~~ ~~ ~~ $(keys 'echo == end ==') ret ~"
SECOND="$(keys 'echo == end ==') ret ~"

boot() { # boot ARCH CPUS KEYS LOG
    if [ "$1" = x86_64 ]; then
        DISK="$DISK.x86_64.$2" SMP=$2 KEYS="$3" "$HERE/qemu-boot.sh" "$ISO" "$4" 300 > /dev/null 2>&1
    else
        SLOTS=$2 KEYS="$3" QEMU_ARGS="-smp $2 -drive file=$DISK.aarch64.$2,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
            "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$4" 600 > /dev/null 2>&1
    fi
}

echo "Booting x86_64 and AArch64 on 1 and 2 CPUs for the file-system benchmark, twice each (logs: $LOG.*)..."
for cpus in 1 2; do
    disk "$DISK.x86_64.$cpus" "$FSBENCH"
    disk "$DISK.aarch64.$cpus" "$A64_FSBENCH"
    for arch in x86_64 aarch64; do
        (boot $arch $cpus "$FIRST" "$LOG.$arch.$cpus" && boot $arch $cpus "$SECOND" "$LOG.$arch.$cpus.mount") &
    done
done
wait

# The exact half, on the host.
(cd "$ROOT/fileserver" && cargo run --release --quiet --example blocks) > "$LOG.blocks" 2>&1 || fail "fileserver's blocks example failed: $(tail -3 "$LOG.blocks")"
: > "$LOG.rings"

SUMMARY=$LOG.summary
{
    echo "| Machine | CPUs | Small file: made, read, removed (us each) | Small file, 4 writers at once: made (us each) | Big file, 8 MiB: written, read into memory, by messages (MB/s) | 2000 names: made, looked up, removed (us each); listed (ms) | Mount: empty, full (ms) |"
    echo "|---|---|---|---|---|---|---|"
} > "$SUMMARY"
for arch in x86_64 aarch64; do
    for cpus in 1 2; do
        T=$LOG.$arch.$cpus
        for log in "$T" "$T.mount"; do
            [ -f "$log" ] || fail "no log $log"
            tr -d '\r' < "$log" > "$log.text"
            # At a line's start, or after the prompt: typed before the
            # shell was ready, the echo can split the line and the answer
            # land on the prompt's ("taaj:/> == end ==", AArch64 on one
            # CPU, the full test of 2026-12-16).
            grep -aEq '(^|> )== end ==$' "$log.text" || fail "$log: the steps did not all run"
            grep -aEq 'fsbench: FAILED|fsbench: this program|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$log.text" \
                && fail "$log: $(grep -aE 'fsbench: FAILED|fsbench: this|PANIC|EXCEPTION|STOPPED' "$log.text" | head -1)"
        done
        for what in "small files, 1 KiB, 200 of them: made and written [0-9.]+ us, read [0-9.]+ us, removed [0-9.]+ us each" \
            "small files, 1 KiB, 200 of them from 4 threads at once: made and written [0-9.]+ us each, [0-9]+ ms in all" \
            "one big file, 8 MiB: written [0-9]+ MB/s, read [0-9]+ MB/s into memory, [0-9]+ MB/s by messages" \
            "a directory of 2000 names: made [0-9.]+ us, looked up [0-9.]+ us each, listed in [0-9]+ ms, removed [0-9.]+ us each" \
            "looked up by a call each [0-9., ]+ us, through a ring [0-9., ]+ us each \(4 rounds of 2000, in turn\)" \
            "1000 names made by a call each [0-9.]+ us, through a ring [0-9.]+ us; removed [0-9.]+ us, [0-9.]+ us" \
            "the ring's [0-9]+ requests cost [0-9]+ doorbells and [0-9]+ waits for an answer" \
            "a second ring on one channel refused, and [0-9]+ doorbells that are not channels" \
            "all [0-9]+ rings taken, the next refused Busy and served by calls, and one had again after" \
            "a DropCache through a ring refused, the ring answering after it; by a call, [0-9]+ bytes given back" \
            "the block check by (PCLMULQDQ|crc32x|tables): the tables' sum at every length to 600 bytes and alignment to 15" \
            "done in [0-9]+ ms" "filled: [0-9]+ files of 1 MiB in [0-9]+ ms, and the volume is full"; do
            grep -aEq "fsbench: $what" "$T.text" || fail "$T: no \"fsbench: $what\""
        done
        # A ring's answer found only after a second's wait: its wake-up was
        # lost (K251 step 3). Only under KVM, where no request takes a
        # second; an emulated CPU on a busy host may.
        if [ "$arch" = x86_64 ] && [ "${TAAJ_ACCEL:-tcg}" = kvm ]; then
            grep -aq "fsbench: the ring's waits for an answer that ran out and found it there: 0" "$T.text" || fail "$T: a ring's wake-up was lost: $(grep -a "fsbench: the ring's waits" "$T.text")"
        fi
        # QEMU's AArch64 CPU (cortex-a72) has the CRC32 instructions: the
        # block check must have found them (crc32x-1), not fallen back.
        if [ "$arch" = aarch64 ]; then
            grep -aq 'fsbench: the block check by crc32x:' "$T.text" || fail "$T: the block check did not use AArch64's CRC32 instructions"
        fi
        mounted() { sed -n 's/.*\[fs\] ready: TaajFS on the disk.*mounted in \([0-9.]*\) ms.*/\1/p' "$1" | head -1; }
        empty=$(mounted "$T.text")
        full=$(mounted "$T.mount.text")
        [ -n "$empty" ] && [ -n "$full" ] || fail "$T: fs did not say how long mounting took"
        small=$(sed -n 's/.*fsbench: small files.*made and written \([0-9.]*\) us, read \([0-9.]*\) us, removed \([0-9.]*\) us each.*/\1, \2, \3/p' "$T.text")
        together=$(sed -n 's/.*fsbench: small files.*from 4 threads at once: made and written \([0-9.]*\) us each.*/\1/p' "$T.text")
        big=$(sed -n 's/.*fsbench: one big file, 8 MiB: written \([0-9]*\) MB\/s, read \([0-9]*\) MB\/s into memory, \([0-9]*\) MB\/s by messages.*/\1, \2, \3/p' "$T.text")
        names=$(sed -n 's/.*fsbench: a directory of 2000 names: made \([0-9.]*\) us, looked up \([0-9.]*\) us each, listed in \([0-9]*\) ms, removed \([0-9.]*\) us each.*/\1, \2, \4; \3/p' "$T.text")
        machine=$([ $arch = x86_64 ] && echo "PC (${TAAJ_ACCEL:-tcg})" || echo "AArch64 (emulated)")
        echo "| $machine | $cpus | $small | $together | $big | $names | $empty, $full |" >> "$SUMMARY"
        # K251 step 3 (k251-rings-1): calls against a ring, in turn.
        grep -ahoE "fsbench: (looked up by a call each|1000 names made by a call each|the ring's [0-9]+ requests cost).*" "$T.text" | sed "s/^/    $machine, $cpus CPUs: /" >> "$LOG.rings"
    done
done
{
    echo
    echo "On the host, the blocks each request costs (exact):"
    echo
    cat "$LOG.blocks"
    echo
    echo "Through a ring for files and by a call each (K251 step 3):"
    echo
    cat "$LOG.rings"
} >> "$SUMMARY"
cat "$SUMMARY"
echo "the file-system benchmark: every measurement, on 1 and 2 CPUs, on both machines, and the blocks per request"
