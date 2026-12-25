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
# Then: neither passphrase is anywhere in the serial log or the system
# log on the disk, nor in the clear in /var/wifi/networks.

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
$(step 'rm /right.psk')$(step 'rm /wrong.psk')"

echo "Booting with wifisim (log: $LOG)..."
rm -f "$LOG" "$LOG.text"
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$WORK/wifi.iso" "$LOG" 240
tr -d '\r' < "$LOG" > "$LOG.text"

said "^\[wlan\] a simulated Wi-Fi card $CARD \(wifisim\): its access points \"TheTaaJ-sim\" 02:54:61:61:4a:a0 on channel 6, WPA2-Personal, and \"TheTaaJ-sim3\" 02:54:61:61:4a:a3 on channel 11, WPA3-Personal" "wlan did not say its simulated card and access points"
said "^\[net\] a Wi-Fi station $CARD - its link is down" "the network service did not take the Wi-Fi station as a card"
said '^not connected' "wifi status did not say not connected before a join"
said '^2 networks found' "the scan did not find two networks"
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
# The e1000 card's network is as it was.
said '^\[net\] this machine is 10\.0\.2\.15/24' "the wired card lost its address"

# The passphrases are nowhere: not in what the machine said, not in its
# log on the disk.
grep -aq -e "$RIGHT" -e "$WRONG" -e "$RING" "$LOG.text" && fail "a passphrase is in the serial log"
"$TFSTOOL" get "$DISK" var/log/system.log > "$WORK/system.log" 2>/dev/null || fail "no system log on the disk"
grep -aq -e "$RIGHT" -e "$WRONG" -e "$RING" "$WORK/system.log" && fail "a passphrase is in the system log"
"$TFSTOOL" get "$DISK" right.psk > /dev/null 2>&1 && fail "the passphrase's file was not removed"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the ring's passphrase's file was not removed"
# The table on the disk: sealed - neither the passphrase nor the table's
# magic in the clear; written whole (no .new left).
"$TFSTOOL" get "$DISK" var/wifi/networks > "$WORK/networks" 2>/dev/null || fail "no /var/wifi/networks on the disk"
[ -s "$WORK/networks" ] || fail "/var/wifi/networks is empty"
grep -aq -e "$RIGHT" -e "TWN" -e "TheTaaJ-sim3" "$WORK/networks" && fail "/var/wifi/networks has something in the clear"
"$TFSTOOL" get "$DISK" var/wifi/networks.new > /dev/null 2>&1 && fail "/var/wifi/networks.new was left"
rm -rf "$WORK"

grep -a '^\[wlan\]\|^\[net\] .*Wi-Fi\|^wifi: \|^connected: \|^kept\|^3 sent\|^tcpsend: |' "$LOG.text"
echo "wifi-test: scanned two networks; WPA2 and WPA3 (SAE): wrong passphrases refused, joined, DHCP, pings and TCP through CCMP; a network kept sealed, read back and joined by a restarted wlan, then forgotten; no passphrase in any log or in the clear on the disk"
