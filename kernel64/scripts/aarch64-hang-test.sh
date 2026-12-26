#!/bin/sh
# aarch64-hang-test.sh - the watchdog on AArch64 (K223, k223-arm-1): a
# CPU stuck with its interrupts off is found and reported, with where
# each CPU was, through GICv3 pseudo-NMIs.
#
#   usage: aarch64-hang-test.sh BUILD_DIR OBJCOPY
#
# The boots, each on QEMU's virt with a GICv3 and two CPUs:
#   one     `fault-hang`: a CPU other than 0 hangs with its interrupts
#           off. CPU 0's beat finds it (as hang64-test's first boot on
#           x86), and the dump's pseudo-NMI reaches the hung CPU, so the
#           record says where it was: at hang_here. Exactly one report,
#           the beat's.
#   all     `fault-hang-all`: every CPU that ticks hangs, so no beat is
#           left to look. Only the timer's pseudo-NMI can find it - the
#           case x86's performance-counter NMI is for (nmi-watchdog-2).
#           Exactly one report, the NMI's.
#   off     `fault-hang` with `pseudo_nmi=0`: interrupts masked by
#           PSTATE.I as before (and as on a GICv2). The beat still finds
#           the hang, but nothing reaches the hung CPU: the record says
#           it was not asked. The boot option is the way back.
# QEMU's virt has no hardware watchdog (its SBSA watchdog is sbsa-ref's,
# which boots only through its own firmware): the machine stays stopped
# after the report, and that is checked too.

set -eu

BUILD=$1
OBJCOPY=$2
HERE=$(cd "$(dirname "$0")/.." && pwd)
TARGET=aarch64-unknown-none-softfloat
OUT="$BUILD/aarch64"
mkdir -p "$OUT"

failed=0
fail() {
    echo "  FAILED: $1"
    failed=1
}
# The serial line ends each line with CR LF: the CRs go before matching,
# so that a pattern may end with `$`.
need() {
    tr -d '\r' < "$1" | grep -aEq "$2" || fail "$1: no line matching: $2"
}
count() {
    tr -d '\r' < "$1" | grep -acE "$2" || true
}

for feature in hang hang-all; do
    (cd "$HERE" && cargo build --release --quiet --target $TARGET --features fault-$feature --target-dir target/aarch64-fault-$feature)
    python3 "$HERE/scripts/fill-symbols.py" "$HERE/target/aarch64-fault-$feature/$TARGET/release/kernel64" > /dev/null
    "$OBJCOPY" -O binary "$HERE/target/aarch64-fault-$feature/$TARGET/release/kernel64" "$OUT/Image-fault-$feature"
done

# boot NAME IMAGE [QEMU_ARGS]: two CPUs, a GICv3. The kernel goes idle
# (with `fault-hang`) or not (every CPU hung) before the hang is found,
# 10 s on; so the boot ends at the report's last line, or 60 s after the
# log last grew. The boot script's own verdict is not used: a hung
# kernel never "finishes" as it means it.
boot() {
    log="$OUT/hang-$1.log"
    echo "aarch64: boot 'hang-$1' (log: $log)"
    MACHINE=,gic-version=3 SLOTS=2 QEMU_ARGS="-smp 2 ${3:-}" UNTIL='\[watchdog\] no hardware to reset the machine' \
        "$HERE/scripts/aarch64-boot.sh" "$2" "$log" 60 || true
    # A kernel that never went idle (every CPU hung) ends at the silence
    # after its report; give the last lines a moment.
    sleep 0.3
}

# ---- one CPU hung: the beat finds it, the dump's pseudo-NMI says where -----
boot one "$OUT/Image-fault-hang"
log=$OUT/hang-one.log
need "$log" '^\[irq\] pseudo-NMIs: interrupts off by priority \(ICC_PMR_EL1\); the stop, the dump and the watchdog.s timer \(interrupt 30\) still arrive$'
need "$log" '^\[watchdog\] no hardware watchdog: a CPU silent for 10 s is reported, and the machine reset$'
need "$log" '^\[watchdog\] each CPU.s physical timer raises a pseudo-NMI every [0-9]+ ms or sooner'
need "$log" '^\[test\] a CPU other than 0 hangs at its next tick, for the watchdog to find$'
need "$log" '^\[test\] CPU 1 hangs now, its interrupts off, for the watchdog to find$'
need "$log" '^\*\*\* KERNEL HUNG: CPU 1 has had no timer interrupt for [0-9]+ ms \(the watchdog, K223\)$'
# Where the hung CPU was: asked by the dump's pseudo-NMI, which its
# interrupts off did not hold back - and its frames walked.
need "$log" '^\[dump\] CPU 1: in the kernel at .*hang_here'
need "$log" '^\[dump\]     #[0-9]+ +.*watchdog.*beat'
need "$log" '^\[dump\] CPU 0: here, in the kernel'
need "$log" '^\[watchdog\] no hardware to reset the machine: resetting it now, if this CPU can$'
[ "$(count "$log" '^\*\*\* KERNEL HUNG')" -eq 1 ] || fail "$log: not exactly one report"
grep -aq 'did not answer' "$log" && fail "$log: a CPU did not answer the dump"
grep -aE '^\*\*\* KERNEL HUNG|^\[dump\] CPU|^\[dump\]     #0' "$log" | cut -c1-120 | sed 's/^/  /'

# ---- every CPU hung: only the timer's pseudo-NMI can find it ---------------
boot all "$OUT/Image-fault-hang-all"
log=$OUT/hang-all.log
need "$log" '^\[irq\] pseudo-NMIs: interrupts off by priority'
need "$log" '^\[watchdog\] each CPU.s physical timer raises a pseudo-NMI every [0-9]+ ms or sooner'
need "$log" '^\[test\] every CPU hangs at its next tick, its interrupts off'
need "$log" '^\[test\] CPU [0-9]+ hangs now, its interrupts off, with every CPU that ticks'
need "$log" '^\*\*\* KERNEL HUNG: CPU [0-9]+ has had no timer interrupt for [0-9]+ ms - found by its own timer pseudo-NMI, its interrupts off \(the watchdog, K223\)$'
need "$log" '^\[watchdog\] CPU [0-9]+ was at .*hang_here_all'
need "$log" '^\[watchdog\] no hardware to reset the machine'
# One report, and it is the NMI's: a beat's would mean a CPU still looked.
[ "$(count "$log" '^\*\*\* KERNEL HUNG')" -eq 1 ] || fail "$log: not exactly one report"
[ "$(count "$log" '^\*\*\* KERNEL HUNG.*found by its own timer pseudo-NMI')" -eq 1 ] || fail "$log: the hang was reported by a beat, not by the NMI"
grep -aE '^\*\*\* KERNEL HUNG|^\[watchdog\] CPU|^\[dump\] CPU' "$log" | cut -c1-120 | sed 's/^/  /'

# ---- pseudo_nmi=0: PSTATE.I again - the beat finds it, nothing reaches it --
boot off "$OUT/Image-fault-hang" "-append pseudo_nmi=0"
log=$OUT/hang-off.log
need "$log" '^  pseudo_nmi=0: interrupts masked by PSTATE.I'
need "$log" '^\[irq\] no pseudo-NMIs \(pseudo_nmi=0\): interrupts off by PSTATE.I$'
need "$log" '^\[watchdog\] no timer pseudo-NMI \(no pseudo-NMIs on this machine'
need "$log" '^\*\*\* KERNEL HUNG: CPU 1 has had no timer interrupt for [0-9]+ ms \(the watchdog, K223\)$'
need "$log" '^\[dump\] CPU 1: did not answer \(not asked: this CPU has no NMI here\)'
[ "$(count "$log" '^\*\*\* KERNEL HUNG')" -eq 1 ] || fail "$log: not exactly one report"
grep -aE '^\*\*\* KERNEL HUNG|^\[dump\] CPU' "$log" | cut -c1-120 | sed 's/^/  /'

if [ $failed -ne 0 ]; then
    echo "aarch64-hang-test: FAILED (logs in $OUT/hang-*.log)"
    exit 1
fi
echo "aarch64: a CPU hung with its interrupts off found by a beat and told where it was by a pseudo-NMI; every CPU hung at once found by the timer's pseudo-NMI; pseudo_nmi=0 masks by PSTATE.I"
