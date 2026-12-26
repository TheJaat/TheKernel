#!/bin/sh
# usb-many-test.sh - four USB controllers in one machine, and an EHCI
# one beside them (K76 step 2: a place per controller the device table
# drives, each its own usb with its own channels; two until then).
#
#   usage: usb-many-test.sh ISO DISK LOG
#
# DISK is a test disk, the system's (virtio). One machine:
#
#   - four xHCI controllers: a mouse on the second, a stick on the
#     third, a keyboard on the fourth - each device on a controller past
#     the first two; and an EHCI controller (ich9-usb-ehci1), which no
#     row of the table drives: it is left alone, and nothing is taken
#     for it.
#   - typed on the fourth's keyboard; then its usb (usb4) started again
#     by itself, and typed on again; the third's stick served and read
#     across it.
#   - power's selective suspend policy reaches every controller's usb.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
typed() { # typed COMMAND...: each a line
    out=
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$LOG: $2"
}
counted() { # counted COUNT PATTERN WHY
    count=$(grep -acE "$2" "$LOG.text")
    [ "$count" = "$1" ] || fail "$LOG: $3 ($count times, not $1)"
}
not() { # not PATTERN WHY
    grep -aEq "$1" "$LOG.text" && fail "$LOG: $2"
}
[ -f "$DISK" ] || fail "no disk at $DISK"
cp "$DISK" "$LOG.img" || fail "cannot copy the disk"
# The stick: another copy of the test disk, as usb-two-test.sh's sticks.
cp "$DISK" "$LOG.stick" || fail "cannot make the stick"

CONTROLLERS="-device qemu-xhci,id=one -device qemu-xhci,id=two -device qemu-xhci,id=three -device qemu-xhci,id=four -device ich9-usb-ehci1,id=ehci"
DEVICES="-device usb-mouse,bus=two.0 -drive if=none,id=stick,format=raw,file=$LOG.stick -device usb-storage,drive=stick,bus=three.0 -device usb-kbd,bus=four.0"
KBD="see:keys,from,0627:0001"
AGAIN="next:keys,from,0627:0001"
# Enter held for 1.5 s: the line runs as it goes down, and its keyboard's
# driver is started again before it comes up (as usb-two-test.sh).
HELD="!sendkey,ret,1500"

echo "Booting x86_64 with four xHCI controllers and an EHCI one (log: $LOG)..."
DISK="$LOG.img" SMP=2 SLOTS=3 \
    KEYS="$KBD $(typed 'echo typed on the fourth' 'service list') $(keys 'service restart usb4') $HELD $AGAIN $(keys 'echo after the fourth') ret next:ran $(typed 'echo == end ==')" \
    QEMU_ARGS="$CONTROLLERS $DEVICES" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 120 > /dev/null 2> "$LOG.err"
tr -d '\r' < "$LOG" > "$LOG.text"

not 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
logged '^== end ==$' "the steps did not all run"
not '^\[usb\] .*(fails every time|cannot be asked|refused)' "a USB driver failed"
not '^\[init\] .*(is no handle init has|line [0-9]+:)' "init refused a service file or a handle"
# Each controller in its place, by the table's row, and a driver each.
for n in 1 2 3 4; do
    logged "^\\[init\\] device [0-9a-f:.]+ \\(1b36:000d\\): usb, usb $n of 4 \\(drivers.table\\)\$" "no xHCI controller took place $n of 4"
done
[ "$(grep -aoE '^\[usb\] xHCI .* controller at [0-9a-f:.]+' "$LOG.text" | sed 's/.* at //' | sort -u | wc -l)" = 4 ] || fail "$LOG: not all four controllers were driven"
# The EHCI controller: no row, so no driver and no place.
not '^\[init\] device [0-9a-f:.]+ \(8086:293a\)' "the EHCI controller was given a driver"
# init started a usb per place: usb3 and usb4 among its services.
logged '^\[init\] started: .* usb3 ' "init did not start the third controller's usb"
logged '^\[init\] started: .* usb4 ' "init did not start the fourth controller's usb"
# The devices past the second controller: the mouse on the second (ports
# 51 up as the class drivers say them), the stick on the third (101 up),
# the keyboard on the fourth (151 up).
logged '^\[usb\] port [0-9]+: mouse \(0627:0001, [a-zA-Z ]+\) ready$' "the second controller's mouse was not driven"
logged '^\[usbstorage\] port 1[0-4][0-9]: disk .* ready$' "the third controller's stick was not driven"
logged '^\[usbstorage\] port 1[0-4][0-9]: served as usb\.disk and usb\.disk\.look$' "the third controller's stick was not served as usb.disk"
logged '^typed on the fourth$' "the line typed on the fourth controller's keyboard did not arrive"
logged '^after the fourth$' "the fourth controller's keyboard did not type after its own driver was started again"
logged '^\[init\] stopped usb4, when asked' "usb4 was not stopped when asked"
logged '^\[init\] started usb4, when asked$' "usb4 was not started again"
not '^\[init\] usb(hid|storage|serial|net) ended' "a class driver ended with a controller's"
# The stick kept its place across the fourth's restart: served once.
counted 1 '^\[usbstorage\] port 1[0-4][0-9]: disk .* ready$' "the third controller's stick was started again by another controller's restart"
# power's policy reached every controller's usb (K76 step 2: one channel
# each, power.service's `each usb 1`).
for which in "the bus" "the second controller's bus" "the third controller's bus" "the fourth controller's bus"; do
    logged "^\\[power\\] USB selective suspend: .* \\(sent to $which\\)\$" "power did not send its policy to $which"
done
rm -f "$LOG.img" "$LOG.stick"
echo "Four USB controllers worked: each in its place with a usb of its own, a keyboard on the fourth across its restart, a stick on the third; the EHCI one left alone"
