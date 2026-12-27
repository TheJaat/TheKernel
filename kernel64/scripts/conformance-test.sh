#!/bin/sh
# conformance-test.sh - libc-test on TheTaaJ (TheTaaJ J89): the tests
# tools/conformance.py built, on a disk of their own, run by ctrun.
#
#   usage: conformance-test.sh ARCH IMAGE OUT LOG CTRUN RESULTS
#
# ARCH x86_64 (IMAGE an ISO) or aarch64 (IMAGE the kernel's Image). OUT
# is conformance.py's build: OUT/ct/*, OUT/list. One boot types
#
#   with programs ctrun /ct/list
#
# and waits for "ct: done". With SH (libc's sh, programs/sh.c) the disk
# has /bin/sh too, as a system does: popen, system and wordexp's command
# substitution start it. conformance.py then reads the log, writes
# OUT/results.txt (one line a test) and fails if a test that passed in
# RESULTS, the baseline kept, does not now. The pass rate is its table.
set -u
ARCH=$1
IMAGE=$2
OUT=$3
LOG=$4
CTRUN=$5
RESULTS=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
DISK=$LOG.disk

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

rm -f "$DISK"
# 128 MiB since night-c1: 314 programs built (pthread_atfork's test
# builds now), 16144 blocks of them on AArch64 and 17224 on x86_64 - more
# than the 16379 a 64 MiB volume has free.
"$TFSTOOL" mkfs "$DISK" 32768 > /dev/null && truncate -s 128M "$DISK" || fail "cannot make $DISK"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null && "$TFSTOOL" mkdir "$DISK" ct > /dev/null || fail "cannot make the directories"
"$TFSTOOL" put "$DISK" bin/ctrun "$CTRUN" > /dev/null || fail "cannot put ctrun"
if [ -n "${SH:-}" ]; then
    "$TFSTOOL" put "$DISK" bin/sh "$SH" > /dev/null || fail "cannot put sh"
fi
"$TFSTOOL" put "$DISK" ct/list "$OUT/list" > /dev/null || fail "cannot put the list"
for test in $(cat "$OUT/list"); do
    "$TFSTOOL" put "$DISK" "ct/$test" "$OUT/ct/$test" > /dev/null || fail "cannot put $test"
done
# Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
# shell checks each program it starts there against /bin/signed,
# rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# ~~ waits up to 90 s for the line just entered; the whole run is
# minutes emulated.
STEPS="$(keys 'with programs ctrun /ct/list') ret ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ $(keys 'echo == end ==') ret ~"
echo "Booting $ARCH to run $(wc -l < "$OUT/list") libc-test programs (log: $LOG)..."
if [ "$ARCH" = x86_64 ]; then
    DISK="$DISK" SMP=2 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 900 > /dev/null 2>&1
else
    SLOTS=2 KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 900 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the system stopped during the run (log: $LOG)"
python3 -I "$ROOT/tools/conformance.py" report "$LOG" "$ARCH" "$OUT" "$RESULTS"
