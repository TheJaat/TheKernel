#!/bin/sh
# keyescape-test.sh - the sandbox-escape fuzzer's keyring step (TheTaaJ
# K248, keyescape-1): programs handed only "keyring" send every request
# there is, on it and on the keys they make, with any handles; none may
# reach the parent's key, do what is keyring.admin's, be handed a
# handle, or stop keyd for others (user/src/bin/keyescape.rs).
#
# On a test disk (made by the Makefile, keyescape on it): the ring made by
# `keyring unlock < keyescape.pass`, the kept key keyescape.bystander
# made, then keyescape - the children of odd seeds with the ring locked.
#
#   usage: keyescape-test.sh ARCH IMAGE DISK LOG [CHILDREN [ROUNDS [SEED]]]

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
CHILDREN=${5:-6}
ROUNDS=${6:-20}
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

# A passphrase for this disk's ring alone, made here and gone with it.
printf 'keyescape-%s\n' "$$" > "$LOG.pass"
"$TFSTOOL" put "$DISK" keyescape.pass "$LOG.pass" > /dev/null || fail "cannot put the passphrase's file on the disk"
rm -f "$LOG.pass"

# The ring's unlock (Argon2id, seconds under TCG) and keyescape's own
# unlocks after each locked child: waited for, "~~" ninety seconds each.
steps="see:[shell],ready see:[keyd],ready $(keys 'keyring unlock < keyescape.pass') ret see~~:[keyd],unlocked"
steps="$steps $(keys 'keyring make seal keyescape.bystander') ret ~"
steps="$steps $(keys "keyescape $CHILDREN $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the keyring-escape fuzzer: $CHILDREN programs, $ROUNDS rounds each, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 1800
else
    DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 1800
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "ESCAPE" "$LOG"; then
    grep -a "ESCAPE" "$LOG" | head -20
    fail "a program got past its keyring"
fi
grep -aE "^keyescape: (seed|the|a child|init)" "$LOG" | head -10
said "^keyescape: $CHILDREN children, $ROUNDS rounds each, seeds $SEED to [0-9]+, odd ones with the ring locked" "keyescape did not start (or found no passphrase)"
said "^keyescape: done - $CHILDREN programs with keyring \([1-9][0-9]* with the ring locked\), [0-9]+ probes \([0-9]+ answered Ok, [0-9]+ refused, at most [0-9]+ keys held by one\), 0 escapes, 0 odd" "keyescape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^keyescape: done" "$LOG"
