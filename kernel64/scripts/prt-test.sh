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
#
# Then a second boot (blk-pin-1): the system disk a modern-only
# virtio-blk (disable-legacy, vectors=0) in slot 3 behind the bridge:
# INTA# as INTD# (+3). Its interrupt status byte is a structure of its
# own, found through its capability; blk must read it there to let the
# pin down, or the machine would hang on its first interrupt.
# In the same machine (gpu-pin-2) the only screen is a virtio GPU without
# MSI-X in slot 4 (INTA# as INTA#, +4: a whole turn) - "-vga none", so
# OVMF's GOP is blit-only, the loader finds no framebuffer and init
# starts the GPU's driver, before power: polled at first. init tells the
# kernel the GPU's route once power answers, and the driver takes its
# pin then; a line typed is drawn and flushed on it.
# And (nic-pin-1) the only network card is a modern-only virtio-net
# without MSI-X in slot 5 (INTA# as INTB#, +5): nic reads its ISR
# structure, as blk does, and the machine gets its address from DHCP
# through it.
set -u
ISO=$1
DISK=$2
LOG=$3
OVMF=${OVMF:?the UEFI firmware}
HERE=$(cd "$(dirname "$0")" && pwd)

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
# The bridge goes before the disk behind it: QEMU makes its devices in the
# order given, and qemu-boot.sh puts the disk's before QEMU_ARGS ("Bus 'br'
# not found", night-b19: no boot had been tried).
BRIDGE="pcie-pci-bridge,id=br,bus=pcie.0,addr=0x8"
echo "Booting a q35 with an e1000, the disk and an xHCI behind a PCI bridge, all without MSI (log: $LOG)..."
DISK="$DISK" DISK_DEVICE="$BRIDGE -device virtio-blk-pci,disable-modern=on,vectors=0,bus=br,addr=0x2" \
    KEYS="see~~:this,machine,is" SMP=2 SLOTS=2 \
    QEMU_ARGS="-machine q35 -bios $OVMF -netdev user,id=n0 -device e1000,netdev=n0,bus=br,addr=0x1 -device qemu-xhci,id=xhci,msi=off,msix=off,bus=br,addr=0x3 -device usb-kbd,bus=xhci.0" \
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
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$LOG.clean" && fail "the kernel failed"
grep -aE '^\[init\] (card|blk|disk)[a-z0-9.]* .*giving up' "$LOG.clean" && fail "init gave the card's or the disk's driver up"
grep -aE '^\[init\] usb .*giving up' "$LOG.clean" && fail "init gave usb up"

MODERN="$LOG.modern"
echo "Booting a q35 with a modern-only virtio disk, a virtio GPU and a modern-only virtio card, all without MSI-X, behind a PCI bridge (log: $MODERN)..."
DISK="$DISK" DISK_DEVICE="$BRIDGE -device virtio-blk-pci,disable-legacy=on,disable-modern=off,vectors=0,bus=br,addr=0x3" \
    KEYS="see~~:[gpu],on,its,pin,now $(keys 'echo pin') ret ~ see:[gpu],a,flush,on,its,pin,shown" SMP=2 SLOTS=2 \
    QEMU_ARGS="-machine q35 -bios $OVMF -vga none -device virtio-gpu-pci,vectors=0,bus=br,addr=0x4 -netdev user,id=n0 -device virtio-net-pci,disable-legacy=on,disable-modern=off,vectors=0,netdev=n0,bus=br,addr=0x5" \
    "$HERE/qemu-boot.sh" "$ISO" "$MODERN" 120 > "$MODERN.out" 2>&1
tr -d '\r' < "$MODERN" > "$MODERN.clean"
LOG=$MODERN
has() { grep -aEq "$1" "$MODERN.clean" || fail "$2"; }
has "^\[init\] [a-z0-9.]+: ([0-9a-f]{2}):03\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTD# of 00:08$" \
    "the modern disk's INTA# was not followed through the bridge (slot 3: INTD# of 00:08) to a q35 GSI"
has '^\[blk\] virtio disk at [0-9a-f]{2}:03\.0, the modern interface: .*its pin.s interrupts \(wired\)' \
    "blk did not take the modern disk's pin (look for '[blk] not on its pin:' - why its ISR could not be read)"
has '^\[shell\] ready' "the shell did not start from the modern disk on its pin"
# The GPU (gpu-pin-2): started polled, routed later, then on its pin.
has '^\[gpu\] virtio GPU at [0-9a-f]{2}:04\.0: .*, polled$' "the GPU's driver did not start polled (before power routed its pin)"
has "^\[init\] gpu: ([0-9a-f]{2}):04\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTA# of 00:08$" \
    "init did not route the GPU's pin (slot 4: INTA# of 00:08) once power answered"
has '^\[gpu\] on its pin now' "the GPU's driver did not take its pin once routed (look for 'its pin was not routed within')"
has '^\[gpu\] a flush on its pin shown' "no flush was shown on the GPU's pin"
has '^\[shell\] ran "echo pin"' "the shell did not run a line typed on the GPU's screen"
# The modern network card (nic-pin-1): routed through the bridge, on its
# pin, and working - DHCP's answers arrive by its interrupts.
has "^\[init\] [a-z0-9.]+: ([0-9a-f]{2}):05\.0 has no MSI: INTA# arrives at GSI $GSI, through 1 bridge as INTB# of 00:08$" \
    "the modern card's INTA# was not followed through the bridge (slot 5: INTB# of 00:08) to a q35 GSI"
has '^\[nic\] virtio network card at [0-9a-f]{2}:05\.0, the modern interface: .*its pin.s interrupts \(wired\)$' \
    "nic did not take the modern card's pin (look for '[nic] not on its pin:' - why its ISR could not be read)"
has '^\[net\] this machine is [0-9.]+/[0-9]+ on card ' "no address from DHCP over the modern card's pin"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$MODERN.clean" && fail "the kernel failed"
grep -aE '^\[init\] (card|blk|disk)[a-z0-9.]* .*giving up' "$MODERN.clean" && fail "init gave the modern card's or disk's driver up"

echo "prt-test: the card, the disk and the xHCI behind a PCI bridge got their pins' lines through the swizzle (INTB#, INTC#, INTD# of 00:08), and all three work on them; a modern disk too, its pin let down through its ISR structure (INTD#), the GPU moved to its pin once routed (INTA#), and a modern network card on its pin got an address (INTB#)"
