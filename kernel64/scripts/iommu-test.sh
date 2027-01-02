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
# read and written - its driver handed the clients' memory itself, mapped
# for the controller (K80's rest, K221: "[block] clients' memory mapped
# ... no copies"). No other DMA may be refused.
#
# In the environment (K221):
#   IOMMU  intel (the default: VT-d) or amd (`-device amd-iommu`: AMD-Vi)
#   DISK   nvme (the default), ahci (q35's own SATA controller), blk
#          (a virtio disk on PCI) or sdhci (an SD card in QEMU's
#          sdhci-pci reader: ADMA2 told the clients' memory, sdhci-k80-1;
#          DISK then 16 MiB, as sdhci-test.sh's) or usb (a stick on
#          QEMU's qemu-xhci: usbstorage lends the clients' memory to usb,
#          which maps it for the controller, usb-dma-1) - the system
#          disk's controller
#
#   usage: iommu-test.sh IMAGE DISK LOG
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
# The sound card behind the IOMMU (k221-rest-1, on the NVMe machine):
# a beep played through its DMA - its ring, its list of buffers, its
# command rings to the codec.
if [ "${DISK_ON:-nvme}" = nvme ]; then
    run="$run $(step sound 'beep 1000 300')"
    # S3 refused while the IOMMU translates (k221-rest-2's eighth
    # review): the firmware resets the unit on the wake, and nothing
    # puts it back yet. (Were it not refused, the machine would sleep,
    # nothing here wakes it, and the steps after would never run.)
    run="$run $(step suspend 'suspend')"
fi
# The network card's DHCP answer (below), waited for before the end.
run="$run see~~:[net],this,machine,is $(keys 'echo == end ==') ret ~"

IOMMU=${IOMMU:-intel}
CONTROLLER=${DISK_ON:-nvme}
echo "Booting x86_64 on a q35 with an IOMMU ($IOMMU), the disk on $CONTROLLER and QEMU's edu device (log: $LOG)..."
# The IOMMU first: QEMU wants it made before the devices it translates.
# Interrupt remapping on (K27): every MSI - NVMe's MSI-X, one per queue
# and CPU - goes through an entry of the unit's table. eim=off: xAPIC
# ids, all the kernel uses. kernel-irqchip=split: QEMU's remapping under
# KVM needs the I/O APIC emulated by QEMU (TCG ignores it). edu's DMA
# reaches 32 bits of address (its default is 28).
case $IOMMU in
    intel)
        ARGS="-machine q35,kernel-irqchip=split -bios $OVMF -device intel-iommu,intremap=on,eim=off"
        # QEMU 10's unit walks 4 levels (48-bit addresses), 8.2's 3 (39-bit).
        REMAPS=yes
        FOUND='^\[iommu\] VT-d [0-9]+\.[0-9]+ at 0xfed90000: [34]-level tables, [0-9]+ domains$'
        ;;
    amd)
        # intremap=on (amdvi-ir-1): each device ID's interrupts through
        # a table of its own; kernel-irqchip=split as for VT-d. Not
        # confirmed by the hardware (no status bit): the log says so.
        REMAPS=unconfirmed
        # dma-remap=on: QEMU 10's AMD-Vi translates a device's DMA
        # only when asked (its default is off: every device's DMA passes
        # untranslated, the tables never read - bug 2 of iommu-2).
        ARGS="-machine q35,kernel-irqchip=split -bios $OVMF -device amd-iommu,dma-remap=on,intremap=on"
        FOUND='^\[iommu\] AMD-Vi at 0xfed80000: 4-level tables, 65536 domains, device [0-9a-f]{2}:[0-9a-f]{2}\.[0-7]$'
        ;;
    *) fail "IOMMU is intel or amd, not $IOMMU" ;;
esac
case $CONTROLLER in
    nvme)
        ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device nvme,serial=taaj0003,drive=n0"
        STARTED='^\[nvme\] NVMe 1\.4 controller at .* in 4 queue\(s\), MSI-X interrupts$'
        ;;
    ahci)
        # q35's own SATA controller (ICH9, 00:1f.2), its first port.
        ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device ide-hd,drive=n0,bus=ide.0"
        STARTED='^\[ahci\] AHCI 1\.0 controller at 00:1f\.2, 6 ports; disk on port 0: QEMU HARDDISK, .*MSI interrupts$'
        ;;
    blk)
        # A modern disk that says its DMA goes through the IOMMU
        # (ACCESS_PLATFORM): a legacy one uses physical addresses
        # whatever the IOMMU (bug 4 of iommu-2), and blk copies for it.
        ARGS="$ARGS -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device virtio-blk-pci,drive=n0,disable-legacy=on,iommu_platform=on"
        STARTED='^\[blk\] virtio disk at [0-9a-f:.]+, the modern interface: [0-9]+ sectors .*MSI-X interrupts$'
        ;;
    sdhci)
        # An SD card (sdhci-test.sh's): QEMU's controller has ADMA2, whose
        # 32-bit descriptors reach the window the kernel maps below 4 GiB.
        ARGS="$ARGS -device sdhci-pci -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device sd-card,drive=n0"
        STARTED='^\[sdhci\] SD host controller 2\.00 at [0-9a-f:.]+: card .*, ADMA2$'
        ;;
    usb)
        # A USB stick on xHCI (usb-dma-1): usbstorage lends each
        # request's client memory to usb, which maps it for the
        # controller (DMA_MAP) and runs the bulk transfer in it. With no
        # other disk, usbstorage serves the one stick as the system's
        # (kill-test.sh's usb PC). Its start line is usbstorage's choice.
        ARGS="$ARGS -device qemu-xhci,id=xhci -drive file=$DISK.iommu,format=raw,if=none,id=n0 -device usb-storage,bus=xhci.0,drive=n0"
        STARTED='^\[usbstorage\] port [0-9.]+: the system.s disk'
        ;;
    *) fail "DISK_ON is nvme, ahci, blk, sdhci or usb, not $CONTROLLER" ;;
esac
# Every other DMA-capable driver behind the IOMMU too (k221-rest-1, K221's
# audit): the network card on each machine, and on the NVMe one the
# screen and the sound card. (And the log's virtio console, below.)
#   - QEMU's own card on a q35 (no -nic given) is an e1000e: `e1000`
#     drives it through its DMA memory, on VT-d (nvme, sdhci, usb) and
#     AMD-Vi (ahci).
#   - blk on AMD-Vi: a modern virtio-net card whose DMA goes through the
#     IOMMU (iommu_platform=on: it takes no features without
#     ACCESS_PLATFORM, which `virtio::modern::start` now accepts) - QEMU's
#     own card left out, so that it is the one the network service uses.
#   - nvme on VT-d: no VGA (-vga none: the loader finds no screen, so
#     init starts `gpu`), a virtio GPU with iommu_platform=on, its
#     screens in DMA_PIECES memory; and an Intel HD Audio card whose
#     sound QEMU writes to $LOG.wav.
NET=e1000
case $CONTROLLER in
    blk)
        NET=nic
        ARGS="$ARGS -nic none -netdev user,id=n0 -device virtio-net-pci,netdev=n0,disable-legacy=on,iommu_platform=on"
        ;;
    nvme)
        rm -f "$LOG.wav"
        ARGS="$ARGS -global ICH9-LPC.disable_s3=0 -vga none -device virtio-gpu-pci,disable-legacy=on,iommu_platform=on -audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
        ;;
esac
# NET_CARD=igb (igb-1, K308): the card is Intel's 82576 instead, QEMU's
# own left out - its rings, buffers and MSI-X messages through VT-d.
if [ "${NET_CARD:-}" = igb ]; then
    NET=igb
    ARGS="$ARGS -nic none -netdev user,id=n0 -device igb,netdev=n0"
fi
ARGS="$ARGS -device edu,dma_mask=0xffffffff"
# The log's virtio console (qemu-boot.sh's, K280) behind the IOMMU too,
# on every machine (k221-rest-2): modern only, its DMA translated
# (iommu_platform=on - QEMU then takes no features without
# ACCESS_PLATFORM, which `virtio::modern::start` accepts). Everything
# logd writes after its handover - most of this log - came through it.
KEYS="$run" QEMU_ARGS="$ARGS" VCONSOLE_PROPS=",disable-legacy=on,iommu_platform=on" SMP=2 SLOTS=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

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
logged "$FOUND" "the kernel did not find the $IOMMU unit"
logged '^\[iommu\] translation on: each device reaches only the memory given to it$' "translation was not switched on"
logged "$STARTED" "$CONTROLLER did not start, through the IOMMU"
# K80's rest: the driver gave the controller the clients' memory itself.
logged '\[block\] clients. memory mapped for the device through the IOMMU \(K80\): no copies$' "$CONTROLLER copied the clients' memory instead of mapping it for the controller"
# usb (usb-dma-1): the copying fallback never taken - usb found the
# IOMMU for its controller, and usbstorage never fell back to copies.
if [ "$CONTROLLER" = usb ]; then
    grep -aq '\[usb\] no IOMMU for the controller' "$TEXT" && fail "usb found no IOMMU for its controller: the sticks' requests were copied"
    grep -aq '\[usbstorage\] usb cannot map clients. memory' "$TEXT" && fail "usb could not map the clients' memory: usbstorage copied"
    grep -aq '\[usbstorage\] usb did not take back a client.s memory' "$TEXT" && fail "usb did not close a client's mapping"
fi
if [ "$REMAPS" = yes ]; then
    logged '^\[iommu\] interrupt remapping on: each device raises only its own interrupts \([1-9][0-9]* I/O APIC input\(s\) remapped\)$' "interrupt remapping was not switched on"
fi
# AMD-Vi: the tables set up, but - no status bit - never claimed as on.
if [ "$REMAPS" = unconfirmed ]; then
    logged '^\[iommu\] interrupt tables set up; remapping not confirmed by the hardware: a device.s message may still raise any interrupt \([1-9][0-9]* I/O APIC input\(s\) given entries\)$' "AMD-Vi's interrupt tables were not set up"
    grep -aq '^\[iommu\] interrupt remapping on' "$TEXT" && fail "remapping claimed on, on AMD-Vi, where the hardware cannot confirm it"
fi
part check | grep -aEq '^disk check: all 10 checks passed$' || fail "disk check failed through the IOMMU"
part files | grep -aEq '^long: 300 lines, 1200 words, 4692 bytes$' || fail "a file could not be read through the IOMMU"
part files | grep -aEq '^copy: 300 lines, 1200 words, 4692 bytes$' || fail "a file written through the IOMMU did not read back"
logged '\[edu\] its own DMA memory: a pattern to the device and back$' "edu's own DMA memory did not work through the IOMMU"
logged '\[edu\] a page of its own mapped for the device at 0x[0-9a-f]+$' "edu's page was not mapped for the device (K80)"
logged '\[edu\] the device read the program.s page and wrote into it$' "the device did not reach the program's page"
logged '\[edu\] after the mapping closed, the device.s write did not land$' "the device wrote a page no longer mapped for it"
logged '\[edu\] all passed$' "edu's checks did not all pass"
# What a mapping costs against a copy (k221-rest-1; the map and its
# close each timed, for 1, 16 and 256 pages, k221-rest-2): said, not judged.
logged '\[edu\] measured \(median of 64\): DMA_MAP [0-9]+ ns and its close [0-9]+ ns for 1 page, [0-9]+ and [0-9]+ ns for 16, [0-9]+ and [0-9]+ ns for 256; a copy \(mean\) [0-9]+ ns for 1514 bytes, [0-9]+ ns for 64 KiB$' "edu did not measure a mapping against a copy"
# The network card behind the IOMMU (k221-rest-1): an address from
# QEMU's DHCP server - frames out of and into the card's DMA memory.
if [ "$NET" = nic ]; then
    logged '\[nic\] virtio network card at [0-9a-f:.]+, the modern interface: ' "the virtio network card (iommu_platform=on) did not start behind the IOMMU"
elif [ "$NET" = igb ]; then
    logged '\[igb\] Intel 82576 at .*: address ..:..:..:..:..:.., link up' "the 82576 did not start behind the IOMMU"
else
    logged '\[e1000\] .* at .*: address ..:..:..:..:..:.., link up' "the e1000e did not start behind the IOMMU"
fi
logged '\[net\] this machine is 10\.0\.2\.15/24 on card ' "no DHCP answer through the $NET card behind the IOMMU"
# The virtio console behind the IOMMU (k221-rest-2): the modern one
# (1af4:1043) started, logd took the console from the kernel, and kept
# it - the lines after, "== end ==" among them, came through its DMA.
logged '^\[pci\] [0-9a-f:.]+ 1af4:1043 ' "the virtio console was not the modern one (iommu_platform=on)"
logged '\[vconsole\] ready: ' "vconsole did not start behind the IOMMU"
logged '\[logd\] the console is the virtio console.s from here' "logd did not hand the log to the virtio console behind the IOMMU"
grep -aEq '\[vconsole\] the device would not start|\[logd\] the virtio console is gone|\[logd\] the kernel took the console back' "$TEXT" && fail "the virtio console stopped behind the IOMMU"
grep -aq '\[selftest\] .*FAILED' "$TEXT" && fail "a kernel selftest failed"
# Each device's DMA memory mapped in its domain, taken out when freed,
# none given when refused, kept when its unit does not confirm, and no
# page kept at the end (k221-rest-2): checked by the kernel for every
# function the unit translates.
logged '^\[selftest\] DMA memory of [1-9][0-9]* function\(s\) mapped in each one.s IOMMU domain, taken out when freed, none given when refused, kept when not confirmed \(0 page\(s\) kept now\)$' "the kernel's DMA memory selftest did not run"
if [ "$CONTROLLER" = nvme ]; then
    logged '\[gpu\] virtio GPU at [0-9a-f:.]+: ' "the virtio GPU (iommu_platform=on) did not start behind the IOMMU"
    grep -aq '\[gpu\] the device will show nothing more' "$TEXT" && fail "the GPU stopped: it found an error in a command"
    logged '^\[audio\] Intel HD Audio 1\.0: codec 0 ' "the sound card did not find its codec behind the IOMMU"
    # The beep reached QEMU's WAV file: samples that are not all silence.
    python3 -I - "$LOG.wav" <<'PY' || fail "the beep did not come out of the sound card behind the IOMMU (its WAV: $LOG.wav)"
import sys, wave
try:
    with wave.open(sys.argv[1]) as w:
        frames = w.readframes(w.getnframes())
except Exception:
    sys.exit(1)
sys.exit(0 if any(frames) else 1)
PY
    logged '^\[acpi\] suspend: an IOMMU unit translates or remaps interrupts, and its state is not put back after a wake yet - not suspended$' "S3 was not refused while the IOMMU translates"
fi
grep -aE '\[edu\] FAILED' "$TEXT" && fail "edu failed"
# Exactly one refusal: edu's write after its mapping closed, at the
# address the page had - nobody else's DMA was refused.
at=$(sed -n 's/.*\[edu\] a page of its own mapped for the device at \(0x[0-9a-f]*\)$/\1/p' "$TEXT" | head -1)
edu=$(sed -n 's/^\[pci\] \([0-9a-f:.]*\) 1234:11e8 .*/\1/p' "$TEXT" | head -1)
[ -n "$edu" ] || fail "the edu device was not found on the bus"
# (A fault names the page: the mapping's start, where edu wrote +0x200.)
refused=$at
if [ "$IOMMU" = amd ]; then
    # QEMU 10's AMD-Vi records 0 as the address of every page fault, a
    # record for each piece of edu's copy, and no RW flag for a page not
    # there ("reaching") - bug 5 of iommu-2: edu's refused, nobody else's.
    logged "\\[iommu\\] refused: $edu reaching 0x0 - nothing mapped there" "the IOMMU did not say it refused edu's write"
    [ "$(grep -a '\[iommu\] refused' "$TEXT" | grep -avc "refused: $edu ")" = 0 ] || fail "DMA other than edu's was refused"
else
    logged "\\[iommu\\] refused: $edu writing $refused - " "the IOMMU did not say it refused edu's write to $refused"
    [ "$(grep -ac '\[iommu\] refused' "$TEXT")" = 1 ] || fail "DMA other than edu's last write was refused"
fi
also=", the $NET card and the virtio console"
[ "$CONTROLLER" = nvme ] && also=", the $NET card, the virtio console, the virtio GPU and the sound card"
echo "the IOMMU ($IOMMU) confined each device: the disk on $CONTROLLER$also worked through it, the disk's driver giving the controller the clients' memory, edu reached its own memory and a page mapped for it, and its write after the mapping closed was refused"
