#!/bin/sh
# wifi-test.sh - Wi-Fi end to end without a radio (TheTaaJ K218,
# k218-sim-1). QEMU has no Wi-Fi card; the kernel's command line word
# `wifisim` starts wlan, the station, with its simulated card: an access
# point "TheTaaJ-sim" (WPA2-Personal, CCMP) on channel 6 and a little
# network behind it - a router at 192.168.50.1 that answers ARP and
# pings and gives addresses by DHCP. Everything but the radio is the
# real code: the scan, open-system authentication, association, the
# 4-way handshake, CCMP both ways, the card protocol to the network
# service, DHCP, IPv4.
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
#   wifi status                            connected, frames counted
#   wifi leave                             the link goes down
#
# Then: neither passphrase is anywhere in the serial log or the system
# log on the disk.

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

# The passphrases, as files on the disk.
printf '%s\n' "$RIGHT" > "$WORK/right.psk"
printf '%s\n' "$WRONG" > "$WORK/wrong.psk"
"$TFSTOOL" put "$DISK" right.psk "$WORK/right.psk" > /dev/null || fail "cannot put the passphrase's file on the disk"
"$TFSTOOL" put "$DISK" wrong.psk "$WORK/wrong.psk" > /dev/null || fail "cannot put the wrong passphrase's file on the disk"
rm -f "$WORK/right.psk" "$WORK/wrong.psk"

KEYS="see~~:this,machine,is see~~:a,simulated,Wi-Fi,card $(keys 'cd bin') ret ~ \
$(step 'wifi status')\
$(step 'wifi scan')\
$(step 'wifi join TheTaaJ-sim')\
$(step 'wifi join elsewhere < /right.psk')\
$(keys 'wifi join TheTaaJ-sim < /wrong.psk') ret ~~ \
$(keys 'wifi join TheTaaJ-sim < /right.psk') ret ~~ \
see~~:Wi-Fi,station,$CARD,is \
$(step 'ping 192.168.50.1 3')\
$(step 'wifi status')\
$(step 'wifi leave')\
see~~:Wi-Fi,station's,link,is,down \
$(step 'rm /right.psk')$(step 'rm /wrong.psk')"

echo "Booting with wifisim (log: $LOG)..."
rm -f "$LOG" "$LOG.text"
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$WORK/wifi.iso" "$LOG" 120
tr -d '\r' < "$LOG" > "$LOG.text"

said "^\[wlan\] a simulated Wi-Fi card $CARD \(wifisim\): its access point \"TheTaaJ-sim\"" "wlan did not say its simulated card"
said "^\[net\] a Wi-Fi station $CARD - its link is down" "the network service did not take the Wi-Fi station as a card"
said '^not connected' "wifi status did not say not connected before a join"
said '^1 network found' "the scan did not find one network"
said '^TheTaaJ-sim +02:54:61:61:4a:a0  channel  6   -42 dBm  WPA2-Personal' "the scan did not show TheTaaJ-sim on channel 6, WPA2-Personal"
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
said '^frames: [1-9][0-9]* sent and [1-9][0-9]* received under CCMP, 0 dropped' "wifi status did not count frames through CCMP"
said '^left' "wifi leave did not leave"
said "^\[net\] the Wi-Fi station's link is down" "the network service did not see the link go down after leaving"
# The e1000 card's network is as it was.
said '^\[net\] this machine is 10\.0\.2\.15/24' "the wired card lost its address"

# The passphrases are nowhere: not in what the machine said, not in its
# log on the disk.
grep -aq -e "$RIGHT" -e "$WRONG" "$LOG.text" && fail "a passphrase is in the serial log"
"$TFSTOOL" get "$DISK" var/log/system.log > "$WORK/system.log" 2>/dev/null || fail "no system log on the disk"
grep -aq -e "$RIGHT" -e "$WRONG" "$WORK/system.log" && fail "a passphrase is in the system log"
"$TFSTOOL" get "$DISK" right.psk > /dev/null 2>&1 && fail "the passphrase's file was not removed"
rm -rf "$WORK"

grep -a '^\[wlan\]\|^\[net\] .*Wi-Fi\|^wifi: \|^connected: \|^3 sent' "$LOG.text"
echo "wifi-test: scanned, a wrong passphrase refused, joined, DHCP and pings through CCMP, left; no passphrase in any log"
