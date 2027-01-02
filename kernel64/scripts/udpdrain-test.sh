#!/bin/sh
# udpdrain-test.sh - how the network service empties programs' sockets
# (TheTaaJ net-drain-1): one program's UDP send rate through this
# machine itself, two sockets sending in turns (neither starved), and a full
# socket closed at once - its port free again soon, its queue taken a
# few messages a turn (user/src/bin/udpdrain.rs).
#
#   usage: udpdrain-test.sh ARCH IMAGE DISK LOG [DATAGRAMS]
#
# DISK is a test disk with the programs installed (make-test-disk):
# udpdrain among them, with its manifest's "uses net".

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
COUNT=${5:-4000}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# A card, so that the network service runs; nothing outside is used.
steps="$(keys "udpdrain $COUNT") ret ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for udpdrain, $COUNT datagrams (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev user,id=n0 -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" KEYS="$steps" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
grep -aE "^udpdrain: " "$LOG"
# A service that sat on a socket (waiting for a message that never
# comes) is stopped by init after its pings go unanswered, and started
# again with its sockets: udpdrain would then pass, late. Not allowed.
# (Anywhere on a line, test-robust-1: init's line can follow the shell's
# prompt on AArch64's serial line, and must not hide there.)
! grep -aq '\[init\] net has not answered' "$LOG" || fail "the network service stopped answering (waiting on a quiet socket?)"
! grep -aq "^udpdrain: FAILED" "$LOG" || fail "udpdrain failed"
said "^udpdrain: rate - $COUNT sent in [0-9]+ us .*, [1-9][0-9]* delivered" "no send rate"
said "^udpdrain: fair - two sockets sending [0-9]+ ticks: [1-9][0-9]* and [1-9][0-9]* sent, [1-9][0-9]* and [1-9][0-9]* delivered" "no fairness"
said "^udpdrain: drain - [0-9]+ queued, the socket closed: its port free again" "the closed socket's port was not freed"
said "^udpdrain: done" "udpdrain did not finish"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after udpdrain"
