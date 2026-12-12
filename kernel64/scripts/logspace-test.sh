#!/bin/sh
# logspace-test.sh - the system log never takes the last of the disk
# (TheTaaJ logd-space-1, journal entry NNN; found by TheJat-WSL's soak,
# soak-1's Bugs 2).
#
#   usage: logspace-test.sh ISO DISK LOG
#
# The disk is filled on the host until at most 1.2 MiB is free - as the
# 12 MiB soak disk was, after its packages - and the system is booted on
# it. `logcheck flood 1536 16` writes 1.5 MiB of lines into the kernel's
# log, 16 KiB at a time with a pause between - more than the disk has room
# for, in small batches that fill it to its last block, as the soak's
# log did; logd keeps them. Then a program writes
# a file, reads it back, and copies a program twice. Before logd-space-1 the log took the last of
# the disk and that write failed ("the file system is full"); now logd
# gives space back when the disk is full, and says so.
set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
TFSTOOL=${TFSTOOL:-$HERE/../../../tools/tfstool-rs/target/release/tfstool}
# What is left free, in 4 KiB blocks: about the soak disk's.
LEAVE=300

fail() { echo "FAIL: $1 (log: $LOG)"; exit 1; }
text() { tr -d '\r' < "$LOG"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
free=$("$TFSTOOL" ls "$DISK" 2>/dev/null | grep -Eo '[0-9]+ blocks free' | grep -Eo '^[0-9]+')
[ -n "$free" ] || fail "could not read how much of $DISK is free"
# A bigger test disk (16 MiB, sysinfo-1) is filled to that; the 12 MiB
# one has about that much free already.
if [ "$free" -gt "$LEAVE" ]; then
    head -c $(( (free - LEAVE) * 4096 )) /dev/zero > "$DISK.filler"
    "$TFSTOOL" put "$DISK" filler "$DISK.filler" > /dev/null || fail "could not fill the disk"
    rm -f "$DISK.filler"
fi
left=$("$TFSTOOL" ls "$DISK" 2>/dev/null | grep -Eo '[0-9]+ blocks free' | grep -Eo '^[0-9]+')
echo "Booting with $left blocks ($((left * 4)) KiB) free, and 1.5 MiB of log written (log: $LOG)..."

KEPT='see~~:[logd],the,system,log,is,on,the,disk:'
DISK=$DISK KEYS="$KEPT $(keys 'logcheck flood 1536 16') ret ~~ see~~:[logd],the,disk,is,full \
$(keys 'write after room-left-after-the-log') ret ~ $(keys 'cat after') ret ~ \
$(keys 'cp /tools/given /copy1') ret ~ $(keys 'cp /tools/given /copy2') ret ~ $(keys 'ls /') ret ~ $(keys 'log -s logcheck -n 1') ret ~ \
$(keys 'ls /var/log') ret ~" \
    SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$LOG" 300 > /dev/null 2> "$LOG.err"

has '^logcheck: flood: [0-9]+ lines, 153[0-9] KiB, written to the kernel log$' "logcheck did not write its 1.5 MiB of log"
has '^\[logd\] the disk is full: the system log gave back its older file, and keeps at most [0-9]+ KiB from now on$' \
    "logd did not give space back when the disk was full"
text | grep -aq 'the file system is full' && fail "a write was refused: the disk was left full"
has '^room-left-after-the-log$' "a program could not write a file after the log filled the disk"
# Two programs more: room a program needs, not scraps between blocks.
# Its size is asked of the disk: it changes as the program does.
size=$("$TFSTOOL" get "$DISK" tools/given 2> /dev/null | wc -c)
[ "$size" -gt 32768 ] || fail "tools/given is $size bytes: no program of 32 KiB or more to copy"
[ "$(text | grep -acE "^ +$size +copy[12]$")" -eq 2 ] || fail "two copies of a $size-byte program did not fit after the log filled the disk"
has '^[0-9-]+ [0-9:.]+ logcheck +info +logcheck: flood: [0-9]+ lines' "logd stopped keeping the log after giving space back"
text | grep -aEq 'system\.log\.1$' && fail "system.log.1 is still there: the older file was not given back"
text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "something failed"
echo "the system log on a nearly full disk: logd gave space back when the disk was full, and a program's write still succeeded"
