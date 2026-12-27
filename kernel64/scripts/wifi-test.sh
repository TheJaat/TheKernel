#!/bin/sh
# wifi-test.sh - Wi-Fi end to end without a radio (TheTaaJ K218,
# k218-sim-1; WPA3, TCP and networks kept: k218-wifi-1). QEMU has no
# Wi-Fi card; the kernel's command line word `wifisim` starts wlan, the
# station, with its simulated card: an access point "TheTaaJ-sim"
# (WPA2-Personal, CCMP) on channel 6 and one "TheTaaJ-sim3"
# (WPA3-Personal: SAE, hash-to-element) on channel 11, each with a
# little network behind it - a router at 192.168.50.1 (192.168.51.1)
# that answers ARP and pings, gives addresses by DHCP and echoes TCP on
# port 7. Everything but the radio is the real code: the scan,
# open-system authentication or SAE, association, the 4-way handshake,
# CCMP both ways, the card protocol to the network service, DHCP, IPv4,
# TCP; and the networks kept, sealed by the keyring (keyring.wifi).
#
#   usage: wifi-test.sh ISO_DIR DISK LOG
#
# The CD is ISO_DIR's with a menu.cfg of one entry, booted at once, its
# command line `wifisim` (as bios-menu-test.sh writes one). The
# passphrases are files the host puts on the disk, never typed or
# said: `wifi join` reads standard input.
#
#   wifi status                            not connected
#   wifi scan                              TheTaaJ-sim, channel 6, WPA2
#   wifi join TheTaaJ-sim                  refused: the keyboard would
#                                          show the passphrase
#   wifi join elsewhere < /right.psk       no such network (exit 4)
#   wifi join TheTaaJ-sim < /wrong.psk     the handshake fails (exit 3);
#                                          the access point gave up
#   wifi join TheTaaJ-sim < /right.psk     connected; the network service
#                                          sees the link come up, DHCP
#                                          gives 192.168.50.20/24
#   ping 192.168.50.1 3                    answered, through CCMP
#   tcpsend 192.168.50.1 7 over WPA2       echoed back over TCP
#   wifi status                            connected, frames counted
#   wifi leave                             the link goes down
#   wifi join TheTaaJ-sim3 < /wrong.psk    SAE fails: the password is
#                                          probably wrong (exit 3)
#   wifi join TheTaaJ-sim3 keep < /right.psk
#                                          joined with SAE; kept, but the
#                                          ring is locked: written once it
#                                          is unlocked (wlan says it waits,
#                                          once); DHCP gives
#                                          192.168.51.20/24
#   ping 192.168.51.1 3, tcpsend ... 7     answered, echoed
#   keyring unlock < /pass                 the system ring made; wlan's
#                                          wait answered: the network
#                                          kept in /var/wifi/networks
#   wifi kept                              1 network kept: TheTaaJ-sim3
#   service restart wlan                   a new wlan reads it back and
#                                          joins TheTaaJ-sim3 by itself
#   wifi forget TheTaaJ-sim3               no longer kept: 0 written
#
# k218-wifi-2: 802.11w, joining again, open networks, the watchdog:
#
#   wifi sim forge-deauth TheTaaJ-sim3     a deauthentication forged in
#                                          the WPA3 network's name: wlan
#                                          asks the access point (SA
#                                          Query), ignores it, stays
#   wifi status, ping                      still connected, protected
#   wifi sim drop TheTaaJ-sim3 6           the access point gone 6 s: the
#                                          link lost (beacon loss), joined
#                                          again with backoff, DHCP again
#   wifi join TheTaaJ-sim < /right.psk     WPA2, no 802.11w: there a
#   wifi sim forge-deauth TheTaaJ-sim      forged deauthentication is
#                                          obeyed - and the network
#                                          joined again
#   wifi join TheTaaJ-open < /right.psk    refused: it is open - and
#                                          TheTaaJ-sim, the network it
#                                          left, joined again by itself
#                                          (k218-wifi-3)
#   wifi join TheTaaJ-sim open             refused: it is encrypted
#   wifi join TheTaaJ-open open            joined, said NOT ENCRYPTED;
#                                          DHCP, ping in the clear
#
# k218-wifi-3: scanning while connected, roaming between two access
# points of TheTaaJ-sim3 (the second, 02:54:61:61:4a:a4 on channel 3,
# out of range until brought in; one network behind both):
#
#   wifi join TheTaaJ-sim3 < /right.psk    joined (a3), DHCP
#   wifi sim signal ...:a4 -45             the second heard, but a3 is
#   wifi scan                              strong: scanned connected -
#                                          4 networks, no roam
#   wifi sim signal TheTaaJ-sim3 -78       a3 weak: wlan scans by itself,
#                                          roams to a4 (SAE with it), the
#                                          link kept - no DHCP again
#   ping 192.168.51.1 2                    answered through a4
#   wifi sim signal ...:a3 -40, ...:a4 -82 back to a3 with the PMK cached
#                                          (PMKSA): no SAE
#   ping, wifi status                      answered; roamed 2 times
#   wifi sim forge-beacon TheTaaJ-sim3     a beacon in its name under a
#                                          made-up key: counted, ignored
#                                          (beacon protection, BIGTK)
#   wifi status                            beacons protected, 1 forged
#
# Counters are each connection's (k218-wifi-3): the forged
# deauthentication of the first WPA3 connection is not shown on later
# ones; `since wlan started` keeps them. The access point's SA Queries
# under the keys of the connection lost are said unreadable, not forged.
#
# k218-eap-1: an Enterprise network, TheTaaJ-eap on channel 9 (802.1X,
# EAP-TLS with TLS 1.3; its server's certificates tls/tests/certs' test
# chain, server name taaj.test; its client CA their root). The CA and
# the client chain are files the host puts on the disk; the client
# certificate's Ed25519 key is imported into the ring as wifi.eap.ann and
# signed with in keyd:
#
#   wifi enterprise ... /eap-other-ca.der ...
#                                          refused: the server's
#                                          certificate is not signed by
#                                          the CA pinned
#   wifi enterprise ... other.test ...     refused: not the server name
#                                          pinned
#   wifi enterprise ... (no client cert)   refused by the network: it
#                                          requires a client certificate
#   keyring import sign wifi.eap.ann /eap.key
#   wifi enterprise TheTaaJ-eap ann@taaj.test taaj.test /eap-ca.der
#     /eap-chain.der wifi.eap.ann          joined: EAP-TLS, the PMK from
#                                          its MSK, the 4-way handshake;
#                                          DHCP 192.168.53.20, ping
#   wifi enterprise ... /eap-ec-chain.pem wifi.eap.ann
#                                          (k218-eap-2) a P-256
#                                          certificate with the Ed25519
#                                          key: wlan refuses to use it,
#                                          said as the key's fault
#   keyring import sign-p256 wifi.eap.ec /eap-ec.key
#   wifi enterprise ... /eap-ec-chain.pem wifi.eap.ec
#                                          joined with a P-256 client
#                                          certificate, its ECDSA key
#                                          signing in keyd; ping
#
# k218-auth-1: Enterprise networks with a password, and fast transition
# (802.11r). TheTaaJ-peap (two access points, a6 on channel 4 and a7 on
# 8; 802.1X and FT-802.1X; PEAP and EAP-TTLS against a RADIUS-like server
# whose log wlan prints as "[wlan] sim radius" lines) and TheTaaJ-ft (a8
# on 2, a9 on 10; PSK and FT-PSK), out of range until brought in:
#   wifi password TheTaaJ-peap bob@taaj.test taaj.test /eap-other-ca.der
#     peap < /radius.pw                    refused: the server's CA is not
#                                          the one pinned - no password
#                                          asked, none sent: the server's
#                                          log has TLS refused and nothing
#                                          from inside the tunnel
#   ... /eap-ca.der peap < /wrong.pw       refused: the password (the
#                                          server's log: wrong)
#   ... peap, ttls-pap, ttls-mschapv2 < /radius.pw
#                                          joined each, with FT-802.1X;
#                                          DHCP 192.168.54.20 and pings
#   wifi sim signal ...:a7 -45, ...:a6 -78 wlan roams to a7 by fast
#                                          transition: no EAP, no 4-way
#                                          handshake; pings
#   wifi join TheTaaJ-ft < /ft.psk         joined with FT-PSK, DHCP
#                                          192.168.55.20
#   wifi sim signal ...:a9 -45, ...:a8 -78 roamed by fast transition;
#                                          wifi status: 1 roam with no
#                                          4-way handshake, 1 handshake
#
#   niccheck stall nic.wlan                wlan made to hang: init's
#                                          watchdog stops it, another
#                                          answers
#
# Then: neither passphrase is anywhere in the serial log or the system
# log on the disk, nor in the clear in /var/wifi/networks; nor the
# client certificate's key; nor the Enterprise passwords or the FT
# network's passphrase.

set -u
ISO_DIR=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
MKISO=${MKISO:-$ROOT/tools/mkiso/target/release/mkiso}
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
# The simulated network's (user/src/bin/wlan.rs), and a wrong one.
RIGHT=taaj-wifi-test
WRONG=not-the-passphrase
CARD=02:54:61:61:4a:01
# The system ring's passphrase, for this test's disk alone.
RING=wifi-sim-ring-passphrase
# The Enterprise network's certificates (k218-eap-1): TLS's test ones.
CERTS=$ROOT/tls/tests/certs
EAP="wifi enterprise TheTaaJ-eap ann@taaj.test"
# k218-auth-1: the RADIUS-like server's user's password
# (wifi::sim::eap_test), a wrong one, and the FT network's passphrase
# (user/src/bin/wlan.rs) - test networks', guarding nothing.
RADIUS_PW=taaj-radius-test
WRONG_PW=not-the-radius-password
FT_PSK=taaj-ft-test-pass
PEAP="wifi password TheTaaJ-peap bob@taaj.test taaj.test"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

step() { # step COMMAND: typed, then waited for
    printf '%s ret ~ ' "$(keys "$1")"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"

# The CD, with the word on its command line.
WORK=$LOG.work
rm -rf "$WORK"
mkdir -p "$WORK/iso"
cp -r "$ISO_DIR"/. "$WORK/iso/"
printf '# wifi-test.sh: the simulated Wi-Fi card (k218-sim-1)\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | wifisim\n' > "$WORK/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$WORK/wifi.iso" "$WORK/iso" > /dev/null || fail "cannot make the CD"

# The passphrases, as files on the disk; and the system ring's.
printf '%s\n' "$RIGHT" > "$WORK/right.psk"
printf '%s\n' "$WRONG" > "$WORK/wrong.psk"
printf '%s\n' "$RING" > "$WORK/pass"
"$TFSTOOL" put "$DISK" right.psk "$WORK/right.psk" > /dev/null || fail "cannot put the passphrase's file on the disk"
"$TFSTOOL" put "$DISK" wrong.psk "$WORK/wrong.psk" > /dev/null || fail "cannot put the wrong passphrase's file on the disk"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the ring's passphrase's file on the disk"
rm -f "$WORK/right.psk" "$WORK/wrong.psk" "$WORK/pass"
printf '%s\n' "$RADIUS_PW" > "$WORK/radius.pw"
printf '%s\n' "$WRONG_PW" > "$WORK/wrong.pw"
printf '%s\n' "$FT_PSK" > "$WORK/ft.psk"
"$TFSTOOL" put "$DISK" radius.pw "$WORK/radius.pw" > /dev/null || fail "cannot put the Enterprise password's file on the disk"
"$TFSTOOL" put "$DISK" wrong.pw "$WORK/wrong.pw" > /dev/null || fail "cannot put the wrong password's file on the disk"
"$TFSTOOL" put "$DISK" ft.psk "$WORK/ft.psk" > /dev/null || fail "cannot put the FT network's passphrase's file on the disk"
rm -f "$WORK/radius.pw" "$WORK/wrong.pw" "$WORK/ft.psk"
# The Enterprise network's: its CA (DER), another CA, the client's chain
# (PEM: its certificate, then the intermediate) and its key's seed.
cat "$CERTS/ed-client.pem" > "$WORK/eap-chain.pem"
openssl x509 -inform der -in "$CERTS/intermediate.der" >> "$WORK/eap-chain.pem" 2>/dev/null || fail "cannot write the client chain"
"$TFSTOOL" put "$DISK" eap-ca.der "$CERTS/root.der" > /dev/null || fail "cannot put the Enterprise network's CA on the disk"
"$TFSTOOL" put "$DISK" eap-other-ca.der "$CERTS/ec-root.der" > /dev/null || fail "cannot put another CA on the disk"
"$TFSTOOL" put "$DISK" eap-chain.pem "$WORK/eap-chain.pem" > /dev/null || fail "cannot put the client chain on the disk"
"$TFSTOOL" put "$DISK" eap.key "$CERTS/ed-client.seed" > /dev/null || fail "cannot put the client key on the disk"
rm -f "$WORK/eap-chain.pem"
EAP_KEY=$(od -An -tx1 "$CERTS/ed-client.seed" | tr -d ' \n')
# k218-eap-2: a P-256 client certificate (under the ECDSA intermediate,
# the access point's server trusting the ECDSA root for clients too) and
# its scalar.
"$TFSTOOL" put "$DISK" eap-ec-chain.pem "$CERTS/ec-client-chain.pem" > /dev/null || fail "cannot put the P-256 client chain on the disk"
"$TFSTOOL" put "$DISK" eap-ec.key "$CERTS/ec-client.scalar" > /dev/null || fail "cannot put the P-256 client key on the disk"
EAP_EC_KEY=$(od -An -tx1 "$CERTS/ec-client.scalar" | tr -d ' \n')

KEYS="see~~:this,machine,is see~~:a,simulated,Wi-Fi,card $(keys 'cd bin') ret ~ \
$(step 'wifi status')\
$(step 'wifi scan')\
$(step 'wifi join TheTaaJ-sim')\
$(step 'wifi join elsewhere < /right.psk')\
$(keys 'wifi join TheTaaJ-sim < /wrong.psk') ret ~~ \
$(keys 'wifi join TheTaaJ-sim < /right.psk') ret ~~ \
see~~:Wi-Fi,station,$CARD,is \
$(step 'ping 192.168.50.1 3')\
$(step 'tcpsend 192.168.50.1 7 over WPA2')\
$(step 'wifi status')\
$(step 'wifi leave')\
see~~:Wi-Fi,station's,link,is,down \
$(keys 'wifi join TheTaaJ-sim3 < /wrong.psk') ret ~~ \
$(keys 'wifi join TheTaaJ-sim3 keep < /right.psk') ret ~~ \
next~~:is,192.168.51.20 \
$(step 'ping 192.168.51.1 3')\
$(step 'tcpsend 192.168.51.1 7 over WPA3')\
$(keys 'keyring unlock < /pass') ret see~~:keyring:,unlocked see~~:[wlan],1,network,kept,in $(keys 'rm /pass') ret ~ \
$(step 'wifi kept')\
$(keys 'service restart wlan') ret see~~:a,network,kept next~~:joined,TheTaaJ-sim3 \
$(step 'wifi status')\
$(step 'wifi forget TheTaaJ-sim3')\
see~~:[wlan],0,networks,kept,in \
$(step 'wifi kept')\
$(keys 'wifi sim forge-deauth TheTaaJ-sim3') ret next~~:management,frame,ignored \
$(step 'wifi status')\
$(step 'ping 192.168.51.1 2')\
$(keys 'wifi sim drop TheTaaJ-sim3 6') ret next~~:TheTaaJ-sim3,joined,again next~~:is,192.168.51.20 \
$(step 'ping 192.168.51.1 2')\
$(keys 'wifi join TheTaaJ-sim < /right.psk') ret ~~ next~~:is,192.168.50.20 \
$(keys 'wifi sim forge-deauth TheTaaJ-sim') ret next~~:TheTaaJ-sim,joined,again next~~:is,192.168.50.20 \
$(step 'wifi status')\
$(keys 'wifi join TheTaaJ-open < /right.psk') ret ~~ \
$(keys 'wifi join TheTaaJ-sim open') ret ~~ \
$(keys 'wifi join TheTaaJ-open open') ret ~~ next~~:is,192.168.52.20 \
$(step 'ping 192.168.52.1 2')\
$(step 'wifi status')\
$(keys 'wifi join TheTaaJ-sim3 < /right.psk') ret ~~ next~~:is,192.168.51.20 \
$(step 'wifi sim signal 02:54:61:61:4a:a4 -45')\
$(keys 'wifi scan') ret ~~ \
$(keys 'wifi sim signal TheTaaJ-sim3 -78') ret next~~:roamed,to,TheTaaJ-sim3 \
$(step 'ping 192.168.51.1 2')\
$(step 'wifi sim signal 02:54:61:61:4a:a3 -40')\
$(keys 'wifi sim signal 02:54:61:61:4a:a4 -82') ret next~~:roamed,to,TheTaaJ-sim3 \
$(step 'ping 192.168.51.1 2')\
$(step 'wifi status')\
$(keys 'wifi sim forge-beacon TheTaaJ-sim3') ret next~~:did,not,check,under,the,BIGTK \
$(step 'wifi status')\
$(keys "$EAP taaj.test /eap-other-ca.der /eap-chain.pem wifi.eap.ann") ret ~~ \
$(keys "$EAP other.test /eap-ca.der /eap-chain.pem wifi.eap.ann") ret ~~ \
$(keys "$EAP taaj.test /eap-ca.der") ret ~~ \
$(step 'keyring import sign wifi.eap.ann /eap.key')$(step 'rm /eap.key')\
$(keys "$EAP taaj.test /eap-ca.der /eap-chain.pem wifi.eap.ann") ret ~~ next~~:is,192.168.53.20 \
$(step 'ping 192.168.53.1 2')\
$(step 'wifi status')\
$(keys "$EAP taaj.test /eap-ca.der /eap-ec-chain.pem wifi.eap.ann") ret ~~ \
$(step 'keyring import sign-p256 wifi.eap.ec /eap-ec.key')$(step 'rm /eap-ec.key')\
$(keys "$EAP taaj.test /eap-ca.der /eap-ec-chain.pem wifi.eap.ec") ret ~~ next~~:is,192.168.53.20 \
$(step 'ping 192.168.53.1 2')\
$(step 'wifi sim signal TheTaaJ-peap -45')\
$(keys "$PEAP /eap-other-ca.der peap < /radius.pw") ret ~~ \
$(keys "$PEAP /eap-ca.der peap < /wrong.pw") ret ~~ \
$(keys "$PEAP /eap-ca.der peap < /radius.pw") ret ~~ next~~:is,192.168.54.20 \
$(step 'ping 192.168.54.1 2')\
$(keys "$PEAP /eap-ca.der ttls-pap < /radius.pw") ret ~~ next~~:is,192.168.54.20 \
$(step 'ping 192.168.54.1 2')\
$(keys "$PEAP /eap-ca.der ttls-mschapv2 < /radius.pw") ret ~~ next~~:is,192.168.54.20 \
$(step 'ping 192.168.54.1 2')\
$(step 'wifi sim signal 02:54:61:61:4a:a7 -45')\
$(keys 'wifi sim signal 02:54:61:61:4a:a6 -78') ret next~~:roamed,to,TheTaaJ-peap \
$(step 'ping 192.168.54.1 2')\
$(step 'wifi status')\
$(step 'wifi sim signal TheTaaJ-ft -45')\
$(keys 'wifi join TheTaaJ-ft < /ft.psk') ret ~~ next~~:is,192.168.55.20 \
$(step 'ping 192.168.55.1 2')\
$(step 'wifi sim signal 02:54:61:61:4a:a9 -45')\
$(keys 'wifi sim signal 02:54:61:61:4a:a8 -78') ret next~~:roamed,to,TheTaaJ-ft \
$(step 'ping 192.168.55.1 2')\
$(step 'wifi status')\
$(step 'rm /radius.pw')$(step 'rm /wrong.pw')$(step 'rm /ft.psk')\
$(keys 'niccheck stall nic.wlan') ret next~~:another,answers ~ \
$(step 'rm /right.psk')$(step 'rm /wrong.psk')"

echo "Booting with wifisim (log: $LOG)..."
rm -f "$LOG" "$LOG.text"
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$WORK/wifi.iso" "$LOG" 660
tr -d '\r' < "$LOG" > "$LOG.text"

said "^\[wlan\] a simulated Wi-Fi card $CARD \(wifisim\): its access points \"TheTaaJ-sim\" 02:54:61:61:4a:a0 on channel 6, WPA2-Personal, and \"TheTaaJ-sim3\" 02:54:61:61:4a:a3 on channel 11, WPA3-Personal, 802\.11w required; and \"TheTaaJ-open\" 02:54:61:61:4a:a1 on channel 1, open \(not encrypted\)" "wlan did not say its simulated card and access points"
said '^\[wlan\] and "TheTaaJ-eap" 02:54:61:61:4a:a5 on channel 9, WPA2/WPA3-Enterprise \(EAP-TLS\): its server taaj\.test' "wlan did not say its Enterprise access point"
said "^\[net\] a Wi-Fi station $CARD - its link is down" "the network service did not take the Wi-Fi station as a card"
said '^not connected' "wifi status did not say not connected before a join"
said '^4 networks found' "the scan did not find four networks"
said '^TheTaaJ-open +02:54:61:61:4a:a1  channel  1   -54 dBm  open  NOT ENCRYPTED: anyone nearby can read what is sent' "the scan did not show TheTaaJ-open as open and not encrypted"
said '^TheTaaJ-sim +02:54:61:61:4a:a0  channel  6   -42 dBm  WPA2-Personal' "the scan did not show TheTaaJ-sim on channel 6, WPA2-Personal"
said '^TheTaaJ-sim3 +02:54:61:61:4a:a3  channel 11   -48 dBm  WPA3-Personal' "the scan did not show TheTaaJ-sim3 on channel 11, WPA3-Personal"
said "^wifi: typed here, the passphrase would be shown" "wifi join took a passphrase from the keyboard without being told it is shown"
said '^wifi: no network of that name answered' "joining a network that is not there did not fail cleanly"
said '^wifi: the 4-way handshake failed: the passphrase is probably wrong' "the wrong passphrase did not fail cleanly"
said '^\[wlan\] the 4-way handshake failed' "wlan did not say the handshake failed"
said '^connected: TheTaaJ-sim' "the right passphrase did not join"
said '^\[wlan\] joined TheTaaJ-sim \(02:54:61:61:4a:a0\) on channel 6, WPA2-Personal: the link is up' "wlan did not say it joined"
said "^\[net\] the Wi-Fi station's link is back: asking DHCP again|^\[net\] a Wi-Fi station $CARD\$" "the network service did not see the link come up"
said "^\[net\] the Wi-Fi station $CARD is 192\.168\.50\.20/24, from 192\.168\.50\.1, for 3600 s, with its router at 192\.168\.50\.1" "DHCP over Wi-Fi gave no address"
said '^[0-9]+ bytes from 192\.168\.50\.1: seq=' "no ping answered through the simulated network"
said '^3 sent to 192\.168\.50\.1, 3 answered' "not every ping was answered"
said '^tcpsend: connected to 192\.168\.50\.1:7' "no TCP connection through WPA2"
said '^tcpsend: \| over WPA2$' "TCP was not echoed through WPA2"
said '^frames: [1-9][0-9]* sent and [1-9][0-9]* received under CCMP, 0 dropped' "wifi status did not count frames through CCMP"
said '^left' "wifi leave did not leave"
said "^\[net\] the Wi-Fi station's link is down" "the network service did not see the link go down after leaving"
# WPA3: a wrong password, then joined with SAE and kept.
said "^wifi: SAE's exchange failed: the password is probably wrong" "the wrong WPA3 password did not fail cleanly"
said "^\[wlan\] SAE's exchange failed" "wlan did not say SAE failed"
said '^connected: TheTaaJ-sim3 ' "the right password did not join the WPA3 network"
said '^kept: sealed by the keyring and joined again at the next start' "wifi join keep did not say the network is kept"
said '^\[wlan\] joined TheTaaJ-sim3 \(02:54:61:61:4a:a3\) on channel 11, WPA3-Personal: the link is up' "wlan did not say it joined the WPA3 network"
said "^\[net\] the Wi-Fi station $CARD is 192\.168\.51\.20/24, from 192\.168\.51\.1, for 3600 s, with its router at 192\.168\.51\.1" "DHCP over WPA3 gave no address"
said '^3 sent to 192\.168\.51\.1, 3 answered' "not every ping through WPA3 was answered"
said '^tcpsend: \| over WPA3$' "TCP was not echoed through WPA3"
# Kept: waiting for the ring, written once it was unlocked, read back by
# a new wlan, which joined by itself; then forgotten.
[ "$(grep -ac '\[wlan\] networks kept wait for the keyring to be unlocked' "$LOG.text")" -eq 1 ] || fail "wlan did not say once that the networks kept wait for the keyring"
said '^keyring: unlocked \(a new ring, made with this passphrase\)$' "keyring unlock < /pass did not make the ring"
said '\[keyd\] made wifi\.networks, a seal key' "keyd did not make the networks' sealing key"
said '\[wlan\] 1 network kept in /var/wifi/networks, sealed by the keyring$' "wlan did not keep the network once the ring was unlocked"
said '^1 network kept$' "wifi kept did not list one network"
said '^TheTaaJ-sim3$' "wifi kept did not name the network"
said '\[wlan\] 1 network kept, loaded from /var/wifi/networks$' "the restarted wlan did not read the network back"
said '\[wlan\] joining TheTaaJ-sim3, a network kept$' "the restarted wlan did not join the network kept"
[ "$(grep -ac '^\[wlan\] joined TheTaaJ-sim3 ' "$LOG.text")" -ge 2 ] || fail "the restarted wlan did not join the WPA3 network again"
said '^TheTaaJ-sim3 no longer kept' "wifi forget did not forget"
said '\[wlan\] 0 networks kept in /var/wifi/networks' "wlan did not write the table without it"
said '^0 networks kept$' "wifi kept still listed a network"
# k218-wifi-2. 802.11w on the WPA3 network: the forged deauthentication
# checked with the access point, ignored; the connection kept.
said '\[wlan\] simulated: a deauthentication forged in TheTaaJ-sim3.s name' "wifi sim did not forge a deauthentication"
said '\[wlan\] an unprotected deauthentication: the access point asked under the keys \(SA Query\)' "wlan did not check the forged deauthentication with an SA Query"
said '\[wlan\] 1 management frame ignored: unprotected, replayed or forged on a connection with 802\.11w' "wlan did not ignore the forged deauthentication"
said '^management frames protected \(802\.11w\)' "wifi status did not say the WPA3 connection is protected"
said '^management frames: 1 forged or replayed dropped, 1 SA queries$' "wifi status did not count the forged frame and the SA Query"
[ "$(grep -ac '^2 sent to 192\.168\.51\.1, 2 answered' "$LOG.text")" -ge 2 ] || fail "pings through WPA3 after the forged deauthentication and after joining again were not all answered"
# The link dropped: lost, joined again, DHCP again.
said '\[wlan\] simulated: TheTaaJ-sim3 out of the air for 6 s' "wifi sim did not drop the access point"
said '\[wlan\] the access point was not heard for 2 s: the link was lost' "wlan did not notice the beacons stop"
said '\[wlan\] TheTaaJ-sim3 will be joined again: the first try in 1 s' "wlan did not start joining again"
said '\[wlan\] joining TheTaaJ-sim3 again' "wlan did not try the network lost"
said '\[wlan\] TheTaaJ-sim3 joined again' "wlan did not join the network lost again"
[ "$(grep -ac "^\[net\] the Wi-Fi station $CARD is 192\.168\.51\.20/24" "$LOG.text")" -ge 3 ] || fail "the network service did not ask DHCP again after the link came back"
# WPA2 without 802.11w: the forged deauthentication obeyed, the network
# joined again.
said '\[wlan\] the access point ended the connection \(reason 7\)' "a forged deauthentication was not obeyed on WPA2 without 802.11w"
said '\[wlan\] TheTaaJ-sim joined again' "wlan did not join TheTaaJ-sim again after the deauthentication"
said '^management frames not protected: the network does not offer 802\.11w' "wifi status did not say the WPA2 connection is unprotected"
# Open networks: only as open, and said so.
said '^wifi: the network is open - not encrypted: joined only when asked for as open' "a passphrase join of an open network was not refused"
said '^wifi: the network is encrypted: a passphrase is needed' "an open join of an encrypted network was not refused"
said '^connected: TheTaaJ-open .*NOT ENCRYPTED' "the open network was not joined, or not said to be unencrypted"
said '^an open network: nothing is encrypted' "wifi status or join did not warn of the open network"
said "^\[net\] the Wi-Fi station $CARD is 192\.168\.52\.20/24" "DHCP over the open network gave no address"
said '^2 sent to 192\.168\.52\.1, 2 answered' "pings through the open network were not answered"
# k218-wifi-3: scanned while connected (the second access point of
# TheTaaJ-sim3 heard), no roam while the first is heard well; weak, a
# scan of wlan's own and a roam with SAE, the link kept (no new DHCP);
# back with the PMKSA cached.
said '^\[wlan\] and a second access point of "TheTaaJ-sim3" 02:54:61:61:4a:a4 on channel 3 \(the same network behind it, for roaming\): out of range' "wlan did not say the second access point of TheTaaJ-sim3"
said '\[wlan\] simulated: 02:54:61:61:4a:a4 heard at -45 dBm' "wifi sim signal did not bring the second access point in"
said '^5 networks found' "a scan while connected did not find five networks"
[ "$(grep -acE '^TheTaaJ-sim3 +02:54:61:61:4a:a4  channel  3   -45 dBm  WPA3-Personal' "$LOG.text")" -ge 1 ] || fail "the scan while connected did not list the second access point"
said "\[wlan\] TheTaaJ-sim3's access point is heard at -[0-9]+ dBm: scanning for a stronger one of it, connected" "wlan did not scan by itself when the access point weakened"
said '\[wlan\] roaming from 02:54:61:61:4a:a3 \(-[0-9]+ dBm\) to 02:54:61:61:4a:a4 on channel 3 \(-45 dBm\)' "wlan did not roam to the stronger access point"
said '\[wlan\] roamed to TheTaaJ-sim3 \(02:54:61:61:4a:a4\) on channel 3, WPA3-Personal: SAE made with it; the link kept' "the roam to the second access point did not end connected"
said '\[wlan\] roaming from 02:54:61:61:4a:a4 \(-[0-9]+ dBm\) to 02:54:61:61:4a:a3 on channel 11 \(-40 dBm\)' "wlan did not roam back"
said '\[wlan\] roamed to TheTaaJ-sim3 \(02:54:61:61:4a:a3\) on channel 11, WPA3-Personal: its PMK cached \(PMKSA\): no new SAE exchange; the link kept' "the roam back did not use the PMKSA cached"
said '^signal -[0-9]+ dBm \(averaged\); roamed 2 times within the network' "wifi status did not count two roams"
[ "$(grep -ac '^2 sent to 192\.168\.51\.1, 2 answered' "$LOG.text")" -ge 4 ] || fail "pings after roaming were not all answered"
grep -aq '\[wlan\] roaming failed' "$LOG.text" && fail "a roam failed"
# Beacon protection: the forged beacon counted and ignored, the only one.
said "\[wlan\] simulated: a beacon forged in TheTaaJ-sim3.s name" "wifi sim did not forge a beacon"
said "\[wlan\] 1 beacon in the access point.s name ignored: it did not check under the BIGTK \(beacon protection\)" "wlan did not ignore the forged beacon"
[ "$(grep -ac 'beacons\? in the access point.s name ignored' "$LOG.text")" -eq 1 ] || fail "a real beacon was taken for a forged one"
said '^beacons protected \(BIGTK\)' "wifi status did not say the beacons are protected"
said '^beacons: 1 forged or replayed dropped' "wifi status did not count the forged beacon"
# Counters per connection; the access point's SA Query to the old
# association unreadable, not forged; a failed hand join goes back to the
# network it left.
[ "$(grep -ac '^management frames: 1 forged or replayed dropped, 1 SA queries$' "$LOG.text")" -eq 1 ] || fail "a later connection showed an earlier one's forged frame"
said '^since wlan started: [0-9]+ frames sent and [0-9]+ received under CCMP, [0-9]+ dropped; 1 management frames and 0 beacons forged or replayed dropped, 1 SA queries' "wifi status did not keep the totals since wlan started"
said '\[wlan\] [0-9]+ protected management frames? from the access point could not be read: no keys with it yet' "wlan did not say the access point's SA Queries under the old keys were unreadable"
said '\[wlan\] the join asked failed: TheTaaJ-sim, the network left, will be joined again' "a failed hand join did not go back to the network it left"
# k218-eap-1: the Enterprise network - refused for the wrong CA, the
# wrong server name and no client certificate, each said; joined with
# the certificate, its key in keyd; DHCP and pings through it.
said '^TheTaaJ-eap +02:54:61:61:4a:a5  channel  9  +-[0-9]+ dBm  WPA2-Enterprise' "the scan did not show TheTaaJ-eap, WPA2-Enterprise"
said '^\[wlan\] joining TheTaaJ-eap, an Enterprise network \(EAP-TLS\) as ann@taaj\.test, its server taaj\.test pinned' "wlan did not say it joins the Enterprise network"
said '^wifi: refused: the network.s server certificate is not signed by the CA pinned for it' "a server certificate of another CA was not refused"
said '^wifi: refused: the network.s server certificate is not for the server name pinned for it' "a server certificate for another name was not refused"
said '^wifi: the network requires a client certificate, and none it takes was given' "a join without a client certificate was not refused clearly"
said '^keyring: imported wifi\.eap\.ann, a sign key, from /eap\.key' "the client certificate's key was not imported"
said '^connected: TheTaaJ-eap ' "the Enterprise network was not joined with the client certificate"
said '^\[wlan\] joined TheTaaJ-eap \(02:54:61:61:4a:a5\) on channel 9, WPA2-Enterprise: the link is up' "wlan did not say it joined the Enterprise network"
said "^\[net\] the Wi-Fi station $CARD is 192\.168\.53\.20/24" "DHCP over the Enterprise network gave no address"
said '^2 sent to 192\.168\.53\.1, 2 answered' "pings through the Enterprise network were not answered"
# k218-eap-2: a P-256 certificate with the Ed25519 key refused, as the
# key's fault; then joined with its own P-256 key, imported as sign-p256.
said "^\[wlan\] the client certificate's key wifi\.eap\.ann could not be used: a sign key, and the certificate's is sign-p256" "an Ed25519 key was used for a P-256 certificate"
said "^wifi: the client certificate's key could not be used" "a key of the wrong kind was not said as the key's fault"
said '^keyring: imported wifi\.eap\.ec, a sign-p256 key, from /eap-ec\.key' "the P-256 client key was not imported"
[ "$(grep -ac '^2 sent to 192\.168\.53\.1, 2 answered' "$LOG.text")" -eq 2 ] || fail "pings through the Enterprise network joined with the P-256 key were not answered"
[ "$(grep -ac '^\[wlan\] joined TheTaaJ-eap ' "$LOG.text")" -eq 2 ] || fail "an Enterprise join that should have been refused connected, or the P-256 join did not"
# The key is opened only to sign, once the server is the one pinned:
# never for the server of another CA or name.
[ "$(grep -ac "^\[wlan\] the client certificate's key wifi\.eap\.ann could not be used: no key by that name" "$LOG.text")" -eq 0 ] || fail "the client certificate's key was asked for a server not pinned"
# k218-auth-1: PEAP and EAP-TTLS. The wrong CA refused before any
# password - the server's log has TLS refused and no inner identity
# before the first one inside a tunnel - the wrong password refused,
# then each method joined, its password checked by the server.
said '^\[wlan\] and "TheTaaJ-peap" 02:54:61:61:4a:a6 and 02:54:61:61:4a:a7 on channels 4 and 8, WPA2/WPA3-Enterprise with FT-802\.1X: PEAP and EAP-TTLS against its RADIUS-like server \(taaj\.test\); and "TheTaaJ-ft" 02:54:61:61:4a:a8 and 02:54:61:61:4a:a9 on channels 2 and 10, FT-PSK' "wlan did not say its password and FT access points"
said '^\[wlan\] joining TheTaaJ-peap, an Enterprise network \(PEAP-MSCHAPv2\) as bob@taaj\.test, its server taaj\.test pinned; the password goes only inside TLS to it' "wlan did not say it joins the PEAP network"
said "^wifi: refused: the network.s server certificate is not signed by the CA pinned for it" "the PEAP server of another CA was not refused"
said '^\[wlan\] sim radius \(TheTaaJ-peap\): TLS refused by the peer \(alert' "the RADIUS-like server did not log TLS refused for the wrong CA"
[ "$(grep -an '\[wlan\] sim radius (TheTaaJ-peap): TLS refused by the peer' "$LOG.text" | head -1 | cut -d: -f1)" -lt "$(grep -an '\[wlan\] sim radius (TheTaaJ-peap): inner identity' "$LOG.text" | head -1 | cut -d: -f1)" ] || fail "something reached the inside of a tunnel before the wrong CA was refused"
said '^\[wlan\] sim radius \(TheTaaJ-peap\): MS-CHAPv2 answer wrong for bob@taaj\.test' "the server did not log the wrong password"
said '^wifi: the network refused the identity or password \(PEAP/TTLS\)' "the wrong password was not said as the password's"
[ "$(grep -ac '^\[wlan\] sim radius (TheTaaJ-peap): MS-CHAPv2 answer checked for bob@taaj\.test' "$LOG.text")" -eq 2 ] || fail "PEAP and TTLS-MSCHAPv2 were not both checked by the server"
said '^\[wlan\] sim radius \(TheTaaJ-peap\): PAP password checked for bob@taaj\.test' "TTLS-PAP was not checked by the server"
said '^\[wlan\] sim radius \(TheTaaJ-peap\): TTLS: the tunnel is up' "the server did not log a TTLS tunnel"
[ "$(grep -ac '^\[wlan\] joined TheTaaJ-peap (02:54:61:61:4a:a6) on channel 4, WPA2-Enterprise with fast transition (802\.11r): the link is up' "$LOG.text")" -eq 3 ] || fail "the three password methods did not each join with FT-802.1X"
[ "$(grep -ac '^2 sent to 192\.168\.54\.1, 2 answered' "$LOG.text")" -eq 4 ] || fail "pings through the password network were not all answered"
# Fast transition: FT-802.1X roamed with no EAP (no new server log
# lines) and no 4-way handshake; FT-PSK the same.
said '\[wlan\] roamed to TheTaaJ-peap \(02:54:61:61:4a:a7\) on channel 8, WPA2-Enterprise: fast transition \(802\.11r\): keys in the reassociation, no 4-way handshake; the link kept' "wlan did not roam by FT on the password network"
said "^\[net\] the Wi-Fi station $CARD is 192\.168\.55\.20/24" "DHCP over the FT-PSK network gave no address"
said '^\[wlan\] joined TheTaaJ-ft \(02:54:61:61:4a:a8\) on channel 2, WPA2-Personal with fast transition \(802\.11r\): the link is up' "the FT-PSK network was not joined with FT"
said '\[wlan\] roamed to TheTaaJ-ft \(02:54:61:61:4a:a9\) on channel 10, WPA2-Personal: fast transition \(802\.11r\): keys in the reassociation, no 4-way handshake; the link kept' "wlan did not roam by FT on the FT-PSK network"
[ "$(grep -ac '^fast transition (802\.11r): 1 roam with no 4-way handshake; 1 4-way handshake this connection' "$LOG.text")" -eq 2 ] || fail "wifi status did not count one fast roam and one handshake on each FT network"
[ "$(grep -ac '^2 sent to 192\.168\.55\.1, 2 answered' "$LOG.text")" -eq 2 ] || fail "pings through the FT-PSK network were not all answered"
grep -aq '\[wlan\] roaming failed' "$LOG.text" && fail "a roam failed"
# Init's watchdog: wlan made to hang is stopped and started again.
said '\[niccheck\] stall: the driver was stopped, and another answers' "init's watchdog did not replace a hung wlan"
[ "$(grep -ac '^\[wlan\] a simulated Wi-Fi card' "$LOG.text")" -ge 3 ] || fail "wlan was not started again after it hung"
# The e1000 card's network is as it was.
said '^\[net\] this machine is 10\.0\.2\.15/24' "the wired card lost its address"

# The passphrases are nowhere: not in what the machine said, not in its
# log on the disk.
grep -aq -e "$RIGHT" -e "$WRONG" -e "$RING" "$LOG.text" && fail "a passphrase is in the serial log"
"$TFSTOOL" get "$DISK" var/log/system.log > "$WORK/system.log" 2>/dev/null || fail "no system log on the disk"
grep -aq -e "$RIGHT" -e "$WRONG" -e "$RING" "$WORK/system.log" && fail "a passphrase is in the system log"
grep -aiq -e "$EAP_KEY" -e "$EAP_EC_KEY" "$LOG.text" "$WORK/system.log" && fail "a client certificate's key is in a log"
grep -aq -e "$RADIUS_PW" -e "$WRONG_PW" -e "$FT_PSK" "$LOG.text" "$WORK/system.log" && fail "an Enterprise password or the FT passphrase is in a log"
"$TFSTOOL" get "$DISK" radius.pw > /dev/null 2>&1 && fail "the Enterprise password's file was not removed"
"$TFSTOOL" get "$DISK" eap-ec.key > /dev/null 2>&1 && fail "the P-256 client key's file was not removed"
"$TFSTOOL" get "$DISK" eap.key > /dev/null 2>&1 && fail "the client key's file was not removed"
"$TFSTOOL" get "$DISK" right.psk > /dev/null 2>&1 && fail "the passphrase's file was not removed"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the ring's passphrase's file was not removed"
# The table on the disk: sealed - neither the passphrase nor the table's
# magic in the clear; written whole (no .new left).
"$TFSTOOL" get "$DISK" var/wifi/networks > "$WORK/networks" 2>/dev/null || fail "no /var/wifi/networks on the disk"
[ -s "$WORK/networks" ] || fail "/var/wifi/networks is empty"
grep -aq -e "$RIGHT" -e "TWN" -e "TheTaaJ-sim3" "$WORK/networks" && fail "/var/wifi/networks has something in the clear"
"$TFSTOOL" get "$DISK" var/wifi/networks.new > /dev/null 2>&1 && fail "/var/wifi/networks.new was left"
rm -rf "$WORK"

grep -a '^\[wlan\]\|^\[net\] .*Wi-Fi\|^wifi: \|^connected: \|^kept\|^keyring: imported\|^[23] sent\|^tcpsend: |\|^management\|^fast transition\|^\[niccheck\]' "$LOG.text"
echo "wifi-test: scanned four networks; WPA2 and WPA3 (SAE): wrong passphrases refused, joined, DHCP, pings and TCP through CCMP; a network kept sealed, read back and joined by a restarted wlan, then forgotten; 802.11w: a forged deauthentication checked by an SA Query and ignored on WPA3, obeyed on WPA2 and joined again; the link dropped and joined again with DHCP; an open network only as open, said unencrypted; scanned while connected and roamed between two access points of one network (SAE, then the PMKSA cached), the link kept; a forged beacon ignored under beacon protection; counters per connection; a failed hand join back to the network left; an Enterprise network (EAP-TLS) refused for the wrong CA, the wrong server name and no client certificate, joined with the certificate, its key signing in keyd, DHCP and pings through it, and again with a P-256 certificate and key (a key of the wrong kind refused); PEAP and EAP-TTLS (PAP, MS-CHAPv2) against a RADIUS-like server - the wrong CA refused before any password, a wrong password refused - each joined with FT-802.1X; fast transition roams (FT-802.1X, FT-PSK) with no EAP and no 4-way handshake; a hung wlan replaced by init's watchdog; no passphrase or password in any log or in the clear on the disk"
