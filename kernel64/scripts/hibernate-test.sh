#!/bin/sh
# hibernate-test.sh - hibernation's first step (TheTaaJ K245): an image
# of memory written to the disk, sealed, and checked on the next boot.
#
#   usage: hibernate-test.sh ISO DISK LOG
#
# Needs TFSTOOL (the host's tfstool) to mark the disk as a test disk:
# `hibernate` writes nothing to a disk without the file hibernate-test.
#
# Boot 1 (one CPU, 256 MiB): `hibernate image` - the kernel's snapshot
# of memory, every used page copied with nothing else running, sealed
# with a key from the passphrase, written to /var/hibernate - then
# `hibernate check` and `poweroff`. Boot 2 (two CPUs, the same disk):
# the image checked again after the power was off; a wrong passphrase
# refused; a snapshot refused with two CPUs; and, with the mark gone,
# the disk left alone.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
: "${TFSTOOL:?TFSTOOL must name the host's tfstool}"
printf 'this disk is a test disk: hibernate may write var/hibernate\n' > "$LOG.mark"
"$TFSTOOL" put "$DISK" hibernate-test "$LOG.mark" > /dev/null || fail "cannot mark the disk"

echo "Booting x86_64 to write an image of memory (log: $LOG.1)..."
STEPS="$(keys 'hibernate image tea-for-two') ret ~~~~~~ $(keys 'hibernate check tea-for-two') ret ~~~~~~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=1 MEMORY=256M KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 240 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^hibernate: [0-9]+ pages \([0-9]+ MiB\) of a 25[0-9] MiB machine copied in [0-9]+ ms with nothing else running, sealed and written to /var/hibernate' "hibernate image did not write an image"
has "$LOG.1" '^hibernate: /var/hibernate holds a whole image - [0-9]+ pages of a 25[0-9] MiB machine, every page.s seal checked$' "the image did not check on the boot that wrote it"
WRITTEN=$(text "$LOG.1" | grep -aoE '^hibernate: [0-9]+ pages' | head -n 1 | grep -aoE '[0-9]+')

echo "Booting again to check it (log: $LOG.2)..."
STEPS="$(keys 'hibernate check tea-for-two') ret ~~~~~~ $(keys 'hibernate check tea-for-three') ret ~~ $(keys 'hibernate image tea-for-two') ret ~~ $(keys 'rm hibernate-test') ret ~ $(keys 'hibernate check tea-for-two') ret ~"
DISK=$DISK SMP=2 MEMORY=256M KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" "^hibernate: /var/hibernate holds a whole image - $WRITTEN pages of a 25[0-9] MiB machine, every page.s seal checked\$" "the image did not check after the power was off"
has "$LOG.2" '^hibernate: /var/hibernate: the passphrase is not the image.s, or its header was changed$' "a wrong passphrase was not refused"
has "$LOG.2" '^hibernate: more than one CPU runs' "a snapshot with two CPUs was not refused"
has "$LOG.2" '^hibernate: this is not a test disk' "a disk without the mark was not left alone"
for l in "$LOG.1" "$LOG.2"; do
    text "$l" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped ($l)"
done
echo "hibernate-test: an image of $WRITTEN pages written, and checked again after the power was off"
