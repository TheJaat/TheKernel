#!/bin/sh
# prt-test.sh - K14's swizzle (k14-prt-3): devices behind a PCI-to-PCI
# bridge, with no MSI, given the line the firmware's _PRT names for the
# bridge's pin they become.
#
#   usage: prt-test.sh ISO DISK LOG       (OVMF: the UEFI firmware)
#
# A q35 (OVMF) with a pcie-pci-bridge in slot 8 of bus 0, and behind it
# two functions with neither MSI-X nor MSI:
#
#   slot 1: an e1000 (82540EM), QEMU's network ("-netdev user", its
#           DHCP server): INTA# leaves the bridge as INTB# (+1);
#   slot 2: the system disk, a legacy virtio-blk with no MSI-X
#           (disable-modern, vectors=0): INTA# as INTC# (+2);
#   slot 3: a qemu-xhci with MSI and MSI-X switched off, a USB keyboard
#           on it (usb-pin-1): INTA# as INTD# (+3).
#
# The q35's DSDT has _PRT for bus 0 only, so the pins must be followed
# up through the bridge (the kernel's PIN_AT_ROOT) before power is
# asked. Checked: init's line for each, naming the bridge's slot and
# the rotated pin, and a GSI of the q35's (16-23); each driver says it
# runs on its pin; and each works through it - the machine boots from
# the disk, has an address from DHCP over the card, and the keyboard
# behind the xHCI is handed to usbhid.
set -u
ISO=$1
DISK=$2
LOG=$3
OVMF=${OVMF:?the UEFI firmware}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
echo "Booting a q35 with an e1000, the disk and an xHCI behind a PCI bridge, all without MSI (log: $LOG)..."
DISK="$DISK" DISK_DEVICE="virtio-blk-pci,disable-modern=on,vectors=0,bus=br,addr=0x2" \
    KEYS="see~~:this,machine,is" SMP=2 SLOTS=2 \
    QEMU_ARGS="-machine q35 -bios $OVMF -device pcie-pci-bridge,id=br,bus=pcie.0,addr=0x8 -netdev user,id=n0 -device e1000,netdev=n0,bus=br,addr=0x1 -device qemu-xhci,id=xhci,msi=off,msix=off,bus=br,addr=0x3 -device usb-kbd,bus=xhci.0" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 120 > "$LOG.out" 2>&1
tr -d '\r' < "$LOG" > "$LOG.clean"
has() { grep -aEq "$1" "$LOG.clean" || fail "$2"; }

GSI='(1[6-9]|2[0-3])'
has "^\[init\] [a-z0-9.]+: ([0-9a-f]{2}):01\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTB# of 00:08$" \
    "the card's INTA# was not followed through the bridge (slot 1: INTB# of 00:08) to a q35 GSI"
has "^\[init\] [a-z0-9.]+: ([0-9a-f]{2}):02\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTC# of 00:08$" \
    "the disk's INTA# was not followed through the bridge (slot 2: INTC# of 00:08) to a q35 GSI"
has '^\[e1000\] [0-9a-f]{2}:01\.0 8086:100e: registers .*, its pin, wired$' "e1000 did not take its pin"
has "^\[blk\] .*its pin's interrupts \(wired\)" "blk did not take its pin"
has "^\[init\] usb: ([0-9a-f]{2}):03\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTD# of 00:08$" \
    "the xHCI's INTA# was not followed through the bridge (slot 3: INTD# of 00:08) to a q35 GSI"
has "^\[usb\] xHCI .* controller at [0-9a-f]{2}:03\.0: .*its pin's interrupts \(wired\)$" "usb did not take its pin"
has '^\[usbhid\] port [0-9.]+: keys from 0627:0001$' "the keyboard behind the xHCI on its pin was not handed to usbhid"
has '^\[net\] this machine is [0-9.]+/[0-9]+ on card ' "no address from DHCP over the card's wired pin"
grep -aiE 'panic|page fault in kernel|CPU EXCEPTION' "$LOG.clean" && fail "the kernel failed"
grep -aE '^\[init\] (card|blk|disk)[a-z0-9.]* .*giving up' "$LOG.clean" && fail "init gave the card's or the disk's driver up"
grep -aE '^\[init\] usb .*giving up' "$LOG.clean" && fail "init gave usb up"
echo "prt-test: the card and the disk behind a PCI bridge and the xHCI got their pins' lines through the swizzle (INTB#, INTC#, INTD# of 00:08), and all three work on them"
