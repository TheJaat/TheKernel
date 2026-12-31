#!/bin/sh
# race-test.sh - two threads racing one call's buffers (K249's racing
# half, race-1): while a call reads a list from a program's memory,
# another thread of the program rewrites it, and the kernel must use
# only what it read once and checked.
#
#   usage: race-test.sh ARCH IMAGE DISK LOG RACE [ROUNDS SEED]
#
# RACE is the program (user/src/bin/race.rs) built for ARCH. The machine
# (four CPUs, so the racer runs beside the call) runs
# `with programs race ROUNDS SEED` (20000 rounds a probe, seed 1, unless
# told), then an ordinary command. No probe may find an escape, each
# must have seen the race end both ways (or nothing was measured), and
# the kernel must still answer.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
RACE=$5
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
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/race "$RACE" > /dev/null || fail "cannot put race on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# "~~" waits up to ninety seconds for the line to finish; a few of them.
steps="$(keys "with programs race $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the racing-buffers fuzzer: $ROUNDS rounds a probe, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" KEYS="$steps" SMP=4 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "race: ESCAPE" "$LOG"; then
    grep -a "race: ESCAPE" "$LOG" | head -20
    fail "the kernel used a word it had not checked"
fi
grep -a "race: odd" "$LOG" | head -5
# "random": the program draws the seed and says it - kept in the log,
# so a finding can be repeated with that number.
[ "$SEED" = random ] && SEEN='[0-9]+' || SEEN=$SEED
# The start line may come right after the shell's prompt, on its line
# ("taaj:/> race: 20000 rounds ...", aarch64-race in full-1222): the
# program's first write can beat the echo of the newline.
said "^(taaj:[^ ]*> )?race: $ROUNDS rounds a probe, seed $SEEN([^0-9]|$)" "race did not start"
said "^race: sends: [1-9][0-9]* delivered" "probe 1 delivered nothing"
said "^race: compositions: [1-9][0-9]* made and checked, [1-9][0-9]* refused" "probe 2 did not see the race both ways"
said "^race: receives: [1-9][0-9]* written, [1-9][0-9]* refused, [1-9][0-9]* buffers taken away, [1-9][0-9]* sentinel pages checked" "probe 3 did not see the race both ways"
said "^race: done - 3 probes, $ROUNDS rounds each, 0 escapes, 0 odd" "race did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^race: (sends|compositions|receives|done)" "$LOG"
