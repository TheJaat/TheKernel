#!/bin/sh
# mnt-test.sh - /mnt (TheTaaJ J67, J68): a FAT volume made on this host,
# on a second disk, read and written by the machine's programs, and
# then checked here by the tools everyone else uses.
#
#   usage: mnt-test.sh ARCH IMAGE DISK LOG
#
# ARCH: x86_64, or aarch64 (K168): there, the system disk on virtio-mmio
# and the second disk on virtio over the virt machine's PCIe, both times
# (in place of the PC's NVMe for the partitioned one). A second disk on
# virtio-mmio is not driven: AArch64's blk takes one virtio-mmio disk,
# and took the FAT one for the system's (docs/tier1-tests.md).
#
# Two boots of the PC, the system disk as for every test and a second
# disk beside it:
#
#   1. a disk that is one FAT32 volume throughout (as a stick is made),
#      on virtio: mkfs.fat and mcopy put hello.txt, alongername.text and
#      dir/note.txt on it;
#   2. a disk with an MBR partition table and a FAT16 partition, not at
#      the start, on NVMe.
#
# Typed at the machine's shell, each time:
#
#   ls /mnt                              what mcopy put there
#   cat /mnt/hello.txt                   read
#   cat /mnt/alongername.text            a long name
#   write /mnt/made.txt written by taaj  a file made
#   mkdir /mnt/made                      a directory made
#   cp /mnt/hello.txt /mnt/made/copy.txt a file copied into it
#   rm /mnt/dir/note.txt                 a file removed
#   cat /mnt/ppp...                      a name of 100 bytes (J118)
#   cp /mnt/ppp... /mnt/made             one made
#   mv /mnt/made/ppp... /mnt/made/qqq... renamed (100 q's)
#   rm /mnt/kkk...                       one removed
#   ls /mnt/made
#   echo /mnt/h*                         a wildcard into the mount: the
#                                        shell's own listing (shell-glob-1)
#   cd /mnt/made; echo in c*; cd /    cd into it, a wildcard there
#
# Then here: mtype finds what was written, mdir what was removed gone,
# and fsck.fat finds nothing wrong.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g' -e 's/\./dot/g' -e 's/\//slash/g'
}

# Names past 64 bytes (J118): 100 p's to read and copy, 100 k's to remove,
# 100 q's to rename the copy to - typed whole (the shell's wildcards do
# not reach into a mount; 255 letters would outlast the boot: 255 is the
# host tests' and longnames64-test's).
Q100=$(printf 'q%.0s' $(seq 100))
P100=$(printf 'p%.0s' $(seq 100))
K100=$(printf 'k%.0s' $(seq 100))
names() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

KEYS="$(keys 'ls /mnt') ret ~ $(keys 'cat /mnt/hello.txt') ret ~ $(keys 'cat /mnt/alongername.text') ret ~ \
$(keys 'write /mnt/made.txt written by taaj') ret ~ $(keys 'mkdir /mnt/made') ret ~ $(keys 'cp /mnt/hello.txt /mnt/made/copy.txt') ret ~ \
$(keys 'rm /mnt/dir/note.txt') ret ~ $(names "cat /mnt/$P100") ret ~ $(names "cp /mnt/$P100 /mnt/made") ret ~ \
$(names "mv /mnt/made/$P100 /mnt/made/$Q100") ret ~ $(names "rm /mnt/$K100") ret ~ $(keys 'ls /mnt/made') ret ~ $(keys 'df') ret ~ $(keys 'df /mnt /tmp') ret ~ \
$(keys 'echo /mnt/h') shift-8 ret ~ $(keys 'cd /mnt/made') semicolon $(keys ' echo in c') shift-8 semicolon $(keys ' cd /') ret ~"

# A FAT volume's files, made here: at OFFSET bytes into FILE.
fill() {
    printf 'hello from the host\n' > "$LOG.hello"
    printf 'a name longer than eight and three\n' > "$LOG.long"
    printf 'to be removed\n' > "$LOG.note"
    MTOOLS_SKIP_CHECK=1 mmd -i "$1@@$2" ::/dir || return 1
    MTOOLS_SKIP_CHECK=1 mcopy -i "$1@@$2" "$LOG.hello" ::/hello.txt || return 1
    MTOOLS_SKIP_CHECK=1 mcopy -i "$1@@$2" "$LOG.long" ::/alongername.text || return 1
    MTOOLS_SKIP_CHECK=1 mcopy -i "$1@@$2" "$LOG.note" ::/dir/note.txt || return 1
    printf 'kept for the host\n' > "$LOG.kept"
    printf 'for the shell to remove\n' > "$LOG.gone"
    MTOOLS_SKIP_CHECK=1 mcopy -i "$1@@$2" "$LOG.kept" "::/$P100" || return 1
    MTOOLS_SKIP_CHECK=1 mcopy -i "$1@@$2" "$LOG.gone" "::/$K100"
}

# boot WHAT DEVICE FILE OFFSET KIND START: one boot with FILE as the
# second disk on DEVICE, its KIND volume at OFFSET bytes (sector START);
# then the volume checked.
boot() {
    what=$1 device=$2 file=$3 offset=$4 kind=$5 start=$6 log="$LOG.$1"
    echo "Booting $ARCH with $what on a second disk (log: $log)..."
    if [ "$ARCH" = aarch64 ]; then
        KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -drive file=$file,format=raw,if=none,id=m0 -device $device,drive=m0" \
            "$HERE/aarch64-boot.sh" "$IMAGE" "$log" 200
    else
        DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-drive file=$file,format=raw,if=none,id=m0 -device $device,drive=m0" \
            "$HERE/qemu-boot.sh" "$IMAGE" "$log" 150
    fi
    said() {
        grep -aEq "$1" "$log" || fail "$what: $2"
    }
    said "\[mnt\] ready: install\.disk's $kind at sectors $start to [0-9]+, [0-9]+ of [0-9]+ KiB free, at /mnt" "mnt did not find the volume"
    said ' hello\.txt.?$' "ls /mnt did not list hello.txt"
    said ' alongername\.text.?$' "ls /mnt did not list the long name"
    said '^hello from the host' "cat did not read hello.txt"
    said '^a name longer than eight and three' "cat did not read the file with a long name"
    said ' copy\.txt.?$' "ls /mnt/made did not list the copy"
    # df (K227): the volume's size as mnt found it, /'s too, and /tmp's
    # files in memory, which cannot say.
    total=$(grep -aoE "[0-9]+ of [0-9]+ KiB free, at /mnt" "$log" | head -1 | sed -E 's/.* of ([0-9]+) KiB.*/\1/')
    said "^ +$total +[0-9]+ +[0-9]+ +[0-9]+% /mnt.?\$" "df did not say /mnt's size as mnt found it ($total KiB)"
    said '^ +[0-9]+ +[0-9]+ +[0-9]+ +[0-9]+% /.?$' "df did not say /'s size"
    said '^ +- +- +- +- /tmp \(cannot say\).?$' "df /tmp did not say it cannot say"
    # The shell's own wildcards reach into the mount (shell-glob-1): it
    # lists /mnt through the same mount table as its programs.
    said '^/mnt/hello\.txt\s*$' "the shell's wildcard /mnt/h* did not match /mnt/hello.txt"
    said '^in copy\.txt\s*$' "after cd /mnt/made, the wildcard c* did not match copy.txt"
    MTOOLS_SKIP_CHECK=1 mtype -i "$file@@$offset" ::/made.txt 2>/dev/null | grep -q '^written by taaj$' || fail "$what: made.txt is not on the disk as written"
    MTOOLS_SKIP_CHECK=1 mtype -i "$file@@$offset" ::/made/copy.txt 2>/dev/null | grep -q '^hello from the host$' || fail "$what: the copy is not on the disk"
    MTOOLS_SKIP_CHECK=1 mdir -i "$file@@$offset" ::/dir 2>/dev/null | grep -qi 'note' && fail "$what: dir/note.txt was not removed"
    said '^kept for the host' "cat did not read the file of a 100-byte name"
    MTOOLS_SKIP_CHECK=1 mtype -i "$file@@$offset" "::/made/$Q100" 2>/dev/null | grep -q '^kept for the host$' || fail "$what: the long name copied and renamed (100 q's) is not on the disk as written"
    MTOOLS_SKIP_CHECK=1 mtype -i "$file@@$offset" "::/$P100" 2>/dev/null | grep -q '^kept for the host$' || fail "$what: the 100-byte name is not on the disk any more"
    MTOOLS_SKIP_CHECK=1 mdir -i "$file@@$offset" -b ::/ 2>/dev/null | grep -q "$K100" && fail "$what: the 100-byte name was not removed"
    dd if="$file" of="$file.volume" bs=512 skip=$((offset / 512)) 2>/dev/null
    fsck.fat -n "$file.volume" > "$log.fsck" 2>&1 || { cat "$log.fsck"; fail "$what: fsck.fat found the volume damaged"; }
    rm -f "$file.volume"
    echo "mnt: $what: read, written, its size said by df, and clean by fsck.fat"
}

# 1: one FAT32 volume, the whole disk.
rm -f "$LOG.whole.img"
mkfs.fat -F 32 -C -n TAAJMNT "$LOG.whole.img" 65536 > /dev/null || fail "mkfs.fat could not make the volume"
fill "$LOG.whole.img" 0 || fail "mtools could not fill the volume"
if [ "$ARCH" = aarch64 ]; then WHOLE_DEVICE=virtio-blk-pci PARTED_DEVICE=virtio-blk-pci; else WHOLE_DEVICE=virtio-blk-pci PARTED_DEVICE="nvme,serial=taajmnt"; fi
boot whole $WHOLE_DEVICE "$LOG.whole.img" 0 Fat32 0

# 2: an MBR, and a FAT16 partition at 1 MiB.
rm -f "$LOG.parted.img" "$LOG.part.img"
dd if=/dev/zero of="$LOG.parted.img" bs=1M count=40 2>/dev/null
printf 'label: dos\nstart=2048, size=61440, type=6\n' | sfdisk -q "$LOG.parted.img" || fail "sfdisk could not make the partition table"
mkfs.fat -F 16 -C -n TAAJPART "$LOG.part.img" 30720 > /dev/null || fail "mkfs.fat could not make the partition's volume"
fill "$LOG.part.img" 0 || fail "mtools could not fill the partition"
dd if="$LOG.part.img" of="$LOG.parted.img" bs=512 seek=2048 conv=notrunc 2>/dev/null
rm -f "$LOG.part.img"
boot parted "$PARTED_DEVICE" "$LOG.parted.img" $((2048 * 512)) Fat16 2048

rm -f "$LOG.hello" "$LOG.long" "$LOG.note" "$LOG.kept" "$LOG.gone"
exit 0
