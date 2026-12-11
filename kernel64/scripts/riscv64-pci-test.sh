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
# riscv64-test keeps the PLIC's machine (no `aia`), so both ways are
# booted. Asked for by name (`make riscv64-pci-test`), as the RISC-V
# disk is, until the RISC-V branches are merged.
set -eu

IMAGE=$1
DISK=$2
OUT=$(dirname "$IMAGE")
log=$OUT/pci.log
keys=$OUT/pci.keys
copy=$OUT/pci.img
cp "$DISK" "$copy"
rm -f "$keys"
mkfifo "$keys"
IOMMU_MACHINE=
NET=virtio-net-pci,netdev=n0
if [ "${IOMMU:-0}" = 1 ]; then
    IOMMU_MACHINE=,iommu-sys=on
    NET=$NET,disable-legacy=on,iommu_platform=on
fi
qemu-system-riscv64 -M virt,aia=aplic-imsic$IOMMU_MACHINE -cpu rv64,ssaia=true,smaia=true -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" \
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
wait_for "^primes exited with code" 60
printf 'cat welcome\r' >&3
wait_for "^Hello from the host" 30
exec 3>&-
kill $qemu 2>/dev/null || true
wait $qemu 2>/dev/null || true
rm -f "$keys" "$copy"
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
grep -qE '\] .* at .*: address ..:..:..:..:..:.., link up' "$log.text" || fail "the network card's driver did not come up"
for bad in "panicked" " in the kernel at " "unexpected interrupt" "has not answered for" \
    "handed to no line" "is not this domain's" "no answer - the controller was reset"; do
    grep -qF "$bad" "$log.text" && fail "\"$bad\""
done
[ -n "$IOMMU_MACHINE" ] && echo "riscv64-pci-test: passed behind the IOMMU (each device's DMA and messages translated)"
echo "riscv64-pci-test: passed (the AIA: wired lines through the APLIC, NVMe's and the network card's messages to the IMSIC)"
