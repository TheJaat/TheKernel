#!/bin/sh
# hang-test.sh - the watchdog (TheTaaJ K223): a kernel whose CPU hangs
# - spins with its interrupts off - is found by another CPU's beat after
# 10 s; where every CPU was goes into the crash record, and the ICH9's
# TCO timer (q35's hardware watchdog) resets the machine. The next boot,
# in the same memory, finds the record and goes on.
#
# Then the same with the watchdog described by the firmware
# (watchdog-wdat-1): a WDAT made by TOOL (tools/fake-wdat.py), which the
# kernel must use instead of the TCO it knows. And with one that points
# into memory: refused, and the TCO used.
#
#   usage: hang-test.sh STAGE1_BIN STAGE2_BIN DISK BUILD_DIR TOOL
#
# The kernel is built with `fault-hang`: a boot that finds no crash
# record hangs CPU 1 at its next tick, inside the timer interrupt. CPU 0
# - never idle, its ticks never stopped - finds it. The first boot does
# not reset the machine itself when there is a TCO: so a second boot
# proves the hardware did. On q35 (the ICH9 is its chipset); QEMU told
# to reset rather than quit, and `noreboot=off` said (QEMU's default, but
# the TCO is what this tests).
#
# Last, under KVM only (TAAJ_ACCEL=kvm), a hang of every CPU at once
# (nmi-watchdog-2): a kernel built with `fault-hang-all`, in which every
# CPU that ticks spins with its interrupts off. No beat is left to find
# it: each CPU's performance-counter NMI (nmi-watchdog-1) must - with
# `-cpu host,pmu=on`, for KVM's virtual counters. TCG has no counters:
# there the first boot must say so, and the hang of every CPU is skipped.

set -eu
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}
STAGE1=$1
STAGE2=$2
DISK=$3
BUILD=$4
TOOL=$5
HERE=$(cd "$(dirname "$0")/.." && pwd)
LOG=$BUILD/hang64.log

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
text() { tr -d '\r' < "$LOG"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/scripts/key-names.py" "$1" || fail "no keys for: $1"; }

target="$HERE/target/fault-hang"
(cd "$HERE" && cargo build --release --quiet --features fault-hang --target-dir "$target")
python3 "$HERE/scripts/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null
iso_dir="$BUILD/hang64"
rm -rf "$iso_dir"
mkdir -p "$iso_dir/kernel"
cp "$STAGE1" "$STAGE2" "$iso_dir/"
strip --strip-debug -o "$iso_dir/kernel/kernel.elf" "$target/x86_64-unknown-none/release/kernel64"
"$MKISO" -b stage1.bin -o "$BUILD/hang64.iso" "$iso_dir"
ISO=$BUILD/hang64.iso

hang() { # hang QEMU_ARGS...: a boot that hangs, and the one after the reset
# A disk of its own: the log on it keeps the hangs of the runs before, and
# the checks below would find those.
cp --sparse=always "$DISK" "$LOG.disk"
set +e
# READY_SECONDS: the CPU may hang before the keyboard's driver is ready, and
# then nothing is said until the watchdog's ten seconds are over and, 24
# after its last feeding, the machine is reset. With the usual five
# seconds of silence the boot was ended at 14 s, the hang not yet found.
TAAJ_CPU=${CPU_MODEL:-${TAAJ_CPU:-}} DISK=$LOG.disk SMP=2 READY_SECONDS=60 FINISHED_ONLY='\[kernel\] idle' QEMU_ARGS="-machine q35 -global ICH9-LPC.noreboot=off -action reboot=reset $*" \
    KEYS="see:[shell],ready see~~:[logd],the,last,boot's,last,words,are,in,the,system,log $(keys 'log -a -s crash') ret ~" \
    "$HERE/scripts/qemu-boot.sh" "$ISO" "$LOG" 120 > /dev/null 2> "$LOG.err" &
booting=$!
# A boot that hangs, its reset, and the boot after it: two kernels. A
# third means the machine is resetting over and over (a hang no one
# reports - full-1222's 449 boots): QEMU is told to quit, through the
# monitor qemu-boot.sh opens, and the checks below say what is missing.
# qemu-boot.sh's 120 s counts only silence, and every reset prints.
while kill -0 $booting 2>/dev/null; do
    kernels=$(grep -ac 'Hello from TheTaaJ' "$LOG" 2>/dev/null)
    if [ "${kernels:-0}" -gt 2 ]; then
        echo "hang-test: a third boot - the machine resets over and over; stopped" | tee -a "$LOG.err" >&2
        echo quit | nc -U -N "$LOG.monitor" > /dev/null 2>&1
        break
    fi
    sleep 2
done
wait $booting
set -e
rm -f "$LOG.disk"
}

LINE='^20[0-9][0-9]-[0-9][0-9]-[0-9][0-9] [0-9][0-9]:[0-9][0-9]:[0-9][0-9]\.[0-9]{3} '
checked() { # checked WATCHDOG: the two boots did what they should, by it
has "^\[watchdog\] $1: the machine resets 24 s after the kernel stops feeding it; a CPU silent for 10 s is reported first\$" "$1 was not armed"
has '^\[test\] CPU [1-9] hangs now, its interrupts off' "no CPU hung"
has '^\*\*\* KERNEL HUNG: CPU [1-9] has had no timer interrupt for [0-9]+ ms' "the watchdog did not find the hung CPU"
has '^\[dump\] CPU [1-9]: in the kernel at .*hang_here' "the record does not say where the hung CPU was"
has '^\[dump\] CPU 0: here, in the kernel' "the record does not say where CPU 0 was"
has '^\[watchdog\] the hardware resets the machine in [0-9]+ ms$' "the watchdog did not leave the reset to the hardware"
text | grep -aq '^\[watchdog\] resetting the machine' && fail "the kernel reset the machine itself"
has '^\[kernel\] the boot before this one stopped: "\*\*\* KERNEL HUNG: CPU [1-9] has had no timer interrupt for [0-9]+ ms' \
    "the second boot did not find the record (was the machine reset?)"
has '^\[test\] the boot before this one left its last words: going on as usual$' "the second boot did not go on"
has '^\[watchdog\] the hardware watchdog reset the machine before this boot$' "the second boot did not see that the TCO reset it"
has "${LINE}crash +crit +\*\*\* KERNEL HUNG: CPU [1-9] " "log -s crash did not show the hang"
[ "$(text | grep -acE "${LINE}crash +crit +\*\*\* KERNEL HUNG")" -eq 1 ] || fail "log -s crash showed another hang than this one"
has "${LINE}crash +crit +\[dump\] CPU [1-9]: in the kernel at .*hang_here" "log -s crash did not show where the hung CPU was"
[ "$(text | grep -acE '^\*\*\* KERNEL HUNG')" -eq 1 ] || fail "the watchdog fired more than once"
[ "$(text | grep -acE '^Hello from TheTaaJ')" -eq 2 ] || fail "not two boots: the machine was reset once more, or not at all"
}

TCO='the ICH9.s TCO timer'
WDAT="the firmware's watchdog \(ACPI's WDAT\)"
echo "Booting x86_64 to hang a CPU, be reset by the watchdog, and find where each CPU was (log: $LOG)..."
hang
checked "$TCO"
text | grep -aq 'WDAT' && fail "a WDAT was found where there is none"
# TCG has no performance counters (nmi-watchdog-1): said, not guessed at.
if [ "${TAAJ_ACCEL:-tcg}" != kvm ]; then
    has '^\[watchdog\] no performance-counter NMI \(.+\): a hang of every CPU at once is left to the hardware watchdog$' \
        "TCG's missing performance counters were not said"
fi

LOG=$BUILD/hang64-wdat.log
echo "Again, with the watchdog described by the firmware (log: $LOG)..."
python3 -I "$TOOL" "$LOG.table" || fail "the WDAT could not be made"
hang "-acpitable file=$LOG.table"
checked "$WDAT"
text | grep -aEq "^\[watchdog\] $TCO" && fail "the TCO was armed beside the firmware's watchdog"

LOG=$BUILD/hang64-broken.log
echo "And with a table that points into memory (log: $LOG)..."
python3 -I "$TOOL" "$LOG.table" --broken || fail "the broken WDAT could not be made"
hang "-acpitable file=$LOG.table"
has "^\[watchdog\] the firmware's watchdog \(WDAT\) is not used: Place\(16\)\$" "a table that points into memory was not refused"
checked "$TCO"

# Every CPU hung at once (nmi-watchdog-2): found by the counters' NMIs.
checked_all() {
has "^\[watchdog\] $TCO: the machine resets 24 s after the kernel stops feeding it; a CPU silent for 10 s is reported first\$" "the TCO was not armed"
has '^\[watchdog\] each CPU.s performance counter raises an NMI every [0-9]+ ms or sooner' \
    "no performance-counter NMI under KVM with -cpu host,pmu=on (no virtual counters?)"
has '^\[test\] every CPU hangs at its next tick, its interrupts off' "the hang of every CPU was not asked"
has '^\[test\] CPU [0-9]+ hangs now, its interrupts off, with every CPU that ticks' "no CPU hung"
has '^\*\*\* KERNEL HUNG: CPU [0-9]+ has had no timer interrupt for [0-9]+ ms - found by its own performance-counter NMI' \
    "the NMI watchdog did not find the hang of every CPU"
has '^\[watchdog\] CPU [0-9]+ was at .*hang_here_all' "the record does not say where the NMI's CPU was"
has '^\[watchdog\] the hardware resets the machine in [0-9]+ ms$' "the watchdog did not leave the reset to the hardware"
text | grep -aq '^\[watchdog\] resetting the machine' && fail "the kernel reset the machine itself"
# One report, and it is the NMI's: a beat's would mean a CPU still looked.
[ "$(text | grep -acE '^\*\*\* KERNEL HUNG')" -eq 1 ] || fail "the watchdog fired more than once"
[ "$(text | grep -acE '^\*\*\* KERNEL HUNG.*found by its own performance-counter NMI')" -eq 1 ] || fail "the hang was reported by a beat, not by the NMI"
has '^\[kernel\] the boot before this one stopped: "\*\*\* KERNEL HUNG: CPU [0-9]+ has had no timer interrupt for [0-9]+ ms' \
    "the second boot did not find the record (was the machine reset?)"
has '^\[test\] the boot before this one left its last words: going on as usual$' "the second boot did not go on"
has '^\[watchdog\] the hardware watchdog reset the machine before this boot$' "the second boot did not see that the TCO reset it"
has "${LINE}crash +crit +\*\*\* KERNEL HUNG: CPU [0-9]+ " "log -s crash did not show the hang"
[ "$(text | grep -acE '^Hello from TheTaaJ')" -eq 2 ] || fail "not two boots: the machine was reset once more, or not at all"
}

# nmi-watchdog-1 programs Intel's architectural counters, and k223-arm-1
# AMD's own (PERF_CTL0/PERF_CTR0, or the core counters from family 15h):
# KVM on an AMD host gives the guest AMD's. Not yet booted on an AMD host
# (MaK-WSL is Intel): the first AMD run is that proof.
ALL_CPUS=no
if [ "${TAAJ_ACCEL:-tcg}" = kvm ]; then
    # And the host's own counters must be there: under WSL2 the host is
    # Intel but has no arch_perfmon (no "cpu" event source), the guest's
    # -cpu host,pmu=on has none either, the watchdog says "no
    # performance-counter NMI", nothing finds the hang, and the TCO resets
    # the machine for ever - 449 boots in 3 h 48 min in full-1222.
    if grep -q '^vendor_id[[:space:]]*:[[:space:]]*GenuineIntel' /proc/cpuinfo && ! grep -qw arch_perfmon /proc/cpuinfo; then
        echo "Every CPU hung at once: skipped - the host's CPU shows no architectural performance counters (arch_perfmon; WSL2 hides them), so the NMI watchdog has none (nmi-watchdog-1)."
    elif grep -q '^vendor_id[[:space:]]*:[[:space:]]*GenuineIntel' /proc/cpuinfo; then
        ALL_CPUS=yes
    # AMD's the same way: its counters shown to the host as perfctr_core
    # (family 15h on) - a host that hides them (a hypervisor of its own)
    # would give the guest none, and the TCO would reset it for ever.
    elif grep -q '^vendor_id[[:space:]]*:[[:space:]]*AuthenticAMD' /proc/cpuinfo && grep -qw perfctr_core /proc/cpuinfo; then
        ALL_CPUS=yes
    else
        echo "Every CPU hung at once: skipped - the host shows neither Intel's architectural counters nor AMD's core counters (arch_perfmon, perfctr_core), so the NMI watchdog has none."
    fi
fi
if [ "$ALL_CPUS" = yes ]; then
    LOG=$BUILD/hang64-all.log
    echo "And every CPU hung at once, found by the performance counters' NMIs (KVM; log: $LOG)..."
    target="$HERE/target/fault-hang-all"
    (cd "$HERE" && cargo build --release --quiet --features fault-hang-all --target-dir "$target")
    python3 "$HERE/scripts/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null
    strip --strip-debug -o "$iso_dir/kernel/kernel.elf" "$target/x86_64-unknown-none/release/kernel64"
    ISO=$BUILD/hang64-all.iso
    "$MKISO" -b stage1.bin -o "$ISO" "$iso_dir"
    CPU_MODEL=host,pmu=on hang
    checked_all
    ALL=", and every CPU hung at once found by the counters' NMIs"
else
    echo "Every CPU hung at once: not booted - TCG has no performance counters for the NMI watchdog (KVM only)"
    ALL=""
fi
echo "the watchdog: a hung CPU found, where each CPU was in the crash record, the machine reset by the TCO - driven by the kernel, and as the firmware's WDAT says; a WDAT that points into memory refused$ALL"
