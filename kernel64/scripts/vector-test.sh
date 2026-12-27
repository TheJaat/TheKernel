#!/bin/sh
# vector-test.sh - the vector registers kept per thread (sched-6: XSAVE).
#
#   usage: vector-test.sh IMAGE DISK LOG VECTOR
#
# VECTOR is vector.c (next to this script) built for x86_64. Two boots:
#
#   1. QEMU's usual CPU, which has neither XSAVE nor AVX: the kernel
#      saves with fxsave, says so, and vector finds no AVX offered.
#   2. -cpu max, which has both (under KVM the host's CPU, under TCG
#      QEMU's): the kernel saves with xsave - xsavec where the CPU has
#      it (sched-15) - x87 SSE AVX at least, and vector's threads and
#      signal handlers keep every YMM register.
#
# VECTOR_CPU names the second boot's QEMU CPU instead of max (bugfix-3-1:
# each save form tried by its model under TAAJ_ACCEL=kvm - e.g.
# "max,xsaves=off,xsaveopt=off" for XSAVEC, "max,xsaves=off,xsaveopt=off,
# xsavec=off" for XSAVE alone, "max,xsaves=off" for XSAVEOPT, "max" for
# XSAVES where the host has it); the kernel's line must then name it (VECTOR_SAVE, a regular
# expression: XSAVEC, XSAVE, ...).
#
# In both, vector's mixed phase (k254-fpu-2): 8 threads keep their
# vector registers, MXCSR and FCW across yields, sleeps and preemption
# while SIGALRM's handler clobbers them in whichever thread it lands.

set -u
IMAGE=$1
DISK=$2
LOG=$3
VECTOR=$4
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

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/vector "$VECTOR" > /dev/null || fail "cannot put vector on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

boot() { # boot LOG CPU
    cpu=
    [ "$2" = max ] && cpu="-cpu ${VECTOR_CPU:-max}"
    DISK="$DISK" KEYS="$steps" QEMU_ARGS="$cpu" "$HERE/qemu-boot.sh" "$IMAGE" "$1" 60
}
healthy() { # healthy LOG
    grep -aq 'not reached' "$1" && fail "$(grep -a 'not reached' "$1" | head -1)"
    grep -a 'has not answered for' "$1" && fail "a service stopped answering during the test"
    grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$1" && fail "the kernel failed"
    grep -aE '"vector" (killed|stopped)|vector was (killed|ended)' "$1" && fail "vector did not end by itself"
    return 0
}

# `with programs`: the files, and leave to start programs - the exec of
# itself (K252: a GS base set before an exec is 0 after it) needs both;
# a bare name is started with neither.
steps="$(keys 'with programs vector') ret ~~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 on QEMU's usual CPU: no XSAVE, no AVX (log: $LOG)..."
boot "$LOG" usual
tr -d '\r' < "$LOG" > "$WORK/log"
grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
grep -aEq '^\[cpu\] each thread.s registers: x87 SSE, by FXSAVE \(512 bytes\)' "$WORK/log" \
    || fail "on QEMU's usual CPU the kernel did not say it saves x87 and SSE with fxsave"
grep -aEq '^vector: no AVX here \(OSXSAVE 0, AVX 0\)' "$WORK/log" || fail "vector did not find AVX turned off"
grep -aEq '^vector: FSGSBASE off \(AT_HWCAP2 0x0\)' "$WORK/log" || fail "vector found FSGSBASE on QEMU's usual CPU, which has none (K252)"
# k254-fpu-2: threads on several CPUs keep their XMM registers, MXCSR and
# FCW across yields, sleeps and preemption, with signals coming in them.
grep -aEq '^vector: mixed \(SSE\): 8 threads x 400 rounds \(yield, sleep, preempted, 20 yields\), [1-9][0-9]* signals in them, XMM MXCSR FCW kept' "$WORK/log" \
    || fail "the mixed phase (SSE) did not keep every thread's registers"
healthy "$WORK/log"

echo "Booting x86_64 again on -cpu ${VECTOR_CPU:-max}: XSAVE and AVX (log: $LOG.max)..."
boot "$LOG.max" max
tr -d '\r' < "$LOG.max" > "$WORK/max"
grep -aq '^== end ==$' "$WORK/max" || fail "the second boot's steps did not all run"
# The exec check first (K252): when it fails vector stops there, and the
# phases after it are missing too.
grep -aE '^vector: exec: (the GS base came through|.* refused)' "$WORK/max" && fail "on -cpu ${VECTOR_CPU:-max} the exec check failed (K252: a GS base set before an exec)"
SAVED=$(grep -aE '^\[cpu\] each thread.s registers: x87 SSE AVX( AVX-512)?, by XSAVE(C|OPT|S)? \([0-9]+ bytes\)' "$WORK/max" | head -1)
[ -n "$SAVED" ] || fail "on -cpu ${VECTOR_CPU:-max} the kernel did not save AVX's registers with xsave"
if [ -n "${VECTOR_SAVE:-}" ]; then
    echo "$SAVED" | grep -aEq "by ${VECTOR_SAVE} \(" || fail "on -cpu ${VECTOR_CPU:-max} the kernel did not save with $VECTOR_SAVE: $SAVED"
fi
grep -a '^\[cpu\] XSAVE.*: CPUID gives its block' "$WORK/max"
grep -a '^\[cpu\] XSAVES not used' "$WORK/max"
grep -aEq '^vector: AVX on: XCR0 0x[0-9a-f]+' "$WORK/max" || fail "vector did not find AVX on"
# FSGSBASE (K252): on where the CPU model has it - QEMU's max does - and
# then each thread's FS and GS bases kept, a GS base in the kernel's
# half among them.
if grep -aq '^\[cpu\] FSGSBASE on' "$WORK/max"; then
    grep -aEq '^vector: bases: 8 threads x 300 rounds, each its own GS base \(the kernel.s half too\) and FS base kept' "$WORK/max" \
        || fail "on -cpu ${VECTOR_CPU:-max} the FS and GS bases were not kept: $(grep -a '^vector: bases' "$WORK/max" | head -1)"
    grep -aEq '^vector: exec: the GS base 0 after an exec' "$WORK/max" \
        || fail "on -cpu ${VECTOR_CPU:-max} a GS base came through an exec: $(grep -a '^vector: exec' "$WORK/max" | head -1)"
else
    grep -aEq '^vector: FSGSBASE off' "$WORK/max" || fail "the kernel says FSGSBASE is off, the program found it on"
fi
grep -a '^vector: ' "$WORK/log" | grep -av 'no AVX here\|mixed (SSE):' | head -5
grep -a '^vector: ' "$WORK/max" | grep -av 'AVX on\|threads:\|signals:\|mixed (AVX):' | head -5
grep -aEq '^vector: threads: 8 threads x 300 switches, every YMM register kept' "$WORK/max" \
    || fail "threads did not keep their YMM registers across switches"
grep -aEq '^vector: signals: 20 handlers that used AVX, the interrupted code.s YMM registers kept' "$WORK/max" \
    || fail "a signal handler's AVX changed the YMM registers of the code it interrupted"
# k254-fpu-2: the same mixed phase with the YMM registers - the one
# XSAVEOPT saves under KVM (its modified optimization, k254-fpu-1).
grep -aEq '^vector: mixed \(AVX\): 8 threads x 400 rounds \(yield, sleep, preempted, 20 yields\), [1-9][0-9]* signals in them, YMM MXCSR FCW kept' "$WORK/max" \
    || fail "the mixed phase (AVX) did not keep every thread's registers"
healthy "$WORK/max"

echo "$SAVED"
grep -a '^vector: mixed' "$WORK/log"
grep -a '^vector: ' "$WORK/max"
echo "the vector registers (x86_64): fxsave on a CPU without XSAVE, xsave with AVX on one with it; 8 threads kept every YMM register across switches, and 20 signal handlers using AVX left the interrupted code's alone"
