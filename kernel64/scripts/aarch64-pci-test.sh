#!/bin/sh
# aarch64-pci-test.sh - PCI Express on AArch64 (K167): QEMU's `virt`
# machine with the system's disk on a PCI controller instead of a
# virtio-mmio one, started without firmware, so that the kernel gives
# every BAR its place in the bridge's windows itself, and the drivers'
# interrupts are messages through the GIC's v2m frame. Three machines,
# booted at once:
#
#   ahci    the disk on an AHCI controller, port 0 - behind a PCI
#           Express root port (K207: a bridge the kernel numbers)
#   nvme    the disk on an NVMe controller - behind a switch, behind a
#           root port: three bridges, one inside another
#   usb     the disk a USB stick on an xHCI controller, on the first bus
#   legacy  the disk a legacy-only virtio disk behind a root port: its
#           registers are I/O ports (K207) - in the bridges' I/O windows,
#           reached by the driver as memory, a page of its own mapped
#
# On each: the kernel's bus and the driver's registers and interrupt,
# the disk's size, `disk check`, files read and written, a program
# loaded from it; then the host reads back what was written. (The
# e1000 network card is `aarch64-e1000-test`: net-test.sh with NIC.)
#
# NONCOHERENT=1 (K206): the same three, on a tree whose PCI bridge is
# not "dma-coherent" - devices that do not see the CPUs' caches, as on
# many ARM boards. The kernel then maps each driver's DMA memory
# uncached; every check below must pass the same. (QEMU's devices see
# the caches whatever the tree says: this shows the drivers work on
# uncached memory, not that a stale cache would have broken them.)
#
# SMMU=1 (K221): the same four behind QEMU virt's SMMUv3 (`iommu=smmuv3`):
# each controller's DMA and its messages translated through the SMMU,
# each device in a domain of its own; the queued disk drivers (ahci,
# nvme, blk) giving their controllers the clients' memory itself (K80);
# and no refusal but one: QEMU's edu device, on the AHCI machine, whose
# driver (`user/src/bin/edu.rs`, among AArch64's programs since
# `iommu-4`) checks its own DMA memory and a page mapped for it, then
# writes there after the mapping closed - the SMMU refuses that write
# and the kernel says so, from the event queue (at CPU 0's next tick).
# And a virtio GPU on the NVMe machine (k221-rest-1), its DMA translated
# too: its screens must be in its domain, or every read of them is
# refused; and a virtio console on PCI beside it (k221-rest-2), which
# logd hands the log to. With GICv2's v2m frame the kernel also says that a device's messages
# are not isolated (any of the frame's interrupts); with an ITS it does
# not.
#
# GIC=3 (K207): the same three on a GICv3 machine, which has no v2m
# frame but an ITS: each driver's messages become LPIs, and the ITS
# tells the devices apart by their requester IDs - each behind its own
# bridge here, on buses 1 and 3, and the USB controller on bus 0.
#
#   usage: aarch64-pci-test.sh IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk-from, AArch64's programs).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (logs: $LOG.ahci, $LOG.nvme, $LOG.usb, $LOG.legacy)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}

[ -f "$DISK" ] && [ -f "$DISK.long" ] || fail "no test disk at $DISK"
# The size the drivers must report, worked out from the image (night-b3):
# not written here as 24576 sectors, since make-test-disk's size
# (TEST_DISK_BLOCKS) grows with the programs - it went from 12 to 16 MiB
# when night-b3's branches (sh-1, git-1, ninja-1: more of libc in each C
# program, about 50 KiB a tool) left a new disk 35 blocks free.
SECTORS=$(( $(stat -c %s "$DISK") / 512 ))
KIB=$(( SECTORS / 2 ))
MIB=$(( KIB / 1024 ))

GIC_MACHINE=
MESSAGES='^\[irq\] v2m frame at 0x8020000: device messages raise interrupts [0-9]+ to [0-9]+$'
MESSAGES_WHY='the v2m frame was not set up'
if [ "${GIC:-2}" = 3 ]; then
    GIC_MACHINE=,gic-version=3
    MESSAGES='^\[irq\] ITS at 0x8080000: device messages raise LPIs 8192 to 16383$'
    MESSAGES_WHY='the ITS was not set up'
fi
TREE=
BRIDGE='device memory coherent with the caches'
HOW=
if [ "${NONCOHERENT:-0}" = 1 ]; then
    # QEMU writes out the tree it would make, for aarch64-boot.sh's
    # machine; the copy without the bridge's "dma-coherent" is passed on
    # - and without the root's: the kernel takes a bus's word for its
    # children (dt-coherent-1), and QEMU writes it on the root as well.
    # One for each number of CPUs booted (`boot`): the kernel starts the
    # CPUs its tree names, and NVMe's boot has 4 (night-b19: with the one
    # tree of 1 CPU, every one of its interrupts was CPU 0's).
    for cpus in 1 4; do
        qemu-system-aarch64 -M "virt$GIC_MACHINE" -smp $cpus -cpu cortex-a72 -m 512M -display none -machine dumpdtb="$LOG.virt-$cpus.dtb" 2>/dev/null \
            || fail "QEMU did not write out its device tree"
        python3 -I "$HERE/dtb-without.py" "$LOG.virt-$cpus.dtb" "$LOG.noncoherent-$cpus.dtb" pcie@10000000 dma-coherent / dma-coherent \
            || fail "the tree without the bridge's dma-coherent could not be made"
    done
    TREE="-dtb $LOG.noncoherent-"
    BRIDGE='devices do NOT see the caches: their DMA memory uncached'
    HOW=", on a bridge whose devices do not see the caches (their DMA memory uncached)"
fi

SMMU_MACHINE=
EDU=
GPU=
if [ "${SMMU:-0}" = 1 ]; then
    SMMU_MACHINE=,iommu=smmuv3
    # edu's DMA reaches 32 bits of address (its default is 28).
    EDU="-device edu,dma_mask=0xffffffff"
    # A virtio GPU on the NVMe machine (k221-rest-1): its DMA through
    # the SMMU (iommu_platform=on, ACCESS_PLATFORM accepted), its screens
    # (DMA_PIECES) mapped for it - before k221-rest-1, on the PC only, so
    # the SMMU refused the GPU's every read of its screen.
    GPU="-device virtio-gpu-pci,disable-legacy=on,iommu_platform=on"
    # And a virtio console on PCI beside it (k221-rest-2), its DMA
    # through the SMMU too: logd hands it the log, which it writes into
    # the machine's log as aarch64-boot.sh's (TAAJ_VCONSOLE=1) does.
    GPU="$GPU -chardev file,id=vcon,path=$LOG.nvme,append=on -device virtio-serial-pci,id=vserial,disable-legacy=on,iommu_platform=on -device virtconsole,chardev=vcon,bus=vserial.0,id=vconsole0"
    HOW="$HOW, behind an SMMUv3 (each device's DMA translated)"
fi

typed="$(step info 'disk')"
typed="$typed $(step check 'disk check')"
typed="$typed $(step files 'cat welcome' 'wc long')"
typed="$typed $(step write 'write saved kept' 'cat saved')"
typed="$typed $(keys 'echo == end ==') ret ~"

[ "${GIC:-2}" = 3 ] && HOW="$HOW, on a GICv3 (messages through its ITS, as LPIs)"
echo "Booting AArch64 four times with the disk on PCI: AHCI, NVMe, a USB stick on xHCI and a legacy virtio disk$HOW (logs: $LOG.ahci, $LOG.nvme, $LOG.usb, $LOG.legacy)..."
boot() { # boot NAME QEMU_ARGS [CPUS]
    cp "$DISK" "$DISK.$1" || fail "cannot copy the disk"
    tree="${TREE:+$TREE${3:-1}.dtb}"
    SLOTS="${3:-1}" KEYS="$typed" MACHINE="$GIC_MACHINE$SMMU_MACHINE" QEMU_ARGS="-smp ${3:-1} $2 $tree" "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.$1" 90 > /dev/null 2>&1
}
boot ahci "-device pcie-root-port,id=rp0,chassis=1 -device ahci,id=sata,bus=rp0 -drive file=$DISK.ahci,format=raw,if=none,id=d0 -device ide-hd,drive=d0,bus=sata.0 $EDU" &
AHCI=$!
boot nvme "-device pcie-root-port,id=rp0,chassis=1 -device x3130-upstream,id=up,bus=rp0 -device xio3130-downstream,id=down,bus=up,chassis=2 -drive file=$DISK.nvme,format=raw,if=none,id=d0 -device nvme,serial=taaj,drive=d0,bus=down $GPU" 4 &
NVME=$!
boot usb "-device qemu-xhci,id=xhci -drive file=$DISK.usb,format=raw,if=none,id=d0 -device usb-storage,bus=xhci.0,drive=d0" &
USB=$!
# Legacy only: on a PCI Express port QEMU makes a virtio device modern
# only, unless told.
boot legacy "-device pcie-root-port,id=rp0,chassis=1 -drive file=$DISK.legacy,format=raw,if=none,id=d0 -device virtio-blk-pci,disable-modern=on,disable-legacy=off,drive=d0,bus=rp0" &
LEGACY=$!
wait $AHCI
wait $NVME
wait $USB
wait $LEGACY

part() { # part MACHINE NAME: the lines after "== NAME ==", to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    tr -d '\r' < "$LOG.$1" | awk -v start="== $2 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on'
}
has() { # has MACHINE NAME PATTERN WHY
    part "$1" "$2" | grep -aEq "$3" || fail "$1: $4"
}
logged() { # logged MACHINE PATTERN WHY: anywhere in the log
    tr -d '\r' < "$LOG.$1" | grep -aEq "$2" || fail "$1: $3"
}

for machine in ahci nvme usb legacy; do
    # The driver: named as the machine, but the legacy virtio disk's,
    # which is blk.
    driver=$machine
    [ $machine = legacy ] && driver=blk
    text=$(tr -d '\r' < "$LOG.$machine")
    printf '%s\n' "$text" | grep -aq '^== end ==$' || fail "$machine: the steps did not all run"
    printf '%s\n' "$text" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "$machine: the kernel stopped"
    printf '%s\n' "$text" | grep -aEq "\[init\] $driver ended|has not answered for" && fail "$machine: the driver ended or stopped answering"
    # The kernel's part: the bus from the device tree, the v2m frame.
    # And the bridges in front of the disk's controller (K207): numbered,
    # and the BARs behind them placed in their windows.
    case $machine in
        ahci) bridges='; 1 bridge numbered, buses 0 to 1, [1-9][0-9]* BARs? behind them placed' ;;
        nvme) bridges='; 3 bridges numbered, buses 0 to 3, [1-9][0-9]* BARs? behind them placed' ;;
        legacy) bridges='; 1 bridge numbered, buses 0 to 1, [2-9][0-9]* BARs? behind them placed' ;;
        *) bridges= ;;
    esac
    logged $machine "^\\[pci\\] PCI Express: configuration space at 0x4010000000, bus 0$bridges; $BRIDGE\$" \
        "the kernel did not find the PCI Express bus in the device tree (or not as the tree says: bridges '$bridges', $BRIDGE)"
    if [ -n "$TREE" ]; then
        logged $machine '^\[dma\] [0-9]+ pages at 0x[0-9a-f]+ for a device that does not see the caches: mapped uncached \(K206\)$' \
            "the driver's DMA memory was not mapped uncached"
    else
        tr -d '\r' < "$LOG.$machine" | grep -aq '^\[dma\] ' && fail "$machine: DMA memory mapped uncached on a bridge that sees the caches"
    fi
    logged $machine "$MESSAGES" "$MESSAGES_WHY"
    # Every message given a way to arrive: none refused by the ITS.
    tr -d '\r' < "$LOG.$machine" | grep -aq '^\[irq\] ITS: no message' && fail "$machine: the ITS refused a device's message"
    logged $machine '^\[pci\] [0-9]+ of [0-9]+ functions handed to init' "the bus's functions were not handed to init"
    # Not anchored either, as fs's line below: the shell's echo of a key
    # typed early may come first on the line (round 4's full test: "ec"
    # before "[init] started: registry usb ...", and usb counted unstarted).
    logged $machine "\\[init\\] started: .* $driver " "init did not start $driver"
    # Not at the start of a line: the shell may echo the first key typed
    # just before it, on the same line.
    logged $machine '\[fs\] ready: TaajFS on the disk' "fs did not find TaajFS on the disk"
    has $machine info '^disk: '"$SECTORS"' sectors of 512 bytes \('"$KIB"' KiB\)$' "the disk's size is wrong"
    has $machine check '^disk check: all [0-9]+ checks passed$' "disk check failed"
    has $machine files '^Hello from the host$' "a file on the disk could not be read"
    has $machine files '^long: 300 lines, 1200 words, 4692 bytes$' "wc did not count the long file, read in many sectors at once"
    has $machine files '\[init\] started wc for the shell, from a file' "wc was not loaded from the disk"
    has $machine write '^kept$' "a file written could not be read back"
    if [ -n "$SMMU_MACHINE" ]; then
        logged $machine '^\[iommu\] SMMUv3 at 0x9050000: 4-level tables, [0-9]+ domains, 15-bit stream IDs$' "the kernel did not find the SMMU"
        logged $machine '^\[iommu\] translation on: each device reaches only the memory given to it$' "the SMMU's translation was not switched on"
        # ahci and nvme mapped the clients' memory; the USB stick's
        # driver copies (it is not a block_service queue), and so does
        # blk for a legacy virtio disk, which ignores the IOMMU.
        [ $machine = usb ] || [ $machine = legacy ] || logged $machine '\[block\] clients. memory mapped for the device through the IOMMU \(K80\): no copies$' \
            "$driver copied the clients' memory instead of mapping it for its controller"
        # GICv2m cannot tell devices' messages apart; the kernel says so.
        if [ "${GIC:-2}" = 3 ]; then
            tr -d '\r' < "$LOG.$machine" | grep -aq '^\[iommu\] MSIs through GICv2m' && fail "$machine: the v2m line on a machine with an ITS"
        else
            logged $machine '^\[iommu\] MSIs through GICv2m: a device can raise any of the frame.s interrupts' "the kernel did not say v2m's messages are not isolated"
        fi
        if [ $machine = nvme ]; then
            logged $machine '\[gpu\] virtio GPU at [0-9a-f:.]+: ' "the virtio GPU (iommu_platform=on) did not start behind the SMMU"
            tr -d '\r' < "$LOG.$machine" | grep -aq '\[gpu\] the device will show nothing more' && fail "$machine: the GPU stopped: it found an error in a command"
            # The virtio console behind the SMMU (k221-rest-2): started,
            # given the log by logd, and kept it.
            logged $machine '\[vconsole\] ready: ' "vconsole (iommu_platform=on) did not start behind the SMMU"
            logged $machine '\[logd\] the console is the virtio console.s from here' "logd did not hand the log to the virtio console behind the SMMU"
            tr -d '\r' < "$LOG.$machine" | grep -aEq '\[vconsole\] the device would not start|\[logd\] the virtio console is gone|\[logd\] the kernel took the console back' && fail "$machine: the virtio console stopped behind the SMMU"
        fi
        tr -d '\r' < "$LOG.$machine" | grep -aq '\[selftest\] .*FAILED' && fail "$machine: a kernel selftest failed"
        logged $machine '^\[selftest\] DMA memory of [1-9][0-9]* function\(s\) mapped in each one.s IOMMU domain, taken out when freed, none given when refused, kept when not confirmed \(0 page\(s\) kept now\)$' "the kernel's DMA memory selftest did not run"
        refusals=$(tr -d '\r' < "$LOG.$machine" | grep -ac '\[iommu\] refused')
        if [ $machine = ahci ]; then
            # edu, beside the AHCI controller: what it may reach, and
            # its one write after the mapping closed refused, at the page
            # the mapping had - nobody else's DMA.
            logged $machine '\[edu\] its own DMA memory: a pattern to the device and back$' "edu's own DMA memory did not work through the SMMU"
            logged $machine '\[edu\] a page of its own mapped for the device at 0x[0-9a-f]+$' "edu's page was not mapped for the device (K80)"
            logged $machine '\[edu\] the device read the program.s page and wrote into it$' "the device did not reach the program's page"
            logged $machine '\[edu\] after the mapping closed, the device.s write did not land$' "the device wrote a page no longer mapped for it"
            logged $machine '\[edu\] all passed$' "edu's checks did not all pass"
            tr -d '\r' < "$LOG.$machine" | grep -aq '\[edu\] FAILED' && fail "$machine: edu failed"
            edu=$(tr -d '\r' < "$LOG.$machine" | sed -n 's/^\[pci\] \([0-9a-f:.]*\) 1234:11e8 .*/\1/p' | head -1)
            [ -n "$edu" ] || fail "$machine: the edu device was not found on the bus"
            at=$(tr -d '\r' < "$LOG.$machine" | sed -n 's/.*\[edu\] a page of its own mapped for the device at \(0x[0-9a-f]*\)$/\1/p' | head -1)
            logged $machine "\\[iommu\\] refused: $edu writing $at - " "the SMMU did not say it refused edu's write to $at"
            # Each of them that one write's: QEMU translates its 64 bytes
            # a few at a time here, and the SMMU reports every piece (16
            # events, batch 2's night test; the PC's units report one).
            others=$(tr -d '\r' < "$LOG.$machine" | grep -a '\[iommu\] refused' | grep -avc "refused: $edu writing $at - ")
            [ "$others" = 0 ] || fail "$machine: DMA other than edu's last write was refused ($others of $refusals refusals)"
        else
            [ "$refusals" = 0 ] || fail "$machine: the SMMU refused a device's DMA ($refusals refusals)"
        fi
    fi
    [ "$("$TFSTOOL" get "$DISK.$machine" saved 2>&1)" = "kept" ] || fail "$machine: \"saved\" on the disk does not hold \"kept\""
done

# Each driver's registers in a BAR the kernel placed, and its interrupt
# a message.
logged ahci '^\[ahci\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 5\), [0-9]+ KiB DMA at 0x[0-9a-f]+, MSI' \
    "ahci was not given the controller's registers and a message interrupt"
logged ahci '^\[ahci\] AHCI 1\.0 controller at 01:00\.0, 6 ports; disk on port 0: QEMU HARDDISK, '"$SECTORS"' sectors \('"$MIB"' MiB\), .*MSI' \
    "ahci did not find the disk on port 0"
# K79: NVMe's four queues, an MSI-X entry each, on four CPUs - entry n
# raised on CPU n (the PC's rule), each line's CPU said by the kernel:
# through the v2m frame (a shared interrupt routed to the CPU), or
# through the ITS (GIC=3, K79-its: the LPI in that CPU's collection).
VIA=v2m
[ "${GIC:-2}" = 3 ] && VIA=ITS
for entry in 0 1 2 3; do
    logged nvme "^\\[irq\\] message interrupt [0-9]+ \\($VIA\\), entry $entry: raised on CPU $entry\$" \
        "NVMe's MSI-X entry $entry was not raised on CPU $entry (K79, $VIA)"
done
if tr -d '\r' < "$LOG.nvme" | grep -aq '^\[irq\] ITS: CPU [0-9]* takes no LPIs'; then fail "nvme: a CPU took no LPIs (K79-its)"; fi
logged nvme '^\[nvme\] 03:00\.0 [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), [0-9]+ KiB DMA at 0x[0-9a-f]+, MSI-X$' \
    "nvme was not given the controller's registers and an MSI-X interrupt"
logged usb '^\[usb\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), [0-9]+ KiB DMA at 0x[0-9a-f]+, ' \
    "usb was not given the xHCI controller's registers"
logged usb '^\[usb\] xHCI .*, MSI-X interrupts$' "the xHCI controller's MSI-X was not used"
# Its ports in the bridge's I/O window, a page of their own (from 0x1000:
# the first page is the PC's legacy ports), and driven through them.
logged legacy '^\[blk\] 01:00\.0 1af4:1001: ports 0x1000\+0x[0-9a-f]+ \(BAR 0\), [0-9]+ KiB DMA at 0x[0-9a-f]+, MSI-X$' \
    "the legacy virtio disk was not given its ports in the bridge's I/O window"
logged legacy '^\[blk\] virtio disk at 01:00\.0: '"$SECTORS"' sectors \('"$KIB"' KiB\).*MSI-X interrupts$' "blk did not drive the legacy virtio disk through its ports"

echo "PCI Express on AArch64$HOW: the bus from the device tree, bridges numbered and BARs placed by the kernel (ahci behind a root port, nvme behind a switch, a legacy virtio disk's ports in a root port's I/O window), interrupts as messages; ahci, nvme, usb (xHCI, a stick) and blk (legacy virtio, through ports) each drove the system's disk - its size, disk check, files read and written, a program loaded - and the host read back what was written"
