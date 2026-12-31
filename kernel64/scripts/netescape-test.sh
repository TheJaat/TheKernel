#!/bin/sh
# netescape-test.sh - the sandbox-escape fuzzer's network step (TheTaaJ
# K248, escape-net-1): programs handed only a TCP connection (and its
# rings), a listener and a UDP socket send every message there is on
# them, attach handles, and scribble over the rings, while the parent
# keeps a connection and a socket of its own busy; none may see or
# change the parent's bytes, be handed what it did not ask for, or
# stop the network service (user/src/bin/netescape.rs). Each child's last
# datagrams, left in its socket's channel as it ends, must be seen as its
# own, never in the next child's time (netescape-1).
#
#   usage: netescape-test.sh ARCH IMAGE DISK LOG [CHILDREN [ROUNDS [SEED]]]
#
# DISK is a test disk with the programs installed (make-test-disk):
# netescape among them, with its manifest's "uses net".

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

# A card, so that the network service runs; nothing outside is used
# (every connection is to this machine itself, 127.0.0.1).
steps="$(keys "netescape $CHILDREN $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the network-escape fuzzer: $CHILDREN programs, $ROUNDS rounds each, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev user,id=n0 -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 1500
else
    DISK="$DISK" KEYS="$steps" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 1500
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "ESCAPE" "$LOG"; then
    grep -a "ESCAPE" "$LOG" | head -20
    fail "a program got past its connection, listener or socket"
fi
grep -aE "^netescape: seed" "$LOG" | head -10
said "^netescape: $CHILDREN children, $ROUNDS rounds each, seeds $SEED to " "netescape did not start"
said "^netescape: done - $CHILDREN programs with a connection, a listener and a socket, [0-9]+ probes \([0-9]+ passed on, [1-9][0-9]* datagrams from them seen, [1-9][0-9]* of the [0-9]+ sent as they ended, [0-9]+ channels given up by the service\), 0 escapes, 0 odd" "netescape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^netescape: done" "$LOG"
