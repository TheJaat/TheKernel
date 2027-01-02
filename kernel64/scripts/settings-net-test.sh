#!/bin/sh
# settings-net-test.sh - the Settings app's Network page (TheTaaJ
# settings-net-1), driven from the keyboard on a machine with a wired
# card (QEMU's, DHCP from QEMU's own network) and the simulated Wi-Fi
# radio (the kernel's `wifisim`: wifi-test.sh's access points).
#
#   usage: settings-net-test.sh ISO_DIR DISK LOG
#
# The CD is ISO_DIR's with a menu.cfg of one entry, its command line
# `wifisim` (as wifi-test.sh makes it). The machine's shell has every
# name, so Settings, started from it, has "net.admin" and "wlan": the
# page may change things.
#
#   netinfo                       the address DHCP gave: the page must
#                                 show the same
#   netfilter drop 10.9.9.0/24 udp 53
#                                 a rule for the Firewall view
#   settings &, Shift+Tab twice   "Network" (beside About this system)
#     the interfaces              interface 0 wired, as netinfo said
#     Enter, Tab, Enter           its Addresses, "By hand"
#     Tab, the address 10.0.2.50, Enter
#                                 applied on trial for 20 s: the network
#                                 service says it, the new router
#                                 (10.0.2.2) answers the page's ping
#     (nothing)                   20 s pass: the service puts DHCP's
#                                 address back by itself, the page says
#                                 "not kept in time"
#     the same again, then Keep   kept: by hand from now on
#     Tab twice, Enter            Wi-Fi: wlan's state and networks kept
#     Tab, Enter                  Scan: the simulated networks, the
#                                 strongest (TheTaaJ-sim) chosen
#     Tab twice, the passphrase, Tab twice, Enter
#                                 "Connect, keep": joined, DHCP over
#                                 Wi-Fi, kept (for this run: no ring)
#     Tab, Tab, Enter             Forget: no longer kept
#     Tab, Enter; Tab x3, Enter   back; the Firewall view: the rule
#     Tab, Enter; Tab x4, Enter, Alt+F4
#                                 back to the settings, closed
#   netinfo                       10.0.2.50/24, "set by hand"
#   ping 10.0.2.2 2               answered from the address set by hand
#   netinfo route address 0 dhcp  refused: netinfo has only "net" - what
#                                 a user's Settings has (K108)
#   route address 0 dhcp trial 0  DHCP's again, for good: 10.0.2.15
#   netinfo                       10.0.2.15/24 again
#
# Then: the passphrase is nowhere in the log.

set -u
ISO_DIR=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
MKISO=${MKISO:-$ROOT/tools/mkiso/target/release/mkiso}
# The simulated network's passphrase (user/src/bin/wlan.rs, as
# wifi-test.sh's): a test network's, guarding nothing.
RIGHT=taaj-wifi-test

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

WORK=$LOG.work
rm -rf "$WORK"
mkdir -p "$WORK/iso"
cp -r "$ISO_DIR"/. "$WORK/iso/"
printf '# settings-net-test.sh: the simulated Wi-Fi card (settings-net-1)\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | wifisim\n' > "$WORK/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$WORK/net.iso" "$WORK/iso" > /dev/null || fail "cannot make the CD"
rm -rf "$WORK/iso"

# The address field emptied: End, then Backspace over its 15 at most.
CLEAR="end backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace"
# From the interfaces' list: its Addresses, by hand, the address typed
# and Enter in its field (Apply).
BY_HAND="ret see:network,view:,Addresses tab ret see:network:,way:,by,hand tab $CLEAR $(keys '10.0.2.50') ret"

KEYS="see~~:this,machine,is see~~:a,simulated,Wi-Fi,card $(keys 'cd bin') ret ~ \
$(step 'netinfo')\
$(step 'netfilter drop 10.9.9.0/24 udp 53')\
$(keys 'settings') spc shift-7 ret see:[settings],window shift-tab shift-tab ret see:network:,changes,allowed \
$BY_HAND see:network,view:,Confirm see~~:router,10.0.2.2,answered see~~:network:,Not,kept,in,time \
$BY_HAND next:network,view:,Confirm next~~:router,10.0.2.2,answered shift-tab ret see:network:,Kept: \
tab tab ret see:network,view:,Wi-Fi see:wifi:,kept: \
tab ret see~~:wifi:,4,networks \
tab tab $(keys "$RIGHT") tab tab ret see~~:wifi:,joined,TheTaaJ-sim next:wifi:,kept:,TheTaaJ-sim \
tab tab ret see:wifi:,forgot,TheTaaJ-sim next:wifi:,kept:,none \
tab ret next:network,view:,Status tab tab tab ret see:firewall: \
tab ret next:network,view:,Status tab tab tab tab ret see:back,to,the,settings alt-f4 see:[settings],closed ~ \
$(step 'netinfo')\
$(keys 'ping 10.0.2.2 2') ret ~~ \
$(step 'netinfo route address 0 dhcp')\
$(keys 'route address 0 dhcp trial 0') ret ~ next~~:from,DHCP,again \
$(step 'netinfo')"

echo "Booting with wifisim, Settings' Network page (log: $LOG)..."
rm -f "$LOG" "$LOG.text"
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$WORK/net.iso" "$LOG" 420
tr -d '\r' < "$LOG" > "$LOG.text"

# What netinfo said first, and what the page shows.
FIRST=$(grep -a -m1 '^address  ' "$LOG.text" | awk '{print $2}' | cut -d/ -f1)
[ -n "$FIRST" ] || fail "netinfo did not say the machine's address"
ESCAPED=$(printf '%s' "$FIRST" | sed 's/\./\\./g')
said "^\[settings\] network: 0 wired, up: $ESCAPED/24 \(DHCP\); Router: 10\.0\.2\.2; DNS: 10\.0\.2\.3; DHCP lease from 10\.0\.2\.2, for " "the page did not show interface 0 as netinfo did ($FIRST), its router, name server and lease"
said '^\[settings\] network: 1 Wi-Fi, (up|down): ' "the page did not show the Wi-Fi station's interface"
said '^\[settings\] network: changes allowed \(net\.admin\)' "the page did not see it may change the network"

# The first trial: applied, the router answered, not kept - put back by
# the service itself.
said '^\[settings\] network: interface 0 set to 10\.0\.2\.50/24 by hand, router 10\.0\.2\.2, DNS 10\.0\.2\.3, on trial for 20 s' "the page did not apply the address by hand"
said '^\[net\] interface 0 is 10\.0\.2\.50/24 by hand, router 10\.0\.2\.2, name server 10\.0\.2\.3, on trial for 20 s' "the network service did not set the address by hand on trial"
said '^\[settings\] network: The router 10\.0\.2\.2 answered' "the new router did not answer the page's ping"
said "^\[net\] interface 0's new address was not kept in time: back to $ESCAPED/24 \(DHCP's\)" "the network service did not put DHCP's address back when the trial ran out"
said "^\[settings\] network: Not kept in time: interface 0 wired, up: $ESCAPED/24 \(DHCP\)" "the page did not say the trial ran out and DHCP's address is back"

# The second: kept.
[ "$(grep -ac '^\[net\] interface 0 is 10\.0\.2\.50/24 by hand' "$LOG.text")" -eq 2 ] || fail "the address by hand was not set twice"
said "^\[net\] interface 0's new address kept" "the network service did not keep the address"
said '^\[settings\] network: Kept: Interface 0: 10\.0\.2\.50/24 by hand' "the page did not say the address was kept"
# ... and kept in /etc/network too, across a boot (net-keep-1).
said '^\[settings\] network: Kept: Interface 0: 10\.0\.2\.50/24 by hand.*; also after a restart' "the page's Keep did not keep the address in /etc/network"

# Wi-Fi.
said '^\[settings\] wifi: not connected' "the Wi-Fi view did not show wlan's state"
said '^\[settings\] wifi: 4 networks: TheTaaJ-sim, ' "the scan did not list four networks, the strongest (TheTaaJ-sim) first"
said '^\[settings\] wifi: joining TheTaaJ-sim, to be kept' "the page did not join TheTaaJ-sim to be kept"
said '^\[wlan\] joined TheTaaJ-sim \(02:54:61:61:4a:a0\) on channel 6, WPA2-Personal: the link is up' "wlan did not join with the passphrase typed in the page"
said '^\[net\] the Wi-Fi station 02:54:61:61:4a:01 is 192\.168\.50\.20/24' "DHCP over Wi-Fi gave no address"
said '^\[settings\] wifi: kept: TheTaaJ-sim$' "the network joined was not listed as kept"
said '^\[settings\] wifi: forgot TheTaaJ-sim' "the page did not forget the network"
said '^\[settings\] wifi: kept: none' "the network forgotten was still listed"

# The firewall.
said '^\[settings\] firewall: 1 rule: from 10\.9\.9\.0/24 udp to port 53; [0-9]+ packets dropped' "the Firewall view did not show netfilter's rule"

# The shell's view of it.
said '^address  10\.0\.2\.50/24' "netinfo did not show the address set by hand"
said '^ipv4     interface 0 set by hand, name server 10\.0\.2\.3' "netinfo did not say interface 0 is set by hand"
said '^2 sent to 10\.0\.2\.2, 2 answered' "the router did not answer pings from the address set by hand"
said '^netinfo: refused: only an administrator can change the network \(net\.admin\)' "netinfo, given only net, was not refused"
said "^route: interface 0's address is DHCP's again" "route address 0 dhcp did not ask DHCP"
# From DHCP again twice: after the first trial ran out (the old lease's
# address put back, and DHCP asked again), and after `route address`.
[ "$(grep -ac "^\[net\] interface 0 is $ESCAPED/24 from DHCP again" "$LOG.text")" -ge 2 ] || fail "DHCP did not give the address back after the trial and after route address 0 dhcp"
[ "$(grep -ac "^address  $ESCAPED/24" "$LOG.text")" -ge 2 ] || fail "netinfo did not show DHCP's address again at the end"
# Twice: the first netinfo, and the last.
[ "$(grep -ac "^ipv4     interface 0 DHCP's, lease from 10\.0\.2\.2 for " "$LOG.text")" -ge 2 ] || fail "netinfo did not say interface 0 is DHCP's again"

# The passphrase typed: never in the log.
grep -aq "$RIGHT" "$LOG.text" && fail "the passphrase is in the log"
# The programs this test drives: none panicked or was killed. (Not any
# "page fault": the boot's own self-test faults programs on purpose -
# peek, memro, gs, echod.)
grep -aE 'panicked|"(settings|net|wlan|route|netinfo|netfilter|ping)" (killed|stopped)' "$LOG.text" && fail "a program this test drives panicked or was killed"
rm -rf "$WORK"
echo "settings-net-test: the Network page showed, set on trial, put back, kept, joined Wi-Fi and showed the firewall"
