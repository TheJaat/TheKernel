#!/bin/sh
# aarch64-iommu-test.sh - AArch64's IOMMU (K27): QEMU's `virt` with an
# SMMUv3 (`iommu=smmuv3`) in front of its PCI Express bus, the system
# disk on an NVMe controller there - its DMA, and its clients' memory
# lent to it (K80), through the SMMU - and QEMU's teaching device `edu`
# on the same bus, whose driver (`user/src/bin/edu.rs`) checks what a
# device may and may not reach, as `iommu-test.sh` does on the PC:
#
#   - its own DMA memory (mapped one to one): a pattern to the device
#     and back;
#   - a page of the program's mapped for it (DMA_MAP), read and written;
#   - after the mapping closed, its write there refused: the kernel says
#     "[iommu] refused", from the SMMU's event queue;
#   - a page mapped read-only: read, and its write there refused.
#
# Two machines, booted at once: one with GICv2's v2m frame, one with
# GICv3's ITS - the doorbell a device's MSI writes to is mapped in each
# domain, and it is not the same page; NVMe's MSI-X interrupts arriving
# shows it was.
#
#   usage: aarch64-iommu-test.sh IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk-from, AArch64's programs).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.v2m, $LOG.its)"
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

typed="$(step check 'disk check')"
typed="$typed $(step files 'cat welcome' 'wc long' 'cp long copy' 'wc copy')"
typed="$typed $(keys 'echo == end ==') ret ~"

echo "Booting AArch64 twice with an SMMUv3, the disk on NVMe and QEMU's edu device: GICv2 (v2m) and GICv3 (ITS) (logs: $LOG.v2m, $LOG.its)..."
boot() { # boot NAME MACHINE
    cp "$DISK" "$DISK.$1" || fail "cannot copy the disk"
    # edu's DMA reaches 32 bits of address (its default is 28).
    KEYS="$typed" MACHINE="$2,iommu=smmuv3" SLOTS=2 \
        QEMU_ARGS="-drive file=$DISK.$1,format=raw,if=none,id=n0 -device nvme,serial=taaj,drive=n0 -device edu,dma_mask=0xffffffff" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.$1" 90 > /dev/null 2>&1
}
boot v2m "" &
V2M=$!
boot its ",gic-version=3" &
ITS=$!
wait $V2M
wait $ITS

for machine in v2m its; do
    TEXT=$LOG.$machine.text
    tr -d '\r' < "$LOG.$machine" > "$TEXT"
    part() { # the lines after "== NAME ==", to the next mark
        awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$TEXT"
    }
    logged() { # logged PATTERN WHY
        grep -aEq "$1" "$TEXT" || fail "$machine: $2"
    }
    grep -aq '^== end ==$' "$TEXT" || fail "$machine: the steps did not all run"
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$TEXT" && fail "$machine: the kernel stopped"
    grep -aEq '\[init\] nvme ended|has not answered for' "$TEXT" && fail "$machine: the disk's driver ended or stopped answering"
    logged '^\[iommu\] SMMUv3 at 0x9050000: stage-1 tables, 4 KiB pages, [0-9]+-bit stream IDs$' "the kernel did not find the SMMUv3 in the device tree"
    logged '^\[iommu\] translation on: each device reaches only the memory given to it$' "translation was not switched on"
    # GICv2m cannot tell devices' messages apart; the kernel says so.
    if [ $machine = v2m ]; then
        logged '^\[iommu\] MSIs through GICv2m: a device can raise any of the frame.s interrupts' "the kernel did not say v2m's interrupts are not isolated"
    else
        grep -aq '^\[iommu\] MSIs through GICv2m' "$TEXT" && fail "$machine: the v2m line on a machine with an ITS"
    fi
    grep -aq '^\[iommu\] the SMMU reports an error of its own' "$TEXT" && fail "$machine: the SMMU reported a global error"
    logged '^\[nvme\] NVMe 1\.4 controller at .*MSI-X interrupts$' "nvme did not start with MSI-X, through the SMMU (its doorbell mapping)"
    part check | grep -aEq '^disk check: all [0-9]+ checks passed$' || fail "$machine: disk check failed through the SMMU"
    part files | grep -aEq '^Hello from the host$' || fail "$machine: a file could not be read through the SMMU"
    part files | grep -aEq '^long: 300 lines, 1200 words, 4692 bytes$' || fail "$machine: a long file could not be read through the SMMU"
    part files | grep -aEq '^copy: 300 lines, 1200 words, 4692 bytes$' || fail "$machine: a file written through the SMMU did not read back"
    logged '^\[nvme\] clients. memory mapped for the controller \(IOMMU\): reads and writes with no copy$' "nvme did not use its clients' memory (K80)"
    logged '\[edu\] its own DMA memory: a pattern to the device and back$' "edu's own DMA memory did not work through the SMMU"
    logged '\[edu\] a page of its own mapped for the device at 0x[0-9a-f]+$' "edu's page was not mapped for the device (K80)"
    logged '\[edu\] the device read the program.s page and wrote into it$' "the device did not reach the program's page"
    logged '\[edu\] after the mapping closed, the device.s write did not land$' "the device wrote a page no longer mapped for it"
    logged '\[edu\] a page mapped for the device to read only, at 0x[0-9a-f]+: read$' "the device could not read a page mapped read-only"
    logged '\[edu\] the device.s write to its read-only page did not land$' "the device wrote a page mapped for it to read only"
    logged '\[edu\] all passed$' "edu's checks did not all pass"
    grep -aE '\[edu\] FAILED' "$TEXT" && fail "$machine: edu failed"
    edu=$(sed -n 's/^\[pci\] \([0-9a-f:.]*\) 1234:11e8 .*/\1/p' "$TEXT" | head -1)
    [ -n "$edu" ] || fail "$machine: the edu device was not found on the bus"
    # The two refusals, from the SMMU's event queue: a translation fault
    # where the closed mapping was, a permission fault on the read-only
    # page - and no other device's DMA refused.
    at=$(sed -n 's/.*\[edu\] a page of its own mapped for the device at \(0x[0-9a-f]*\)$/\1/p' "$TEXT" | head -1)
    logged "\\[iommu\\] refused: $edu writing $at - nothing mapped there" "the SMMU did not say it refused edu's write to $at"
    read_only=$(sed -n 's/.*\[edu\] a page mapped for the device to read only, at \(0x[0-9a-f]*\): read$/\1/p' "$TEXT" | head -1)
    logged "\\[iommu\\] refused: $edu writing $read_only - not allowed there" "the SMMU did not say it refused edu's write to its read-only page at $read_only"
    [ "$(grep -ac '\[iommu\] refused' "$TEXT")" = 2 ] || fail "$machine: DMA other than edu's two refused writes was refused"
done
echo "AArch64's SMMUv3 confined each device, with GICv2's v2m and GICv3's ITS: NVMe's disk and its MSI-X worked through it, edu reached its own memory and a page mapped for it, and its writes after the mapping closed and to a read-only page were refused and said"
