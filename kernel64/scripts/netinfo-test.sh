#!/bin/sh
# netinfo-test.sh - the interfaces and the routing table, shown and
# changed from a program (K209). One card on QEMU's own network,
# 10.0.2.0/24, its router 10.0.2.2. The far end pinged is this host's
# own address, off that network: QEMU sends a guest's echo on to it
# through an ICMP socket of its own (allowed here by
# net.ipv4.ping_group_range), so the answer comes back only if the
# packet went to the router - by way of the default, or of a route set.
#
#   netinfo                          the interfaces and the table
#   ping FAR 1                       answered, by way of the default
#   route default none               no default (route: net.admin)
#   ping FAR 1                       no route
#   netinfo route add FAR/32 ...     refused: netinfo is given "net"
#   route add FAR/32 via 10.0.2.2    a route set
#   route                            the table, with it
#   ping FAR 1                       answered, by way of it
#   route del FAR/32                 taken away
#   ping FAR 1                       no route again
#   route default 10.0.2.3           an admin's router, not the lease's
#   (x86_64: the link dropped and back: DHCP asked again, and its
#   lease's router, 10.0.2.2, does not replace the admin's)
#   route                            the default still 10.0.2.3, admin
#   route default dhcp               the lease's again
#   route                            10.0.2.2, dhcp
#   ping FAR 1                       answered
#
# The table says where each line came from (link, dhcp, admin).
#
#   usage: netinfo-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE the ISO) or aarch64 (IMAGE the kernel).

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
FAR=$(hostname -I 2>/dev/null | awk '{print $1}')
case "$FAR" in
    [0-9]*.[0-9]*.[0-9]*.[0-9]*) ;;
    *) fail "this host has no IPv4 address to ping" ;;
esac
case "$FAR" in
    10.0.2.*) fail "this host's address $FAR is on the guest's own network: not a far end" ;;
esac
step() { # step COMMAND: typed, then waited for
    printf '%s ret ~ ' "$(keys "$1")"
}
# The link dropped and back, through QEMU's monitor (as net-test.sh; the
# AArch64 boot has none): the service asks DHCP again.
LINK=
[ "$ARCH" = aarch64 ] || LINK="!set_link,n0,off see:the,link,is,down !set_link,n0,on see~~:is,10.0.2.15/24,again "
KEYS="see~~:this,machine,is $(keys 'cd bin') ret ~ \
$(step 'netinfo')\
$(step "ping $FAR 1")\
$(step 'route default none')\
$(step "ping $FAR 1")\
$(step "netinfo route add $FAR/32 via 10.0.2.2")\
$(step "route add $FAR/32 via 10.0.2.2")\
$(step 'route')\
$(step "ping $FAR 1")\
$(step "route del $FAR/32")\
$(step "ping $FAR 1")\
$(step 'route default 10.0.2.3')\
$LINK\
$(step 'route')\
$(step 'route default dhcp')\
$(step 'route')\
$(step "ping $FAR 1")\
$(step 'echo == end ==')"

echo "Booting $ARCH with one card; the far end is this host, $FAR (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev user,id=n0 -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2>&1
else
    DISK="$DISK" KEYS="$KEYS" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
F=$(echo "$FAR" | sed 's/\./\\./g')
# A line of the route table, not a route command as typed: the echo of a
# typed "route add ..." or "route default none" starts with "route" too,
# and lands alone on its line when the kernel writes after the prompt
# (night-c1, aarch64: "taaj:/bin> [net] IPv6: ..." then "route default
# none"). A table line always says how its network is reached.
TABLE='^route +[^ ]+ +(by way of|straight on) '

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
# netinfo: the interface and the table.
has '^interface 0 up 52:54:00:12:34:56 10\.0\.2\.15/24 router 10\.0\.2\.2, mtu 1500, frames [1-9][0-9]* in, [1-9][0-9]* out$' \
    "netinfo did not show the interface: its card, address, router, MTU, link and frames"
has '^route +10\.0\.2\.0/24 +straight on 0, link$' "netinfo did not show the card's network in the table"
has '^route +default +by way of 10\.0\.2\.2 on 0, dhcp$' "netinfo did not show the lease's default"

# What each ping, and each change, came to - in the order they ran.
ORDER=$(grep -aE "^[0-9]+ bytes from $F: seq=|^ping: |^no answer from $F|^$F cannot be reached|^(route|netinfo): " "$LOG.text" \
    | sed -E "s/^[0-9]+ bytes from $F: .*/answered/; s/^ping: that address is not on this network.*/no route/; s/^no answer from .*/no answer/; s/^$F cannot be reached.*/unreachable/" \
    | tr '\n' '|')
echo "in order: $ORDER"
WANT="answered|route: no default on 0|no route|netinfo: refused: only a program given net.admin may do that (a port below 1024, the filter, or the routes)|route: $FAR/32 by way of 10.0.2.2 on 0, set|answered|route: $FAR/32 taken away|no route|route: default by way of 10.0.2.3 on 0|route: the default on 0 is its lease's again|answered|"
[ "$ORDER" = "$WANT" ] || fail "the pings and changes did not come to: $WANT"

# The table with the route set, the longest first.
has "^route +$F/32 +by way of 10\.0\.2\.2 on 0, admin$" "route did not show the route set, an admin's"
LINES=$(grep -aE "$TABLE" "$LOG.text" | sed -n '/\/32 /,$p' | head -2 | sed -E 's/ +/ /g' | tr '\n' '|')
[ "$LINES" = "route $FAR/32 by way of 10.0.2.2 on 0, admin|route 10.0.2.0/24 straight on 0, link|" ] \
    || fail "the route set is not first in the table, before the card's network: $LINES"
# The service's own account of each change; none for the refused one.
# Its lines anywhere on a line, by net's own "[net] " (test-robust-1):
# the service writes them while route ends and the shell writes its
# prompt, so on AArch64 one can follow "taaj:/> " - or land in the next
# line typed - as the kernel's do (night-c1, above).
has "\[net\] no router on interface 0 from now on" "the service did not say the default went"
has "\[net\] a route set: $F/32 by way of 10\.0\.2\.2, out of interface 0$" "the service did not say the route was set"
has "\[net\] the route to $F/32 taken away$" "the service did not say the route went"
has "\[net\] interface 0's router is 10\.0\.2\.3 from now on$" "the service did not say an admin set the router"
has "\[net\] interface 0's router is its lease's again: 10\.0\.2\.2$" "the service did not go back to the lease's router"
# Each default the table showed, in order: the lease's, the admin's (on
# x86_64 after a new lease), the lease's again.
DEFAULTS=$(grep -aE '^route +default +by way of ' "$LOG.text" | sed -E 's/^route +default +by way of ([0-9.]+) on 0, (dhcp|admin)$/\2 \1/' | tr '\n' '|')
[ "$DEFAULTS" = "dhcp 10.0.2.2|admin 10.0.2.3|dhcp 10.0.2.2|" ] || fail "the defaults shown were not the lease's, the admin's, the lease's: $DEFAULTS"
if [ "$ARCH" = x86_64 ]; then
    has '^\[net\] the link is down' "the link was not dropped"
    has '^\[net\] this machine is 10\.0\.2\.15/24 again, from ' "no new lease when the link came back"
    has '^\[net\] the router an admin set, 10\.0\.2\.3, is kept over the lease.s \(10\.0\.2\.2\)$' \
        "a new lease replaced the router an admin set"
    # The admin's default shown after the lease, not before.
    awk '/this machine is 10\.0\.2\.15\/24 again/ { lease = 1 } lease && /^route +default +by way of 10\.0\.2\.3 on 0, admin$/ { found = 1 } END { exit !found }' "$LOG.text" \
        || fail "after the new lease, the table did not show the admin's router"
fi
[ "$(grep -acE '\[net\] a route set' "$LOG.text")" = 1 ] || fail "a route was set more than once: the refused one too?"
grep -aE "^interface |$TABLE|^\\[net\\] (a route|the route|no router|interface 0|the router an admin|this machine is .* again)" "$LOG.text" | head -24
echo "$ARCH: netinfo showed the interface and the table, each line's origin; a route set by net.admin's program carried a ping the default no longer did, and with it taken away the ping had no route; an admin's router outlasted a new lease (x86_64), and let go was the lease's again; netinfo, given only net, was refused"
