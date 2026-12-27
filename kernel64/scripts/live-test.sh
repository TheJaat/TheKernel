#!/bin/sh
# live-test.sh - live queries (TheTaaJ J113), through the file
# service: livecheck, on a disk of its own, on both CPUs. It asks a query
# that stays open, changes what it matches every way there is, and checks
# what it hears - when it is not read fast enough, and when it ends - and
# then that the volume and its indexes still check on the host.
#
#   usage: live-test.sh ISO A64_IMAGE DISK LOG LIVECHECK A64_LIVECHECK

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
disk() { # disk FILE PROGRAM: 2048 blocks of 4 KiB, the program in /bin
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" && "$TFSTOOL" mkdir "$1" bin > /dev/null \
        && "$TFSTOOL" put "$1" bin/livecheck "$2" > /dev/null || fail "cannot make $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}
KEYS="$(keys 'with files livecheck') ret ~~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 and AArch64 to check live queries (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5"
disk "$DISK.aarch64" "$6"
DISK="$DISK.x86_64" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 120 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 300 > /dev/null 2>&1
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    grep -aq "== end ==" "$log" || fail "$arch: the check did not finish (log: $log)"
    grep -aq "livecheck: FAILED" "$log" && fail "$arch: $(grep -a 'livecheck: FAILED' "$log" | head -1)"
    line=$(grep -aoE "livecheck: [0-9]+ checks passed" "$log" | head -1)
    [ -n "$line" ] || fail "$arch: no 'livecheck: N checks passed' (log: $log)"
    echo "live queries ($arch): $line"
done
for arch in x86_64 aarch64; do
    "$TFSTOOL" fsck "$DISK.$arch" > "$LOG.$arch.fsck" 2>&1 || fail "$arch: fsck: $(tail -3 "$LOG.$arch.fsck")"
    "$TFSTOOL" indexes "$DISK.$arch" 2>&1 | grep -q rating && fail "$arch: the rating index was left behind"
    echo "live queries ($arch): the volume checks"
done
