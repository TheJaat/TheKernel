#!/bin/sh
# viewescape-test.sh - the sandbox-escape fuzzer's file step (TheTaaJ
# K248, escape-files-1): programs handed only a user's view of the disk
# (open::VIEW, a session's files) send every file request there is,
# raw, on paths in, out of and around the home; nothing hidden may be
# told, nothing outside the home changed (user/src/bin/viewescape.rs).
#
#   usage: viewescape-test.sh ARCH IMAGE DISK LOG VIEWESCAPE [CHILDREN [ROUNDS [SEED]]]

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
VIEWESCAPE=$5
CHILDREN=${6:-10}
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
"$TFSTOOL" put "$DISK" bin/viewescape "$VIEWESCAPE" > /dev/null || fail "cannot put viewescape on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# "~~" waits up to ninety seconds for the line to have run, and once it
# has, at once: twelve of them are up to 18 minutes, inside the boot's
# 1500 s. A child takes ~10 s alone, but ~60 s under TCG on a loaded host
# (m4-all-1's first test64: aarch64, 7 children in 450 s - the five
# waits of before ran out, and "echo still here" was typed in the
# middle).
steps="$(keys "with programs viewescape $CHILDREN $ROUNDS $SEED") ret ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the view-escape fuzzer: $CHILDREN programs, $ROUNDS rounds each, seed $SEED (log: $LOG)..."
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
    fail "a program got past its view"
fi
said "^viewescape: $CHILDREN children, $ROUNDS rounds each, seeds $SEED to " "viewescape did not start"
said "^viewescape: done - $CHILDREN programs with eve's view, [0-9]+ probes \([0-9]+ answered Ok\), 0 escapes, 0 odd" "viewescape did not finish clean"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^viewescape: (done|seed)" "$LOG" | head -3
