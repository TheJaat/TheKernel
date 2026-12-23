#!/bin/sh
# bt-sim-test.sh - Bluetooth LE keyboards end to end without a radio
# (TheTaaJ K219, bt-sim-1). QEMU has no Bluetooth device; the kernel's
# command line word `btsim` starts btsim, a simulated radio, in usbbt's
# place. Behind it are two LE keyboards (bluetooth::sim):
#
#   C2:54:61:61:4A:01  shows a passkey (DisplayOnly); once paired and
#                      its notifications on, types `echo bt-typed-ok`;
#                      then goes away (drops the link), advertises a
#                      second later, and once reconnected types
#                      `echo bt-again-ok`
#   C2:54:61:61:4A:02  Just Works only (NoInputNoOutput); types
#                      `echo bt-justworks-typed` as soon as its link is
#                      encrypted - which must never reach the shell
#
# Everything but the radio is the real code: btd's HCI, L2CAP, the
# security manager (LE Secure Connections, passkey entry), the bonds,
# the reconnection of a bonded device, HID over GATT, the Report Map,
# and the keys to the shell as a USB keyboard's.
#
#   usage: bt-sim-test.sh ISO_DIR DISK LOG
#
# The CD is ISO_DIR's with a menu.cfg of one entry, booted alone, its
# command line `btsim` (as bios-menu-test.sh writes one; its timeout,
# one second, ends with that entry booted). The steps:
#
#   bt radios                              the simulated radio, driven
#   bt pair C2:54:61:61:4A:01 random       the keyboard shows six digits
#                                          ([btsim] passkey NNNNNN): typed
#                                          at bt's prompt; paired, bonded
#   (the keyboard types)                   the shell runs echo bt-typed-ok
#   (it goes away and comes back)          btd reconnects it, encrypted
#                                          with its bond, no pairing; the
#                                          shell runs echo bt-again-ok
#   bt pair C2:54:61:61:4A:02 random       paired with Just Works; btd
#                                          closes it: a keyboard must be
#                                          paired with a passkey; nothing
#                                          it types reaches the shell; its
#                                          bond forgotten (bt-classic-1),
#                                          so it is not reconnected
#   bt bonds                               the first keyboard's alone

set -u
ISO_DIR=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
MKISO=${MKISO:-$ROOT/tools/mkiso/target/release/mkiso}
# bluetooth/src/sim.rs's.
RADIO=00:54:61:61:4A:B0
KEYBOARD=C2:54:61:61:4A:01
JUST_WORKS=C2:54:61:61:4A:02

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
printf '# bt-sim-test.sh: the simulated Bluetooth radio (bt-sim-1)\ntimeout 1\nentry TheTaaJ | \\kernel\\kernel.elf | btsim\n' > "$WORK/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$WORK/bt.iso" "$WORK/iso" > /dev/null || fail "cannot make the CD"

# `digits:` types what btsim's passkey line says, once it is there
# (qemu-boot.sh). Each `see~~:` waits for what the keyboards do by
# themselves: their lines typed, the reconnection.
KEYS="see~~:[btd],radio,0:,Bluetooth,radio,$RADIO $(keys 'cd bin') ret ~ \
$(step 'bt radios')\
$(keys "bt pair $KEYBOARD random") ret digits:[btsim],passkey, ret \
see~~:[shell],ran,\"echo,bt-typed-ok\" \
see~~:a,bonded,device,is,back \
see~~:[shell],ran,\"echo,bt-again-ok\" \
$(keys "bt pair $JUST_WORKS random") ret ~~ \
see~~:a,keyboard,must,be,paired,with,a,passkey \
$(step 'bt bonds')"

echo "Booting with btsim (log: $LOG)..."
rm -f "$LOG" "$LOG.text"
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$WORK/bt.iso" "$LOG" 120
tr -d '\r' < "$LOG" > "$LOG.text"

said "^\[btsim\] a simulated Bluetooth radio $RADIO \(the kernel's \`btsim\`\)" "btsim did not start (or not with the btsim word)"
grep -aq '^\[usbbt\]' "$LOG.text" && fail "usbbt ran beside btsim"
said "^\[btd\] radio 0: Bluetooth radio $RADIO, HCI version 9 \(revision 0x0001\), maker 0xffff, LE, " "btd did not start the simulated radio"
said '^radio 0: port 0, ffff:b751, 00:54:61:61:4A:B0, HCI version 9, maker 0xffff, LE' "bt radios did not list the simulated radio"
# Pairing with the passkey the keyboard shows.
said '^\[btsim\] passkey [0-9]{6}: shown by the keyboard '"$KEYBOARD" "the keyboard showed no passkey"
said 'Type the six digits the device shows, then Enter' "bt pair did not ask for the passkey"
said "^\[btd\] link 0x[0-9a-f]+: paired with $KEYBOARD random \(passkey entry: protected against a man in the middle\); bonded" "the keyboard was not paired with its passkey"
said "^paired with $KEYBOARD random \(passkey entry: protected against a man in the middle\); bonded" "bt pair did not say paired"
said "^\[btd\] link 0x[0-9a-f]+: a keyboard \(63 bytes of Report Map\), typing" "btd did not read the keyboard's HID service"
said "^\[btsim\] keyboard $KEYBOARD: input report notifications on" "btd did not switch the keyboard's input report on"
said '\[shell\] ran "echo bt-typed-ok"' "what the keyboard typed did not reach the shell"
said '^bt-typed-ok$' "the shell did not print what the keyboard typed"
# Away and back: reconnected with its bond, never paired again.
said "^\[btsim\] keyboard $KEYBOARD: goes away" "the keyboard did not go away"
said "^\[btd\] radio 0: a bonded device is back, at $KEYBOARD random: reconnecting" "btd did not reconnect the bonded keyboard when it advertised"
said "^\[btd\] link 0x[0-9a-f]+: $KEYBOARD random connected, encrypted with its bond \(protected against a man in the middle\)" "the keyboard came back without its bond's encryption"
[ "$(grep -ac '^\[btsim\] passkey ' "$LOG.text")" -eq 1 ] || fail "the keyboard was paired again when it came back (more than one passkey)"
said '\[shell\] ran "echo bt-again-ok"' "what the keyboard typed after it came back did not reach the shell"
said '^bt-again-ok$' "the shell did not print what the keyboard typed after it came back"
# Just Works: bonded, and closed for it; nothing it typed taken.
said "^\[btd\] link 0x[0-9a-f]+: paired with $JUST_WORKS random \(Just Works: not protected against a man in the middle\); bonded" "the Just Works keyboard did not pair"
said "^\[btd\] link 0x[0-9a-f]+: a keyboard must be paired with a passkey; this one was not: closed, and its bond forgotten \(bt pair it again, with a passkey\)" "btd did not close the Just Works keyboard"
said "^\[btd\] $JUST_WORKS random: its Just Works bond forgotten" "btd kept the Just Works keyboard's bond"
said "^\[btsim\] keyboard $JUST_WORKS: typing its line" "the Just Works keyboard did not try to type"
grep -aq 'justworks' "$LOG.text" && fail "what the Just Works keyboard typed reached the shell"
# The bonds: the keyboard's alone, the Just Works one forgotten - and so
# never reconnected (bt-sim-1's bug: 400 times a minute).
said "^$KEYBOARD random, protected against a man in the middle$" "bt bonds did not list the keyboard as protected"
grep -aq "^$JUST_WORKS random, Just Works" "$LOG.text" && fail "bt bonds still lists the Just Works keyboard"
back=$(grep -ac "a bonded device is back, at $JUST_WORKS" "$LOG.text")
[ "$back" -eq 0 ] || fail "the Just Works keyboard was reconnected $back times"
rm -rf "$WORK"

grep -a '^\[btsim\]\|^\[btd\]' "$LOG.text" | grep -v "$JUST_WORKS" | head -40
echo "bt-sim-test: paired with a passkey, typed, away and back with its bond, typed again; a Just Works keyboard closed, its bond forgotten, nothing typed, never reconnected; the bonds listed"
