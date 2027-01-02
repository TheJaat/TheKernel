#!/bin/sh
# tcp-test.sh - the TCP test: connections out of the machine and into
# it, from Rust and from C, through a TCP that is not mine.
#
#   usage: tcp-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for net-test.sh. One boot, the card on QEMU's
# own network; the other side is ordinary sockets on this host
# (tcp-host.py, whose verdict goes to LOG.host).
#
# Typed at the machine's shell:
#
#   tcpecho 7 5 &                   echoes five connections from the host
#   tcpsend HOST ASK hello ...      a line to the host and back
#   tcpsend HOST ASK fill 300000    300000 bytes there and back
#   cnet send HOST ASK hello ...    the same from C, with socket calls
#   tcpsend HOST CLOSED             refused: nothing listens there
#   tcpsend 10.0.2.99 80            nobody has that address
#   tcpecho 7 1                     refused: tcpecho has port 7 (typed
#                                   while the first still listens: the
#                                   host waits for cnet's refusal below
#                                   before its last connection)
#   cnet serve 7 1                  refused: a port below 1024, and cnet
#                                   has "net", not "net.admin" (K56)
#   cnet serve 8000 2               two connections from the host, in C
#   cnet self 10.0.2.2 CLOSED       this machine to itself, from C (K33,
#                                   K49, K55): UDP and TCP to 127.0.0.1,
#                                   non-blocking calls, poll, 24 sockets
#                                   and 12 connections at once; connect
#                                   without waiting and one a signal
#                                   ends (k203-threads-2), refused by
#                                   the host's closed port - a refusal
#                                   from this machine would count below
#   cnet resolve NAME 10.0.2.2:DNS  names looked up by getaddrinfo (K31),
#                                   of dns-host.py's name server: two
#                                   addresses, an alias, no such name;
#                                   and localhost and an address, which
#                                   are not looked up
#   append /etc/hosts 127.0.0.1 ... a name only /etc/hosts gives
#   cnet addrs, name, host, hostaddr IPv6's records, aliases, TC and TCP,
#                                   reverse lookups, gethostbyname
#                                   (dns6-1) - see dns-host.py
#   cnet loop NAME                  (hosts-1): no such name before the
#                                   line is written, 127.0.0.1 after,
#                                   and a connection to this machine by
#                                   it, and by localhost
#   netfilter drop 10.0.2.2 icmp    a rule of the packet filter (K56),
#   netfilter                       listed;
#   ping 10.0.2.2 1                 and the answer dropped by it
#   netfilter clear                 then no rules,
#   ping 10.0.2.2 1                 and the answer comes
#   timesync 10.0.2.2:NTP           the clock set from ntp-host.py's
#                                   time server (K156): 2030, which the
#                                   machine could not have had by chance;
#                                   the RTC written too
#   timesync 10.0.2.2:NTP           again: now only milliseconds off,
#                                   slewed, not stepped (ntp-slew-1)
#   netinfo                         what the service counted
#   tlsget 10.0.2.2 TLS taaj.test root.der
#                                   a page over TLS 1.3 (K37) from openssl
#                                   s_server on this host, its Ed25519
#                                   chain checked up to root.der (put on
#                                   the disk): tls/tests/certs
#   netsurvive                      the network service ended and started
#                                   again (K59): two sockets and a port
#                                   listened on kept, a connection told
#                                   the network went away (netsurvive.rs)
#
# Meanwhile the host connects to tcpecho and to cnet (see tcp-host.py).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")
# NIC (x86_64 only): the card, as for net-test.sh - virtio-net-pci, or
# e1000 or e1000e (driven by `e1000`), or igb (the 82576, `igb`).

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
# The helpers, stopped however this script ends (dns6-1).
peer= names= times= tlsd=
trap 'kill -TERM $peer $names $times $tlsd 2>/dev/null' EXIT
"$HERE/tcp-host.py" "$LOG.ports" "$LOG.host" "$LOG" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the other side (tcp-host.py) did not start"; }
read -r echo_port serve_port ask_port closed_port < "$LOG.ports"
rm -f "$LOG.dns"
"$HERE/dns-host.py" "$LOG.dns" &
names=$!
ticks=0
until [ -s "$LOG.dns" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.dns" ] || { kill $peer $names 2>/dev/null; fail "the name server (dns-host.py) did not start"; }
read -r dns_port < "$LOG.dns"
dns="10.0.2.2:$dns_port"
rm -f "$LOG.ntp"
"$HERE/ntp-host.py" "$LOG.ntp" &
times=$!
ticks=0
until [ -s "$LOG.ntp" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ntp" ] || { kill $peer $names $times 2>/dev/null; fail "the time server (ntp-host.py) did not start"; }
read -r ntp_port < "$LOG.ntp"
# TLS (K37): OpenSSL's server, with the tls crate's test certificates; the
# machine trusts their root.
CERTS="$HERE/../../../tls/tests/certs"
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
"$TFSTOOL" put "$DISK" root.der "$CERTS/root.der" > /dev/null || { kill $peer $names $times 2>/dev/null; fail "cannot put root.der on the disk"; }
tls_port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
openssl s_server -quiet -www -tls1_3 -accept "$tls_port" -cert "$CERTS/leaf.pem" -key "$CERTS/leaf.key.pem" -cert_chain "$CERTS/intermediate.pem" < /dev/null > "$LOG.tls" 2>&1 &
tlsd=$!

# The firewall (K305) lets nothing in to a port a plain "net" program
# listens on without a rule: `netfilter in accept tcp port 8000` first
# (K305 review B4). Each test has its own disk, so the kept rule is
# this test's alone.
KEYS="$(keys 'tcpecho 7 5') spc shift-7 ret ~ $(keys "tcpsend 10.0.2.2 $ask_port hello from taaj") ret ~ \
$(keys "tcpsend 10.0.2.2 $ask_port fill 300000") ret ~~ $(keys "cnet send 10.0.2.2 $ask_port hello from c") ret ~ \
$(keys "tcpsend 10.0.2.2 $closed_port") ret ~ $(keys 'tcpsend 10.0.2.99 80') ret ~ $(keys 'tcpecho 7 1') ret ~ $(keys 'cnet serve 7 1') ret ~ \
$(keys 'netfilter in accept tcp port 8000') ret ~ $(keys 'cnet serve 8000 2') ret ~~ $(keys "cnet self 10.0.2.2 $closed_port") ret ~~ \
$(keys "cnet resolve taaj.test $dns") ret ~ $(keys "cnet resolve alias.taaj.test $dns") ret ~ $(keys "cnet resolve nowhere.taaj.test $dns") ret ~ \
$(keys 'cnet resolve localhost') ret ~ $(keys 'cnet resolve 10.0.2.2') ret ~ \
$(keys "cnet resolve hostsonly.test $dns") ret ~ $(python3 -I "$HERE/key-names.py" 'append /etc/hosts 127.0.0.1 hostsonly.test') ret ~ \
$(keys "cnet resolve hostsonly.test $dns") ret ~ $(keys 'cnet loop hostsonly.test') ret ~ $(keys 'cnet loop localhost') ret ~ \
$(keys "cnet addrs taaj.test 6 $dns") ret ~ $(keys "cnet addrs taaj.test any $dns") ret ~ $(keys "cnet addrs chain.taaj.test 4 $dns") ret ~ \
$(keys "cnet addrs six.taaj.test 4 $dns") ret ~ $(keys "cnet addrs big.taaj.test 4 $dns") ret ~ \
$(keys "cnet name 10.0.2.99 $dns") ret ~ $(keys "cnet name fd00::99 $dns") ret ~ $(keys "cnet name 127.0.0.1 $dns") ret ~ $(keys "cnet name 10.0.2.96 $dns") ret ~ \
$(keys "cnet host taaj.test $dns") ret ~ $(keys "cnet hostaddr 10.0.2.99 $dns") ret ~ \
$(keys 'netfilter drop 10.0.2.2 icmp') ret ~ $(keys 'netfilter') ret ~ $(keys 'ping 10.0.2.2 1') ret ~ \
$(keys 'netfilter clear') ret ~ $(keys 'ping 10.0.2.2 1') ret ~ $(keys "timesync 10.0.2.2:$ntp_port") ret ~ $(keys "timesync 10.0.2.2:$ntp_port") ret ~ $(keys 'netinfo') ret ~ $(keys "tlsget 10.0.2.2 $tls_port taaj.test root.der") ret ~~ $(keys 'netsurvive') ret ~~ $(keys 'echo net checked') ret ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$echo_port-:7,hostfwd=tcp:127.0.0.1:$serve_port-:8000"
# Every packet to LOG.pcap: when netinfo counts a "no such connection"
# answer, tcp-resets.py says which segment it answered (TheTaaJ K52).
DUMP="-object filter-dump,id=dump0,netdev=n0,file=$LOG.pcap"
rm -f "$LOG.pcap"

echo "Booting $ARCH on QEMU's own network, for TCP (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0 $DUMP" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device ${NIC:-virtio-net-pci},netdev=n0 $DUMP" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi
kill -TERM $peer $names $times $tlsd 2>/dev/null
wait $peer
cat "$LOG.host" 2>/dev/null
grep -q '^host: ok: 5 checks; 3 connections from the machine served, 300029 bytes' "$LOG.host" || fail "the host did not see what it should have"

# From the first free port (49152) - or, with the connections spread over
# several shards (TAAJ_NET_SHARDS, said by net), the first of the next
# 32 free ones whose connection lands on the shard asked (net-fast-4's
# claim_tcp_port, CLAIM_TRIES: 49152 to 49183).
first_port=49152
grep -aq 'connections spread over [0-9]* shards' "$LOG" && first_port='49(15[2-9]|1[6-7][0-9]|18[0-3])'
said "^tcpsend: connected to 10\\.0\\.2\\.2:[0-9]+ from port $first_port" "tcpsend did not connect from the first free port"
said '^tcpsend: \| hello from taaj' "the line sent to the host did not come back"
said '^tcpsend: 300000 bytes sent, sum ([0-9a-f]{8})' "tcpsend did not send 300000 bytes"
sent=$(grep -ao 'tcpsend: 300000 bytes sent, sum [0-9a-f]*' "$LOG" | sed 's/.* sum //')
said "^tcpsend: 300000 bytes back, sum $sent" "the 300000 bytes did not come back as they were sent"
# (With several shards, one of the next eight free ports after tcpsend's:
# up to 49167.)
cnet_port='4915[0-9]'
[ "$first_port" = 49152 ] || cnet_port='491(5[0-9]|6[0-7])'
said "^cnet: connected to 10\\.0\\.2\\.2:[0-9]+ from port $cnet_port" "cnet send did not connect"
said '^hello from c' "what cnet sent did not come back"
said '^cnet: 13 bytes back, and the other side is done' "cnet did not read to the end"
said "^tcpsend: 10\.0\.2\.2:$closed_port: nothing is listening on that port there" "a connection to a closed port was not refused"
said '^tcpsend: 10\.0\.2\.99:80: nobody on this network has that address' "a connection to nobody did not say so"
said '^cnet: port 7: this program was not given that' "a program with \"net\" was given a port below 1024 (K56)"
said '^tcpecho: port 7: another program has that port' "a port that is listened on was given out again"
# (The built-in two, icmp and icmp6, and cnet serve's port: K305.)
said '^netfilter: 3 rules' "netfilter did not add the rule for cnet serve's port"
said '^netfilter: drop from 10\.0\.2\.2/32 icmp' "netfilter did not list its rule"
said '^no answer from 10\.0\.2\.2: seq=1' "the filter did not drop the ping's answer"
said '^netfilter: 0 rules' "netfilter did not clear the rules"
said '^56 bytes from 10\.0\.2\.2: seq=1' "with no rules, the ping was not answered"
said '^filtered [1-9][0-9]* packets dropped' "netinfo did not count what the filter dropped"
# ntp-host.py's clock starts at 03:04:05 at the first question (since
# stack-night-1: it started with the server, before qemu-boot.sh's wait
# for a CPU slot, and a 21.5-minute wait in test64 put the answer at
# 03:28) and goes on from there. Any time in the ten minutes after: the
# second ask comes seconds later; entry 283 saw 03:05:12 when the clock
# started with the server. 2030 still cannot be had by chance; a test's
# upper limit is generous (the timing rules).
WINDOW='2030-01-02 03:(0[4-9]|1[0-3]):[0-5][0-9] UTC'
said "^timesync: the clock is now $WINDOW" "timesync did not set the clock from the time server (K156)"
said "\[clock\] set to $WINDOW by process [0-9]+ .*now says $WINDOW" "the real-time clock was not written (K156)"
# The second ask, seconds after the first: the clock already right to a
# few ms, so the kernel slews it (at most 128 ms is slewed) - the first
# was a step, from 1970 or the RTC's time to 2030.
said '\[net\] the time from 10\.0\.2\.2:[0-9]+ \(stratum 1\): the clock moved -?[0-9]+ ms \(stepped\)' "the first network time was not stepped (ntp-slew-1)"
said '\[net\] the time from 10\.0\.2\.2:[0-9]+ \(stratum 1\): the clock moved -?[0-9]+ ms \(slewed\)' "the second network time, milliseconds off, was not slewed (ntp-slew-1)"
said '\[clock\] slewing -?[0-9]+ us by process [0-9]+ \(in [0-9]+ s, never going back\)' "the kernel did not say it slewed the clock (ntp-slew-1)"
said '^cnet: self: [0-9]+ checks, all passed' "cnet self: this machine did not reach itself (loopback, UDP, non-blocking, poll or many sockets)"
said '^cnet: taaj\.test is 10\.0\.2\.99, port 80' "getaddrinfo did not find taaj.test's first address"
said '^cnet: taaj\.test is 10\.0\.2\.98, port 80' "getaddrinfo did not find taaj.test's second address"
said '^cnet: alias\.taaj\.test is 10\.0\.2\.99, port 80' "getaddrinfo did not follow an alias"
said '^cnet: nowhere\.taaj\.test: no such name' "getaddrinfo did not say there is no such name"
said '^cnet: localhost is 127\.0\.0\.1, port 80' "getaddrinfo did not know localhost"
# /etc/hosts (hosts-1): a name the name server does not know, then
# written in the file - read again because it changed - and a
# connection made to this machine by it, and by localhost.
said '^cnet: hostsonly\.test: no such name' "hostsonly.test was known before /etc/hosts named it (hosts-1)"
said '^cnet: hostsonly\.test is 127\.0\.0\.1, port 80' "getaddrinfo did not read /etc/hosts again once it changed (hosts-1)"
said '^cnet: loop hostsonly\.test: 127\.0\.0\.1, 15 bytes across' "no connection by a name /etc/hosts gives (hosts-1)"
said '^cnet: loop localhost: 127\.0\.0\.1, 15 bytes across' "no connection to localhost by name (hosts-1)"
# IPv6 names and reverse lookups (dns6-1): AAAA asked for AF_INET6, both
# for AF_UNSPEC (IPv6's first only if the machine has an IPv6 route), a
# chain of two aliases, a name with no IPv4 address, an answer too big
# for UDP fetched again over TCP; PTR in in-addr.arpa and ip6.arpa,
# /etc/hosts's name for 127.0.0.1, no name; gethostbyname and -byaddr.
said '^cnet: addrs taaj\.test 6: fd00::99\s*$' "getaddrinfo did not ask for taaj.test's AAAA (dns6-1)"
said '^cnet: addrs taaj\.test any: (fd00::99 10\.0\.2\.99 10\.0\.2\.98|10\.0\.2\.99 10\.0\.2\.98 fd00::99)\s*$' "getaddrinfo did not give both families for AF_UNSPEC (dns6-1)"
said '^cnet: addrs chain\.taaj\.test 4: 10\.0\.2\.99 10\.0\.2\.98\s*$' "getaddrinfo did not follow two aliases (dns6-1)"
said '^cnet: addrs six\.taaj\.test 4: the name has no address' "a name with only an IPv6 address was given an IPv4 one (dns6-1)"
said '^cnet: addrs big\.taaj\.test 4: 10\.0\.3\.1 10\.0\.3\.2 .* 10\.0\.3\.40\s*$' "an answer cut short was not asked for again over TCP (dns6-1)"
said '^cnet: name 10\.0\.2\.99: taaj\.test\s*$' "getnameinfo did not find 10.0.2.99's name (PTR, dns6-1)"
said '^cnet: name fd00::99: taaj\.test\s*$' "getnameinfo did not find fd00::99's name (ip6.arpa, dns6-1)"
said '^cnet: name 127\.0\.0\.1: localhost\s*$' "getnameinfo did not take /etc/hosts's name (dns6-1)"
said '^cnet: name 10\.0\.2\.96: no such name' "getnameinfo found a name for an address with none (dns6-1)"
said '^cnet: host taaj\.test: taaj\.test, 10\.0\.2\.99 10\.0\.2\.98\s*$' "gethostbyname did not find taaj.test (dns6-1)"
said '^cnet: host 10\.0\.2\.99: taaj\.test, 10\.0\.2\.99\s*$' "gethostbyaddr did not find 10.0.2.99's name (dns6-1)"
grep -a '^cnet: addrs taaj\.test any:' "$LOG"
said '^cnet: 10\.0\.2\.2 is 10\.0\.2\.2, port 80' "getaddrinfo did not take an address as itself"
# (No "^": tcpecho runs in the background, and what it says can land
# in the middle of a line being typed.)
said 'tcpecho: 1000000 bytes echoed to 10\.0\.2\.2:[0-9]+' "tcpecho did not echo the megabyte"
[ "$(grep -ac 'tcpecho: 20000 bytes echoed to 10\.0\.2\.2:[0-9]*' "$LOG")" -eq 3 ] || fail "tcpecho did not echo three connections of 20000 bytes"
said 'tcpecho: 0 bytes echoed to 10\.0\.2\.2' "tcpecho did not end the empty connection"
said '\[process\] [0-9]+ "tcpecho" exited with code 0' "tcpecho did not end after five connections"
[ "$(grep -ac 'cnet: [0-9]* bytes from 10\.0\.2\.2:[0-9]*, answered' "$LOG")" -eq 2 ] || fail "cnet serve did not answer two connections"
if ! grep -aEq '^tcp +[0-9]+ segments in, [0-9]+ sent again, 0 answered "no such connection"' "$LOG"; then
    python3 -I "$HERE/tcp-resets.py" "$LOG.pcap"
    fail "netinfo did not count the segments, or the machine answered \"no such connection\" (packets: $LOG.pcap)"
fi
said '^tlsget: TLS 1\.3 with taaj\.test, (Aes128Gcm|ChaCha20Poly1305); its certificate checked' "tlsget did not make a TLS connection with s_server, or did not check its certificate (K37; s_server: $LOG.tls)"
said '^HTTP/1\.0 200 ok' "tlsget did not get s_server's page (K37)"
said '^tlsget: [0-9]+ bytes, and the server closed it in order' "tlsget's connection did not end in order (K37)"
said '^\[net\] asked to end \(K59' "netsurvive did not have the network service end (K59)"
said '^\[net\] taken back from the last one: sockets ([2-9]|[1-9][0-9]+), listeners [1-9][0-9]*; gone 0' "the network service started again did not take back the sockets and the listener (K59)"
said '^\[net\] a request it died serving 2 times: refused' "a request that killed the network service twice was not refused (K148)"
said '^\[netsurvive\] [0-9]+ checks, all passed' "netsurvive found a socket, a listener or a connection not as K59 says"
said '^net checked' "the shell did not go on after netsurvive"
grep -a 'broke' "$LOG" && fail "a connection broke"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
exit 0
