#!/bin/sh
# fstools-test.sh - TRIM, quotas and growth on TheTaaJ (TheTaaJ
# fstools-1): the file protocol's TRIM, QUOTA_GET, QUOTA_SET and RESIZE
# through fstrim, quota, growfs and libc's quotactl.
#
# DISK is a test disk (make-test-disk). The host grows its image by 4 MiB
# before the boot - the volume does not know yet - and gives it to QEMU
# as the system's disk with discard=unmap. Typed at the shell:
#
#   quota                       none kept yet
#   with files cquota           quotactl: a limit set and read, a write
#                               past it EDQUOT, the limit taken away
#   quota set 0 1 0             owner 0 at most one block: the shell's
#   echo hi > over              write is refused (over the disk quota)
#   quota                       the limit and the use
#   quota set 0 0 0             and no limit again
#   fstrim                      "N blocks discarded"
#   df ; growfs ; df            16 MiB, grown to 20 MiB, 20 MiB
#
# After the boot the host reads the image: the volume 5120 blocks, and
# tfstool fsck clean. The test starts no helper of its own: QEMU is
# qemu-boot.sh's, which stops it whatever happens.
#
#   usage: fstools-test.sh ISO DISK LOG CQUOTA

set -u
ISO=$1
DISK=$2
LOG=$3
CQUOTA=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }
said() { grep -aEq "$1" "$LOG" || fail "$2"; }

"$TFSTOOL" put "$DISK" bin/cquota "$CQUOTA" > /dev/null || fail "cannot put cquota"
before=$("$TFSTOOL" dump "$DISK" | sed -n 's/.* of \([0-9]*\) free$/\1/p' | tail -1)
# The test disk's size worked out, not written (the merge forward of
# night-b2: main made the test disks 16 MiB, TEST_DISK_BLOCKS 4096, and
# works the size out in its tests): the volume fills the disk, and
# growfs takes it 4 MiB further.
BLOCKS=$(( $(stat -c %s "$DISK") / 4096 ))
GROWN=$(( BLOCKS + 1024 ))
[ "$before" = "$BLOCKS" ] || fail "the test disk is $before blocks, not $BLOCKS"
truncate -s $(( GROWN * 4096 )) "$DISK" || fail "cannot grow $DISK"

KEYS="$(line 'quota') $(line 'with files cquota') $(line 'quota set 0 1 0') $(line 'echo hi > over') $(line 'quota')"
KEYS="$KEYS $(line 'quota set 0 0 0') $(line 'fstrim') $(line 'df') $(line 'growfs') $(line 'df') $(line 'echo == end ==')"
echo "Booting to set a quota, trim and grow the volume (log: $LOG)..."
# (Its own name for the image: `DISK= ... file=$DISK` in one command
# would be expanded after DISK was emptied - QEMU given no file.)
IMAGE=$DISK
DISK= KEYS="$KEYS" SMP=2 QEMU_ARGS="-drive file=$IMAGE,format=raw,if=none,cache=unsafe,id=d0,discard=unmap -device virtio-blk-pci,drive=d0" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 150 > /dev/null 2>&1

said '== end ==' "the commands did not all run"
said 'quota: /: no quotas kept' "quota did not say none were kept"
said 'cquota: [0-9]+ checks, all passed' "cquota's checks did not all pass"
said 'cquota: a write past the limit: over the disk quota' "cquota's write past the limit was not EDQUOT"
said 'quota: owner 0: at most 1 blocks and - files' "quota set did not say the limit"
said 'over: over the disk quota|over the disk quota' "the shell's write past the limit was not refused for the quota"
said '^ +0 +[0-9]+ +1 +[0-9]+ +-' "quota did not list owner 0 with its limit of 1 block"
said 'fstrim: /: [0-9]+ blocks discarded' "fstrim did not say how many blocks it discarded"
said "^ +$(( BLOCKS * 4 )) +[0-9]+ +[0-9]+ +[0-9]+% /.?\$" "df did not say $(( BLOCKS / 256 )) MiB before growfs"
said "growfs: /: $BLOCKS -> $GROWN blocks" "growfs did not grow the volume to the disk"
said "^ +$(( GROWN * 4 )) +[0-9]+ +[0-9]+ +[0-9]+% /.?\$" "df did not say $(( GROWN / 256 )) MiB after growfs"
grep -aE 'FAILED|KERNEL PANIC|CPU EXCEPTION|panicked' "$LOG" && fail "something failed"

total=$("$TFSTOOL" dump "$DISK" | sed -n 's/.* of \([0-9]*\) free$/\1/p' | tail -1)
[ "$total" = "$GROWN" ] || fail "the volume on the disk is $total blocks, not $GROWN"
"$TFSTOOL" fsck "$DISK" > "$DISK.fsck" 2>&1 && grep -q "fsck: clean" "$DISK.fsck" || { cat "$DISK.fsck"; fail "fsck is not clean"; }
told=$(grep -aoE 'fstrim: /: [0-9]+ blocks discarded' "$LOG" | grep -oE '[0-9]+' | head -1)
rm -f "$DISK" "$DISK.fsck"
echo "fstools: a quota held (EDQUOT through quotactl, the shell's write refused); fstrim discarded $told blocks; growfs took the volume from $BLOCKS to $GROWN blocks, df said $(( GROWN / 256 )) MiB; fsck clean"
