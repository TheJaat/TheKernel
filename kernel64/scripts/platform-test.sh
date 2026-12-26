#!/bin/sh
# platform-test.sh - platform devices on the PC (TheTaaJ platform-dev-1,
# K220): controllers only the firmware's AML describes, asked of the
# kernel by power through the platform handle (abi::device::PLATFORM),
# granted or refused by the kernel, and driven by gpio and i2chid.
#
#   usage: platform-test.sh ISO DISK LOG TOOL
#
# TOOL is TheTaaJ's tools/fake-ssdt.py. QEMU has none of these
# controllers, so the test gives it an SSDT (`--platform 0x100000000`)
# that describes some on memory it adds that is not RAM: a pc-dimm at
# 4 GiB (no E820 range covers it; nothing else claims it):
#
#   GPF0  AMD's GPIO controller, a page at 4 GiB, edge interrupt 5:
#         granted; gpio maps it and sets the touchpad's pin 0x9
#   I2CF  AMD's I2C controller, the page at 4 GiB + 8 KiB, edge
#         interrupt 3: granted; i2chid takes it from power - and finds
#         no DesignWare controller there (it is plain memory)
#   GPF1  in GPF0's page: refused, granted already
#   GPR0  in RAM (1 MiB): refused, the machine's memory
#   GPK0  on the IO APIC's page: refused, the kernel's own
#
# The kernel's self-test of every refusal runs on this boot too. And
# (the review of platform-dev-1) a program at the shell holding
# power.watch asks for the platform devices (`powerwatch platform`):
# refused - only gpio and i2chid, on their own channels, are told, each
# of its own controllers.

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
python3 -I "$TOOL" "$LOG.aml" --platform 0x100000000 || fail "the SSDT could not be made"

echo "Booting x86_64 with controllers only the AML describes (log: $LOG)..."
MEMORY="512M,slots=2,maxmem=1G" DISK=$DISK \
QEMU_ARGS="-acpitable file=$LOG.aml -object memory-backend-ram,id=pd0,size=2M -device pc-dimm,id=pd0dimm,memdev=pd0,addr=0x100000000" \
KEYS="see~~:waiting,on,its,line see~~:[i2chid] ~ $(keys 'powerwatch platform') ret ~" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 180 > /dev/null 2> "$LOG.err"

has "$LOG" '^\[selftest\] platform: 20 refusals, each for its reason' "the kernel's self-test of the refusals did not pass"
hasnt "$LOG" '\[selftest\] platform: FAILED' "the kernel's self-test of the refusals failed"
has "$LOG" '^\[platform\] the platform handle handed to init, for power.s asks$' "the kernel did not hand init the platform handle"
# Granted: whole pages, the line with its trigger.
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPF0 \(AMDI0030\): AMD.s GPIO controller at 0x100000500 \(0x400 bytes\); GSI 5 \(edge, active high\) - granted by the kernel \(0x100000000, 0x1000 bytes\), for its driver$' "GPF0 was not granted"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.I2CF \(AMDI0010\): AMD.s I2C controller, 150 MHz at 0x100002000 \(0x1000 bytes\); GSI 3 \(edge, active high\) - granted by the kernel \(0x100002000, 0x1000 bytes\), for its driver$' "I2CF was not granted"
# Refused, each for its reason (the kernel says which).
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPF1 .* - the kernel refused it \(AccessDenied\)$' "GPF1, in GPF0's page, was not refused"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPR0 .* - the kernel refused it \(AccessDenied\)$' "GPR0, in RAM, was not refused"
has "$LOG" '\[power\] ACPI-only: \\_SB_\.GPK0 .* - the kernel refused it \(AccessDenied\)$' "GPK0, on the IO APIC, was not refused"
has "$LOG" '^\[platform\] ACPI.s granted to power \([0-9]+\): 0x100000000-0x100000fff, line 5 \(edge, active high\); registers and its line only, no DMA$' "the kernel did not say it granted GPF0"
has "$LOG" '^\[platform\] ACPI.s granted to power \([0-9]+\): 0x100002000-0x100002fff, line 3 \(edge, active high\); registers and its line only, no DMA$' "the kernel did not say it granted I2CF"
has "$LOG" '^\[platform\] ACPI.s \(0x100000000, 0x1000 bytes\) asked by power \([0-9]+\): refused - another platform device.s pages$' "the kernel did not say why GPF1 was refused"
has "$LOG" '^\[platform\] ACPI.s \(0x100000, 0x1000 bytes\) asked by power \([0-9]+\): refused - (the kernel.s own pages|memory the firmware.s map calls usable)$' "the kernel did not say why GPR0 was refused"
has "$LOG" '^\[platform\] ACPI.s \(0xfec00000, 0x1000 bytes\) asked by power \([0-9]+\): refused - an interrupt controller.s frame$' "the kernel did not say why GPK0 was refused"
# gpio: power told it, it mapped the page and set the touchpad's pin.
has "$LOG" '\[power\] platform devices: asked by gpio - 1 told$' "power did not tell gpio of its GPIO controller"
has "$LOG" '\[power\] platform devices: asked by i2chid - 1 told$' "power did not tell i2chid of its I2C controller"
# A program holding power.watch (the shell gives it) is told nothing.
has "$LOG" '^powerwatch: platform devices refused' "a program on power.watch was not refused the platform devices"
hasnt "$LOG" 'powerwatch: platform devices GIVEN' "a program on power.watch was given the platform devices"
has "$LOG" '^\[gpio\] \\_SB_\.GPF0: pin 0x9 set \(edge, Both\)$' "gpio did not set the touchpad's pin"
has "$LOG" '^\[gpio\] \\_SB_\.GPF0: 1 pin\(s\) set, waiting on its line$' "gpio did not wait on GPF0's line"
has "$LOG" '^\[platform\] 0x100000000: line 5 set up for its driver, off until it waits$' "the kernel did not set up GPF0's line"
# i2chid: the ACPI-only controller taken, its touchpad matched to it.
has "$LOG" '^\[i2chid\] \\_SB_\.I2CF\.TPF0: not started - ' "i2chid did not try the touchpad on the ACPI-only controller"
hasnt "$LOG" '^\[i2chid\] no I2C controller given' "i2chid was not told of the ACPI-only controller"
hasnt "$LOG" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
echo "platform-test: two controllers only the AML describes granted (whole pages, their lines) and driven by gpio and i2chid; one in a granted page, one in RAM and one on the IO APIC refused, each said; a program on power.watch refused them"
