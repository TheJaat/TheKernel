#!/bin/sh
# settingsescape-test.sh - the sandbox-escape fuzzer's settings step
# (TheTaaJ K248, settingsescape-1): programs handed only "settings" send
# every request there is, and messages of any length, with any handles;
# none may change a setting, be handed a handle, or stop settingsd for
# others (user/src/bin/settingsescape.rs).
#
#   usage: settingsescape-test.sh ARCH IMAGE DISK LOG [CHILDREN [ROUNDS [SEED]]]

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
CHILDREN=${5:-6}
ROUNDS=${6:-20}
SEED=${7:-1}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

steps="see:[shell],ready $(keys "settingsescape $CHILDREN $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the settings-escape fuzzer: $CHILDREN programs, $ROUNDS rounds each, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 1500
else
    DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 1500
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "ESCAPE" "$LOG"; then
    grep -a "ESCAPE" "$LOG" | head -20
    fail "a program got past its settings"
fi
# settingsd started again by init: a child stopped it.
! grep -aq "settingsd ended with code" "$LOG" || { grep -a "settingsd ended with code" "$LOG" | head -3; fail "settingsd ended while the fuzzer ran"; }
grep -aE "^settingsescape: (seed|the|a child)" "$LOG" | head -10
said "^settingsescape: $CHILDREN children, $ROUNDS rounds each, seeds $SEED to " "settingsescape did not start"
said "^settingsescape: done - $CHILDREN programs with settings, [0-9]+ probes \([0-9]+ answered Ok, [0-9]+ refused, [0-9]+ unanswered, at most [0-9]+ watches kept for one\), the marker set [1-9][0-9]* times, 0 escapes, 0 odd" "settingsescape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^settingsescape: done" "$LOG"
