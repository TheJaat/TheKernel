#!/bin/sh
# netkeep-test.sh - interfaces kept across a boot (TheTaaJ net-keep-1,
# docs/design/net-keep.md): /etc/network, written by `route ... --keep`,
# read by the network service at its start and at a card's arrival.
#
#   usage: netkeep-test.sh ISO_DIR DISK LOG
#
# The CD is ISO_DIR's with a menu.cfg of one entry, its command line
# `wifisim` (as settings-net-test.sh makes it): the simulated Wi-Fi
# station is interface 1. The wired card (QEMU's virtio-net, MAC
# 52:54:00:12:34:56) is wired to netkeep-wire.py, the network made by
# hand: router 10.0.2.2, name server 10.0.2.3 (taaj.test), DHCP's
# 10.0.2.15 - and it writes down whether DHCP was asked, pinged, asked a
# name. Five boots on the same disk:
#
#   1. DHCP's at the start. `--keep` on a trial refused; `route address 0
#      10.0.2.50/24 via 10.0.2.2 dns 10.0.2.3 trial 0 --keep` and a route
#      kept (`route add ... --keep`); /etc/network shown; `netsurvive`
#      ends the network service and init starts it again (K59): by hand
#      as before, from the hold, no DHCP asked.
#      The host then adds a line for the Wi-Fi station's MAC.
#   2. By hand from /etc/network at the start: netinfo shows it, the
#      router answers pings, taaj.test resolves through 10.0.2.3, and
#      DHCP is never asked. The station's line is skipped (said); `route
#      address 1 ... trial 0 --keep` on it is refused before anything
#      is set.
#      The host then damages /etc/network and gives its last good copy
#      a line no machine can have (the router off the network).
#   3. The file damaged (said, with its line), the last good copy read,
#      its line skipped (said): DHCP's 10.0.2.15. Kept by hand again
#      (the client, too, falls back to the last good copy and writes
#      both), then `route address 0 dhcp trial 0 --keep`: its line gone.
#   4. DHCP's at the start: nothing kept.
#   5. Another MAC on the virtio card (QEMU's own network), and a USB
#      adapter (QEMU's usb-net) added after the start, whose line the
#      host wrote: the virtio card is DHCP's (the line for 52:54:00:12:
#      34:56 is not its card's), the adapter is set by hand from the file,
#      no DHCP asked.
#
# Logs: LOG.1 ... LOG.5; the wire's: LOG.N.wire.

set -u
ISO_DIR=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
MKISO=${MKISO:-$ROOT/tools/mkiso/target/release/mkiso}
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
CARD=52:54:00:12:34:56
STATION=02:54:61:61:4a:01
OTHER=52:54:00:aa:bb:cc
ADAPTER=52:54:00:12:34:57

peer=
boot=0
trap 'kill -TERM $peer 2>/dev/null' EXIT

fail() {
    echo "FAIL: $1 (log: $LOG.$boot)"
    exit 1
}

# said BOOT PATTERN WHY
said() {
    grep -aEq "$2" "$LOG.$1.text" || { boot=$1; fail "$3"; }
}

# unsaid BOOT PATTERN WHY
unsaid() {
    grep -aEq "$2" "$LOG.$1.text" && { boot=$1; fail "$3"; }
    return 0
}

# (Run inside $(...): a failure stops the whole script, not only the
# subshell - its FAIL would otherwise be typed as keys.)
keys() {
    python3 -I "$HERE/key-names.py" "$1" || { echo "FAIL: no keys for: $1" >&2; kill -TERM $$; exit 1; }
}

step() { # step COMMAND: typed, then waited for
    printf '%s ret ~ ' "$(keys "$1")"
}

# The wire (Python): on a machine with systemd, held to 1 GiB, so that a
# fault in it cannot take the host's memory. It closes the descriptors
# it is given beyond the first three (a test lock's).
wire() {
    rm -f "$LOG.$1.ports" "$LOG.$1.wire"
    if systemd-run --user --scope -q true 2>/dev/null; then
        systemd-run --user --scope -q -p MemoryMax=1G python3 -I "$HERE/netkeep-wire.py" "$LOG.$1.ports" "$LOG.$1.wire" &
    else
        python3 -I "$HERE/netkeep-wire.py" "$LOG.$1.ports" "$LOG.$1.wire" &
    fi
    peer=$!
    ticks=0
    until [ -s "$LOG.$1.ports" ] || [ $ticks -ge 50 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    [ -s "$LOG.$1.ports" ] || { boot=$1; fail "the network made by hand (netkeep-wire.py) did not start"; }
    read -r ours theirs < "$LOG.$1.ports"
}

# boot N KEYS [QEMU_ARGS]: boot N on the disk, the card wired to a new
# wire unless QEMU_ARGS are given.
boot() {
    if [ $# -ge 3 ]; then
        args=$3
    else
        wire "$1"
        args="-netdev socket,id=n0,udp=127.0.0.1:$ours,localaddr=127.0.0.1:$theirs -device virtio-net-pci,netdev=n0"
    fi
    rm -f "$LOG.$1" "$LOG.$1.text"
    DISK="$DISK" SMP=1 KEYS="$2" QEMU_ARGS="$args" "$HERE/qemu-boot.sh" "$WORK/net.iso" "$LOG.$1" 300 > /dev/null 2>&1
    if [ -n "$peer" ]; then
        kill -TERM $peer 2>/dev/null
        wait $peer 2>/dev/null
        peer=
    fi
    tr -d '\r' < "$LOG.$1" > "$LOG.$1.text"
}

# put NAME TEXT: /etc/NAME on the disk, as the host writes it.
put() {
    printf '%s' "$2" > "$WORK/put"
    "$TFSTOOL" put "$DISK" "etc/$1" "$WORK/put" > /dev/null || fail "cannot put /etc/$1 on the disk"
}

[ -f "$DISK" ] || { boot=1; fail "no test disk at $DISK"; }
WORK=$LOG.work
rm -rf "$WORK"
mkdir -p "$WORK/iso"
cp -r "$ISO_DIR"/. "$WORK/iso/"
printf '# netkeep-test.sh: the simulated Wi-Fi card, interface 1 (net-keep-1)\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | wifisim\n' > "$WORK/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$WORK/net.iso" "$WORK/iso" > /dev/null || { boot=1; fail "cannot make the CD"; }
rm -rf "$WORK/iso"
"$TFSTOOL" rm "$DISK" etc/network > /dev/null 2>&1
"$TFSTOOL" rm "$DISK" etc/network.good > /dev/null 2>&1

START="see~~:this,machine,is see~~:a,simulated,Wi-Fi,card"

# 1. Kept by hand; the service restarted.
echo "Booting: kept by hand, and the network service started again (log: $LOG.1)..."
boot 1 "$START \
$(step 'route address 0 10.0.2.50/24 via 10.0.2.2 dns 10.0.2.3 trial 30 --keep')\
$(step 'route address 0 10.0.2.50/24 via 10.0.2.2 dns 10.0.2.3 trial 0 --keep')\
$(step 'route add 10.77.0.0/16 via 10.0.2.2 on 0 --keep')\
$(step 'cat /etc/network')\
$(keys 'netsurvive') ret ~~ \
$(step 'netinfo')\
$(step 'echo boot one checked')"
said 1 '^\[net\] kept interfaces: no /etc/network, 0 cards' "the service did not say there was no /etc/network"
said 1 '^\[net\] this machine is 10\.0\.2\.15/24 on card' "DHCP's address was not taken at the start"
said 1 '^route: a change on trial is kept with `route address 0 keep --keep` once it works' "--keep on a trial was not refused"
said 1 "^route: interface 0 \($CARD\) kept in /etc/network: by hand, 0 routes, also after a restart" "the address by hand was not kept"
said 1 '^route: kept with no trial: if it cuts this machine off' "trial 0 --keep did not say what it risks"
said 1 "^route: interface 0 \($CARD\) kept in /etc/network: by hand, 1 route, also after a restart" "the route was not kept"
said 1 "^interface $CARD address 10\.0\.2\.50/24 router 10\.0\.2\.2 dns 10\.0\.2\.3 route 10\.77\.0\.0/16 via 10\.0\.2\.2\s*$" "/etc/network does not hold the line kept"
said 1 '^\[net\] asked to end \(K59' "netsurvive did not have the network service end (K59)"
said 1 "^\[net\] interface 0 \($CARD\): by hand as before the restart: 10\.0\.2\.50/24, router 10\.0\.2\.2, name server 10\.0\.2\.3, 1 kept route" "after the restart, the address by hand did not come back from the hold"
said 1 '^\[net\] the address is set by hand; the name server is 10\.0\.2\.3' "after the restart, the service did not say the address is by hand"
said 1 '^\[netsurvive\] [0-9]+ checks, all passed' "netsurvive found something wrong"
said 1 '^address  10\.0\.2\.50/24' "netinfo did not show the address by hand after the restart"
said 1 '^boot one checked' "the first boot did not run to its end"
# DHCP once, at the start: after the restart, by hand, neither a
# DISCOVER nor the last lease asked back (INIT-REBOOT's REQUEST).
[ "$(grep -c '^dhcp DISCOVER' "$LOG.1.wire")" -eq 1 ] && [ "$(grep -c '^dhcp REQUEST' "$LOG.1.wire")" -eq 1 ] \
    || { boot=1; fail "DHCP was asked other than once, at the start ($(grep -c '^dhcp ' "$LOG.1.wire") messages): after the restart, by hand, it must not be"; }

# The host: a line for the Wi-Fi station's MAC.
"$TFSTOOL" get "$DISK" etc/network > "$WORK/network" || fail "cannot read /etc/network from the disk"
put network "$(cat "$WORK/network")
interface $STATION address 192.168.50.77/24
"

# 2. By hand from the file.
echo "Booting: by hand from /etc/network (log: $LOG.2)..."
boot 2 "$START \
$(step 'netinfo')\
$(keys 'ping 10.0.2.2 2') ret ~~ \
$(step 'cnet resolve taaj.test')\
$(step 'route address 1 192.168.50.77/24 trial 0 --keep')\
$(step 'echo boot two checked')"
said 2 '^\[net\] kept interfaces: /etc/network, 2 cards' "the service did not read /etc/network"
said 2 "^\[net\] interface 0 \($CARD\): by hand from /etc/network: 10\.0\.2\.50/24, router 10\.0\.2\.2, name server 10\.0\.2\.3, 1 route" "the address by hand was not taken from /etc/network"
said 2 '^\[net\] this machine is 10\.0\.2\.50/24 on card' "the machine did not start at the address kept"
said 2 "^\[net\] interface 1 \($STATION\): its line in /etc/network is skipped: the Wi-Fi station's address is not kept" "the Wi-Fi station's line was not skipped"
said 2 '^address  10\.0\.2\.50/24' "netinfo did not show the address kept"
said 2 '^ipv4     interface 0 set by hand, name server 10\.0\.2\.3' "netinfo did not say interface 0 is set by hand"
said 2 '^route +10\.77\.0\.0/16 +by way of 10\.0\.2\.2 on 0, admin' "netinfo did not show the route kept"
said 2 '^2 sent to 10\.0\.2\.2, 2 answered' "the router did not answer pings from the address kept"
said 2 '^cnet: taaj\.test is 10\.0\.2\.99' "taaj.test did not resolve through the name server kept"
said 2 "^route: not kept: a Wi-Fi interface's address is not kept" "keeping the Wi-Fi station's address was not refused"
unsaid 2 "^route: interface 1 is 192\.168\.50\.77" "the Wi-Fi station's address was changed though it could not be kept"
said 2 '^boot two checked' "the second boot did not run to its end"
grep -q '^dhcp ' "$LOG.2.wire" && { boot=2; fail "DHCP was asked for an interface kept by hand"; }
grep -q '^ping 10\.0\.2\.50$' "$LOG.2.wire" || { boot=2; fail "the pings did not come from 10.0.2.50"; }
grep -q '^dns taaj\.test 10\.0\.2\.50$' "$LOG.2.wire" || { boot=2; fail "the name was not asked of 10.0.2.3"; }

# The host: the file damaged; its last good copy's line one no machine
# can have.
put network "interface nonsense
"
put network.good "interface $CARD address 10.0.2.50/24 router 10.9.9.9
"

# 3. Damaged: DHCP's; kept again; back to DHCP, kept.
echo "Booting: /etc/network damaged (log: $LOG.3)..."
boot 3 "$START \
$(step 'route address 0 10.0.2.50/24 via 10.0.2.2 dns 10.0.2.3 trial 0 --keep')\
$(step 'route address 0 dhcp trial 0 --keep')\
$(step 'cat /etc/network')\
$(step 'echo boot three checked')"
said 3 '^\[net\] /etc/network, line 1: .*: damaged' "the damaged file was not said, with its line"
said 3 '^\[net\] kept interfaces: the last good copy, /etc/network\.good, 1 card' "the last good copy was not read"
said 3 "^\[net\] interface 0 \($CARD\): its line in /etc/network is skipped: .*; DHCP for it" "the line no machine can have was not skipped"
said 3 '^\[net\] this machine is 10\.0\.2\.15/24 on card' "the machine did not take DHCP's address"
said 3 '^route: /etc/network, line 1: .*: damaged - the last good copy, /etc/network\.good, changed and written as both' "route did not say it kept from the last good copy"
said 3 "^route: interface 0 \($CARD\) kept in /etc/network: by hand, 0 routes" "the address by hand was not kept again"
said 3 "^route: interface 0 \($CARD\) is DHCP's: its line in /etc/network taken away" "back to DHCP, the line was not taken away"
said 3 '^boot three checked' "the third boot did not run to its end"
grep -q '^dhcp DISCOVER' "$LOG.3.wire" || { boot=3; fail "DHCP was not asked"; }
"$TFSTOOL" get "$DISK" etc/network > "$WORK/network" || fail "cannot read /etc/network from the disk"
grep -q '^interface' "$WORK/network" && { boot=3; fail "/etc/network still keeps a card after going back to DHCP"; }
"$TFSTOOL" get "$DISK" etc/network.good | cmp -s - "$WORK/network" || { boot=3; fail "/etc/network.good is not /etc/network"; }

# 4. DHCP's.
echo "Booting: DHCP's again (log: $LOG.4)..."
boot 4 "$START $(step 'echo boot four checked')"
said 4 '^\[net\] kept interfaces: /etc/network, 0 cards' "the file kept was not read"
said 4 '^\[net\] this machine is 10\.0\.2\.15/24 on card' "the machine did not take DHCP's address"
said 4 '^\[net\] the address is DHCP.s' "the address is not DHCP's"
unsaid 4 'by hand from /etc/network' "an interface was set by hand from the file"
said 4 '^boot four checked' "the fourth boot did not run to its end"
grep -q '^dhcp DISCOVER' "$LOG.4.wire" || { boot=4; fail "DHCP was not asked"; }

# 5. Another card; a USB adapter whose line the host wrote.
put network "# written by netkeep-test.sh
interface $CARD address 10.0.2.50/24 router 10.0.2.2
interface $ADAPTER address 192.168.7.50/24 router 192.168.7.2 dns 192.168.7.3
"
echo "Booting: another card, and a USB adapter kept (log: $LOG.5)..."
boot 5 "$START \
!device_add,usb-net+bus=xhci.0+netdev=u0+mac=$ADAPTER+id=usbnet1 see~~:a,USB,adapter \
see~~:set,by,hand:,no,DHCP,asked \
$(step 'netinfo')\
$(step 'echo boot five checked')" \
"-netdev user,id=n0 -device virtio-net-pci,netdev=n0,mac=$OTHER -device qemu-xhci,id=xhci -netdev user,id=u0,net=192.168.7.0/24"
said 5 '^\[net\] kept interfaces: /etc/network, 2 cards' "the host's file was not read"
said 5 "^\[net\] this machine is 10\.0\.2\.15/24 on card" "the other card did not take DHCP's address"
unsaid 5 "^\[net\] interface 0 \(" "the virtio card was set from a line not its card's"
said 5 "^\[net\] interface [0-9] \($ADAPTER\): by hand from /etc/network: 192\.168\.7\.50/24, router 192\.168\.7\.2, name server 192\.168\.7\.3, 0 routes" "the USB adapter was not set by hand from the file"
said 5 "^\[net\] the USB adapter's address is set by hand: no DHCP asked" "DHCP was asked for the USB adapter kept by hand"
said 5 "^interface [0-9] up $ADAPTER 192\.168\.7\.50/24 router 192\.168\.7\.2" "netinfo did not show the adapter's address"
said 5 "^ipv4     interface [0-9] set by hand, name server 192\.168\.7\.3" "netinfo did not say the adapter is set by hand"
said 5 '^boot five checked' "the fifth boot did not run to its end"

# No program this test drives panicked or was killed - but for the
# network service's deaths netsurvive asks for (net.admin's CRASH, K148),
# each said "asked to crash" by net itself.
for n in 1 2 3 4 5; do
    grep -aE '"(net|route|netinfo|netsurvive|cnet|ping)" (killed|stopped)' "$LOG.$n.text" && { boot=$n; fail "a program this test drives was killed"; }
    [ "$(grep -ac 'panicked' "$LOG.$n.text")" -le "$(grep -ac '^\[net\] asked to crash (abi::net::CRASH)' "$LOG.$n.text")" ] \
        || { boot=$n; fail "a program this test drives panicked"; }
done
rm -rf "$WORK"
echo "netkeep-test: kept by hand, back after a restart and a boot; damage fell back to DHCP; DHCP's again; a USB adapter kept"
