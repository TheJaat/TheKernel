#!/bin/sh
# ipv6-test.sh - IPv6 (TheTaaJ K36) on QEMU's own network.
#
#   usage: ipv6-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for net-test.sh; NIC (x86_64 only) the card:
# virtio-net-pci, or e1000, e1000e or igb (whose filter has to be told the
# groups IPv6 speaks to). QEMU's "user" network is a router for IPv6:
# it advertises fec0::/64, and fec0::2 is this host, whose ::1 is
# ipv6-host.py's (its verdict in LOG.host). Typed at the machine's shell:
#
#   net6check TCP UDP     the address from the router's prefix, pings,
#                         TCP and UDP to the host and back, refusals,
#                         a listener for both kinds (net6check.rs)
#   cnet six TCP          the same from C: AF_INET6 sockets, inet_pton,
#                         getaddrinfo, an IPv4 machine's connection to
#                         an IPv6 socket
#   ping fec0::2 1        ping, of an IPv6 address
#   netinfo               the addresses and the router

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

# keys WORDS: a command line (letters, digits, dots, colons, spaces) as the
# names of the keys that type it.
keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g' -e 's/\./dot/g' -e 's/:/shift-semicolon/g'
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

rm -f "$LOG.ports" "$LOG.host" "$LOG"
"$HERE/ipv6-host.py" "$LOG.ports" "$LOG.host" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the other side (ipv6-host.py) did not start: has this host an IPv6 ::1?"; }
read -r tcp_port udp_port < "$LOG.ports"

# (The address from the router's prefix comes a second or two after the
# prompt: net6check waits for it, up to ten seconds.)
KEYS="$(keys "net6check $tcp_port $udp_port") ret ~~ $(keys "cnet six $tcp_port") ret ~ $(keys 'ping fec0::2 1') ret ~ $(keys 'netinfo') ret ~"
NETDEV="user,id=n0"
DUMP="-object filter-dump,id=dump0,netdev=n0,file=$LOG.pcap"
rm -f "$LOG.pcap"

echo "Booting $ARCH on QEMU's own network, for IPv6 (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0 $DUMP" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device ${NIC:-virtio-net-pci},netdev=n0 $DUMP" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi
kill -TERM $peer 2>/dev/null
wait $peer
cat "$LOG.host" 2>/dev/null
grep -q '^host6: ok: [1-9][0-9]* connections, [0-9]* bytes, [1-9][0-9]* datagrams' "$LOG.host" || fail "the host saw nothing over IPv6"

said '\[net\] IPv6: fe80::5054:ff:fe12:3456 on the wire' "the link-local address was not checked and kept"
said '\[net\] IPv6: the router is fe80::2' "QEMU's router was not heard"
said '\[net\] IPv6: this machine is fec0::5054:ff:fe12:3456/64, from a router.s prefix' "no address from the router's prefix (SLAAC)"
said '^\[net6check\] [0-9]+ checks, all passed: this machine is fec0::5054:ff:fe12:3456' "net6check found a fault"
said '^cnet: six: [0-9]+ checks, all passed' "cnet six found a fault (IPv6 from C)"
said '^56 bytes from fec0::2: seq=1' "ping of an IPv6 address was not answered"
said '^ipv6 +fec0::5054:ff:fe12:3456/64.?$' "netinfo did not show the address from the router's prefix"
said '^router6 +fe80::2' "netinfo did not show the router"
grep -a 'IPv6: .* is someone else.s' "$LOG" && fail "an address was given up as someone else's"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
exit 0
