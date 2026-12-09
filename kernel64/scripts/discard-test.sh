#!/bin/sh
# discard-test.sh - DISCARD (J117, TRIM) through each block driver.
#
#   usage: discard-test.sh ISO DISK LOG
#
# A PC with three disks beside the system's - virtio-blk, NVMe, and a
# SATA disk on an AHCI controller - each an 8 MiB raw image full of a
# pattern, given to QEMU with discard=unmap. `discardcheck` discards
# sectors 4096-6143 on each (and checks the wrong requests refused);
# then each image must have those sectors zeros, and every other byte
# as it was.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

pattern() { # pattern FILE: 8 MiB, no sector of zeros
    python3 -I -c '
import sys
sector = lambda s: bytes(((s * 31 + i * 7) & 0xFF) | 1 for i in range(512))
open(sys.argv[1], "wb").write(b"".join(sector(s) for s in range(16384)))
' "$1" || fail "cannot make $1"
}

for kind in blk nvme ahci; do
    pattern "$LOG.$kind.img"
    cp "$LOG.$kind.img" "$LOG.$kind.before"
done
drive() { echo "-drive file=$LOG.$1.img,format=raw,if=none,id=$1,discard=unmap"; }
MACHINE="$(drive blk) -device virtio-blk-pci,drive=blk \
$(drive nvme) -device nvme,serial=taajtrim,drive=nvme \
$(drive ahci) -device ahci,id=sata -device ide-hd,drive=ahci,bus=sata.0"
KEYS="$(echo 'discardcheck' | sed -e 's/./& /g') ret see:[discardcheck],every,check"
echo "Booting a PC with three disks to discard on (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$KEYS" QEMU_ARGS="$MACHINE" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 90

said '\[blk\] takes discards: up to [0-9]+ sectors each' "virtio-blk did not offer discards, or blk did not take them"
said '\[nvme\] takes discards: Dataset Management' "the NVMe controller did not say it takes Dataset Management"
said '\[ahci\] takes discards: TRIM' "the SATA disk did not say it takes TRIM"
said '\[discardcheck\] 3 disk\(s\), every check held' "discardcheck did not pass on three disks"
[ "$(grep -ac '\[discardcheck\] install.disk[.0-9]*: takes discards' "$LOG")" -eq 3 ] || fail "not every disk took discards"
grep -aE 'FAILED|KERNEL PANIC|CPU EXCEPTION' "$LOG" && fail "something failed"
for kind in blk nvme ahci; do
    python3 -I -c '
import sys
now, before = open(sys.argv[1], "rb").read(), open(sys.argv[2], "rb").read()
a, b = 4096 * 512, 6144 * 512
assert len(now) == len(before), "the image changed size"
assert now[a:b] == bytes(b - a), "sectors 4096-6143 are not zeros"
assert now[:a] == before[:a] and now[b:] == before[b:], "bytes outside the range changed"
' "$LOG.$kind.img" "$LOG.$kind.before" || fail "$kind: the image is not what the discard should leave"
done
rm -f "$LOG".*.before
echo "discard: blk, nvme and ahci each threw away 2048 sectors, and nothing else"
