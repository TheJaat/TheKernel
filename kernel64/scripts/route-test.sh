#!/bin/sh
# route-test.sh - two network cards, two networks, and the routing table
# between them (K57): QEMU's own network on each card - 10.0.2.0/24 on
# the first (virtio), 192.168.7.0/24 on the second (an Intel e1000e) -
# each with its router and DHCP server. Each router is on one network
# only, so a ping that comes back went out of the right card.
#
#   usage: route-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE the ISO) or aarch64 (IMAGE the kernel; its
# first card a virtio-mmio one, its second on the PCI bus, K167).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
# Once the network service has both addresses.
KEYS="see~~:on,a,second,card $(keys 'ping 10.0.2.2 2') ret ~ $(keys 'ping 192.168.7.2 2') ret ~ $(keys 'echo == end ==') ret ~"
SECOND="-netdev user,id=n1,net=192.168.7.0/24 -device e1000e,netdev=n1"

echo "Booting $ARCH with two network cards on two networks (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev user,id=n0 -device virtio-net-device,netdev=n0 $SECOND" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 90 > /dev/null 2>&1
else
    DISK="$DISK" KEYS="$KEYS" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0 $SECOND" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '^\[init\] started: .* card2 ' "init did not start the second card's driver"
has '\[net\] this machine is 10\.0\.2\.15/24 on card ' "the first card did not get its address"
has '\[net\] and 192\.168\.7\.15/24 on a second card ..:..:..:..:..:.., with its router at 192\.168\.7\.2$' \
    "the second card did not get an address of its own network from its DHCP server"
has '[0-9]+ bytes from 10\.0\.2\.2: seq=' "the first network's router did not answer"
has '[0-9]+ bytes from 192\.168\.7\.2: seq=' "the second network's router did not answer: not sent out of the second card"
grep -a '\[net\] this machine\|\[net\] and \|bytes from' "$LOG.text" | head -4
echo "$ARCH: two cards on two networks, an address from each one's DHCP server, and each router reached through its own card"
