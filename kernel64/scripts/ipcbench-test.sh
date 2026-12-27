#!/bin/sh
# ipcbench-test.sh - the IPC benchmark (TheTaaJ K60), run on one CPU and
# on two, on a PC (under KVM where there is one) and on AArch64
# (emulated).
#
#   usage: ipcbench-test.sh ISO A64_IMAGE DISK LOG IPCBENCH A64_IPCBENCH
#
# Each boot runs `with programs ipcbench all`, then the pools alone
# POOL_ROUNDS times over (`ipcbench pool`, reply-match-1: a key handed to
# two of a pool's threads at once showed once in some hundreds of
# rounds). This checks that every measurement ran and that nothing
# failed - never how fast: a busy host or an emulated CPU is slower,
# and that is not a failure. The numbers
# go to LOG.summary, a table for the journal, printed at the end.
set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
IPCBENCH=$5
A64_IPCBENCH=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
disk() { # disk FILE PROGRAM
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 1024 > /dev/null && truncate -s 4M "$1" && "$TFSTOOL" mkdir "$1" bin > /dev/null \
        && "$TFSTOOL" put "$1" bin/ipcbench "$2" > /dev/null || fail "cannot make $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}
# ~~ waits up to 90 s for the line just entered: well under a second
# under KVM, many times that emulated.
POOL_ROUNDS=${POOL_ROUNDS:-10}
STEPS="$(keys 'with programs ipcbench all') ret ~~ ~~ $(keys "with programs ipcbench pool $POOL_ROUNDS") ret next~~:pool,rounds: ~~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 and AArch64 on 1 and 2 CPUs for the IPC benchmark (logs: $LOG.*)..."
for cpus in 1 2; do
    disk "$DISK.x86_64.$cpus" "$IPCBENCH"
    DISK="$DISK.x86_64.$cpus" SMP=$cpus KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64.$cpus" 40 > /dev/null 2>&1 &
    disk "$DISK.aarch64.$cpus" "$A64_IPCBENCH"
    SLOTS=$cpus KEYS="$STEPS" QEMU_ARGS="-smp $cpus -drive file=$DISK.aarch64.$cpus,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64.$cpus" 60 > /dev/null 2>&1 &
done
wait

SUMMARY=$LOG.summary
{
    echo "| Machine | CPUs | Round trip, two programs (median, 99%) | Round trip, two threads | Messages, 1 KiB | Shared memory | 4 clients: a server of 1 thread, of 4 (requests/s) | 4 clients, no work: plain calls 1, 4 threads; port_reply_receive 1, 4 (requests/s) | channel_call through memory (median) | In registers (K251, medians): both; a call through memory to a server in registers; a call in registers to channel_reply_receive | In turn (K251, medians): in registers; through memory to channel_reply_receive |"
    echo "|---|---|---|---|---|---|---|---|---|---|---|"
} > "$SUMMARY"
for arch in x86_64 aarch64; do
    for cpus in 1 2; do
        T=$LOG.$arch.$cpus
        [ -f "$T" ] || fail "no log $T"
        tr -d '\r' < "$T" > "$T.text"
        grep -aq '^== end ==$' "$T.text" || fail "$T: the steps did not all run"
        grep -aEq 'ipcbench: (could not|no |the round trips|a bulk message|the two ways differ)|FAILED|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$T.text" \
            && fail "$T: $(grep -aE 'ipcbench: (could not|no |the round trips|a bulk|the two ways differ)|FAILED|PANIC|EXCEPTION|STOPPED' "$T.text" | head -1)"
        for what in "round trip, two programs, 16 bytes: median [0-9]+ ns, 99% [0-9]+ ns" \
            "round trip, two threads, 16 bytes: median [0-9]+ ns, 99% [0-9]+ ns" "messages, 1024 bytes: [0-9]+ MB/s \(8 MiB\)" \
            "round trip, two programs, one channel, the server answering with channel_reply_receive: channel_call median [0-9]+ ns, 99% [0-9]+ ns" \
            "round trip, two programs, init's shape \\(an answer channel each; the server receives at once, no wait first\\): send and receive median [0-9]+ ns, 99% [0-9]+ ns; channel_call_reply median [0-9]+ ns, 99% [0-9]+ ns" \
            "shared memory, 1 MiB at a time: [0-9]+ MB/s \(16 MiB\), every byte checked" "done in [0-9]+ ms" \
            "a request with a handle to a server waiting in its receive and to one not yet, and an answer by channel_reply_receive and by a send and a receive, gave the same answers" \
            "register messages gave the same answers as messages in memory, 0 to 32 bytes" \
            "round trip, two programs, one channel, 16 bytes, in turn: in registers both ways median [0-9]+ ns, 99% [0-9]+ ns; through memory, the server answering with channel_reply_receive, median [0-9]+ ns, 99% [0-9]+ ns" \
            "round trip in registers, two programs, one channel, 16 bytes: channel_call_regs to a server answering with channel_reply_receive_regs median [0-9]+ ns, 99% [0-9]+ ns; channel_call to it median [0-9]+ ns, 99% [0-9]+ ns; channel_call_regs to a server answering with channel_reply_receive median [0-9]+ ns, 99% [0-9]+ ns" \
            "4 clients, 50 us of work a request: a server with 1 thread [0-9]+ requests/s, with 4 threads [0-9]+ requests/s; every reply its own request's, no client served by two threads at once: yes" \
            "4 clients, no work: a pool answering by plain calls, 1 thread [0-9]+ requests/s, 4 threads [0-9]+ requests/s; by port_reply_receive, 1 thread [0-9]+ requests/s, 4 threads [0-9]+ requests/s; every reply its own request's, no client served by two threads at once: yes"; do
            grep -aEq "^ipcbench: $what" "$T.text" || fail "$T: no \"ipcbench: $what\""
        done
        grep -aEq "^ipcbench: pool rounds: $POOL_ROUNDS rounds of 6 pools, 0 failed" "$T.text" \
            || fail "$T: the pools, $POOL_ROUNDS rounds: $(grep -aE '^ipcbench: pool (round|rounds)' "$T.text" | head -3)"
        programs=$(sed -n 's/^ipcbench: round trip, two programs, 16 bytes: median \([0-9]*\) ns, 99% \([0-9]*\) ns.*/\1 ns, \2 ns/p' "$T.text")
        threads=$(sed -n 's/^ipcbench: round trip, two threads, 16 bytes: median \([0-9]*\) ns, 99% \([0-9]*\) ns.*/\1 ns, \2 ns/p' "$T.text")
        messages=$(sed -n 's/^ipcbench: messages, 1024 bytes: \([0-9]*\) MB\/s.*/\1 MB\/s/p' "$T.text")
        shared=$(sed -n 's/^ipcbench: shared memory, 1 MiB at a time: \([0-9]*\) MB\/s.*/\1 MB\/s/p' "$T.text")
        pool=$(sed -n 's/^ipcbench: 4 clients.*with 1 thread \([0-9]*\) requests\/s, with 4 threads \([0-9]*\) requests\/s.*/\1, \2/p' "$T.text")
        regs=$(sed -n 's/^ipcbench: round trip in registers.*receive_regs median \([0-9]*\) ns.*; channel_call to it median \([0-9]*\) ns.*receive median \([0-9]*\) ns.*/\1 ns; \2 ns; \3 ns/p' "$T.text")
        turn=$(sed -n 's/^ipcbench: round trip, two programs, one channel, 16 bytes, in turn: in registers both ways median \([0-9]*\) ns.*channel_reply_receive, median \([0-9]*\) ns.*/\1 ns, \2 ns/p' "$T.text")
        call=$(sed -n 's/^ipcbench: round trip, two programs, one channel: .*channel_call median \([0-9]*\) ns.*/\1 ns/p' "$T.text")
        answering=$(sed -n 's/^ipcbench: 4 clients, no work: .* 1 thread \([0-9]*\) requests\/s, 4 threads \([0-9]*\) requests\/s; by port_reply_receive, 1 thread \([0-9]*\) requests\/s, 4 threads \([0-9]*\) requests\/s.*/\1, \2; \3, \4/p' "$T.text")
        machine=$([ $arch = x86_64 ] && echo "PC (${TAAJ_ACCEL:-tcg})" || echo "AArch64 (emulated)")
        echo "| $machine | $cpus | $programs | $threads | $messages | $shared | $pool | $answering | $call | $regs | $turn |" >> "$SUMMARY"
    done
done
cat "$SUMMARY"
echo "the IPC benchmark: every measurement, on 1 and 2 CPUs, on both machines"
