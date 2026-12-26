#!/bin/sh
# platform-test.sh - platform devices on the PC (TheTaaJ platform-dev-1,
# K220): controllers only the firmware's AML describes, asked of the
# kernel by power through the platform handle (abi::device::PLATFORM),
# granted or refused by the kernel, and driven by gpio and i2chid.
#
#   usage: platform-test.sh ISO DISK LOG TOOL
#
# TOOL is TheTaaJ's tools/fake-ssdt.py. QEMU has none of these
# controllers, so the test gives it an SSDT (`--platform 0xfedc4000`)
# that describes some in the one window the kernel gives a PC's
# platform devices in (AMD's FCH I2C controllers' pages, 0xFEDC2000 to
# 0xFEDC6FFF: the fifth review), where q35 has nothing and no E820
# range is:
#
#   GPF0  AMD's GPIO controller (a stand-in: a real one's bank shares
#         AcpiMmio's page, refused), a page at 0xFEDC4000, edge
#         interrupt 5: granted; gpio maps it and sets the touchpad's
#         pin 0x9
#   I2CF  AMD's I2C controller, the page at 0xFEDC6000, edge interrupt
#         3: granted; i2chid takes it from power - and finds no
#         DesignWare controller there (nothing answers)
#   GPF1  in GPF0's page: refused, granted already
#   GPR0  in RAM (1 MiB): refused, the machine's memory
#   GPK0  on the IO APIC's page: refused, the kernel's own
#   GPH0  in the PCI hole (0x90000000): refused, no platform device's
#         place
#
# The window is AMD's, given only on an AMD or Hygon PC (the sixth
# review): QEMU's host bridge is Intel's, so the CPU says AuthenticAMD
# (`-cpu ...,vendor=AuthenticAMD`, KVM's too). A second, short boot
# says GenuineIntel, and GPF0 and I2CF are then outside every window.
#
# The kernel's self-test of every refusal runs on this boot too. And
# (the review of platform-dev-1) a program at the shell holding
# power.watch asks for the platform devices (`powerwatch platform`):
# refused - only gpio and i2chid, on their own channels, are told, each
# of its own controllers - after a message longer than power.watch
# takes, which init must drop and close, not leave queued in front of
# the ask (the third review). power seals the platform handles once it
# has asked: no new platform device after it.

set -u
ISO=$1
DISK=$2
LOG=$3
TOOL=$4
HERE=$(cd "$(dirname "$0")" && pwd)
keys() { python3 -I "$HERE/key-names.py" "$1" || { echo "FAIL: no keys for: $1"; exit 1; }; }

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq -- "$2" || fail "$3"; }
hasnt() {
    text "$1" | grep -aEq -- "$2" && fail "$3"
    return 0
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
python3 -I "$TOOL" "$LOG.aml" --platform 0xfedc4000 || fail "the SSDT could not be made"

echo "Booting x86_64 with controllers only the AML describes (log: $LOG)..."
MEMORY="512M" DISK=$DISK \
QEMU_ARGS="-acpitable file=$LOG.aml -cpu ${TAAJ_CPU:-qemu64},vendor=AuthenticAMD" \
KEYS="see~~:waiting,on,its,line see~~:[i2chid] ~ $(keys 'powerwatch platform') ret ~" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 180 > /dev/null 2> "$LOG.err"

has "$LOG" '^\[selftest\] platform: 23 refusals, each for its reason' "the kernel's self-test of the refusals did not pass"
hasnt "$LOG" '\[selftest\] platform: FAILED' "the kernel's self-test of the refusals failed"
has "$LOG" '^\[platform\] the platform handle handed to init, for power.s asks$' "the kernel did not hand init the platform handle"
# Granted: whole pages, the line with its trigger.
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPF0 \(AMDI0030\): AMD.s GPIO controller at 0xfedc4500 \(0x400 bytes\); GSI 5 \(edge, active high\) - granted by the kernel \(0xfedc4000, 0x1000 bytes\), for its driver$' "GPF0 was not granted"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.I2CF \(AMDI0010\): AMD.s I2C controller, 150 MHz at 0xfedc6000 \(0x1000 bytes\); GSI 3 \(edge, active high\) - granted by the kernel \(0xfedc6000, 0x1000 bytes\), for its driver$' "I2CF was not granted"
# Refused, each for its reason (the kernel says which).
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPF1 .* - the kernel refused it \(AccessDenied\)$' "GPF1, in GPF0's page, was not refused"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPR0 .* - the kernel refused it \(AccessDenied\)$' "GPR0, in RAM, was not refused"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPK0 .* - the kernel refused it \(AccessDenied\)$' "GPK0, on the IO APIC, was not refused"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPH0 .* - the kernel refused it \(AccessDenied\)$' "GPH0, in the PCI hole, was not refused"
has "$LOG" '^\[platform\] ACPI.s granted to power \([0-9]+\): 0xfedc4000-0xfedc4fff, line 5 \(edge, active high\); registers and its line only, no DMA$' "the kernel did not say it granted GPF0"
has "$LOG" '^\[platform\] ACPI.s granted to power \([0-9]+\): 0xfedc6000-0xfedc6fff, line 3 \(edge, active high\); registers and its line only, no DMA$' "the kernel did not say it granted I2CF"
has "$LOG" '^\[platform\] ACPI.s \(0xfedc4000, 0x1000 bytes\) asked by power \([0-9]+\): refused - another platform device.s pages$' "the kernel did not say why GPF1 was refused"
has "$LOG" '^\[platform\] ACPI.s \(0x100000, 0x1000 bytes\) asked by power \([0-9]+\): refused - (the kernel.s own pages|memory the firmware.s map calls usable)$' "the kernel did not say why GPR0 was refused"
has "$LOG" '^\[platform\] ACPI.s \(0xfec00000, 0x1000 bytes\) asked by power \([0-9]+\): refused - an interrupt controller.s frame$' "the kernel did not say why GPK0 was refused"
has "$LOG" '^\[platform\] ACPI.s \(0x90000000, 0x1000 bytes\) asked by power \([0-9]+\): refused - outside the windows this machine.s platform devices are known to be in' "the kernel did not say why GPH0 was refused"
# power sealed the platform handles once it had asked (the third review).
has "$LOG" '^\[platform\] sealed by power \([0-9]+\): 2 platform device\(s\) granted, no new one from now on$' "power did not seal the platform handles"
# gpio: power told it, it mapped the page and set the touchpad's pin.
has "$LOG" '\[power\] platform devices: asked by gpio - 1 told$' "power did not tell gpio of its GPIO controller"
has "$LOG" '\[power\] platform devices: asked by i2chid - 1 told$' "power did not tell i2chid of its I2C controller"
# A program holding power.watch (the shell gives it) is told nothing.
has "$LOG" '^powerwatch: platform devices refused, both closed$' "a program on power.watch was not refused the platform devices, or init left a long message queued"
hasnt "$LOG" 'powerwatch: platform devices GIVEN' "a program on power.watch was given the platform devices"
has "$LOG" '^\[gpio\] \\_SB_\.GPF0: pin 0x9 set \(edge, Both\)$' "gpio did not set the touchpad's pin"
has "$LOG" '^\[gpio\] \\_SB_\.GPF0: 1 pin\(s\) set, waiting on its line$' "gpio did not wait on GPF0's line"
has "$LOG" '^\[platform\] 0xfedc4000: line 5 set up for its driver, off until it waits$' "the kernel did not set up GPF0's line"
# i2chid: the ACPI-only controller taken, its touchpad matched to it.
has "$LOG" '^\[i2chid\] \\_SB_\.I2CF\.TPF0: not started - ' "i2chid did not try the touchpad on the ACPI-only controller"
hasnt "$LOG" '^\[i2chid\] no I2C controller given' "i2chid was not told of the ACPI-only controller"
hasnt "$LOG" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
echo "Booting it again on an Intel PC (log: $LOG.intel)..."
MEMORY="512M" DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.aml -cpu ${TAAJ_CPU:-qemu64},vendor=GenuineIntel" "$HERE/qemu-boot.sh" "$ISO" "$LOG.intel" 180 > /dev/null 2> "$LOG.intel.err"
has "$LOG.intel" '^\[platform\] ACPI.s \(0xfedc4000, 0x1000 bytes\) asked by power \([0-9]+\): refused - outside the windows this machine.s platform devices are known to be in$' "on an Intel PC GPF0 was not refused as outside the windows"
has "$LOG.intel" '^\[platform\] ACPI.s \(0xfedc6000, 0x1000 bytes\) asked by power \([0-9]+\): refused - outside the windows this machine.s platform devices are known to be in$' "on an Intel PC I2CF was not refused as outside the windows"
hasnt "$LOG.intel" '^\[platform\] ACPI.s granted to power' "on an Intel PC a platform device was granted"
hasnt "$LOG.intel" '\[selftest\] platform: FAILED' "the kernel's self-test of the refusals failed on an Intel PC"

echo "platform-test: two controllers only the AML describes granted (whole pages, their lines) and driven by gpio and i2chid; one in a granted page, one in RAM, one on the IO APIC and one outside the PC's place refused, each said; the handles sealed by power; a program on power.watch refused them, a long message before its ask dropped; on an Intel PC none granted, AMD's window not given"
