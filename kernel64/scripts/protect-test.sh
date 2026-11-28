#!/bin/sh
# protect-test.sh - SMEP and SMAP on a PC, PAN on AArch64 (TheTaaJ
# K84): on a CPU that has them, the kernel turns them on, and the
# system runs as before - its every touch of a program's memory is one
# of its copies, through the frames, never the program's addresses.
#
#   usage: protect-test.sh ISO DISK A64_IMAGE A64_DISK LOG
#
# A PC and an AArch64 machine, each with QEMU's `max` CPU (the default
# ones have none of the three), each with a test disk: the self-tests
# (programs that break rules on purpose, IPC, files), then typed: ls,
# cat welcome, chello with arguments, ps. That the protections catch
# what they must is fault64-smep-test's and fault64-smap-test's.

set -u
ISO=$1
DISK=$2
A64_IMAGE=$3
A64_DISK=$4
LOG=$5
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1"
    exit 1
}
text() { tr -d '\r' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$1: $3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
KEYS="$(keys 'ls') ret ~ $(keys 'cat welcome') ret ~ $(keys 'chello one two') ret ~ $(keys 'ps') ret ~"

echo "Booting x86_64 and AArch64 with SMEP, SMAP and PAN on (logs: $LOG.x86_64, $LOG.aarch64)..."
DISK=$DISK SMP=2 QEMU_ARGS="-cpu max" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 60 > /dev/null 2>&1 &
CPU=max SLOTS=2 KEYS="$KEYS" QEMU_ARGS="-smp 2 -drive file=$A64_DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 60 > /dev/null 2>&1 &
wait

has "$LOG.x86_64" '^\[memory\] SMEP and SMAP on: ' "SMEP and SMAP were not turned on"
has "$LOG.aarch64" '^\[memory\] PAN on: ' "PAN was not turned on"
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    has "$log" '^\[selftest\] user: hello exited 42' "the user self-test did not pass"
    has "$log" '^ +[0-9]+  welcome' "ls did not list the disk"
    has "$log" '^Hello from the host' "cat did not read a file"
    has "$log" '^argc 3' "chello did not get its arguments"
    has "$log" '^[0-9]+ processes, [0-9]+ threads, [0-9]+ channels' "ps did not list the processes"
    text "$log" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "$log: something failed"
done
echo "SMEP and SMAP on the PC, PAN on AArch64: on, and everything ran"
