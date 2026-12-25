#!/bin/sh
# sysinfo-test.sh - `sysinfo` and `lsdev` (TheTaaJ K227): what the
# system is and runs on, and the PCI devices with their drivers, from
# the kernel's machine_info.
#
#   usage: sysinfo-test.sh ARCH ISO DISK LOG [OVMF]
#
# ARCH: x86_64 (ISO the PC's image; by UEFI if OVMF is given, else by
# BIOS) or aarch64 (ISO the kernel's Image; the disk on virtio-mmio).
#
# Types `sysinfo`, then `lsdev`. Checks every line sysinfo shows, the
# machine and firmware as QEMU's SMBIOS describes them on a PC (SeaBIOS
# by BIOS, EDK II by UEFI: the table found by the kernel in the BIOS
# area, or passed by the UEFI loader) and as the device tree does on
# AArch64; and that lsdev lists the disk's controller with its driver.

set -u
ARCH=$1
ISO=$2
DISK=$3
LOG=$4
OVMF=${5:-}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
text() { tr -d '\r' < "$LOG"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
how=$ARCH
[ -n "$OVMF" ] && how="$ARCH by UEFI"
# A baseboard (SMBIOS type 2) of known names, so the board's two keys
# (board.vendor, board.name) are checked whatever QEMU puts there by
# itself; no spaces, since QEMU_ARGS is split on them.
BOARD="-smbios type=2,manufacturer=TaajTestBoards,product=TB-1"
echo "Booting $how for sysinfo and lsdev (log: $LOG)..."
STEPS="$(keys 'sysinfo') ret ~ $(keys 'lsdev') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
elif [ -n "$OVMF" ]; then
    DISK=$DISK SMP=2 KEYS="$STEPS" QEMU_ARGS="-bios $OVMF $BOARD" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK SMP=2 KEYS="$STEPS" QEMU_ARGS="$BOARD" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
fi

text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|^sysinfo: |^lsdev: ' && fail "something failed"
# The day is TheTaaJ's commit's (the Makefile's TAAJ_BUILD_DATE, exported
# to this script too): the same source, the same image.
day=${TAAJ_BUILD_DATE:-}
[ -n "$day" ] || day="[0-9]{4}-[0-9]{2}-[0-9]{2}"
has "^TheTaaJ 0\.6 \($ARCH\), built $day$" "sysinfo did not say the release, the CPU's architecture and the day of its commit"
has '^  commits +TheTaaJ [0-9a-f]{7,}, TheKernel [0-9a-f]{7,}$' "sysinfo did not say the commits it was built from"
has '^  cores +2 CPUs running: [12] cores?, [12] threads? each$' "sysinfo did not count the two CPUs"
has '^Memory +[0-9]+ MiB, [0-9]+ MiB used, [0-9]+ MiB free$' "sysinfo did not show the memory"
has '^Uptime +([0-9]+ min )?[0-9]+ s$' "sysinfo did not show the uptime"
has '^  running +[0-9]+ processes, [0-9]+ threads$' "sysinfo did not count the processes"
# Power (K246, K247, sysinfo-power): the profile at boot, and why there
# are no energy counters - a virtual machine on a PC, not read yet on
# AArch64.
has '^Power +profile balanced; no energy counters \((a virtual machine|not read on this architecture yet)\)$' "sysinfo did not show the power profile and the energy counters"
# Temperature (K243, sysinfo-temp-1): the CPU's own sensors, as the
# kernel reads them (THERMAL_INFO) - none in QEMU's CPUs, on either.
has 'Temperature +no CPU sensor this system can read \(an emulator.s CPU, an AMD CPU before family 10h, or AArch64.s\)$' "sysinfo did not show the CPU's temperature, or why there is none"
# The ACPI thermal zones (K243, sysinfo-thermal-1): power asked
# (THERMAL, through power.watch) - QEMU's tables have none, and AArch64's
# machine has no ACPI; a zone's line is thermal-test.sh's (boot 1).
has '^  zones +no ACPI thermal zone$' "sysinfo did not ask power for the thermal zones, or did not say there are none"
has '^ADDRESS  ID         WHAT +DRIVER$' "lsdev did not show its columns"
has '^[0-9]+ PCI functions, [0-9]+ with a driver running$' "lsdev did not count the functions"
case "$ARCH:$OVMF" in
aarch64:*)
    has '^  booted by +not said$' "sysinfo said a loader the kernel was not told of"
    has '^Machine +linux,dummy-virt$' "sysinfo did not give the device tree's model"
    has '^CPU +Arm Cortex-A72 \(MIDR 0x410fd08[0-9a-f]\)$' "sysinfo did not name the CPU from MIDR_EL1"
    ;;
x86_64:)
    has '^  booted by +TheTaaJBoot \(BIOS\)$' "sysinfo did not say the loader"
    has '^Machine +QEMU .*PC' "sysinfo did not give SMBIOS's maker and product"
    has '^  firmware +SeaBIOS, ' "sysinfo did not give the BIOS's vendor (SMBIOS, found in the BIOS area)"
    has '^  board +TaajTestBoards TB-1$' "sysinfo did not give the baseboard's maker and name (SMBIOS type 2)"
    has '^\[machine\] SMBIOS [23]\.[0-9]+: QEMU .*PC' "the kernel did not log the SMBIOS table"
    ;;
x86_64:*)
    has '^  booted by +TheTaaJBoot \(UEFI\)$' "sysinfo did not say the loader"
    has '^Machine +QEMU .*PC' "sysinfo did not give SMBIOS's maker and product"
    has '^  firmware +.*EDK II' "sysinfo did not give the firmware's vendor (SMBIOS, from the UEFI loader)"
    has '^  board +TaajTestBoards TB-1$' "sysinfo did not give the baseboard's maker and name (SMBIOS type 2)"
    ;;
esac
if [ "$ARCH" = x86_64 ]; then
    has '^CPU +.+ \(family [0-9]+, model [0-9]+, stepping [0-9]+\)$' "sysinfo did not describe the CPU from CPUID"
    has '^  caches +L1 ' "sysinfo did not list the caches"
    # The test disk is virtio's, driven by blk.
    has '^ +disk controller at 00:[0-9a-f]{2}\.0, driven by blk$' "sysinfo did not list the disk's controller and its driver"
    has '^00:[0-9a-f]{2}\.0  1af4:1001  virtio \(Red Hat\) disk controller +blk \([0-9]+\)$' "lsdev did not list the virtio disk with blk driving it"
    has '^00:00\.0  8086:1237  Intel host bridge +-$' "lsdev did not list the host bridge, with no driver"
fi
echo "sysinfo and lsdev ($how): the release, the build, the machine, its firmware, the CPU; the devices and their drivers"
