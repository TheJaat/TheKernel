#!/bin/sh
# cpuoff-test.sh - a PC CPU switched off and started again under load
# (K256, k256-offline-1), with no device interrupt lost.
#
# A q35 (UEFI) with four CPUs, its system disk on an NVMe controller
# (four queues, MSI-X: queue n's interrupt on CPU n, K79) and a
# virtio-net card (MSI-X: receive on CPU 0, transmit on CPU 1), booted
# with `cpuoff=cycle` (the ISO's menu): once CPU 1's lines are firing,
# the kernel takes CPU 1 offline - its device interrupts moved to the
# CPUs online, what its local APIC still held sent on, then INIT: it
# waits for a SIPI - waits until CPU 1's lines have fired again on the
# other CPUs, and brings it back (INIT, STARTUP); three times. Meanwhile
# the shell pings the host 40 times, a second apart, in the background,
# and reads and writes the disk. Checked:
#
#   - each round: CPU 1 really off (INIT sent), its interrupts moved,
#     its lines firing elsewhere while it is off and none on it, and
#     back: its own interrupts again, and a thread run on it;
#   - nothing lost: every ping answered, `disk check` passed, the files
#     written read back whole - a device interrupt lost would have left
#     a queue waiting;
#   - and the boot's own self-test: the last CPU switched off and back.
#
# With IOMMU=intel (`-device intel-iommu,intremap=on`) or IOMMU=amd
# (`-device amd-iommu,intremap=on`): the interrupts are moved in the
# IOMMU's remapping entries (VT-d: the IEC invalidated and drained;
# AMD-Vi: the device's table invalidated, then a completion wait);
# without, in the devices' MSI-X entries (masked meanwhile).
#
#   usage: cpuoff-test.sh ISO DISK LOG
#
# ISO is the image with `cpuoff=cycle` on its menu (the Makefile's
# cpuoff-iso64); DISK a test disk; OVMF, in the environment, the UEFI
# firmware.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}
IOMMU=${IOMMU:-none}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
cp "$DISK" "$DISK.cpuoff" || fail "cannot copy the disk"

# MODE=sleep: booted by the BIOS (SeaBIOS, S3 allowed), whose menu says
# `cpuoff=sleep`: CPU 1 switched off once the drivers have their lines,
# then `suspend` typed and the machine woken - the park must pass the
# switched-off CPU over and not wake it, and it must start again after.
if [ "${MODE:-cycle}" = sleep ]; then
    S3="-global PIIX4_PM.disable_s3=0 -global ICH9-LPC.disable_s3=0"
    run="see~~:switched,off,for,a,sleep $(keys 'suspend') ret asleep !system_wakeup see~~:suspend:,slept see~~:after,the,sleep"
    run="$run $(keys 'uptime') ret ~ $(keys 'echo == end ==') ret ~"
    echo "Booting x86_64 with 4 CPUs by the BIOS, CPU 1 switched off, then a suspend to RAM (log: $LOG)..."
    DISK="$DISK.cpuoff" KEYS="$run" SMP=4 QEMU_ARGS="$S3 -netdev user,id=net0 -device virtio-net-pci,netdev=net0" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 300
    tr -d '\r' < "$LOG" > "$LOG.text"
    TEXT=$LOG.text
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked' "$TEXT" && fail "the kernel stopped"
    grep -aq '^== end ==$' "$TEXT" || fail "the steps did not all run"
    grep -aq 'cpuoff=sleep: CPU 1 is switched off' "$TEXT" || fail "the kernel was not given cpuoff=sleep"
    grep -aq '^\[cpuoff\] CPU 1 switched off for a sleep$' "$TEXT" || fail "CPU 1 was not switched off before the sleep"
    grep -aEq '^\[acpi\] suspend: 2 of 2 other CPUs parked and started again; 1 switched off, left off \(K256\)$' "$TEXT" \
        || fail "the sleep did not pass the switched-off CPU over (or woke it)"
    grep -aEq '^\[cpuoff\] after the sleep: CPU 1 Off \(not woken by it\); started again and ran a thread: yes$' "$TEXT" \
        || fail "CPU 1 was woken by the sleep, or did not start again after it"
    grep -aEq '^\[acpi\] suspend: every CPU.s MSRs as before the sleep \(' "$TEXT" || fail "the CPUs' MSRs were not all as before the sleep (the one switched off left out)"
    grep -aEq '^up [0-9]+\.[0-9]+ s \([0-9]+ ticks\), on 4 CPUs' "$TEXT" || fail "uptime did not answer after, on 4 CPUs"
    echo "cpuoff-test (sleep): CPU 1 switched off, a suspend to RAM passed it over and left it off, and it started again after"
    exit 0
fi

# The pings in the background (their lines in the log among the rest),
# then the disk, over and over, while the kernel switches CPU 1 off and
# on; then the cycle's end and the pings' summary waited for.
run="see~~:this,machine,is $(keys 'ping 10.0.2.2 40 &') ret ~"
for n in 1 2 3 4 5 6; do
    run="$run $(step "disk-$n" 'disk check' "cp long copy$n" "wc copy$n")"
done
run="$run see~~:started,again,3,times,under,load see~~:40,sent,to,10.0.2.2"
run="$run $(keys 'echo == end ==') ret ~"

ARGS="-machine q35 -bios $OVMF"
case $IOMMU in
    none) HOW='the devices. MSI and MSI-X entries, masked meanwhile and read back' ;;
    intel)
        # As iommu-test.sh: remapping on, xAPIC ids, QEMU's I/O APIC
        # under KVM (kernel-irqchip=split).
        ARGS="-machine q35,kernel-irqchip=split -bios $OVMF -device intel-iommu,intremap=on,eim=off"
        HOW='the IOMMU.s remapping entries, invalidated and drained'
        ;;
    amd)
        # As iommu-test.sh's AMD-Vi boot: each device ID's interrupts
        # through a table of its own (INVALIDATE_INTERRUPT_TABLE, then
        # COMPLETION_WAIT, when one moves).
        ARGS="-machine q35,kernel-irqchip=split -bios $OVMF -device amd-iommu,dma-remap=on,intremap=on"
        HOW='the IOMMU.s remapping entries, invalidated and drained'
        ;;
    *) fail "IOMMU is none, intel or amd, not $IOMMU" ;;
esac
ARGS="$ARGS -drive file=$DISK.cpuoff,format=raw,if=none,id=n0 -device nvme,serial=taaj0004,drive=n0"
ARGS="$ARGS -netdev user,id=net0 -device virtio-net-pci,netdev=net0"
echo "Booting x86_64 with 4 CPUs, NVMe and virtio-net, IOMMU $IOMMU, CPU 1 switched off and on under load (log: $LOG)..."
KEYS="$run" QEMU_ARGS="$ARGS" SMP=4 SLOTS=5 MEMORY=1G "$HERE/qemu-boot.sh" "$ISO" "$LOG" 240

tr -d '\r' < "$LOG" > "$LOG.text"
TEXT=$LOG.text
part() { # the lines after "== NAME ==", to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z0-9-]+ ==$/ { on = 0 } on' "$TEXT"
}
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$TEXT" || fail "$2"
}

grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked' "$TEXT" && fail "the kernel stopped"
grep -aq '^== end ==$' "$TEXT" || fail "the steps did not all run"
logged 'cpuoff=cycle: CPU 1 is switched off' "the kernel was not given cpuoff=cycle"
if [ "$IOMMU" = intel ]; then
    logged '^\[iommu\] interrupt remapping on: ' "interrupt remapping was not switched on"
fi
logged '^\[nvme\] NVMe .* in 4 queue\(s\), MSI-X interrupts$' "NVMe did not start on four queues with MSI-X"
# The boot's self-test, before any driver: the last CPU off and back.
logged '\[selftest\] CPU 3 taken offline and back \(K256\): switched off \(INIT: waiting for a SIPI\) and started again' "the boot's self-test did not switch CPU 3 off"
grep -aq '\[cpuoff\] FAILED' "$TEXT" && fail "$(grep -a '\[cpuoff\] FAILED' "$TEXT" | head -1)"
for round in 1 2 3; do
    logged "^\[cpuoff\] round $round: CPU 1 Off; the interrupt left pending on it taken on CPU [0-9]+; while off its lines took [1-9][0-9]* interrupt\(s\), on other CPUs, 0 on it; back, it took its own again and ran a thread: yes$" "round $round of the cycle did not pass"
done
logged '^\[cpuoff\] done: CPU 1 switched off and started again 3 times under load$' "the cycle did not finish"
# Each time: moved by the way remapping says, then INIT, then back.
[ "$(grep -acE "^\[smp\] CPU 1 offline: [1-9][0-9]* device interrupt\(s\) moved to CPUs online \($HOW; " "$TEXT")" -ge 3 ] \
    || fail "CPU 1's interrupts were not moved through $HOW each time"
[ "$(grep -acE '^\[smp\] CPU 1 switched off: INIT sent, it waits for a SIPI; of what its APIC still held, [1-9][0-9]* device interrupt\(s\) sent on' "$TEXT")" -ge 3 ] || fail "CPU 1 was not sent INIT each time, or what its APIC held was not sent on"
[ "$(grep -acE '^\[smp\] CPU 1 awake again \(K256\)' "$TEXT")" -ge 3 ] || fail "CPU 1 did not start again each time"
[ "$(grep -acE '^\[smp\] CPU 1 back: [1-9][0-9]* device interrupt\(s\) home again' "$TEXT")" -ge 3 ] || fail "CPU 1's interrupts did not go home each time"
grep -aq 'not all its device interrupts could be moved' "$TEXT" && fail "an offline CPU's interrupts could not all be moved"
grep -aq 'not all home' "$TEXT" && fail "a CPU's interrupts did not all go home"
# Nothing lost.
grep -aEq '40 sent to 10\.0\.2\.2, 40 answered$' "$TEXT" || fail "not every ping was answered"
for n in 1 2 3 4 5 6; do
    part "disk-$n" | grep -aEq '^disk check: all 10 checks passed$' || fail "disk check $n failed"
    part "disk-$n" | grep -aEq "^copy$n: 300 lines, 1200 words, 4692 bytes$" || fail "copy $n did not read back"
done
grep -aEq 'gave up|timed out' "$TEXT" && fail "a driver gave up waiting: $(grep -aE 'gave up|timed out' "$TEXT" | head -1)"
moved=$(sed -n 's/^\[smp\] CPU 1 offline: \([0-9]*\) device.*/\1/p' "$TEXT" | head -1)
sent=$(sed -n 's/^\[smp\] CPU 1 switched off: .* \([0-9]*\) device interrupt(s) sent on.*/\1/p' "$TEXT" | paste -sd+ | bc)
echo "cpuoff-test ($IOMMU): CPU 1 switched off and on 3 times under load; $moved interrupt(s) moved each time, $sent sent on from its APIC in all; every ping answered, every disk check and copy whole"
