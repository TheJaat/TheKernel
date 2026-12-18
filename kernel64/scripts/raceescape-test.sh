#!/bin/sh
# raceescape-test.sh - K248's race step (raceescape-1): a wait's list
# and a dying thread's robust list rewritten by another thread while the
# kernel reads them, and the list's page given back (MEMORY_DISCARD) by
# a third, again and again. The kernel must use only what it read once
# and checked, and fault on nothing.
#
#   usage: raceescape-test.sh ARCH IMAGE DISK LOG RACEESCAPE [ROUNDS SEED]
#
# RACEESCAPE is the program (user/src/bin/raceescape.rs) built for ARCH.
# The machine (four CPUs, so the rewriting and discarding threads run
# truly beside the call - on one they would rarely meet, and the
# program would say odd) runs `raceescape ROUNDS SEED` (20000 rounds,
# seed 1, unless told), then an ordinary command. Plain, not `with
# programs` as race-test.sh: it starts nothing and asks for no service.
# No probe may find an escape, each must have seen the race end both
# ways, and the kernel must still answer.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
RACEESCAPE=$5
ROUNDS=${6:-20000}
SEED=${7:-1}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" put "$DISK" raceescape "$RACEESCAPE" > /dev/null || fail "cannot put raceescape on the disk"

# "~~" waits up to ninety seconds for the line to finish; a few of them.
steps="$(keys "raceescape $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the racing-lists fuzzer: $ROUNDS rounds, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" KEYS="$steps" SMP=4 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "raceescape: ESCAPE" "$LOG"; then
    grep -a "raceescape: ESCAPE" "$LOG" | head -20
    fail "the kernel used a word it had not checked"
fi
if grep -aq "raceescape: odd" "$LOG"; then
    grep -a "raceescape: odd" "$LOG" | head -5
    fail "raceescape found something odd (the race not seen both ways, or a call's answer it did not expect)"
fi
# "random": the program draws the seed and says it - kept in the log,
# so a finding can be repeated with that number. (The program raises
# fewer than 10 rounds to 10, and says the number it uses.)
[ "$SEED" = random ] && SEEN='[0-9]+' || SEEN=$SEED
said "^raceescape: [0-9]+ rounds, seed $SEEN([^0-9]|$)" "raceescape did not start"
said "^raceescape: waits: [1-9][0-9]* timed out, [1-9][0-9]* refused, [1-9][0-9]* pages given back" "the waits probe did not see the race both ways, or no page was given back"
said "^raceescape: robust: [1-9][0-9]* marked, [1-9][0-9]* kept, [1-9][0-9]* pages given back" "the robust-list probe did not see the race both ways, or no page was given back"
# Its absence is the hang check: the program never finished.
said "^raceescape: done - 2 probes, 0 escapes, 0 odd" "raceescape did not finish clean"
said '^\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^raceescape: (waits|robust|done)" "$LOG"
