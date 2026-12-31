#!/bin/sh
# escape-test.sh - the sandbox-escape fuzzer (K248): programs handed a
# few handles with few rights try every way past them, and none may get
# one.
#
#   usage: escape-test.sh ARCH IMAGE DISK LOG ESCAPE [CHILDREN ROUNDS SEED]
#
# ESCAPE is the program (user/src/bin/escape.rs) built for ARCH. The
# machine runs `with programs escape CHILDREN ROUNDS SEED` (20 children
# of 20 rounds, seed 1, unless told), then an ordinary command. Every
# child must report, none find an escape, every plain touch of the
# kernel's memory must fault - and the kernel must still answer.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
ESCAPE=$5
CHILDREN=${6:-20}
ROUNDS=${7:-20}
SEED=${8:-1}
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
"$TFSTOOL" put "$DISK" bin/escape "$ESCAPE" > /dev/null || fail "cannot put escape on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# Up to ten seconds a child: "~~" (ninety seconds each) a few times.
steps="$(keys "with programs escape $CHILDREN $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the sandbox-escape fuzzer: $CHILDREN programs, $ROUNDS rounds each, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "ESCAPE" "$LOG"; then
    grep -a "ESCAPE" "$LOG" | head -20
    fail "a program got past its handles"
fi
said "^escape: $CHILDREN children, $ROUNDS rounds each, seeds $SEED to " "escape did not start"
said "^escape: 10 touches of the kernel's memory, each a fault" "not every touch of the kernel's memory faulted"
said "^escape: done - $CHILDREN sandboxed programs, [0-9]+ probes, 0 escapes, 0 odd" "escape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^escape: done" "$LOG" | head -1
