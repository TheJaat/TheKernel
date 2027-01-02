#!/bin/sh
# wireguard-test.sh - WireGuard (wireguard-1) against Linux's own: a
# tunnel between the machine and a `wireguard` interface of this host's
# kernel, through QEMU's own network.
#
#   usage: wireguard-test.sh IMAGE DISK LOG
#
# Everything runs in a network namespace of its own, made by an
# unprivileged user (`unshare -rn`): Linux's wg0 and wg1 are made there,
# and QEMU's user network reaches them as 10.0.2.2 - nothing of this
# host's own network is touched. Needs Linux's WireGuard module (loaded:
# /sys/module/wireguard) and wireguard-tools' `wg` (WG, default `wg` on
# the PATH); without either it FAILS - it is not skipped.
#
# Keys are made here, for this run alone (`wg genkey`): none is in the
# tree. The machine's tunnels:
#
#   good   10.99.0.2/24 <-> Linux's wg0 (10.99.0.1) at 10.0.2.2:51820,
#          with a preshared key
#   wrong  the same peer, with a private key wg0 does not know
#   all    as good, AllowedIPs 0.0.0.0/0: everything through the tunnel
#
# Typed at the machine's shell:
#
#   service start wireguard         started when asked
#   netfilter in accept udp port 51820   the tunnel's port open: since
#                                   firewall-1, nothing from outside
#                                   reaches a port opened through "net"
#                                   (mak-hand-1: without it, wg0 moved
#                                   to 51822 and wg1's handshake were
#                                   dropped by the firewall, not
#                                   followed and dropped by wireguard)
#   wg import good good.conf        refused: the keyring is locked
#   keyring unlock < /pass          the system ring made
#   wg import good good.conf ...    the three kept (their keys sealed)
#   wg up good                      its address, its route
#   ping 10.99.0.1 3                through the tunnel: the handshake
#   tcpsend 10.99.0.1 7777 fill 300000   there and back, through it
#   wg set rekey-after 5            REKEY_AFTER_TIME shortened
#   ping 10.99.0.1 12               a new session while it pings
#   (meanwhile this script moves wg0 to port 51822: the machine follows
#   it - roaming - and has wg1, a key it does not know, send it a
#   handshake: dropped)
#   ping 10.99.0.1 3                still through (wg0 back at 51820 by
#                                   then, followed again)
#   wg show                         no private or preshared key in it
#   wg down good; wg up wrong       the handshake refused by Linux
#   ping 10.99.0.1 2                no answer
#   wg down wrong; wg up all        everything through the tunnel
#   ping 10.99.0.1 1                through
#   ping 198.51.100.7 1             through too (Linux drops it there)
#   service stop wireguard          the card gone: the kill switch
#   ping 198.51.100.7 1             no answer, and nothing sent in clear
#   service start wireguard; wg down all   the routes taken away
#   ping 10.0.2.2 1                 the network as before

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
WG=${WG:-wg}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

# Inside the namespace: the rest of this script.
if [ "${WIREGUARD_TEST_INSIDE:-}" != yes ]; then
    [ -d /sys/module/wireguard ] || fail "Linux's WireGuard module is not loaded (/sys/module/wireguard): the test needs it"
    command -v "$WG" > /dev/null 2>&1 || fail "no wg ($WG): the test needs wireguard-tools' wg (WG=PATH)"
    command -v ip > /dev/null 2>&1 || fail "no ip (iproute2)"
    WIREGUARD_TEST_INSIDE=yes exec unshare -rn "$0" "$@"
fi

ip link set lo up || fail "lo cannot be brought up in the namespace"
# (Not "$LOG".*: the disk is "$LOG.disk".)
rm -rf "$LOG" "$LOG.echo" "$LOG.host" "$LOG.pcap" "$LOG.wg0" "$LOG.work"
WORK="$LOG.work"
mkdir -p "$WORK"
umask 077
"$WG" genkey > "$WORK/linux.key"
"$WG" genkey > "$WORK/taaj.key"
"$WG" genkey > "$WORK/wrong.key"
"$WG" genkey > "$WORK/stranger.key"
"$WG" genpsk > "$WORK/psk"
LINUX_PUB=$("$WG" pubkey < "$WORK/linux.key")
TAAJ_PUB=$("$WG" pubkey < "$WORK/taaj.key")
TAAJ_KEY=$(cat "$WORK/taaj.key")
PSK=$(cat "$WORK/psk")

# Linux's side: wg0 the machine's peer; wg1 a stranger to it.
ip link add wg0 type wireguard || fail "wg0 cannot be made (is the module loaded?)"
"$WG" set wg0 private-key "$WORK/linux.key" listen-port 51820 peer "$TAAJ_PUB" preshared-key "$WORK/psk" allowed-ips 10.99.0.2/32
ip address add 10.99.0.1/24 dev wg0
ip link set wg0 up
ip link add wg1 type wireguard
"$WG" set wg1 private-key "$WORK/stranger.key" listen-port 51830 peer "$TAAJ_PUB" allowed-ips 10.98.0.2/32 endpoint 127.0.0.1:51840
ip address add 10.98.0.1/24 dev wg1
ip link set wg1 up

# The machine's tunnels, on its disk.
TFSTOOL=${TFSTOOL:-$HERE/../../../tools/tfstool-rs/target/release/tfstool}
conf() {
    printf '[Interface]\nPrivateKey = %s\nListenPort = 51820\nAddress = 10.99.0.2/24\n\n[Peer]\nPublicKey = %s\n%sAllowedIPs = %s\nEndpoint = 10.0.2.2:51820\n' "$1" "$LINUX_PUB" "$2" "$3"
}
conf "$TAAJ_KEY" "PresharedKey = $PSK
" 10.99.0.0/24 > "$WORK/good.conf"
conf "$(cat "$WORK/wrong.key")" "" 10.99.0.0/24 > "$WORK/wrong.conf"
conf "$TAAJ_KEY" "PresharedKey = $PSK
" 0.0.0.0/0 > "$WORK/all.conf"
for name in good wrong all; do
    "$TFSTOOL" put "$DISK" "$name.conf" "$WORK/$name.conf" > /dev/null || fail "cannot put $name.conf on the disk"
done
# The system ring's passphrase, for this run alone (wifi-test's way): the
# tunnels' keys are sealed by a key of that ring.
"$WG" genpsk > "$WORK/pass"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the ring's passphrase's file on the disk"

# A TCP echo on wg0's address: what comes, back, until the other side is
# done - for the machine's tunnel address alone. (QEMU's user network
# runs in this namespace too: a connection the machine makes outside
# the tunnel reaches 10.99.0.1 as well, from QEMU's own socket - closed
# at once here.) (Its memory bounded: this host is shared.)
(ulimit -v 1048576; exec python3 -I -c '
import socket, threading
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("10.99.0.1", 7777))
s.listen(4)
def serve(c, peer):
    with c:
        if peer[0] != "10.99.0.2":
            return
        while True:
            data = c.recv(65536)
            if not data:
                break
            c.sendall(data)
        c.shutdown(socket.SHUT_WR)
while True:
    c, peer = s.accept()
    threading.Thread(target=serve, args=(c, peer), daemon=True).start()
') > "$LOG.echo" 2>&1 &
echo_pid=$!

# Once the machine's first handshake is seen: wg0 moved to another port
# (roaming - the machine must follow it), and wg1 - a key the machine
# does not know - sends it a handshake (dropped).
(
    i=0
    while [ $i -lt 1800 ]; do
        stamp=$("$WG" show wg0 latest-handshakes | awk '{ print $2 }')
        [ -n "$stamp" ] && [ "$stamp" != 0 ] && break
        sleep 0.2
        i=$((i + 1))
    done
    echo "host: first handshake seen at $(date +%s)" >> "$LOG.host"
    # Past the TCP transfer, into the long ping.
    i=0
    until grep -aq 'rekey after 5 s' "$LOG" 2>/dev/null || [ $i -ge 900 ]; do
        sleep 0.2
        i=$((i + 1))
    done
    sleep 3
    "$WG" set wg0 listen-port 51822
    echo "host: wg0 moved to port 51822" >> "$LOG.host"
    ping -c 2 -W 1 10.99.0.2 > /dev/null 2>&1
    ping -c 1 -W 1 10.98.0.2 > /dev/null 2>&1
    echo "host: wg1 sent its handshake" >> "$LOG.host"
    # Once the machine has followed it, back to 51820 - where the other
    # tunnels' files say it is - and followed again.
    i=0
    until grep -aq 'now at 10\.0\.2\.2:51822' "$LOG" 2>/dev/null || [ $i -ge 100 ]; do
        sleep 0.2
        i=$((i + 1))
    done
    "$WG" set wg0 listen-port 51820
    ping -c 2 -W 1 10.99.0.2 > /dev/null 2>&1
    echo "host: wg0 back at port 51820" >> "$LOG.host"
) &
mover=$!
trap 'kill -TERM $echo_pid $mover 2>/dev/null' EXIT

k() {
    python3 -I "$HERE/key-names.py" "$1"
}

# (see: takes a pattern: "ready:" alone, not the service's "[wireguard]".)
KEYS="$(k 'service start wireguard') ret see:ready:,no,tunnel,up ~ \
$(k 'netfilter in accept udp port 51820') ret ~ \
$(k 'wg import good good.conf') ret ~ $(k 'keyring unlock < /pass') ret see~~:keyring:,unlocked $(k 'rm /pass') ret ~ \
$(k 'wg import good good.conf') ret ~ $(k 'wg import wrong wrong.conf') ret ~ $(k 'wg import all all.conf') ret ~ \
$(k 'wg up good') ret ~~ $(k 'ping 10.99.0.1 3') ret ~~ \
$(k 'tcpsend 10.99.0.1 7777 fill 300000') ret ~~ $(k 'wg set rekey-after 5') ret ~ $(k 'ping 10.99.0.1 12') ret ~~ \
$(k 'ping 10.99.0.1 3') ret ~~ $(k 'wg show') ret ~ \
$(k 'wg down good') ret ~ $(k 'wg up wrong') ret ~~ $(k 'ping 10.99.0.1 2') ret ~~ $(k 'wg down wrong') ret ~ \
$(k 'wg up all') ret ~~ $(k 'ping 10.99.0.1 1') ret ~~ $(k 'ping 198.51.100.7 1') ret ~~ \
$(k 'service stop wireguard') ret ~ $(k 'ping 198.51.100.7 1') ret ~~ \
$(k 'service start wireguard') ret ~ $(k 'wg down all') ret ~ $(k 'ping 10.0.2.2 1') ret ~~ $(k 'echo wireguard checked') ret ~"
# Linux's wg1 reaches the machine's port through QEMU: 127.0.0.1:51840.
NETDEV="user,id=n0,hostfwd=udp:127.0.0.1:51840-:51820"
DUMP="-object filter-dump,id=dump0,netdev=n0,file=$LOG.pcap"

echo "Booting on QEMU's own network, in a namespace with Linux's WireGuard (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0 $DUMP" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90
kill -TERM $echo_pid $mover 2>/dev/null
# The keys made for this run go with it.
rm -rf "$WORK"
"$WG" show wg0 > "$LOG.wg0" 2>&1
"$WG" show wg0 transfer >> "$LOG.wg0" 2>&1
cat "$LOG.host" 2>/dev/null

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

said 'echo wireguard checked|^wireguard checked' "the test did not run to its end"
said '^good kept: public key '"$(printf '%s' "$TAAJ_PUB" | sed 's/[+/]/./g')"', 1 peer' "good.conf was not imported (or its public key is not the one wg makes)"
said 'good.conf can be removed now' "wg import did not say the file can go"
said '^wg: the keyring is locked' "wg import went on with the keyring locked"
said '^\[wireguard\] good up: public key' "the tunnel did not come up"
said '^wg: good up on interface [1-9] as 10\.99\.0\.2; 1 route set' "wg up did not set the tunnel's route"
said '^\[wireguard\] good: a session with peer 0 made \(we initiated\)' "no handshake with Linux's wg0"
# Through the tunnel Linux answers with its TTL, 64; outside it QEMU's
# user network answers for any address, with 255 - so ttl=64 is the
# tunnel's.
said '^[0-9]+ bytes from 10\.99\.0\.1: seq=[0-9]+ ttl=64 ' "no ping answered through the tunnel (ttl=64: Linux's, not QEMU's)"
said '^tcpsend: 300000 bytes sent, sum ([0-9a-f]{8})' "tcpsend did not send 300000 bytes through the tunnel"
sent=$(grep -ao 'tcpsend: 300000 bytes sent, sum [0-9a-f]*' "$LOG" | head -1 | sed 's/.* sum //')
said "^tcpsend: 300000 bytes back, sum $sent" "the 300000 bytes did not come back through the tunnel as they were sent"
sessions=$(grep -ac '^\[wireguard\] good: a session with peer 0 made (we initiated)' "$LOG")
[ "$sessions" -ge 2 ] || fail "no rekey: $sessions session(s) made with REKEY_AFTER_TIME at 5 s"
grep -q 'host: wg0 moved to port 51822' "$LOG.host" || fail "the host did not move wg0 (no handshake seen?)"
said '^\[wireguard\] good: peer 0 now at 10\.0\.2\.2:51822' "the machine did not follow wg0 to its new port (roaming)"
grep -q 'host: wg0 back at port 51820' "$LOG.host" || fail "the host did not move wg0 back"
said '^\[wireguard\] good: dropped: initiations from no peer of ours' "wg1's handshake (a key the machine does not know) was not dropped"
said '^peer: '"$(printf '%s' "$LINUX_PUB" | sed 's/[+/]/./g')" "wg show did not show the peer"
said '^  preshared key: \(hidden\)' "wg show did not hide the preshared key"
said '^  latest handshake: [0-9]+ seconds ago' "wg show did not show the handshake"
# The wrong key: Linux refuses its handshake - retried, never made.
said '^\[wireguard\] wrong up: public key' "the wrong tunnel did not come up"
said '^no answer from 10\.99\.0\.1: seq=2' "a ping went through with a key Linux does not know"
grep -aq '^\[wireguard\] wrong: a session' "$LOG" && fail "a session was made with a key Linux does not know"
# Everything through the tunnel, then the kill switch.
said '^wg: all up on interface [1-9] as 10\.99\.0\.2; 3 routes set: everything goes through the tunnel' "wg up all did not set its three routes"
said "the WireGuard tunnel's card has gone: its interface and routes kept" "net did not keep the tunnel's routes when its card went"
said '^wg: all down; 3 routes taken away' "wg down all did not take the three routes away"
said '^[0-9]+ bytes from 10\.0\.2\.2: seq=' "the network did not work again after wg down"
# No key of the machine's in its log: the private key and the preshared
# key were typed nowhere and must be said nowhere.
grep -aqF "$TAAJ_KEY" "$LOG" && fail "the machine's private key is in its log"
grep -aqF "$PSK" "$LOG" && fail "the preshared key is in the log"
# Linux's side: a handshake, and the transfer both ways.
grep -q 'latest handshake' "$LOG.wg0" || fail "Linux's wg0 saw no handshake"
received=$(awk -v k="$TAAJ_PUB" '$1 == k { print $2 }' "$LOG.wg0")
[ "${received:-0}" -ge 300000 ] || fail "Linux's wg0 received only ${received:-0} bytes from the machine"
# Nothing to 198.51.100.7 in clear on the wire - not through the tunnel,
# not after its card went (the kill switch).
python3 -I - "$LOG.pcap" 198.51.100.7 <<'EOF' || fail "a packet to 198.51.100.7 left the machine outside the tunnel"
import struct, sys
data = open(sys.argv[1], "rb").read()
target = bytes(int(x) for x in sys.argv[2].split("."))
at, leaks = 24, 0
while at + 16 <= len(data):
    length = struct.unpack("<I", data[at + 8:at + 12])[0]
    frame = data[at + 16:at + 16 + length]
    if len(frame) >= 34 and frame[12:14] == b"\x08\x00" and frame[30:34] == target:
        leaks += 1
    at += 16 + length
print(f"pcap: {leaks} frames to {sys.argv[2]} in clear")
sys.exit(1 if leaks else 0)
EOF
echo "wireguard: handshake, ping, 300000 bytes by TCP, rekey ($sessions sessions), roaming, a stranger's handshake dropped, a wrong key refused, everything through the tunnel and the kill switch - against Linux's WireGuard"
