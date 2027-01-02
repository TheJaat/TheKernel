#!/bin/sh
# portrace-test.sh - ports closed while their channels tell them they
# are ready (deadlock-1): a port dropped by the kernel's own telling
# took the channel's lock twice on one CPU, and the machine hung.
#
#   usage: portrace-test.sh ARCH IMAGE DISK LOG PORTRACE [ROUNDS]
#
# PORTRACE is the program (user/src/bin/portrace.rs) built for ARCH. The
# machine (four CPUs: a sender, a receiver and two binders side by side)
# runs `with programs portrace ROUNDS` (20000 ports a binder, unless
# told), then an ordinary command. The program must finish and the
# kernel must still answer; a hung CPU is said by the watchdog.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PORTRACE=$5
ROUNDS=${6:-20000}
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
"$TFSTOOL" put "$DISK" bin/portrace "$PORTRACE" > /dev/null || fail "cannot put portrace on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# "~~" waits up to ninety seconds for the line to finish; a few of them.
steps="$(keys "with programs portrace $ROUNDS") ret ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for ports closed while told: $ROUNDS ports a binder (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" KEYS="$steps" SMP=4 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
if grep -aq "KERNEL PANIC\|CPU EXCEPTION\|KERNEL HUNG" "$LOG"; then
    sed -n '/KERNEL PANIC\|CPU EXCEPTION\|KERNEL HUNG/,$p' "$LOG" | head -30
    fail "the kernel stopped"
fi
grep -aq "portrace: FAILED" "$LOG" && { grep -a "portrace:" "$LOG" | head; fail "portrace failed"; }
# The first line may come right after the shell's prompt, on its line.
# QUIET_END (speed-read-1): its close queues the key, wakes nobody.
said "^(taaj:[^ ]*> )?portrace: quiet ok" "QUIET_END not as it should be"
said "^portrace: $ROUNDS rounds a binder" "portrace did not start"
said "^portrace: [0-9]+ ports closed, [1-9][0-9]* messages sent" "portrace did not finish"
said "^portrace: done" "portrace did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after portrace"
grep -aE "^portrace: [0-9]+ ports closed" "$LOG"
