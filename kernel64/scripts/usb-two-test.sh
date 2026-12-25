#!/bin/sh
# usb-two-test.sh - two USB controllers in one machine (K76), as AMD's
# PCs and those with Thunderbolt have, and more devices than 8 on one.
#
#   usage: usb-two-test.sh ISO DISK STICK LOG
#
# DISK is a test disk; STICK is a stick image (make's hybrid64) that
# boots, with the same files. Three machines at once:
#
#   both    the system's disk is a virtio one. A stick on the first
#           controller; on the second a stick and, behind a hub behind a
#           hub, six mice and a keyboard: ten devices, with the
#           hubs, a serial and a network adapter.
#           Typed on that keyboard, before and after each controller's
#           driver is started again by itself. And a smart card reader
#           (usb-ccid), which nothing here drives, on the second: power's
#           selective suspend policy reaches that controller's driver
#           too, which suspends it (k83-usb-two-1; until then the policy
#           went to the first controller only)
#   silent  the second controller's driver is stopped, then usbstorage
#           started again: the first one's stick is served all the same
#   system  started from a stick on the second controller, another stick
#           on the first: the system's disk is the one started from,
#           and is again after usbstorage stalls and is started again

set -u
ISO=$1
DISK=$2
STICK=$3
LOG=$4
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
logged() { # logged MACHINE PATTERN WHY
    grep -aEq "$2" "$LOG.$1.text" || fail "$LOG.$1: $3"
}
counted() { # counted MACHINE COUNT PATTERN WHY
    count=$(grep -acE "$3" "$LOG.$1.text")
    [ "$count" = "$2" ] || fail "$LOG.$1: $4 ($count times, not $2)"
}
not() { # not MACHINE PATTERN WHY
    grep -aEq "$2" "$LOG.$1.text" && fail "$LOG.$1: $3"
}
[ -f "$DISK" ] && [ -f "$STICK" ] || fail "no disk at $DISK, or no stick at $STICK"
for copy in both both1 both2 silent silent1 other; do
    cp "$DISK" "$LOG.$copy.img" || fail "cannot copy the disk"
done
cp "$STICK" "$LOG.system.img" || fail "cannot copy the stick"
# qemu-boot.sh always gives a CD drive: one that nothing can boot from.
head -c 65536 /dev/zero > "$LOG.blank" || fail "cannot make the blank CD"

drive() { # drive ID IMAGE BUS.PORT[,MORE]: a stick
    echo "-drive if=none,id=$1,format=raw,file=$2 -device usb-storage,drive=$1,$3"
}
CONTROLLERS="-device qemu-xhci,id=one -device qemu-xhci,id=two"
KBD="see:keys,from,0627:0001"
AGAIN="next:keys,from,0627:0001"
# Enter held for 1.5 s: the line runs as it goes down, and its keyboard's
# driver is started again before it comes up. It must not stay down for
# the display, which would drop the next Enter as one more repeat.
HELD="!sendkey,ret,1500"

echo "Booting x86_64 three times with two USB controllers (logs: $LOG.*)..."
MANY="-device usb-hub,bus=two.0,port=2 -device usb-hub,bus=two.0,port=2.1"
for port in 1 2 3 4 5 6; do MANY="$MANY -device usb-mouse,bus=two.0,port=2.1.$port"; done
MANY="$MANY -device usb-ccid,bus=two.0,port=3 -chardev file,id=line,path=$LOG.line -device usb-serial,bus=two.0,port=2.2,chardev=line -netdev user,id=net -device usb-net,bus=two.0,port=2.3,netdev=net,mac=52:54:00:12:34:59 -device usb-kbd,bus=two.0,port=2.1.7"
DISK="$LOG.both.img" SMP=2 SLOTS=3 \
    KEYS="$KBD $(typed 'echo typed on the second') $(keys 'service restart usb') ret next:served,as $(typed 'echo after the first') $(keys 'service restart usb2') $HELD $AGAIN $(keys 'echo after the second') ret next:ran $(typed 'echo == end ==')" \
    QEMU_ARGS="$CONTROLLERS $(drive s1 "$LOG.both1.img" bus=one.0) $(drive s2 "$LOG.both2.img" bus=two.0,port=1) $MANY" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.both" 120 > /dev/null 2> "$LOG.both.err" &
DISK="$LOG.silent.img" SMP=2 SLOTS=3 \
    KEYS="$KBD $(typed 'service stop usb2') $(keys 'service restart usbstorage') ret next:served,as,usb.disk $(typed 'echo == end ==')" \
    QEMU_ARGS="$CONTROLLERS -device usb-kbd,bus=one.0 $(drive s1 "$LOG.silent1.img" bus=one.0)" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.silent" 120 > /dev/null 2> "$LOG.silent.err" &
DISK= SMP=2 SLOTS=3 \
    KEYS="$KBD $(typed 'disk' 'echo kept > saved') $(keys 'disk stall 3') ret see:usbstorage,ended,with,code,-1001 ~ $(typed 'disk' 'cat saved' 'echo == end ==')" \
    QEMU_ARGS="$CONTROLLERS -device usb-kbd,bus=one.0 $(drive other "$LOG.other.img" bus=one.0) $(drive sys "$LOG.system.img" bus=two.0,bootindex=0)" \
    "$HERE/qemu-boot.sh" "$LOG.blank" "$LOG.system" 120 > /dev/null 2> "$LOG.system.err" &
wait

for machine in both silent system; do
    tr -d '\r' < "$LOG.$machine" > "$LOG.$machine.text"
    not $machine 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
    logged $machine '^== end ==$' "the steps did not all run"
    not $machine '^\[usb\] .*(fails every time|cannot be asked|refused)' "a USB driver failed"
    # Each controller has a driver of its own.
    [ "$(grep -aoE '^\[usb\] xHCI .* controller at [0-9a-f:.]+' "$LOG.$machine.text" | sed 's/.* at //' | sort -u | wc -l)" = 2 ] || fail "$LOG.$machine: not both controllers were driven"
done

logged both '^typed on the second$' "the line typed on the second controller's keyboard did not arrive"
logged both '^\[usb\] port [0-9]+\.1: a hub \(0409:55aa, full speed\), 8 ports$' "the hub behind the hub was not driven"
logged both '^\[usb\] port [0-9]+\.1\.7: keyboard \(0627:0001, [a-zA-Z ]+\) ready$' "the keyboard, the second controller's last device, was not driven"
# Six mice, at the start and once the second driver was started again.
counted both 12 '^\[usb\] port [0-9]+\.1\.[1-6]: mouse \(0627:0001, [a-zA-Z ]+\) ready$' "the six mice were not all driven, twice"
not both 'more (devices|sticks|keyboards)' "a device found no place"
# The serial adapter (a real PC's log comes out of one): the log, on it.
logged both '^\[usbserial\] port 5[0-9]\.2: FTDI adapter \(0403:6001\) - the system log' "the second controller's serial adapter was not driven"
grep -aq "TheTaaJ's system log follows" "$LOG.line" || fail "$LOG.line: the second controller's serial adapter did not send the log"
grep -aq '^after the first' "$LOG.line" || fail "$LOG.line: the adapter stopped when the other controller's driver was started again"
# The network adapter: served once, kept when the other controller's
# driver was started again, and back after its own was.
logged both '^\[usbnet\] port 5[0-9]\.3: CDC-ECM adapter \(0525:a4a2\), address 52:54:00:12:34:59 - served as nic\.usb$' "the second controller's network adapter was not served"
counted both 1 '^\[usbnet\] port 5[0-9]\.3: usb started again$' "the network adapter was not let go once, by its own controller's driver"
logged both '^\[usbnet\] port 5[0-9]\.3: the same adapter, back$' "the network adapter was not served again"
# Each driver started again: only its own devices went, and came back.
logged both '^after the first$' "the second controller's keyboard did not type after the first's driver was started again"
logged both '^after the second$' "the keyboard did not type after its own driver was started again"
counted both 2 '^\[usbstorage\] port [1-9]: disk .* ready$' "the first controller's stick was not started twice: at the start, and after its driver"
counted both 2 '^\[usbstorage\] port 5[0-9]: disk .* ready$' "the second controller's stick was not started twice: at the start, and after its driver"
logged both '^\[usbstorage\] port [0-9]+: served as usb\.disk and usb\.disk\.look$' "no stick was served as usb.disk"
logged both '^\[usbstorage\] port [0-9]+: served as usb\.disk\.2 and usb\.disk\.2\.look$' "no stick was served as usb.disk.2"
not both '^\[init\] usb(hid|storage|serial|net) ended' "a class driver ended with a controller's"
# Selective suspend on both controllers (k83-usb-two-1): power sends its
# policy to each bus, each driver says it, and the reader nobody drives -
# on the second controller, the first having only a stick - is suspended.
logged both '^\[power\] USB selective suspend: .* \(sent to the bus\)$' "power did not send its policy to the first controller's bus"
logged both "^\[power\] USB selective suspend: .* \(sent to the second controller's bus\)$" "power did not send its policy to the second controller's bus"
# That usb2 took it is the reader's suspension below: counting usb's
# "selective suspend: devices nobody drives" lines would not show it,
# since the first controller's driver says it again at each minute's
# policy and after its restart.
# usb's own lines number each controller's ports from 1 - only the
# class drivers' are moved up, by 50 for the second (K76; 100 until K76
# step 2, which made room for four controllers), and a first
# version of this check looked for 1xx in usb's (k83-usb-two-1's bug 1).
# The reader is the machine's one device nobody drives, so its port is
# read from its line, and that port must be suspended.
reader=$(grep -aoE '^\[usb\] port [0-9]+: [0-9a-f]{4}:[0-9a-f]{4}, [a-zA-Z ]+, a smart card reader .*- not driven' "$LOG.both.text" | head -1 | sed -E 's/^\[usb\] port ([0-9]+):.*/\1/')
[ -n "$reader" ] || fail "$LOG.both: the second controller's smart card reader was not seen as not driven"
logged both "^\\[usb\\] port $reader: suspended - nobody drives its device \\(selective suspend\\)\$" "the reader nobody drives, on the second controller's port $reader, was not suspended"

logged silent '^\[usbstorage\] port [0-9]+: served as usb\.disk and usb\.disk\.look$' "the stick was not served"
counted silent 2 '^\[usbstorage\] port [0-9]+: served as usb\.disk and' "the stick was not served again with the second controller's driver stopped"

SECTORS=$(($(stat -c %s "$LOG.system.img") / 512))
counted system 2 "^disk: $SECTORS sectors of 512 bytes" "the system's disk is not the stick started from, before and after usbstorage was started again"
counted system 2 "^\\[usbstorage\\] port 5[0-9]: the system's disk" "the second controller's stick was not chosen, twice"
not system "^\\[usbstorage\\] port [1-9]: the system's disk" "the first controller's stick was taken for the system's"
counted system 2 '^\[usbstorage\] port [1-9]: served as usb\.disk and' "the other stick was not served as usb.disk, twice"
logged system '^\[init\] usbstorage ended with code -1001 - restarting it$' "usbstorage was not started again"
logged system '^kept$' "a file written to the system's stick was not there after usbstorage was started again"
rm -f "$LOG".*.img "$LOG.blank"
echo "Two USB controllers worked: twelve devices on one, typing on it across each driver's restart, sticks on both, and the system's stick on the second"
