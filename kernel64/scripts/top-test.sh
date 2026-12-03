#!/bin/sh
# top-test.sh - `top` (TheTaaJ K141): the processes with their CPU,
# memory, threads and handles, refreshed.
#
#   usage: top-test.sh ARCH ISO DISK LOG
#
# ARCH: x86_64 (ISO the PC's image) or aarch64 (ISO the kernel's Image;
# the disk on virtio-mmio) - K168, every Tier 1 test on both CPUs.
#
# One PC with two CPUs and a test disk: `forever spin &` keeps a CPU
# busy in the background, then `top -n 2` shows two frames. The busy
# program must be at the top, near 100% of a CPU; init and the shell
# must show the memory charged to them, their threads and handles.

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
echo "Booting $ARCH for top (log: $LOG)..."
STEPS="$(keys 'forever spin &') ret ~ $(keys 'top -n 2') ret ~~ $(keys 'top -x') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK SMP=2 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
fi

ROW='^ +[0-9]+  '
has '^top: [0-9]+ processes, [0-9]+ threads, [0-9]+ channels; memory [0-9]+ MiB used of [0-9]+; 2 CPUs$' "top did not show the system's line"
has '^  PID  NAME +CPU% +CPU TIME +MEMORY +THREADS +HANDLES$' "top did not show its columns"
[ "$(text | grep -ac '^  PID  NAME')" -eq 2 ] || fail "top -n 2 did not show two frames"
# The busy program first in each frame, near a whole CPU (over 80%).
text | grep -aA1 '^  PID  NAME' | grep -aE "${ROW}forever +(8[0-9]|9[0-9]|1[0-9][0-9])\.[0-9]%" | [ "$(wc -l)" -eq 2 ] \
    || fail "forever spin was not at the top of both frames, near 100% of a CPU"
has "${ROW}init +[0-9]+\.[0-9]% +[0-9]+\.[0-9]{3} s +[1-9][0-9]* KiB +[1-9][0-9]* +[1-9][0-9]*$" "init's row did not show its memory, threads and handles"
has "${ROW}shell +[0-9]+\.[0-9]% +[0-9]+\.[0-9]{3} s +[1-9][0-9]* KiB +[1-9][0-9]* +[1-9][0-9]*$" "the shell's row did not show its memory, threads and handles"
has '^usage: top \[-n TIMES\] \[-d SECONDS\]$' "top -x did not say how to use it"
text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|^top: this program was not given' && fail "something failed"
echo "top: the busy program first, near 100%; memory, threads and handles for each"
