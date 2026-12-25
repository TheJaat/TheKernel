#!/bin/sh
# devmgr-test.sh - the device manager's table (K76, k76-devmgr-1):
# several devices of one kind, each with a driver of its own, and a
# crashed driver started again with the same device.
#
#   usage: devmgr-test.sh IMAGE DISK LOG
#
# One PC (QEMU's default, from the ISO), with
#
#   three virtio disks  the system's (DISK), and two empty ones of 96 and
#                       48 MiB: one row of devices/drivers.table (blk)
#                       takes all three, as disk 1, 2 and 3 of 4 - the
#                       system's for fs, the others the installer's
#                       ("install.disk", "install.disk.2"), each its own
#                       blk with its own device;
#   two Intel 82540EMs  e1000 on two networks, QEMU's own (10.0.2.0/24)
#                       and a second (192.168.7.0/24): one row (pci-list
#                       intel-card) takes both, as card 1 and 2 of 2 - the
#                       services card and card2, net's two networks (K57).
#
# Then the second card's driver is killed as if it had crashed (`service
# kill card2`): init starts it again, and it must be given the same
# device - its e1000 says the same PCI address and the same MAC as
# before - and the second network's router must answer through it.
#
# Checked in the log: init's line for each device ("[init] device
# BB:DD.F (VVVV:DDDD): DRIVER, KIND N of MOST (drivers.table)"), both
# disks listed by `install --list` at their sizes, both cards' addresses
# from their own DHCP servers, the restart, the same device after it, and
# a ping out of the restarted card.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
ONE=$LOG.disk2
TWO=$LOG.disk3
rm -f "$ONE" "$TWO" && truncate -s 96M "$ONE" && truncate -s 48M "$TWO" || fail "cannot make the two empty disks"

# Once net has both addresses (route-test's wait), as in route-test.
KEYS="see~~:on,a,second,card"
KEYS="$KEYS $(step list 'install --list')"
KEYS="$KEYS $(step before 'ping 192.168.7.2 2')"
# The kill, then a wait for the new driver: init restarts card2 at once,
# and the e1000 it starts says so when the card is set up again.
KEYS="$KEYS $(keys 'echo == kill ==') ret ~ $(keys 'service kill card2') ret ~ next~~:Intel,82540EM,at"
KEYS="$KEYS $(step after 'ping 192.168.7.2 3')"
KEYS="$KEYS $(keys 'echo == end ==') ret ~"
CARDS="-netdev user,id=n0 -device e1000,netdev=n0,id=card0 -netdev user,id=n1,net=192.168.7.0/24 -device e1000,netdev=n1,id=card1"
DISKS="-drive file=$ONE,format=raw,if=none,id=t0 -device virtio-blk-pci,drive=t0,id=disk1 -drive file=$TWO,format=raw,if=none,id=t1 -device virtio-blk-pci,drive=t1,id=disk2"
echo "Booting x86_64 with three virtio disks and two e1000s, and killing the second card's driver (log: $LOG)..."
DISK="$DISK" KEYS="$KEYS" QEMU_ARGS="$CARDS $DISKS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2>&1
tr -d '\r' < "$LOG" > "$LOG.text"
T=$LOG.text

part() { # part NAME: the lines after "== NAME ==", to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$T"
}
has() { # has PATTERN WHY: anywhere in the log
    grep -aEq "$1" "$T" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked at' "$T" && fail "something panicked or the kernel stopped"

# --- Several of a kind, from one row each. -----------------------------
for n in 1 2 3; do
    has "^\[init\] device [0-9a-f:.]+ \(1af4:1001\): blk, disk $n of 4 \(drivers.table\)$" "the table did not give virtio disk $n a blk"
done
for n in 1 2; do
    has "^\[init\] device [0-9a-f:.]+ \(8086:100e\): e1000, card $n of 2 \(drivers.table\)$" "the table did not give e1000 card $n a driver"
done
[ "$(grep -acE '^\[init\] device .*\(drivers.table\)$' "$T")" -ge 5 ] || fail "fewer than five devices given drivers"
has '\[init\] the second disk \(blk, [0-9a-f:.]+\): for the installer, as "install.disk"' "init did not start a blk for the second disk"
has '\[init\] the third disk \(blk, [0-9a-f:.]+\): for the installer, as "install.disk.2"' "init did not start a blk for the third disk"
part list | grep -aEq '^install: disk 1: 96 MiB$' || fail "install --list did not show the 96 MiB disk: its blk does not serve it"
part list | grep -aEq '^install: disk 2: 48 MiB$' || fail "install --list did not show the 48 MiB disk: its blk does not serve it"
has '\[net\] this machine is 10\.0\.2\.15/24 on card ' "the first card did not get its address"
has '\[net\] and 192\.168\.7\.15/24 on a second card ' "the second card did not get its address from its own network"
part before | grep -aEq '[0-9]+ bytes from 192\.168\.7\.2: seq=' || fail "the second network's router did not answer before the kill"

# --- The second card's driver killed, and given the same device. -------
second=$(grep -aE '^\[init\] device [0-9a-f:.]+ \(8086:100e\): e1000, card 2 of 2' "$T" | head -1 | cut -d' ' -f3)
[ -n "$second" ] || fail "no address for the second card"
first=$(grep -aE '^\[init\] device [0-9a-f:.]+ \(8086:100e\): e1000, card 1 of 2' "$T" | head -1 | cut -d' ' -f3)
[ "$first" != "$second" ] || fail "both cards at one address ($first)"
part kill | grep -aEq '^\[init\] card2 ended with code -?[0-9]+ - restarting it$' || fail "init did not restart card2 after it was killed"
# Every e1000 start line for the second card's address: one at boot, one
# after the kill - and none for it with another address.
starts=$(grep -acE "^\[e1000\] Intel 82540EM at $second: " "$T")
[ "$starts" -ge 2 ] || fail "the restarted e1000 did not come up on $second (its start lines: $starts)"
mac=$(grep -aE "^\[e1000\] Intel 82540EM at $second: " "$T" | sed -n 's/.*: address \([0-9a-f:]*\),.*/\1/p' | sort -u)
[ "$(echo "$mac" | wc -l)" -eq 1 ] || fail "the second card's MAC changed across the restart: $mac"
# The first card was not touched: started once.
[ "$(grep -acE "^\[e1000\] Intel 82540EM at $first: " "$T")" -eq 1 ] || fail "the first card's driver started more than once"
part after | grep -aEq '[0-9]+ bytes from 192\.168\.7\.2: seq=' || fail "the second network's router did not answer through the restarted driver"
grep -aE '^\[init\] device .*drivers.table|^\[e1000\] Intel|^\[init\] card2 ended' "$T" | cut -c1-120
echo "x86_64: three virtio disks and two e1000s each given a driver by one table row; card2's e1000 killed, restarted on the same device ($second, $mac), the second network reached through it"
