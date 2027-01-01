#!/bin/sh
# jit-test.sh - code made at run time (jit-1, the user's option A): a
# program whose manifest says `uses jit` writes machine code into an
# anonymous page, makes it read-and-run with mprotect, and calls it; the
# rest stays refused. And the same program with no manifest, refused.
#
#   jitcheck    `return 42` and `return 7` written and run (from
#               read-write straight to code, and from read-only); code
#               never writable again, read-only or none (EACCES), a write
#               to it faults; PROT_WRITE|PROT_EXEC refused by mprotect
#               and mmap; shared memory and a file's mappings never code;
#               a jump into data, or into a page made code untouched,
#               faults; a frozen page never code, code never frozen
#               (webkit-1)
#   jitdeny     jitcheck with no names - no jit handle: every PROT_EXEC
#               refused, the code written never runs
#
#   usage: jit-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE the ISO) or aarch64 (IMAGE the kernel). DISK is
# a test disk with the C programs on it.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
KEYS="$(keys 'jitcheck') ret next~~:checks"
KEYS="$KEYS $(keys 'jitdeny') ret next~~:checks"
KEYS="$KEYS $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH: code made at run time with the jit handle, and refused without it (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 200 > /dev/null 2>&1
else
    DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 200 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aE '^jit(check|deny): .*WRONG' "$LOG.text" && fail "a check was wrong"
has '^jitcheck: code written at run time ran: 42 and 7$' "the code written was not run, or returned the wrong value"
has '^jitcheck: code stays code: writable, read-only and none refused, a write faults$' "code did not stay code"
has '^jitcheck: write-and-run, shared memory and files refused$' "write-and-run, shared memory or a file was made code"
has '^jitcheck: frozen pages never become code, and code is never frozen$' "a frozen page was made code, or code was frozen (webkit-1)"
has '^jitcheck: [0-9]+ checks, all passed$' "jitcheck did not pass"
has '^jitdeny: without the jit handle every PROT_EXEC is refused, and nothing runs$' "PROT_EXEC was not refused without the jit handle"
has '^jitdeny: [0-9]+ checks, all passed$' "jitdeny did not pass"
grep -a '^jitcheck: \|^jitdeny: ' "$LOG.text"
echo "$ARCH: code written at run time ran behind the jit handle, one way and never writable; refused without it"
