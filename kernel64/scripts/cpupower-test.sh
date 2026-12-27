#!/bin/sh
# cpupower-test.sh - the CPUs' power policy (TheTaaJ K157,
# k157-cpu-power-1): the cpupower service holds the kernel's cpu-power
# handle and sets the idle and speed limits from the power profile; the
# idle loop's counters rise; a program without the handle is refused.
#
#   usage: cpupower-test.sh ISO DISK LOG
#
# Two PCs with two CPUs, emulated (TCG) in both - KVM gives a guest no
# MWAIT here (the host does not offer it to its guests):
#   1. `-cpu max`: QEMU's emulated MONITOR/MWAIT. QEMU's firmware has no
#      _CST, so power reads CPUID leaf 5 instead and hands the kernel
#      what it lists - QEMU 10's TCG lists no sub-state, so power says
#      so and the kernel halts (a CPU that lists some: the table, and its
#      entries checked to rise);
#      `energy` twice - the mwait states' entries rise between the two
#      - and `profile performance`, then `profile balanced`: cpupower
#      applies each; `cpupower` from the shell is refused.
#   2. QEMU's own CPU (no MONITOR): halt only, said; cpupower's halt
#      counts rise between its two lines.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG.1, $LOG.2)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
STEPS="$(keys 'energy') ret ~ $(keys 'profile performance') ret ~ see:performance:,idle,states $(keys 'energy') ret ~ $(keys 'profile balanced') ret ~ next:balanced:,idle,states $(keys 'cpupower') ret ~"

echo "Booting with MONITOR/MWAIT (TCG, -cpu max) for cpupower (log: $LOG.1)..."
DISK=$DISK SMP=2 TAAJ_ACCEL=tcg QEMU_ARGS="-smp 2 -cpu max" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 120 > /dev/null 2> "$LOG.1.err"
L=$LOG.1
has "$L" '^\[cpupower\] holding the cpu-power handle: 2 CPUs, [0-9] idle states, no speed control here$' "cpupower did not start holding the cpu-power handle"
# power found no _CST and read CPUID leaf 5 (k157-cpu-power-1).
has "$L" '^\[power\] C-states: no _CST - from CPUID leaf 5: ' "power did not read CPUID leaf 5 where there is no _CST"
if text "$L" | grep -aq '^\[power\] C-states: the kernel took [0-9] states from CPUID for every CPU$'; then
    TABLE=yes
    has "$L" '^\[idle\] every CPU: .*mwait 0x00' "the kernel did not say the CPUID states it took"
else
    TABLE=no
    has "$L" '^\[power\] C-states: no _CST - from CPUID leaf 5: (leaf 5 lists no C1 sub-state|no MONITOR/MWAIT|MWAIT does not end on a masked interrupt \(leaf 5 ECX bits 0-1\)) - halt only' "power neither handed CPUID's states over nor said why not"
fi
# The policy: balanced at the start, performance, balanced again.
[ "$(text "$L" | grep -ac "^\[cpupower\] balanced: idle states up to 200 us, speed 0-100 %, the profile's EPP$")" -eq 2 ] \
    || fail "cpupower did not apply balanced at its start and again after performance"
has "$L" '^\[cpupower\] performance: idle states up to 20 us, speed 50-100 %, EPP 0$' "cpupower did not apply performance"
text "$L" | grep -aq '\[cpupower\] .*refused by the kernel' && fail "the kernel refused cpupower's limits"
# Without the handle: refused (the shell's cpupower has the system handle only).
has "$L" '^cpupower: refused \(WrongType\) - the CPUs. power limits are the cpupower service.s alone' "cpupower from the shell was not refused"
# The idle counters rise: with CPUID's table, the mwait states' entries
# that `energy` says (all CPUs together); without one, halts below.
if [ "$TABLE" = yes ]; then
    COUNTS=$(text "$L" | grep -aoE '^  C1 mwait 0x00, exit 1 us: entered [0-9]+' | awk '{print $NF}')
    [ "$(echo "$COUNTS" | wc -l)" -ge 2 ] || fail "energy did not say the idle states' counters twice"
    FIRST=$(echo "$COUNTS" | head -1)
    LAST=$(echo "$COUNTS" | tail -1)
    [ "$LAST" -gt "$FIRST" ] || fail "the mwait states' entries did not rise ($FIRST, then $LAST)"
    echo "cpupower: CPUID's mwait states taken; C1 entries $FIRST, then $LAST"
fi
text "$L" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped (boot 1)"

echo "Booting with QEMU's own CPU (no MONITOR) for cpupower (log: $LOG.2)..."
STEPS="$(keys 'profile saver') ret ~ next:saver:,idle,states pause pause $(keys 'profile balanced') ret ~ next:balanced:,idle,states"
DISK=$DISK SMP=2 TAAJ_ACCEL=tcg QEMU_ARGS="-smp 2" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 120 > /dev/null 2> "$LOG.2.err"
L=$LOG.2
has "$L" '^\[power\] C-states: no _CST - from CPUID leaf 5: no MONITOR/MWAIT - halt only$' "power did not say this CPU halts only"
has "$L" '^\[cpupower\] saver: idle states as deep as pays, speed 0-100 %, the profile.s EPP$' "cpupower did not apply the saver"
HALTS=$(text "$L" | grep -aoE '^\[cpupower\] cpu0 so far: [0-9]+ halts' | awk '{print $5}')
[ "$(echo "$HALTS" | wc -l)" -ge 3 ] || fail "cpupower did not say the halts at each change"
FIRST=$(echo "$HALTS" | head -1)
LAST=$(echo "$HALTS" | tail -1)
[ "$LAST" -gt "$FIRST" ] || fail "the halt count did not rise ($FIRST, then $LAST)"
text "$L" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped (boot 2)"
echo "cpupower: the handle held, the policy applied and changed with the profile, the shell's cpupower refused; halts $FIRST, then $LAST"
