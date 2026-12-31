#!/bin/sh
# riscv64-netdebug-test.sh - the kernel's log over the network on RISC-V
# (TheTaaJ K225, k225-rest-1): as aarch64-netdebug-test.sh's virtio-mmio
# boots, on QEMU's riscv64 `virt`. With `netdebug=10.0.2.15,10.0.2.2:PORT`
# on the command line (QEMU's -append, the tree's /chosen/bootargs) the
# kernel keeps the first virtio network card in the tree's places for
# itself and sends its log to the host as UDP; init gets the other card.
#
#   usage: riscv64-netdebug-test.sh IMAGE DISK LOG
#
# Three boots, each until init's network service has its address:
#   1. the places' version 1 interface (QEMU's default)
#   2. their version 2 (-global virtio-mmio.force-legacy=false)
#   3. QEMU's tree with "dma-noncoherent" on the root (dtb-add.py,
#      k225-rest-2): the card left alone - RISC-V's devices see the
#      caches unless the tree says they do not, and this one says so.
# 1 and 2: the card kept and not handed to init, init's network on the
# other card, and the host has the card's line, the boot's first lines
# before it (marked late, netdebug-early.py) and the network service's
# line after.
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
TOOLS=$(cd "$HERE/../../../tools" && pwd)

fail() { echo "FAIL: $1 (logs: $LOG.*)"; exit 1; }
[ -f "$DISK" ] || fail "no test disk at $DISK"
PORT=$(python3 -I -c 'import socket; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
LINE="netdebug=10.0.2.15,10.0.2.2:$PORT"

# boot NAME [QEMU options]: one boot, the host listening, until init's
# network service has its address (or 180 s of nothing new), then two
# seconds more for the host.
boot() {
    name=$1
    shift
    log=$LOG.$name
    rm -f "$log" "$log.host" "$log.ready" "$log.img"
    : > "$log"
    cp "$DISK" "$log.img"
    python3 -I "$TOOLS/netdebug.py" --port "$PORT" --log "$log.host" --ready "$log.ready" --seconds 600 > /dev/null 2> "$log.host.err" &
    host=$!
    waited=0
    until [ -e "$log.ready" ] || [ $waited -gt 50 ]; do sleep 0.1; waited=$((waited + 1)); done
    [ -e "$log.ready" ] || fail "$name: the host's end did not start"
    "$HERE/boot-slots.sh" 2 qemu-system-riscv64 -M virt -m 512M -smp 2 -display none -no-reboot -nic none \
        -chardev "file,id=com1,path=$log,append=on" -serial chardev:com1 -monitor none \
        -kernel "$IMAGE" -append "$LINE" \
        -drive file="$log.img",if=none,format=raw,id=d0,cache=unsafe -device virtio-blk-device,drive=d0 \
        -netdev user,id=debug -device virtio-net-device,netdev=debug \
        -netdev user,id=n0 -device virtio-net-device,netdev=n0 "$@" 2> "$log.qemu" &
    qemu=$!
    ticks=0
    size=-1
    while [ $ticks -lt 1800 ] && kill -0 $qemu 2> /dev/null; do
        # [net]'s line unanchored here and in the serial checks below
        # (test-robust-1): the shell's prompt shares the serial line, and
        # a service's line can follow it ("taaj:/> [shell] ready ...",
        # riscv64's init log).
        grep -aEq '\[net\] this machine is|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked at' "$log" && break
        now=$(wc -c < "$log")
        if [ "$now" != "$size" ]; then size=$now; ticks=0; fi
        sleep 0.1
        ticks=$((ticks + 1))
    done
    sleep 2
    # boot-slots.sh runs QEMU as its child: both go.
    pkill -P $qemu 2> /dev/null || true
    kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    kill $host 2> /dev/null || true
    wait $host 2> /dev/null || true
    rm -f "$log.img"
    tr -d '\r' < "$log" > "$log.text" 2> /dev/null || : > "$log.text"
    tr -d '\r' < "$log.host" > "$log.host.text" 2> /dev/null || : > "$log.host.text"
}
serial() { grep -aqE "$2" "$LOG.$1.text" || fail "$1: $3"; }
host() { grep -aqE "$2" "$LOG.$1.host.text" || fail "$1: $3 (the host received $(wc -c < "$LOG.$1.host.text") bytes)"; }

# check NAME INTERFACE
check() {
    name=$1
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked at' "$LOG.$name.text" && fail "$name: the kernel stopped"
    serial "$name" "command line +.*$LINE" "the kernel did not have the option on its command line"
    serial "$name" '\[netdebug\] 0x[0-9a-f]+ virtio-net \(mmio, '"$2"'\) kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the virtio-mmio card ($(grep -a '\[netdebug\]' "$LOG.$name.text" | head -1))"
    kept=$(sed -n 's/^\[netdebug\] \(0x[0-9a-f]*\) virtio-net (mmio.*/\1/p' "$LOG.$name.text" | head -1)
    serial "$name" "^\\[virtio\\] $kept: kept by the kernel for debugging over the network, not handed to init" "the kept card's place was handed to init all the same"
    serial "$name" '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the other card"
    host "$name" '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
    host "$name" '^\[net\] this machine is' "the network service's line did not reach the host"
    early=$(python3 -I "$HERE/netdebug-early.py" "$LOG.$name.text" "$LOG.$name.host.text") || fail "$name: $early"
    echo "riscv64-netdebug-test: $name ($2): $early"
}

echo "Booting RISC-V with a virtio-mmio card kept for debugging, its log to UDP port $PORT (log: $LOG.mmio)..."
boot mmio
check mmio legacy
echo "Booting it again, the places' version 2 interface (log: $LOG.modern)..."
boot modern -global virtio-mmio.force-legacy=false
check modern modern
echo "Booting it again, its tree saying dma-noncoherent: the card must be left alone (log: $LOG.noncoherent)..."
# With -kernel and -append, as the boot has them: the tree QEMU writes
# then has /chosen's bootargs (and -append is refused without -kernel).
qemu-system-riscv64 -M virt -m 512M -smp 2 -display none -nic none -kernel "$IMAGE" -append "$LINE" -machine dumpdtb="$LOG.virt.dtb" 2> /dev/null \
    || fail "QEMU did not write out its device tree"
python3 -I "$HERE/dtb-add.py" "$LOG.virt.dtb" "$LOG.noncoherent.dtb" / dma-noncoherent \
    || fail "the tree with dma-noncoherent could not be made"
boot noncoherent -dtb "$LOG.noncoherent.dtb"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked at' "$LOG.noncoherent.text" && fail "noncoherent: the kernel stopped"
serial noncoherent "command line +.*$LINE" "the kernel did not have the option on its command line"
serial noncoherent '\[netdebug\] 0x[0-9a-f]+ virtio-net: its place does not see the caches \(dma-noncoherent\) - not used' "the kernel did not refuse a card whose place does not see the caches ($(grep -a '\[netdebug\]' "$LOG.noncoherent.text" | head -1))"
grep -aE '\[netdebug\] .* kept by the kernel' "$LOG.noncoherent.text" && fail "noncoherent: the kernel kept the card all the same"
serial noncoherent '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address"
[ ! -s "$LOG.noncoherent.host.text" ] || fail "noncoherent: the host received $(wc -c < "$LOG.noncoherent.host.text") bytes from a card the kernel did not take"
echo "riscv64-netdebug-test: a virtio-mmio card kept by the kernel on RISC-V's virt, version 1 and 2, the boot's first lines and the network service's line received by the host as UDP, init's network on the other card; left alone where the tree says dma-noncoherent"
