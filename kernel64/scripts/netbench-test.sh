#!/bin/sh
# netbench-test.sh - the network benchmark (K53): what the network
# costs, measured from a program on the machine.
#
#   usage: netbench-test.sh ARCH IMAGE DISK LOG [MIB]
#
# ARCH, IMAGE and DISK as for tcp-test.sh; NIC too (x86_64 only: the
# card, virtio-net-pci if not given, or e1000 or e1000e). One boot, the
# card on QEMU's own network; the other side is netbench-host.py on this
# host. Typed at the machine's shell:
#
#   netbench 10.0.2.2 SINK SOURCE CLOSE MIB
#
# which measures TCP both ways (MIB, default 16), connections a second,
# a ping's round trip, and TCP through loopback (see user/src/bin/
# netbench.rs). This test checks that each was measured - not how fast:
# a busy host and an emulated CPU are slower, and a benchmark that fails
# on a slow machine is a flaky test (entry 105). The numbers go in the
# journal, and are printed here.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
MIB=${5:-16}
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g' -e 's/\./dot/g'
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

rm -f "$LOG.ports" "$LOG"
"$HERE/netbench-host.py" "$LOG.ports" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the other side (netbench-host.py) did not start"; }
read -r sink source close < "$LOG.ports"

# Each measurement waited for in turn, ninety seconds at most each: an
# emulated machine moves a few megabytes a second.
KEYS="see:this,machine,is $(keys "netbench 10.0.2.2 $sink $source $close $MIB") ret \
see~~:netbench:,TCP,out see~~:netbench:,TCP,in see~~:netbench:,connections see~~:netbench:,ping see~~:netbench:,done"
NETDEV="user,id=n0"

echo "Booting $ARCH with ${NIC:-virtio-net}, for the network benchmark (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device ${NIC:-virtio-net-pci},netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi
kill -TERM $peer 2>/dev/null
wait $peer

grep -a '^netbench: ' "$LOG"
grep -a '^netbench: .*FAILED' "$LOG" && fail "a measurement failed"
said "^netbench: TCP out, $MIB MiB: [0-9]+ MB/s" "netbench did not measure TCP out"
said "^netbench: TCP in, $MIB MiB: [0-9]+ MB/s" "netbench did not measure TCP in"
said '^netbench: connections, 200 made and ended: [0-9]+ a second' "netbench did not measure connections"
said '^netbench: ping, 50 of 56 bytes: median [0-9]+ us, worst [0-9]+ us' "netbench did not measure the ping"
said "^netbench: TCP through loopback, $MIB MiB: [0-9]+ MB/s" "netbench did not measure loopback"
# K210: a stream's bytes through shared rings, both ends of loopback's
# and the one to the host.
said "^netbench: TCP out, $MIB MiB: [0-9]+ MB/s \\(rings\\)" "TCP out did not go through the stream's rings"
said "^netbench: TCP through loopback, $MIB MiB: [0-9]+ MB/s \\(rings, rings\\)" "loopback did not go through the stream's rings"
said '^netbench: done' "netbench did not finish"
said '\[process\] [0-9]+ "netbench" exited with code 0' "netbench did not exit with 0"
grep -a 'broke' "$LOG" && fail "a connection broke"
exit 0
