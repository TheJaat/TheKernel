#!/bin/sh
# riscv64-pci-test.sh IMAGE DISK (K169, rv-aia-1): RISC-V's `virt` with
# the AIA (`aia=aplic-imsic`) in place of a PLIC, and its devices on
# PCI Express, whose interrupts are messages - MSIs to the harts' IMSIC
# files, which only the AIA has:
#
#   - the system's disk (`make riscv64-disk`) on an NVMe controller
#     behind a root port: the shell runs `primes 50` from it and reads
#     `welcome` - every read a command the NVMe driver waited for;
#   - a virtio network card on PCI: its driver comes up, link up;
#   - the serial port, a wired line: through the APLIC, in MSI mode -
#     the prompt and what is typed at it.
#
# IOMMU=1 (rv-iommu-1): the same behind QEMU's RISC-V IOMMU
# (`iommu-sys=on`): each device's DMA translated at the second stage in
# a domain of its own, its messages through its MSI page table (only
# its own harts' files); the virtio card with ACCESS_PLATFORM, so that
# its DMA goes through the IOMMU too. No refusal may be said.
#
# IOMMU=pci (rv-iommu-2): the same IOMMU as a PCI function instead
# (`-device riscv-iommu-pci`, given first so that it is 00:01.0, as the
# tree's `iommu-map` then says): the kernel keeps it - never handed to
# init, no driver may turn its bus mastering on - places its BAR, sets
# it up, and leaves it out of its own translation.
#
# NONCOHERENT=1 (k206-1, K206): the same on a board whose PCI bridge's
# devices do not see the caches - QEMU's tree with the bridge's
# "dma-coherent" renamed "dma-noncoherent" (RISC-V's devices are
# coherent unless the tree says not), and a CPU with Svpbmt, so that
# the kernel maps NVMe's and the network card's DMA memory uncached, and
# Zicbom (QEMU's default), so that it writes back what the CPU held of
# it and the virtio card's syncs run `cbo.clean` and `cbo.flush`. QEMU's
# devices see the caches whatever the tree says: this shows that the
# kernel reads the tree and that the drivers work on uncached memory.
# Without NONCOHERENT no `[dma]` line may be said: QEMU's virtio and
# PCI devices are coherent.
#
# riscv64-test keeps the PLIC's machine (no `aia`), so both ways are
# booted. Asked for by name (`make riscv64-pci-test`), as the RISC-V
# disk is, until the RISC-V branches are merged.
set -eu

IMAGE=$1
DISK=$2
OUT=$(dirname "$IMAGE")
# Each kind of run its own files: make test64 runs both.
NAME=pci
[ "${NONCOHERENT:-0}" = 1 ] && NAME=pci-noncoherent
log=$OUT/$NAME.log
# The last run's log must be gone before QEMU starts in the background:
# the shell empties it only in the child, and a look before that read the
# old run's last line, took this boot for finished and stopped it after a
# second (riscv64-test's fault boots, the night test of 2026-12-12).
rm -f "$log" "$log.text"
keys=$OUT/$NAME.keys
copy=$OUT/$NAME.img
cp "$DISK" "$copy"
rm -f "$keys"
mkfifo "$keys"
IOMMU_MACHINE=
IOMMU_DEVICE=
NET=virtio-net-pci,netdev=n0
case ${IOMMU:-0} in
1)
    IOMMU_MACHINE=,iommu-sys=on
    NET=$NET,disable-legacy=on,iommu_platform=on ;;
pci)
    IOMMU_DEVICE="-device riscv-iommu-pci"
    NET=$NET,disable-legacy=on,iommu_platform=on ;;
esac
CPU=rv64,ssaia=true,smaia=true
TREE=
if [ "${NONCOHERENT:-0}" = 1 ]; then
    CPU=$CPU,svpbmt=true,zicbom=true
    # QEMU writes out the tree it would make for this same machine; the
    # copy, with the bridge not coherent, is what the kernel is given.
    qemu-system-riscv64 -M virt,aia=aplic-imsic$IOMMU_MACHINE -cpu $CPU -m 512M -smp 2 -display none $IOMMU_DEVICE -machine dumpdtb="$log.virt.dtb" > /dev/null 2>&1 \
        || { echo "riscv64-pci-test: QEMU did not write out its device tree"; exit 1; }
    python3 -I "$(dirname "$0")/dtb-rename.py" "$log.virt.dtb" "$log.noncoherent.dtb" pci@30000000 dma-coherent dma-noncoherent \
        || { echo "riscv64-pci-test: the tree with the bridge not coherent could not be made"; exit 1; }
    TREE="-dtb $log.noncoherent.dtb"
fi
# $IOMMU_DEVICE and $TREE unquoted: empty, or two words.
qemu-system-riscv64 -M virt,aia=aplic-imsic$IOMMU_MACHINE -cpu $CPU $TREE -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" \
    $IOMMU_DEVICE \
    -device pcie-root-port,id=rp0,chassis=1 \
    -drive file="$copy",format=raw,if=none,id=d0 -device nvme,serial=taaj,drive=d0,bus=rp0 \
    -netdev user,id=n0 -device $NET < "$keys" > "$log" 2>&1 &
qemu=$!
exec 3> "$keys"
wait_for() { # wait_for PATTERN SECONDS
    waited=0
    until grep -aq "$1" "$log" 2>/dev/null || [ $waited -ge "$2" ]; do
        sleep 1
        waited=$((waited + 1))
    done
}
wait_for "taaj:/> " 300
sleep 2
printf 'primes 50\r' >&3
wait_for '"primes" exited with code' 60
printf 'cat welcome\r' >&3
wait_for "Hello from the host" 30
exec 3>&-
kill $qemu 2>/dev/null || true
wait $qemu 2>/dev/null || true
rm -f "$keys" "$copy" "$log.virt.dtb"
tr -d '\r' < "$log" > "$log.text"

fail() {
    echo "riscv64-pci-test: $1 - see $log"
    exit 1
}
for want in "[irq] AIA (APLIC and IMSIC): " \
    "[pci] PCI Express: configuration space at " \
    "[kernel] serial port at 0x10000000, interrupt 10 (level): handed to init, for a driver" \
    "taaj:/> " \
    "primes below 50: 2 3 5 7 11 13 17 19 23 29 31 37 41 43 47" \
    "Hello from the host"; do
    grep -qF "$want" "$log.text" || fail "missing: $want"
done
if [ -n "$IOMMU_MACHINE" ]; then
    grep -qE '^\[iommu\] RISC-V IOMMU at 0x3010000: Sv(48|39)x4 second stage, 65536 domains, 15-bit device IDs, messages through MSI page tables of [0-9]+ files, each device to its own$' "$log.text" || fail "the kernel did not find the IOMMU"
    grep -qF "[iommu] translation on: each device reaches only the memory given to it" "$log.text" || fail "the IOMMU's translation was not switched on"
    grep -qF "[iommu] refused: " "$log.text" && fail "the IOMMU refused a device's DMA or message"
    grep -qF "could not be let through" "$log.text" && fail "a device's messages were not let through"
fi
if [ -n "$IOMMU_DEVICE" ]; then
    grep -qE '^\[iommu\] RISC-V IOMMU at PCI function 00:01\.0 \(BAR 0 at 0x[0-9a-f]+, kept by the kernel, not behind itself\): Sv(48|39)x4 second stage, 65536 domains, 15-bit device IDs, messages through MSI page tables of [0-9]+ files, each device to its own$' "$log.text" || fail "the kernel did not find the IOMMU on the bus"
    grep -qF "[pci] 00:01.0: the IOMMU - kept by the kernel, not handed to init" "$log.text" || fail "the IOMMU's function was not kept by the kernel"
    grep -qF "[pci] 00:01.0: bus mastering on, for its driver" "$log.text" && fail "a driver turned the IOMMU's bus mastering on"
    grep -qF "[iommu] translation on: each device reaches only the memory given to it" "$log.text" || fail "the IOMMU's translation was not switched on"
    grep -qF "[iommu] refused: " "$log.text" && fail "the IOMMU refused a device's DMA or message"
    grep -qF "could not be let through" "$log.text" && fail "a device's messages were not let through"
    grep -qF "[iommu] 00:01.0: no domain left" "$log.text" && fail "the IOMMU was placed behind itself"
fi
if [ -n "$TREE" ]; then
    grep -qF "[tree] extensions  Svpbmt yes; Zicbom, 64-byte blocks;" "$log.text" || fail "the kernel did not read Svpbmt and Zicbom from the tree"
    grep -qF "devices do NOT see the caches: their DMA memory uncached" "$log.text" || fail "the kernel took the bridge for coherent"
    grep -qE '\[dma\] [0-9]+ pages at 0x[0-9a-f]+ for a device that does not see the caches: mapped uncached \(K206\)' "$log.text" || fail "no driver's DMA memory was mapped uncached"
else
    grep -qF "[dma] " "$log.text" && fail "DMA memory mapped uncached for QEMU's devices, which see the caches"
    grep -qF "device memory coherent with the caches" "$log.text" || fail "the bridge was not taken for coherent"
fi
grep -qE '\] .* at .*: address ..:..:..:..:..:.., link up' "$log.text" || fail "the network card's driver did not come up"
for bad in "panicked" " in the kernel at " "unexpected interrupt" "has not answered for" \
    "handed to no line" "is not this domain's" "no answer - the controller was reset"; do
    grep -qF "$bad" "$log.text" && fail "\"$bad\""
done
[ -n "$IOMMU_MACHINE" ] && echo "riscv64-pci-test: passed behind the IOMMU (each device's DMA and messages translated)"
[ -n "$IOMMU_DEVICE" ] && echo "riscv64-pci-test: passed behind the IOMMU as a PCI function (kept by the kernel; each other device's DMA and messages translated)"
[ -n "$TREE" ] && echo "riscv64-pci-test: passed on a bridge whose devices do not see the caches (their DMA memory uncached, Zicbom's syncs)"
echo "riscv64-pci-test: passed (the AIA: wired lines through the APLIC, NVMe's and the network card's messages to the IMSIC)"
