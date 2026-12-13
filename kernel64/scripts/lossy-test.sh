#!/bin/sh
# lossy-test.sh - TCP over a network that loses frames (K35): the
# network service told to drop 10 frames in a hundred, each way
# (`netfilter loss 10`), and this host fetching the 1 MiB file from the
# machine's web server three times with curl - this host's TCP against
# TheTaaJ's, with selective acknowledgments, timestamps and a window
# scale agreed. Every byte must arrive; segments are sent again.
#
#   usage: lossy-test.sh ARCH IMAGE DISK LOG BIG
#
# As http-test.sh: DISK has the site and BIG as www/big.bin.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
BIG=$5
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] && [ -f "$BIG" ] || fail "no test disk at $DISK, or no $BIG"
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

# This host's side: once httpd serves, three fetches, each compared.
rm -f "$LOG" "$LOG.host"
(
    ticks=0
    until grep -aq "httpd: serving /www on port 80" "$LOG" 2>/dev/null || [ $ticks -ge 1800 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    # A fetch that got no answer at all is asked again, twice at most:
    # httpd gives a connection 10 s to send its request, and with a frame
    # in ten lost, a request lost twice or more comes later than that
    # ("sent no request"). That is httpd's rule, and not what is tested.
    # One cut short, or with a wrong byte, is never asked again.
    whole=0
    asked=0
    unheard=0
    rm -f "$LOG.got1" "$LOG.got2" "$LOG.got3"
    for n in 1 2 3; do
        while :; do
            asked=$((asked + 1))
            curl -s --max-time 180 -o "$LOG.got$n" "http://127.0.0.1:$port/big.bin"
            [ $? -eq 52 ] && [ ! -s "$LOG.got$n" ] && [ $unheard -lt 2 ] || break
            unheard=$((unheard + 1))
        done
        cmp -s "$LOG.got$n" "$BIG" && whole=$((whole + 1))
    done
    echo "host: $whole of 3 fetches whole, $unheard asked again" > "$LOG.host"
    # Small ones up to httpd's 6 connections: it ends after them, so the
    # machine is not stopped while the third is still on its way here.
    while [ $asked -lt 6 ]; do
        asked=$((asked + 1))
        curl -s --max-time 60 -o /dev/null "http://127.0.0.1:$port/"
    done
) &
peer=$!

KEYS="$(keys 'netfilter loss 10') ret ~ $(keys 'httpd 80 /www 6') ret see~~:6,connections,served see~~:6,connections,served see~~:6,connections,served see~~:6,connections,served $(keys 'netinfo') ret ~ $(keys 'echo == end ==') ret ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$port-:80"
echo "Booting $ARCH with 10 frames in a hundred lost, each way, and fetching 1 MiB three times (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2>&1
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2>&1
fi
wait $peer
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
cat "$LOG.host" 2>/dev/null
has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '\[net\] 10 frames in a hundred dropped on purpose from now on, each way' "the network service did not take the loss (K35)"
grep -q '^host: 3 of 3 fetches whole, ' "$LOG.host" || fail "not every fetch of the 1 MiB came whole over the lossy network"
has '^httpd: 10\.0\.2\.2 "GET /big\.bin" 200 1048576 bytes' "httpd did not give the 1 MiB whole"
again=$(grep -ao 'segments in, [0-9]* sent again' "$LOG.text" | tail -1 | sed 's/segments in, \([0-9]*\) sent again/\1/')
[ "${again:-0}" -gt 0 ] || fail "no segment was sent again: was anything lost?"
echo "$ARCH: 1 MiB fetched three times, whole, with 10 frames in a hundred lost each way; $again segments sent again"
