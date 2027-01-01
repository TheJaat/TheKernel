#!/bin/sh
# profile-test.sh - the profiler (TheTaaJ K140): the timer's samples of
# where each CPU is, counted by `profile` - the kernel's functions by
# name, programs by name and address.
#
#   usage: profile-test.sh ARCH ISO DISK LOG
#
# ARCH: x86_64 (ISO the PC's image) or aarch64 (ISO the kernel's Image;
# the disk on virtio-mmio) - K168, every Tier 1 test on both CPUs.
#
# One PC with two CPUs and a test disk: `forever spin &` keeps one CPU
# busy, then `profile -s 2`. The busy program must have about half the
# time (one CPU of two), by program and at its place; the kernel's places
# must be named by its symbols (the idle loop, the other CPU's half).

set -u
ARCH=$1
ISO=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
# A clear screen is a form feed on the PC's console and ESC [2J ESC [H on
# AArch64's serial port: neither is text.
ESC=$(printf '\033')
text() { tr -d '\r\f' < "$LOG" | sed "s/${ESC}\\[2J${ESC}\\[H//g"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
echo "Booting $ARCH for the profiler (log: $LOG)..."
STEPS="$(keys 'forever spin &') ret ~ $(keys 'profile -s 2 -n 6') ret ~~ $(keys 'profile -x') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK SMP=2 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
fi

has '^profile: [12]\.[0-9]{2} s on 2 CPUs: [1-9][0-9]+ samples \(0 lost\)$' "profile did not sample two seconds on both CPUs, with the kernel's symbols, none lost"
# About half the time: one CPU of two (40% to 60%) - on emulated AArch64,
# whose idle CPU's timer can come late on a busy host, 35% to 70%.
if [ "$ARCH" = aarch64 ]; then HALF='(3[5-9]|[456][0-9]|70)\.[0-9]%'; LOW=35; HIGH=70; else HALF='([45][0-9]|60)\.[0-9]%'; LOW=40; HIGH=60; fi
has "^ +$HALF +[0-9]+ ms +[0-9]+ forever$" "forever did not have about half the time by program"
# Its places, together: a loop of one instruction on the PC, of two on
# AArch64, each its own place.
PLACES=$(text | grep -aE '^ +[0-9]+\.[0-9]% +[0-9]+ ms  forever \([0-9]+\)  at 0x[0-9a-f]+$' | awk '{ sum += $1 } END { printf "%d", sum }')
[ "${PLACES:-0}" -ge $LOW ] && [ "${PLACES:-0}" -le $HIGH ] || fail "forever's places (its addresses) did not have about half the time between them: ${PLACES:-0}%"
# The halt is in the idle loop, in its own function (sched-13's
# IdleHere), or in the scheduler's idle round that calls it (sched-10's
# `Scheduler::idle_round`, generic over IdleCpu): wherever the compiler
# inlined it. full-1217's AArch64 build put it in the round (mail 255):
# a build's inlining is not the profiler's to fix.
has '^ +[0-9]+\.[0-9]% +[0-9]+ ms  kernel  (kernel64::threads::idle_loop|<kernel64::threads::IdleHere as kernel64::sched::IdleCpu>::halt|<kernel64::sched::Scheduler>::idle_round)$' "the kernel's idle loop was not named by its symbols"
has '^usage: profile \[-s SECONDS\] \[-n PLACES\] \[-p PROGRAM\] \[-r\]$' "profile -x did not say how to use it"
text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|^profile: (this program|the handle)' && fail "something failed"
echo "the profiler: the busy program about half the time, the kernel's functions by name"
