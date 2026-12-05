#!/bin/sh
# std-test.sh - Rust's std on TheTaaJ (TheTaaJ J15): a program built
# with std for TheTaaJ (ports/rust/hello, rusthello) run on it:
#
#   with programs rusthello   files, directories, the environment and
#                             the program's own file, four threads,
#                             mutexes, channels, a condition's time limit
#                             (the monotonic clock), sleep and the time
#                             of day, the processors, and a child started
#                             with Command (posix_spawn): its arguments,
#                             environment, output and exit code
#
#   usage: std-test.sh ARCH IMAGE DISK LOG PROGRAM
#
# DISK is a test disk; PROGRAM is put on it as /bin/rusthello.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PROGRAM=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
[ -f "$PROGRAM" ] || fail "no program at $PROGRAM"
"$TFSTOOL" put "$DISK" bin/rusthello "$PROGRAM" > /dev/null || fail "cannot put rusthello on the disk"

KEYS="see:[shell],ready $(keys 'with programs rusthello') ret see~~:[rusthello] $(keys 'echo == end ==') ret ~"
echo "Booting $ARCH: Rust's std, from a program (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 180 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$KEYS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180 > /dev/null 2> "$LOG.err"
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { grep -aEq "$1" "$LOG.text" || fail "$2"; }

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aq '^\[rusthello\] FAILED' "$LOG.text" && fail "$(grep -a '^\[rusthello\] FAILED' "$LOG.text" | head -1)"
grep -aq 'panicked at' "$LOG.text" && fail "a Rust program panicked: $(grep -a -A1 'panicked at' "$LOG.text" | tail -1)"
has '"/bin/rusthello" exited with code 7' "the child Command started did not end with its code"
has '^\[rusthello\] [0-9]+ checks, all passed$' "rusthello's checks did not all pass"
grep -a '^\[rusthello\] ' "$LOG.text"
echo "$ARCH: a Rust program with std - files, the environment, threads, time, a child process - on TheTaaJ"
