#!/bin/sh
# jobcheck-test.sh - job control's kernel half in a running system (K45):
# `jobcheck` (user/src/bin/jobcheck.rs: a stop held until a kill, stop and
# continue told once each, Ctrl+C ending a stopped job, spawn_system
# refused, NOHANG; k45-k253-1: SIGTTOU from JOB_TERMINAL under tostop and
# for a change of settings, its rules, SCHED_FIFO read back; k45-2: SIGTTOU
# to a whole pipeline and to a grandchild, an orphaned job refused and sent
# SIGHUP and SIGCONT) and `chldstop` (chldstop.c, next to this script:
# SIGCHLD to the parent at a child's stop and continue, SIGNAL_NOCLDSTOP).
#
#   usage: jobcheck-test.sh ARCH IMAGE DISK LOG CHLDSTOP
#
# JOBCHECK and FOREVER: the programs, built for ARCH; CHLDSTOP is
# chldstop.c built for ARCH. jobcheck was only ever run by hand ("boot
# tests for the night", entries 456 and 457) until k45-chld-1 found no
# test ran it, and made this one.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
CHLDSTOP=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
JOBCHECK=${JOBCHECK:?the jobcheck program, built for $ARCH}
FOREVER=${FOREVER:?the forever program, built for $ARCH}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

put() {
    "$TFSTOOL" put "$DISK" "bin/$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 4M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
put jobcheck "$JOBCHECK"
put forever "$FOREVER"
put chldstop "$CHLDSTOP"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# ~~ waits up to 90 s for the line just entered: jobcheck's first check
# keeps a process stopped 5 s, and each of chldstop's waits up to 3 s.
steps="$(keys 'with programs jobcheck') ret see~~:jobcheck:,all ~"
steps="$steps $(keys 'with programs chldstop') ret see~~:chldstop:,all ~"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH for job control's kernel half (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

tr -d '\r' < "$LOG" > "$LOG.text"
T="$LOG.text"
grep -aq '^== end ==$' "$T" || fail "the steps did not all run"
grep -aE '(jobcheck|chldstop): .*FAILED' "$T" && fail "a check failed (above)"
for n in 1 2 3 4 5 6 7 8 9 10 11 12; do
    grep -aEq "^jobcheck: $n passed" "$T" || fail "jobcheck's check $n did not pass"
done
# k45-k253-1: the kernel said the SIGTTOU stops (checks 6 and 7).
grep -aEq '"jobcheck": stopped by SIGTTOU \(K45\)' "$T" || fail "the kernel never said a program was stopped by SIGTTOU"
# k45-2: check 12's orphaned job - SIGHUP and SIGCONT to its stopped
# members, the one taking SIGHUP's default ended by it.
grep -aEq '"jobcheck": its job of 2 processes, stopped, is orphaned: SIGHUP and SIGCONT \(K45\)' "$T" || fail "the kernel did not say it orphaned check 12's job"
grep -aEq '"jobcheck" ended by signal 1 \(SIGHUP\)' "$T" || fail "no program was ended by SIGHUP (check 12's orphaned job)"

grep -aq '^jobcheck: all passed' "$T" || fail "jobcheck did not say all passed"
for n in 1 2 3 4 5 6; do
    grep -aEq "^chldstop: $n passed" "$T" || fail "chldstop's check $n did not pass"
done
grep -aq '^chldstop: all passed' "$T" || fail "chldstop did not say all passed"
grep -aq '"jobcheck" exited with code 0' "$T" || fail "jobcheck did not exit with code 0"
grep -aq '"chldstop" exited with code 0' "$T" || fail "chldstop did not exit with code 0"
grep -aiE 'panicked at|kernel panic|page fault in kernel' "$T" && fail "the kernel failed"
echo "job control's kernel half: jobcheck's 12 checks and chldstop's 6 passed on $ARCH"
