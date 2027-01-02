#!/bin/sh
# dhcp-renew-test.sh - a DHCP lease's whole life (TheTaaJ dhcp-renew-1):
# renewed at T1, rebound at T2, dropped at its end, and another taken.
#
#   usage: dhcp-renew-test.sh IMAGE DISK LOG
#
# The PC's card wired to dhcp-wire.py, a DHCP server on this host that
# gives leases of 30 s (QEMU's own gives a day: nothing would happen in
# a test). It answers three renewals, then stops answering: the network
# service must rebind, drop the address at the lease's end and ask
# again from the start - and take the other address it is then given.
# The wire checks what the machine sends and when (LOG.wire); this
# checks what the machine says (LOG), and `netinfo` at the end.
#
# About 90 s of the machine's life after boot: three renewals 15 s
# apart, then 33 s to the end.

set -u
IMAGE=$1
DISK=$2
LOG=$3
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

rm -f "$LOG.ports" "$LOG.wire" "$LOG"
# (Under a memory cap of 256 MiB: it needs a few.)
(ulimit -v 262144 && exec python3 -I "$HERE/dhcp-wire.py" "$LOG.ports" "$LOG.wire" "$LOG") &
peer=$!
trap 'kill -TERM $peer 2>/dev/null' EXIT
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || fail "the DHCP server (dhcp-wire.py) did not start"
read -r ours theirs < "$LOG.ports"

# Each step waited for in the log (ninety seconds at most each), then
# netinfo once the new address is taken.
KEYS="see~~:this,machine,is,10.0.2.15/24 \
see~~:renewed,by,10.0.2.2:,for,31,s \
see~~:renewed,by,10.0.2.2:,for,32,s \
see~~:renewed,by,10.0.2.2:,for,33,s \
see~~:ran,out \
see~~:this,machine,is,10.0.2.16/24,again \
$(keys 'netinfo') ret ~"

echo "Booting x86_64 with its card wired to a DHCP server of 30 s leases (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev socket,id=n0,udp=127.0.0.1:$ours,localaddr=127.0.0.1:$theirs -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60 > /dev/null 2>&1
kill -TERM $peer 2>/dev/null
wait $peer
trap - EXIT
cat "$LOG.wire" 2>/dev/null
grep -q '^dhcp-wire: ok' "$LOG.wire" || fail "the DHCP server saw something wrong, or not all of it"

said '\[net\] the address is DHCP.s, from 10\.0\.2\.2, for 30 s' "the first lease was not taken"
for seconds in 31 32 33; do
    said "\[net\] the lease of 10\.0\.2\.15 renewed by 10\.0\.2\.2: for $seconds s" "the renewal giving $seconds s was not taken"
done
said '\[net\] the lease of 10\.0\.2\.15 ran out, no server having answered: its address, routes and name server dropped; asking for another' "the lease's end was not said"
said '\[net\] this machine is 10\.0\.2\.16/24 again, from 10\.0\.2\.2, for 3600 s' "the new address was not taken"
said '^address  10\.0\.2\.16/24' "netinfo did not show the new address"
# Rebound is never said: nobody answered it.
grep -aq 'rebound by' "$LOG" && fail "a lease was rebound, and nobody answered REBINDING"
[ "$(grep -ac '\[net\] this machine is 10\.0\.2\.15/24 on card' "$LOG")" -eq 1 ] || fail "the network service itself was restarted"
exit 0
