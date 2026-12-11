#!/bin/sh
# net-usb-test.sh - the network through a USB adapter that comes and goes
# (TheTaaJ net-usb-1).
#
#   usage: net-usb-test.sh ISO DISK LOG
#
# One boot of QEMU's PC with an xHCI controller and QEMU's usb-net on it
# as the machine's only network card - no PCI card at all, so the network
# service starts for the USB bus alone (`when card usb`) and waits for
# the adapter ("nic.usb", usbnet's) instead of ending. On the machine:
#
#   (net)                     the adapter found; DHCP gives it an address
#   cnet send 10.0.2.2 PORT   a TCP connection to this host, which sends
#                             back what it was sent
#   device_del (monitor)      the adapter pulled out: its link down
#   device_add (monitor)      another adapter (another MAC address) on the
#                             same network: usbnet starts again, net drops
#                             the old interface and gives it to the new
#                             one, and DHCP an address again
#   cnet send 10.0.2.2 PORT   through the new adapter
#
# The host side is a little echo server here. It closes every descriptor
# it was given beyond the first three - the test lock's among them - and
# is stopped however this script ends (a trap).

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

echo_server=
trap 'kill -TERM $echo_server 2>/dev/null' EXIT
rm -f "$LOG.port"
python3 -I -c '
import os, signal, socket, sys
os.closerange(3, os.sysconf("SC_OPEN_MAX"))
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
server = socket.socket()
server.bind(("127.0.0.1", 0))
server.listen(4)
with open(sys.argv[1], "w") as f:
    f.write(f"{server.getsockname()[1]}\n")
while True:
    connection, _ = server.accept()
    connection.settimeout(10)
    data = b""
    try:
        while True:
            piece = connection.recv(4096)
            if not piece:
                break
            data += piece
        connection.sendall(data)
    except OSError:
        pass
    connection.close()
' "$LOG.port" &
echo_server=$!
ticks=0
until [ -s "$LOG.port" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.port" ] || fail "the echo server did not start"
read -r port < "$LOG.port"

FIRST=52:54:00:12:34:58
SECOND=52:54:00:12:34:59
KEYS="see~~:adapter,$FIRST,is $(keys "cnet send 10.0.2.2 $port over usb") ret ~ \
!device_del,usbnet1 see~~:adapter's,link,is,down \
!device_add,usb-net+bus=xhci.0+netdev=u0+mac=$SECOND+id=usbnet2 see~~:adapter,$SECOND,is \
$(keys "cnet send 10.0.2.2 $port again") ret ~"

echo "Booting with a USB network adapter as the only card (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$KEYS" QEMU_ARGS="-device qemu-xhci,id=xhci -netdev user,id=u0 -device usb-net,bus=xhci.0,netdev=u0,mac=$FIRST,id=usbnet1" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 90

said '\[net\] no network card.s driver: waiting for a USB adapter' "net did not wait for a USB adapter on a machine with no card"
said "\[net\] a USB adapter $FIRST" "net did not take the USB adapter"
said "\[net\] the USB adapter $FIRST is 10\.0\.2\.15/24" "DHCP gave the USB adapter no address"
said '^cnet: connected to 10\.0\.2\.2:[0-9]+ from port [0-9]+' "no TCP connection to the host through the USB adapter"
said '^over usb\s*$' "what went to the host did not come back"
said "\[net\] the USB adapter.s link is down" "the adapter pulled out, and net did not see its link go"
said '\[net\] the USB adapter has gone: its interface dropped' "another adapter, and net did not drop the old one's interface"
said "\[net\] a USB adapter $SECOND" "net did not take the second adapter"
said "\[net\] the USB adapter $SECOND is 10\.0\.2\.15/24" "DHCP gave the second adapter no address"
said '^again\s*$' "nothing came back through the second adapter"
grep -a "^\[net\] .*USB adapter\|^cnet: " "$LOG"
echo "net-usb-test: the adapter found, used, pulled out, and another found and used"
