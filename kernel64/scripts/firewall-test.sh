#!/bin/sh
# firewall-test.sh - the stateful firewall's test (K305,
# docs/design/firewall.md section 14).
#
#   usage: firewall-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for ip-test.sh. Two boots on the same disk:
#
#   1. The card wired to firewall-peer.py, the network's router made by
#      hand. The machine asks it for each step with `udpsend 10.0.2.2
#      9000 STEP`, and its answer says how the step went:
#        - cnet serve on 8000 (a plain "net" listener): a SYN to it, a
#          datagram to it and a SYN to 8001 (nobody) get no answer at
#          all, and the firewall logs the drops;
#        - `netfilter in accept tcp port 8000`: a SYN to it is answered;
#          `netfilter in reject tcp port 8001`: a SYN there gets a RST;
#        - a connection out (tcpsend to a port the router has closed)
#          and its answer, the RST, in;
#        - `netfilter out drop tcp to 10.0.2.2 port 5001`: tcpsend there
#          fails at once, and nothing reaches the router;
#        - a connection to tcpecho (net.admin) made; 3000 SYNs from
#          made-up sources to 8000; `netfilter status` shows the table
#          within its room, flows evicted; the connection still echoes.
#      Log: LOG; the router's verdict: LOG.peer
#   2. Started again on the same disk (QEMU's own network): the rules
#      typed in the first boot are read from /etc/firewall and listed.
#      Log: LOG.again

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

keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g' -e 's/\./dot/g'
}

# boot LOG NETDEV KEYS
boot() {
    if [ "$ARCH" = aarch64 ]; then
        KEYS="$3" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $2 -device virtio-net-device,netdev=n0" \
            "$HERE/aarch64-boot.sh" "$IMAGE" "$1" 60
    else
        DISK="$DISK" SMP=1 KEYS="$3" QEMU_ARGS="-netdev $2 -device ${NIC:-virtio-net-pci},netdev=n0" \
            "$HERE/qemu-boot.sh" "$IMAGE" "$1" 60
    fi
}

said() {
    grep -aEq "$2" "$1" || { LOG=$1; fail "$3"; }
}

# The router is Python: on a machine with systemd, held to 1 GiB, so
# that a fault in it cannot take the host's memory.
if systemd-run --user --scope -q true 2>/dev/null; then
    set -- systemd-run --user --scope -q -p MemoryMax=1G python3 -I
else
    set -- python3 -I
fi
rm -f "$LOG.ports" "$LOG.peer"
"$@" "$HERE/firewall-peer.py" "$LOG.ports" "$LOG.peer" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the router made by hand did not start"; }
read -r ours theirs < "$LOG.ports"

step() {
    echo "$(keys "udpsend 10.0.2.2 9000 $1") ret ~"
}
KEYS="$(keys 'tcpecho 7 1') spc shift-7 ret ~ $(keys 'cnet serve 8000 1') spc shift-7 ret see~~:8000,is,opened,through \
$(step closed) \
$(keys 'netfilter in accept tcp port 8000') ret ~ $(keys 'netfilter in reject tcp port 8001') ret ~ $(step open) \
$(keys 'tcpsend 10.0.2.2 5000') ret ~ \
$(keys 'netfilter out drop tcp to 10.0.2.2 port 5001') ret ~ $(keys 'tcpsend 10.0.2.2 5001') ret ~ $(step out) \
$(step flood) $(keys 'netfilter status') ret ~ $(step survive) \
$(keys 'netfilter') ret ~ $(keys 'echo firewall checked') ret ~"

echo "Booting $ARCH with its card wired to a router made by hand (log: $LOG)..."
boot "$LOG" "socket,id=n0,udp=127.0.0.1:$ours,localaddr=127.0.0.1:$theirs" "$KEYS"
kill -TERM $peer 2>/dev/null
wait $peer
cat "$LOG.peer" 2>/dev/null

said "$LOG" '\[net\] firewall: the built-in rules \(no rules file\), 2 rules' "the firewall did not start with its built-in rules"
said "$LOG" '\[net\] this machine is 10\.0\.2\.15/24' "the network service did not start"
said "$LOG" "\[net\] firewall: tcp port 8000 is opened through \"net\"" "the service did not say cnet serve's port is closed from outside"
said "$LOG" 'udpsend: .*firewall-peer: closed ok' "what nobody opened was answered (the router: $(cat "$LOG.peer" 2>/dev/null))"
said "$LOG" '\[net\] firewall: dropped in tcp 10\.0\.2\.2:40000 > 10\.0\.2\.15:8000 on 0 \(policy\)' "the firewall did not log the SYN it dropped"
said "$LOG" 'udpsend: .*firewall-peer: open ok' "a rule's port was not opened, or reject did not answer a RST"
said "$LOG" '^tcpsend: 10\.0\.2\.2:5000: nothing is listening on that port there' "the answer to a connection out (a RST) did not come in"
# (The stack asks the firewall before the SYN: refused at once, as
# NO_ROUTE - not left waiting for an answer that cannot come.)
said "$LOG" "^tcpsend: 10\.0\.2\.2:5001: that address is not on this network, and there is no way out of it" "tcpsend to a port the rules keep it from did not fail at once"
said "$LOG" 'udpsend: .*firewall-peer: out ok' "a connection out went past an out drop rule"
said "$LOG" 'udpsend: .*firewall-peer: flood ok' "the connection to tcpecho was not made before the flood"
said "$LOG" '^netfilter: 5 rules; flows [0-9]+ \([0-9]+ opening\) of 4096' "netfilter status did not say the table"
said "$LOG" '^netfilter: dropped by the policy [1-9]' "netfilter status did not count the policy's drops"
said "$LOG" 'evicted [1-9][0-9]*' "3000 SYNs evicted no flow"
said "$LOG" 'udpsend: .*firewall-peer: survive ok' "after the SYN flood, the connection made before it did not work"
said "$LOG" '^netfilter: in accept tcp port 8000 - [1-9]' "netfilter did not list the rule with its count"
said "$LOG" '^firewall checked' "the test did not run to its end"
grep -q '^peer: ok' "$LOG.peer" || fail "the router made by hand saw something wrong"

echo "Booting it again on the same disk (log: $LOG.again)..."
boot "$LOG.again" "user,id=n0" "$(keys 'netfilter') ret ~ $(keys 'echo firewall kept') ret ~"
said "$LOG.again" '\[net\] firewall: the rules of /etc/firewall, 5 rules' "the rules were not read from /etc/firewall at the start"
said "$LOG.again" '^netfilter: in accept tcp port 8000' "the rule for 8000 was not kept"
said "$LOG.again" '^netfilter: out drop tcp to 10\.0\.2\.2 port 5001' "the out rule was not kept"
said "$LOG.again" '^firewall kept' "the second boot did not run to its end"
echo "firewall test passed"
