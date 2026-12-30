#!/bin/sh
# quickboot-test.sh - the boot for use (K259): the kernel given
# `selftest=quick` by a menu entry with no wait, booted by UEFI from a
# disk (as an installed system boots), to the shell.
#
# The tests boot every self-test; this is the one boot that runs what an
# ordinary start runs, so it is where boot-9's change is checked: with
# the TSC's rate stated (KVM's kvmclock, CPUID 0x15, a hypervisor's leaf)
# a quick boot believes it and times the APIC timer by the TSC, the PIT
# not read; with nothing stated (TCG's qemu64) the PIT is measured as
# ever. Either way the quick self-tests' timer check - ten interrupts
# against the clock - must pass, and the shell must come up.
#
#   usage: quickboot-test.sh ISO DISK LOG ACCEL
set -eu
ISO=$1
DISK=$2
LOG=$3
ACCEL=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$HERE/../../..

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

python3 "$ROOT/tools/boot-timeline.py" "$ISO" --disk "$DISK" --uefi --boot-from virtio \
    --accel "$ACCEL" --runs 1 --limit 60 --quiet --save "$LOG" > "$LOG.milestones" 2>&1 || true
[ -s "$LOG" ] || fail "the quick boot wrote nothing"
grep -aq '\[shell\] ready' "$LOG" || fail "the quick boot did not reach the shell"
grep -aq 'self-tests: the quick ones only (selftest=quick' "$LOG" || fail "the kernel was not given selftest=quick"
grep -aq '\[selftest\] timer: 10 interrupts in ' "$LOG" || fail "the quick timer check did not pass"
# The timer's other checks are the kernel's wiring, left to the tests'
# boots (boot-fast-2): the tick count after late interrupts, the
# handlers' time. And the screens' budget, 72 MiB taken and freed.
grep -aq '\[selftest\] late interrupts\|\[selftest\] interrupt time\|its screens. memory' "$LOG" && fail "a quick boot ran the timer's wiring checks or the screens' budget check"
grep -aq 'panic\|PANIC' "$LOG" && fail "the kernel panicked"
line=$(grep -a '\[irq\] APIC timer at' "$LOG" | head -1)
[ -n "$line" ] || fail "no timer line"
case "$line" in
    *"stated by"*|*"CPUID 0x15"*)
        case "$line" in
            *"the PIT not read (selftest=quick"*) how="the stated rate believed, the PIT not read" ;;
            *) fail "a quick boot with a stated TSC rate still read the PIT" ;;
        esac ;;
    *)
        case "$line" in
            *"PIT windows kept"*) how="nothing stated: the PIT measured" ;;
            *) fail "nothing stated, and the PIT was not measured" ;;
        esac ;;
esac
shell=$(sed -n 's/^  shell *\([0-9.]*\) s.*/\1/p' "$LOG.milestones" | head -1)
echo "quickboot-test: the boot for use reached the shell${shell:+ in $shell s} ($ACCEL; $how)"
