#!/bin/sh
# fuzz-test.sh - the system-call fuzzer (K104, journal entry 123): the
# kernel takes random calls from programs with no handles, and is still
# there afterwards.
#
#   usage: fuzz-test.sh ARCH IMAGE DISK LOG FUZZ [CHILDREN CALLS SEED]
#
# FUZZ is the fuzz program (user/src/bin/fuzz.rs) built for ARCH. The
# machine runs `with programs fuzz CHILDREN CALLS SEED` (100 children of
# 3000 calls each, seed 1, unless told) and then a few ordinary
# commands. It must say how every child ended, never panic, and answer
# the commands after - a kernel that hung or lost something would not.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
FUZZ=$5
CHILDREN=${6:-100}
CALLS=${7:-3000}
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
"$TFSTOOL" put "$DISK" bin/fuzz "$FUZZ" > /dev/null || fail "cannot put fuzz on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# The fuzzer's line runs for up to two seconds a child: "~~" a few times.
steps="$(keys "with programs fuzz $CHILDREN $CALLS $SEED ${TRACE:-}") ret ~~ ~~ ~~ ~~"
steps="$steps $(keys 'ps') ret ~ $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the system-call fuzzer: $CHILDREN programs, $CALLS calls each, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
said "^fuzz: $CHILDREN children, $CALLS calls each, seeds $SEED to " "fuzz did not start"
said "^fuzz: [0-9]+ made all their calls, [0-9]+ were killed for breaking a rule, [0-9]+ were stopped after 2 s, [0-9]+ ended otherwise, 0 did not start" \
    "fuzz did not say how every child ended (or one did not start)"
said "^fuzz: done - $CHILDREN programs with no handles, [0-9]+ calls from those that finished, the kernel still here" "fuzz did not finish"
# The shell's "ran" line anywhere on a line (test-robust-1): it comes
# through the log after the shell has written its next prompt, and on
# AArch64's serial line often on it ("taaj:/> [shell] ran ...").
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "^fuzz: [0-9]+ made all" "$LOG" | head -1
# Most children make all their calls (fuzz-stops-1; the rule agreed with
# TheJat-WSL, mail 250): at least 90 in 100. Fewer means a call that
# waits is drawn as often as the rest - missing from fuzz.rs's WAITING.
# fuzz ran the first stopped seed again, each call written before it
# was made: the last one written names the call to list.
finished=$(grep -aoE "^fuzz: [0-9]+ made all their calls" "$LOG" | head -1 | grep -oE "[0-9]+")
if [ $((finished * 10)) -lt $((CHILDREN * 9)) ]; then
    last=$(grep -aoE "^fuzz: call [0-9]+: [0-9]+\(" "$LOG" | tail -1 | sed -E 's/.*: ([0-9]+)\(/\1/')
    name=$(awk '/^pub mod call \{/{p=1} p&&/^\}/{exit} p' "$HERE/../../abi/src/lib.rs" | grep -oE "pub const [A-Z0-9_]+: u64 = ${last:-x};" | sed -E 's/pub const ([A-Z0-9_]+):.*/\1/')
    fail "only $finished of $CHILDREN children made all their calls (90 in 100 needed): the stopped ones stood still in call ${last:-unknown}${name:+ ($name)} - list it in fuzz.rs's WAITING if it waits"
fi
