#!/bin/sh
# raceescape-test.sh - K248's race step (raceescape-1): a program that
# holds nothing it may use rewrites the lists two calls read from its
# memory - OBJECT_WAIT_FOR's (handle, what) pairs and the robust list
# the kernel walks when a thread ends - while a third thread gives the
# list page back (MEMORY_DISCARD). The kernel must use only what it read
# once and checked, and never write a word the dying thread did not own.
#
#   usage: raceescape-test.sh ARCH IMAGE DISK LOG [ROUNDS SEED]
#
# DISK is an ordinary test disk (make-test-disk): raceescape is in /bin,
# signed, its manifest - empty - packaged. The machine (four CPUs, so
# the racer and the discarder run beside the call) runs plain
# `raceescape ROUNDS SEED`, not `with programs`: it starts nothing and
# must hold no more than its manifest gives (20000 rounds for the
# waits and 2000 dying threads for the robust lists, seed 1, unless
# told), then an ordinary command. No probe may find an escape, each must
# have seen the race end both ways with pages given back under it (or
# nothing was measured), and the kernel must still answer. The same
# shape as race-test.sh, which races the three calls that move things
# out of a program.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
ROUNDS=${5:-20000}
SEED=${6:-1}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# "~~" waits up to ninety seconds for the line to finish; a few of them.
# The robust probe starts and ends a thread each round, so it is the
# slow one under TCG: six waits, one more than race-test's.
steps="$(keys "raceescape $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the raceescape fuzzer: $ROUNDS rounds, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 720
else
    DISK="$DISK" KEYS="$steps" SMP=4 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 720
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "raceescape: ESCAPE" "$LOG"; then
    grep -a "raceescape: ESCAPE" "$LOG" | head -20
    fail "the kernel used a word it had not checked, or wrote one the thread did not own"
fi
# An odd answer (neither good nor a refusal) or a probe that could not
# be set up fails at once, with its line: unlike race-test, which
# shows them and lets the done line judge, so the cause is in the FAIL.
if grep -aq "raceescape: odd" "$LOG"; then
    grep -a "raceescape: odd" "$LOG" | head -5
    fail "raceescape met an answer it did not expect"
fi
# "random": the program draws the seed and says it - kept in the log,
# so a finding can be repeated with that number.
[ "$SEED" = random ] && SEEN='[0-9]+' || SEEN=$SEED
# The program raises ROUNDS below 10 to 10; the test is given more.
said "^raceescape: $ROUNDS rounds, seed $SEEN([^0-9]|$)" "raceescape did not start"
said "^raceescape: waits: [1-9][0-9]* timed out, [1-9][0-9]* refused, [1-9][0-9]* pages given back" "the waits probe did not see the race both ways"
said "^raceescape: robust: [1-9][0-9]* marked, [1-9][0-9]* kept, [1-9][0-9]* pages given back" "the robust probe did not see the race both ways"
said "^raceescape: done - 2 probes, 0 escapes, 0 odd" "raceescape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^raceescape: (waits|robust|done)" "$LOG"
