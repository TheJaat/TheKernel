#!/bin/sh
# gpt-test.sh - the file service finds its volume in a GPT partition
# (TheTaaJ K11): the test disk, wrapped by `tfstool gpt` in a GUID
# partition table - a protective MBR, the table, the partition from
# sector 2048, the table's copy at the end - as a PC's own disk is laid
# out. TheTaaJ boots, fs names the partition, and a file on it is read.
#
#   usage: gpt-test.sh x86_64|aarch64 IMAGE DISK LOG
#
# IMAGE is the ISO (x86_64) or the kernel image (aarch64); DISK the GPT
# disk.

set -eu
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
SCRIPTS=$(cd "$(dirname "$0")" && pwd)
fail() { echo "FAIL ($ARCH): $*"; exit 1; }

# The partition runs from 2048 to just before the table's copy.
SECTORS=$(($(stat -c %s "$DISK") / 512))
LAST=$((SECTORS - 34))
KEYS="c a t spc w e l c o m e ret ~"

if [ "$ARCH" = x86_64 ]; then
    DISK="$DISK" KEYS="$KEYS" "$SCRIPTS/qemu-boot.sh" "$IMAGE" "$LOG"
else
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$SCRIPTS/aarch64-boot.sh" "$IMAGE" "$LOG" 40
fi

# fs prints its ready line while the shell may already be waiting: it
# can follow the prompt on the same line, so no ^ for fs's lines.
grep -aq "\[fs\] TaajFS partition: sectors 2048 to $LAST\b" "$LOG" \
    || fail "fs did not find the TaajFS partition at sectors 2048 to $LAST: $(grep -a '\[fs\]' "$LOG" | head -3)"
grep -aq "\[fs\] ready: TaajFS on the disk" "$LOG" || fail "fs did not mount the volume in the partition"
grep -aq "Hello from the host" "$LOG" || fail "a file in the partition could not be read"
echo "GPT ($ARCH): fs found the TaajFS partition at sectors 2048 to $LAST, mounted it, and a file on it was read"
