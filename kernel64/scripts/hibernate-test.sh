#!/bin/sh
# hibernate-test.sh - hibernation's first step (TheTaaJ K245): an image
# of memory written to the disk, sealed, and checked on the next boot.
#
#   usage: hibernate-test.sh ISO DISK LOG
#
# Needs TFSTOOL (the host's tfstool) to mark the disk as a test disk:
# `hibernate` writes nothing to a disk without the file hibernate-test.
#
# Boot 1 (one CPU, 320 MiB): `hibernate image` - the kernel's snapshot
# of memory, every used page copied with nothing else running, sealed
# with a key from the passphrase, written to /var/hibernate - then
# `hibernate check` and `poweroff`. Boot 2 (two CPUs, the same disk):
# the image checked again after the power was off; a wrong passphrase
# refused; the one-CPU image not resumed with two - and, since it never
# can be, put aside (42d13e65c), so not tried again. Boot 2b (one CPU)
# makes the image again, as boot 1 did; boot 3 (one CPU) resumes it.
# Before each snapshot and each restore the file service gives back its
# caches (DropCache, fs-cache-2), said with how much. Boot 4 (two CPUs, k245-smp-1): the image used once, and
# a new one made with two CPUs, the other parked for the copy; boot 5
# (two CPUs) resumes it - the image's kernel starts its second CPU
# again - and, with the mark gone, the disk is left alone.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1 to $LOG.5, and $LOG.2b)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
# No apostrophe in the words: bash reads a quote inside ${VAR:?WORD} even
# within double quotes, and then cannot parse the file (dash can) - found
# by TheJat-WSL (mail 269), full-1218-mak-fix-1.
: "${TFSTOOL:?TFSTOOL must name the tfstool of the host}"
printf 'this disk is a test disk: hibernate may write var/hibernate\n' > "$LOG.mark"
"$TFSTOOL" put "$DISK" hibernate-test "$LOG.mark" > /dev/null || fail "cannot mark the disk"

# Every boot's machine: 320 MiB since mak-hand-1, 256 before. The
# kernel's snapshot copies every used page into free ones, and refuses
# (OutOfMemory) unless the free frames are at least the used ones and
# 4 MiB more (1024 pages of slack: `pages_for`). Before the image,
# k180-hib-1 alone used 26555 pages (104 MiB) and the merge of
# MaK-WSL's thirty branches 29097 (114 MiB, hibernate64-test's boot 1).
# Under UEFI, 225 of 256 MiB is usable - the firmware keeps the rest -
# so 114 MiB no longer fit, and hibernate64-uefi-test's boot 1 said "the
# kernel made no snapshot (OutOfMemory)". 320 MiB leaves room again for
# both loaders; the checks below read a "31x MiB machine".
MEMORY_SIZE=320M
echo "Booting x86_64 to write an image of memory (log: $LOG.1)..."
# The shell's variable is the state that must survive: set before the
# image, echoed after the resume (boot 3) by the same shell process.
STEPS1="$(keys 'KEPT=tea-and-cake') ret ~ $(keys 'hibernate image tea-for-two') ret ~~ $(keys 'hibernate check tea-for-two') ret ~~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=1 MEMORY=$MEMORY_SIZE KEYS="$STEPS1" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 240 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^hibernate: [0-9]+ pages \([0-9]+ MiB\) of a 31[0-9] MiB machine copied in [0-9]+ ms with nothing else running, sealed and written to /var/hibernate' "hibernate image did not write an image"
has "$LOG.1" '^hibernate: /var/hibernate holds a whole image - [0-9]+ pages of a 31[0-9] MiB machine, every page.s seal checked$' "the image did not check on the boot that wrote it"
has "$LOG.1" '^hibernate: the file service gave back [0-9]+ MiB of its caches before the snapshot$' "the file service was not asked to give back its caches before the snapshot"
WRITTEN=$(text "$LOG.1" | grep -aoE '^hibernate: [0-9]+ pages' | head -n 1 | grep -aoE '[0-9]+')

echo "Booting again to check it (log: $LOG.2)..."
STEPS="$(keys 'hibernate check tea-for-two') ret ~~ $(keys 'hibernate check tea-for-three') ret ~~ $(keys 'hibernate resume tea-for-two') ret ~~ $(keys 'hibernate check tea-for-two') ret ~~ $(keys 'rm /var/hibernate.failed') ret ~"
DISK=$DISK SMP=2 MEMORY=$MEMORY_SIZE KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" "^hibernate: /var/hibernate holds a whole image - $WRITTEN pages of a 31[0-9] MiB machine, every page.s seal checked\$" "the image did not check after the power was off"
has "$LOG.2" '^hibernate: /var/hibernate: the key is not the image.s \(a wrong passphrase, or another ring\), or its header was changed$' "a wrong passphrase was not refused"
# k245-smp-1: an image goes on only with the CPUs it was made with.
has "$LOG.2" '^hibernate: the image was made with 1 CPU and this boot runs 2 - it is resumed only with as many: nothing done$' "a one-CPU image was not refused on two CPUs"
# 42d13e65c: an image that can never be resumed here is put aside, not
# left to hold every later hibernation off - and not tried again.
has "$LOG.2" '^hibernate: /var/hibernate can never be resumed: put aside as /var/hibernate.failed - another session may hibernate now$' "the refused two-CPU resume did not put the image aside"
has "$LOG.2" '^hibernate: no image in /var/hibernate$' "the image put aside was still in /var/hibernate"
# Its owner's to look at; removed here, or the 256 MiB test disk would
# not hold it, the image used in boot 3 and boot 4's (95 MiB each).
has "$LOG.2" '"rm" exited with code 0' "the image put aside could not be removed"

# Boot 2b: the image made again with one CPU, as in boot 1, for boot 3.
echo "Booting again to make the image again (log: $LOG.2b)..."
DISK=$DISK SMP=1 MEMORY=$MEMORY_SIZE KEYS="$STEPS1" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2b" 240 > /dev/null 2> "$LOG.2b.err"
has "$LOG.2b" '^hibernate: the file service gave back [0-9]+ MiB of its caches before the snapshot$' "the file service was not asked to give back its caches before the second snapshot"
has "$LOG.2b" '^hibernate: [0-9]+ pages \([0-9]+ MiB\) of a 31[0-9] MiB machine copied in [0-9]+ ms with nothing else running, sealed and written to /var/hibernate' "hibernate image did not write the image again after one was put aside"
has "$LOG.2b" '^hibernate: /var/hibernate holds a whole image - [0-9]+ pages of a 31[0-9] MiB machine, every page.s seal checked$' "the second image did not check on the boot that wrote it"
WRITTEN=$(text "$LOG.2b" | grep -aoE '^hibernate: [0-9]+ pages' | head -n 1 | grep -aoE '[0-9]+')

# REFUSE_CPU (K252): boot 3 on that QEMU CPU model instead, one without
# what the image's kernel turned on (FSGSBASE, PCIDs: make the image on
# TAAJ_CPU=max, refuse on qemu64) - the kernel must refuse the image
# before the point of no return, and this boot go on. Then the test ends:
# the image refused is put aside, as one of another CPU count is.
if [ -n "${REFUSE_CPU:-}" ]; then
    echo "Booting again on -cpu $REFUSE_CPU, which must refuse it (log: $LOG.3)..."
    STEPS="$(keys 'hibernate resume tea-for-two') ret ~~ $(keys 'echo this boot went on') ret ~"
    TAAJ_CPU=$REFUSE_CPU DISK=$DISK SMP=1 MEMORY=$MEMORY_SIZE KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.3" 300 > /dev/null 2> "$LOG.3.err"
    has "$LOG.3" '^\[hibernate\] not restored: the image.s kernel used( FSGSBASE)?( PCIDs)?, which this CPU does not have - this boot goes on$' "the image was not refused on -cpu $REFUSE_CPU"
    has "$LOG.3" '^this boot went on$' "the boot did not go on after the refusal"
    text "$LOG.3" | grep -aE '^\[hibernate\] not restored'
    echo "hibernate-test: an image of a kernel that used $(text "$LOG.2b" | grep -aoE 'FSGSBASE on|PCIDs on' | tr '\n' ' ')refused on -cpu $REFUSE_CPU, the boot going on"
    exit 0
fi

# Boot 3 (power-4): resumed. A wrong passphrase first (nothing done),
# then the right one: the kernel restores the image and the first
# boot's kernel, shell and `hibernate image` go on - which prints its
# "resumed" line, and the shell still has KEPT.
echo "Booting again to resume it (log: $LOG.3)..."
STEPS="$(keys 'hibernate resume tea-for-three') ret ~~ $(keys 'hibernate resume tea-for-two') ret see~~:hibernate:,resumed ~ $(keys 'echo the shell kept $KEPT') ret ~ $(keys 'echo written-after-the-resume > after.txt') ret ~ $(keys 'cat after.txt') ret ~"
DISK=$DISK SMP=1 MEMORY=$MEMORY_SIZE KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.3" 300 > /dev/null 2> "$LOG.3.err"
has "$LOG.3" '^hibernate: /var/hibernate: the key is not the image.s \(a wrong passphrase, or another ring\), or its header was changed$' "a wrong passphrase was not refused at resume"
has "$LOG.3" "^hibernate: $WRITTEN pages opened and checked; /var/hibernate put aside" "the image was not opened for the resume"
has "$LOG.3" '^hibernate: the file service gave back [0-9]+ MiB of its caches before the restore$' "the file service was not asked to give back its caches before the restore"
has "$LOG.3" '^\[hibernate\] restoring [0-9]+ pages: this boot ends here' "the kernel did not restore the image"
has "$LOG.3" '^\[hibernate\] resumed: the snapshot made at [0-9]+ ms of uptime goes on' "the image's kernel did not go on"
has "$LOG.3" '^hibernate: resumed - this machine is back where it was when the image was made$' "the program that made the image did not go on"
has "$LOG.3" '^the shell kept tea-and-cake$' "the shell did not keep its variable through the resume"
# power-5: the drivers, and what uses them, restarted by init; then the
# disk works again - a file written and read back.
has "$LOG.3" '^hibernate: restarted after the resume: .*(blk|ahci|nvme).* fs' "init did not restart the disk's driver and the file service after the resume"
has "$LOG.3" '^written-after-the-resume$' "a file could not be written and read after the resume"

# Boot 4: the image was used once. Then (k245-smp-1) a new image made
# with two CPUs: the kernel parks the second for the copy and starts it
# again after.
echo "Booting a fourth time: no image left; an image made with two CPUs (log: $LOG.4)..."
STEPS="$(keys 'hibernate check tea-for-two') ret ~~ $(keys 'cat after.txt') ret ~ $(keys 'KEPT=two-cpus-and-tea') ret ~ $(keys 'hibernate image tea-for-two') ret ~~ $(keys 'hibernate check tea-for-two') ret ~~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=2 MEMORY=$MEMORY_SIZE KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.4" 240 > /dev/null 2> "$LOG.4.err"
has "$LOG.4" '^hibernate: no image in /var/hibernate$' "the image was left to be resumed again"
has "$LOG.4" '^written-after-the-resume$' "the file written after the resume was not on the disk at the next boot"
has "$LOG.4" '^\[hibernate\] snapshot: 1 of 1 other CPUs parked for the copy and started again$' "the second CPU was not parked for the snapshot and started again"
has "$LOG.4" '^hibernate: [0-9]+ pages \([0-9]+ MiB\) of a 31[0-9] MiB machine copied in [0-9]+ ms with nothing else running, sealed and written to /var/hibernate' "hibernate image did not write an image with two CPUs"
has "$LOG.4" '^hibernate: /var/hibernate holds a whole image - [0-9]+ pages of a 31[0-9] MiB machine, every page.s seal checked$' "the two-CPU image did not check on the boot that wrote it"
WRITTEN2=$(text "$LOG.4" | grep -aoE '^hibernate: [0-9]+ pages \(' | head -n 1 | grep -aoE '[0-9]+')

# Boot 5 (two CPUs): the two-CPU image resumed. The restoring boot puts
# its second CPU in INIT's wait before the copy; the image's kernel
# starts its own second CPU again, which returns to the thread it was
# parked in. Then the mark goes, and a disk without it is left alone.
echo "Booting a fifth time: the two-CPU image resumed, then no mark (log: $LOG.5)..."
STEPS="$(keys 'hibernate resume tea-for-two') ret see~~:hibernate:,resumed ~ $(keys 'echo the shell kept $KEPT') ret ~ $(keys 'echo written-on-two-cpus > after2.txt') ret ~ $(keys 'cat after2.txt') ret ~ $(keys 'cpus') ret ~ $(keys 'rm hibernate-test') ret ~ $(keys 'hibernate resume tea-for-two') ret ~"
DISK=$DISK SMP=2 MEMORY=$MEMORY_SIZE KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.5" 300 > /dev/null 2> "$LOG.5.err"
has "$LOG.5" "^hibernate: $WRITTEN2 pages opened and checked; /var/hibernate put aside" "the two-CPU image was not opened for the resume"
has "$LOG.5" '^\[hibernate\] restoring [0-9]+ pages: this boot ends here' "the kernel did not restore the two-CPU image"
has "$LOG.5" '^\[hibernate\] resumed: the snapshot made at [0-9]+ ms of uptime goes on' "the two-CPU image's kernel did not go on"
has "$LOG.5" '^\[hibernate\] resumed: 1 of 1 other CPUs started again$' "the image's kernel did not start its second CPU again"
has "$LOG.5" '^hibernate: resumed - this machine is back where it was when the image was made$' "the program that made the two-CPU image did not go on"
has "$LOG.5" '^the shell kept two-cpus-and-tea$' "the shell did not keep its variable through the two-CPU resume"
has "$LOG.5" '^hibernate: restarted after the resume: .*(blk|ahci|nvme).* fs' "init did not restart the disk's driver and the file service after the two-CPU resume"
has "$LOG.5" '^written-on-two-cpus$' "a file could not be written and read after the two-CPU resume"
has "$LOG.5" '^hibernate: this is not a test disk' "a disk without the mark was not left alone"
text "$LOG.5" | grep -aq 'did not come back' && fail "a CPU did not come back after the two-CPU resume ($LOG.5)"
for l in "$LOG.1" "$LOG.2" "$LOG.2b" "$LOG.3" "$LOG.4" "$LOG.5"; do
    text "$l" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped ($l)"
    # K280: the console never taken back from logd - after a resume the
    # virtio console is set up again (vconsole is restarted with the DMA
    # drivers), not left stalled for the kernel to cover with COM1.
    text "$l" | grep -aq '\[log\] the log service carried nothing for a second' && fail "the console was taken back from logd ($l): the virtio console stopped writing"
done
# UEFI=1 (hibernate64-uefi-test, K135): the loader moved each boot's
# kernel to a random 2 MiB step, so the boot that hibernated (2b) and
# the one that resumed (3) ran it at two addresses - the resume jumped into
# the image's kernel at its own. (The same step twice, about one boot in
# 500, is said, not failed: the resume is then the old case.)
if [ "${UEFI:-}" = 1 ]; then
    virtual() { text "$1" | sed -n 's/^  kernel  *0x[0-9a-f]* bytes at physical 0x[0-9a-f]*, virtual \(0x[0-9a-f]*\).*/\1/p' | head -1; }
    for l in "$LOG.2b" "$LOG.3"; do
        has "$l" 'running [0-9]+ MiB up from its linked addresses \(K135\)' "the UEFI loader did not move the kernel ($l)"
    done
    v1=$(virtual "$LOG.2b"); v3=$(virtual "$LOG.3")
    if [ "$v1" = "$v3" ]; then
        echo "hibernate-test: both boots' kernels at $v1 by chance - the resume across two addresses was not tried this time"
    else
        echo "hibernate-test: hibernated with the kernel at $v1, resumed by a boot with it at $v3"
    fi
fi
echo "hibernate-test: an image of $WRITTEN pages written, checked after the power was off, and resumed - the shell kept its variable; one of $WRITTEN2 pages made and resumed with two CPUs"
