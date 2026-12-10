#!/bin/sh
# iommu-test.sh - the IOMMU (K27) and DMA into a program's own memory
# (K80): a q35 (UEFI) with QEMU's Intel VT-d (`-device intel-iommu`),
# its system disk on an NVMe controller - whose DMA now goes through the
# IOMMU, four queues of it - and QEMU's teaching device `edu`, whose
# driver (`user/src/bin/edu.rs`) checks:
#
#   - that a device reaches its own DMA memory (init's, mapped one to
#     one): a pattern copied to the device and back;
#   - that it reaches a page of the program's, mapped for it (DMA_MAP),
#     reading and writing it;
#   - and that once the mapping's handle is closed, the device's write
#     there is refused: the kernel says so ("[iommu] refused"), and the
#     page is untouched.
#
# And the disk works through the IOMMU as anywhere: `disk check`, files
# read and written. No other DMA may be refused.
#
#   usage: iommu-test.sh IMAGE DISK LOG
#
# With DISK_ON=ahci in the environment, the system disk is on the q35's
# own AHCI controller instead of NVMe (K80: AHCI's reads and writes in
# the clients' memory, through the IOMMU). With DISK_ON=blk, on a
# modern virtio-blk with iommu_platform=on: a virtio device's DMA goes
# through the IOMMU only when VIRTIO_F_ACCESS_PLATFORM is agreed, and
# blk maps clients' memory only then.
#
# DISK is a test disk (make-test-disk); OVMF, in the environment, the
# UEFI firmware.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}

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
cp "$DISK" "$DISK.iommu" || fail "cannot copy the disk"

run="$(step check 'disk check')"
run="$run $(step files 'cat welcome' 'wc long' 'cp long copy' 'wc copy')"
run="$run $(keys 'echo == end ==') ret ~"

# The IOMMU first: QEMU wants it made before the devices it translates.
# Interrupt remapping on (K27): every MSI - NVMe's MSI-X, one per queue
# and CPU - goes through an entry of the unit's table. eim=off: xAPIC
# ids, all the kernel uses. kernel-irqchip=split: QEMU's remapping under
# KVM needs the I/O APIC emulated by QEMU (TCG ignores it). edu's DMA
# reaches 32 bits of address (its default is 28).
ARGS="-machine q35,kernel-irqchip=split -bios $OVMF -device intel-iommu,intremap=on,eim=off"
DISK_ON=${DISK_ON:-nvme}
echo "Booting x86_64 on a q35 with an IOMMU, the disk on $DISK_ON and QEMU's edu device (log: $LOG)..."
case $DISK_ON in
    nvme) ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device nvme,serial=taaj0003,drive=n0" ;;
    # The q35's own controller (00:1f.2), its fourth port.
    ahci) ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=d0 -device ide-hd,drive=d0,bus=ide.3" ;;
    blk) ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=v0 -device virtio-blk-pci,drive=v0,disable-legacy=on,iommu_platform=on" ;;
    *) fail "DISK_ON is nvme, ahci or blk, not $DISK_ON" ;;
esac
ARGS="$ARGS -device edu,dma_mask=0xffffffff"
KEYS="$run" QEMU_ARGS="$ARGS" SMP=2 SLOTS=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
TEXT=$LOG.text
part() { # the lines after "== NAME ==", to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$TEXT"
}
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$TEXT" || fail "$2"
}

grep -aq '^== end ==$' "$TEXT" || fail "the steps did not all run"
# edu's lines and the kernel's are not looked for at a line's start:
# the shell's echo of a key typed just then may come first on the line.
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$TEXT" && fail "the kernel stopped"
# QEMU 10's unit walks 4 levels (48-bit addresses), 8.2's 3 (39-bit).
logged '^\[iommu\] VT-d [0-9]+\.[0-9]+ at 0xfed90000: [34]-level tables, [0-9]+ domains$' "the kernel did not find the VT-d unit"
logged '^\[iommu\] translation on: each device reaches only the memory given to it$' "translation was not switched on"
logged '^\[iommu\] interrupt remapping on: each device raises only its own interrupts \([1-9][0-9]* I/O APIC input\(s\) remapped\)$' "interrupt remapping was not switched on"
if [ "$DISK_ON" = blk ]; then
    logged '^\[blk\] the device.s DMA goes through the IOMMU \(ACCESS_PLATFORM\): clients. memory may be mapped for it$' "blk did not agree ACCESS_PLATFORM with an iommu_platform=on device"
fi
if [ "$DISK_ON" = nvme ]; then
    logged '^\[nvme\] NVMe 1\.4 controller at .* in 4 queue\(s\), MSI-X interrupts$' "nvme did not start, through the IOMMU"
fi
part check | grep -aEq '^disk check: all 10 checks passed$' || fail "disk check failed through the IOMMU"
part files | grep -aEq '^long: 300 lines, 1200 words, 4692 bytes$' || fail "a file could not be read through the IOMMU"
part files | grep -aEq '^copy: 300 lines, 1200 words, 4692 bytes$' || fail "a file written through the IOMMU did not read back"
# K80: NVMe's reads go straight into the client's memory, mapped for
# the controller through the IOMMU - disk check's READ_MANYs above.
device=controller
[ "$DISK_ON" = blk ] && device=device
logged "^\\[$DISK_ON\\] clients. memory mapped for the $device \\(IOMMU\\): reads and writes with no copy\$" "$DISK_ON did not use its clients' memory (K80)"
logged '\[edu\] its own DMA memory: a pattern to the device and back$' "edu's own DMA memory did not work through the IOMMU"
logged '\[edu\] a page of its own mapped for the device at 0x[0-9a-f]+$' "edu's page was not mapped for the device (K80)"
logged '\[edu\] the device read the program.s page and wrote into it$' "the device did not reach the program's page"
logged '\[edu\] after the mapping closed, the device.s write did not land$' "the device wrote a page no longer mapped for it"
logged '\[edu\] a page mapped for the device to read only, at 0x[0-9a-f]+: read$' "the device could not read a page mapped read-only (K80)"
logged '\[edu\] the device.s write to its read-only page did not land$' "the device wrote a page mapped for it to read only"
logged '\[edu\] all passed$' "edu's checks did not all pass"
grep -aE '\[edu\] FAILED' "$TEXT" && fail "edu failed"
# Two refusals: edu's write after its mapping closed, at the address
# the page had, and (below) its write to a read-only page - nobody
# else's DMA was refused.
at=$(sed -n 's/.*\[edu\] a page of its own mapped for the device at \(0x[0-9a-f]*\)$/\1/p' "$TEXT" | head -1)
edu=$(sed -n 's/^\[pci\] \([0-9a-f:.]*\) 1234:11e8 .*/\1/p' "$TEXT" | head -1)
[ -n "$edu" ] || fail "the edu device was not found on the bus"
# (A fault names the page: the mapping's start, where edu wrote +0x200.)
refused=$at
logged "\\[iommu\\] refused: $edu writing $refused - " "the IOMMU did not say it refused edu's write to $refused"
# And the second (K80's read-only mapping): edu's write to the page it
# may only read, at that page's address - refused and reported.
read_only=$(sed -n 's/.*\[edu\] a page mapped for the device to read only, at \(0x[0-9a-f]*\): read$/\1/p' "$TEXT" | head -1)
[ -n "$read_only" ] || fail "edu did not say where its read-only page is"
logged "\\[iommu\\] refused: $edu writing $read_only - " "the IOMMU did not say it refused edu's write to its read-only page at $read_only"
[ "$(grep -ac '\[iommu\] refused' "$TEXT")" = 2 ] || fail "DMA other than edu's two refused writes was refused"
echo "the IOMMU confined each device: NVMe's disk worked through it, edu reached its own memory and a page mapped for it, its write after the mapping closed was refused, and so was its write to a page mapped read-only"
