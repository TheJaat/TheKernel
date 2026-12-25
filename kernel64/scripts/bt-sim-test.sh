#!/bin/sh
# bt-sim-test.sh - Bluetooth keyboards and a headset end to end without a
# radio (TheTaaJ K219, bt-sim-1, bt-classic-hid-1, bt-classic-again-1,
# k219-a2dp-1, k219-reconnect-1). QEMU has no Bluetooth device; the kernel's command line
# word `btsim` starts btsim, a simulated radio, in usbbt's place. Behind
# it are two LE keyboards, two classic ones and a headset
# (bluetooth::sim):
#
#   C2:54:61:61:4A:01  shows a passkey (DisplayOnly); once paired and
#                      its notifications on, types `echo bt-typed-ok`;
#                      then goes away (drops the link), advertises a
#                      second later, and once reconnected types
#                      `echo bt-again-ok`
#   C2:54:61:61:4A:02  Just Works only (NoInputNoOutput); types
#                      `echo bt-justworks-typed` as soon as its link is
#                      encrypted - which must never reach the shell
#   00:54:61:61:4A:03  classic, KeyboardOnly: types the six digits the
#                      host shows (Secure Simple Pairing's Passkey
#                      Entry); once its HID channels are open, types
#                      `echo bt-classic-ok`; then goes away, pages the
#                      host a second later, authenticates and encrypts
#                      with its key, opens its own HID channels and
#                      types `echo bt-classic-again-ok`
#   00:54:61:61:4A:04  classic, Just Works only; once encrypted, opens
#                      its own interrupt channel to the host and types
#                      `echo bt-classic-justworks-typed` - refused
#   00:54:61:61:4A:05  a headset (class: audio), Just Works; an A2DP sink
#                      (SBC) that decodes what it is sent and says so;
#                      bonded, when the radio is reset under its link
#                      (btd started again), pages the host a second later
#
# Everything but the radio is the real code: btd's HCI, L2CAP, the
# security manager (LE Secure Connections, passkey entry), the bonds,
# the reconnection of a bonded device, HID over GATT, the Report Map,
# the classic pairer (Secure Connections only, AES-CCM, a 16-byte key),
# SDP and the HID profile's channels, and the keys to the shell as a USB
# keyboard's.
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
#   bt pair 00:54:61:61:4A:03 classic      bt shows six digits; the
#                                          keyboard types them; paired,
#                                          bonded; its SDP record read,
#                                          its HID channels opened; the
#                                          shell runs echo bt-classic-ok
#   (nothing typed)                        the keyboard goes away and
#                                          pages the host (page scan on:
#                                          a classic bond); taken, secured
#                                          with its bond - no passkey -
#                                          its own channels; the shell
#                                          runs echo bt-classic-again-ok
#   bt pair 00:54:61:61:4A:04 classic      Just Works: closed, its bond
#                                          forgotten; its own interrupt
#                                          channel refused (3: security
#                                          block); nothing it
#                                          types reaches the shell
#   bt bonds                               the first LE keyboard and the
#                                          classic one
#
# The bonds across boots (bt-keyring-1): the ring was locked all along,
# so btd said once that the bonds wait for it, and wrote nothing.
#
#   keyring unlock < /pass                 the system ring made (the file
#                                          put on the disk from the host,
#                                          removed after); btd, told by
#                                          keyd, keeps the bond: sealed
#                                          with bluetooth.bonds, in
#                                          /var/bluetooth/bonds
#   service restart btd                    a new btd reads it back, and
#                                          the keyboard is reconnected
#                                          with its bond - no passkey -
#                                          and types bt-again-ok again
#   bt bonds                               both, read back
#
# Then, from the host: /var/bluetooth/bonds is a sealed table of one LE
# and one classic bond (8 + 56 + 28 bytes, and the seal's 40), not the
# table itself.
#
# The headset (k219-a2dp-1), last:
#
#   bt scan 3                              finds it, its class audio
#   bt pair 00:54:61:61:4A:05 classic      Just Works (enough: AVDTP needs
#                                          encryption); btd runs A2DP's
#                                          source: AVDTP's stream agreed
#                                          (SBC 48 kHz joint stereo,
#                                          bitpool 53), opened
#   bt present                             before the pairing, PRESENT
#                                          (abi::audio, K240's) on
#                                          bluetooth.audio: no headset (0);
#                                          after it, a headset ready (1)
#                                          (k219-present-1)
#   bt play 2                              two seconds of 440 Hz on
#                                          "bluetooth.audio", the headset's
#                                          sound card: started, sent at
#                                          the clock's pace, all 750 SBC
#                                          frames heard by the headset, at
#                                          the tone's level; suspended
#                                          when over
#
# The headset back (k219-reconnect-1), with no search:
#
#   service restart btd                    a new btd reads the bonds back
#                                          (the LE keyboard back types
#                                          bt-again-ok, awaited first),
#                                          the headset's with its class of
#                                          device (bond format 3); the
#                                          headset pages it and is taken
#                                          (its page's class audio),
#                                          secured with its bond, and
#                                          served as bluetooth.audio again
#                                          - not taken for a keyboard (it
#                                          was, before: btd knew a headset
#                                          only from a search)
#   bt bonds                               the headset's bond, ", audio"
#   bt play 2                              heard again, every frame

set -u
ISO_DIR=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
MKISO=${MKISO:-$ROOT/tools/mkiso/target/release/mkiso}
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
# The system ring's passphrase, for this test's disk alone.
PASSPHRASE=bt-sim-passphrase
# bluetooth/src/sim.rs's.
RADIO=00:54:61:61:4A:B0
KEYBOARD=C2:54:61:61:4A:01
JUST_WORKS=C2:54:61:61:4A:02
CLASSIC=00:54:61:61:4A:03
CLASSIC_JW=00:54:61:61:4A:04
HEADSET=00:54:61:61:4A:05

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
printf '%s\n' "$PASSPHRASE" > "$LOG.pass"
"$TFSTOOL" put "$DISK" pass "$LOG.pass" > /dev/null || fail "cannot put the passphrase's file on the disk"
rm -f "$LOG.pass"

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
$(keys "bt pair $CLASSIC classic") ret \
see~~:[shell],ran,\"echo,bt-classic-ok\" \
see~~:[shell],ran,\"echo,bt-classic-again-ok\" \
$(keys "bt pair $CLASSIC_JW classic") ret ~~ \
see~~:$CLASSIC_JW,classic:,its,Just,Works,bond,forgotten \
$(step 'bt bonds')\
$(keys 'keyring unlock < /pass') ret see~~:keyring:,unlocked see~~:[btd],bonds,kept,in $(keys 'rm /pass') ret ~ \
$(keys 'service restart btd') ret see~~:[btd],bonds,loaded,from \
next~~:a,bonded,device,is,back next~~:[shell],ran,\"echo,bt-again-ok\" \
$(step 'bt bonds')\
$(step 'bt scan 3')\
$(step 'bt present')\
$(keys "bt pair $HEADSET classic") ret see~~:bluetooth.audio,plays,on,it ~ \
$(step 'bt present')\
$(keys 'bt play 2') ret ~~ next~~:the,headset,suspended \
$(keys 'service restart btd') ret next~~:[btd],bonds,loaded,from \
next~~:[shell],ran,\"echo,bt-again-ok\" next~~:bluetooth.audio,plays,on,it ~ \
$(step 'bt bonds')\
$(keys 'bt play 2') ret ~~ next~~:the,headset,suspended"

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
# Classic (bt-classic-hid-1): Passkey Entry, the digits shown here and
# typed on the keyboard; Secure Connections, AES-CCM, a whole key.
said "^Type [0-9]{6} on the device, then Enter on it\.$" "bt pair did not show the classic keyboard's passkey"
shown=$(grep -aoE '^Type [0-9]{6} on the device' "$LOG.text" | tail -1 | cut -d' ' -f2)
said "^\[btsim\] classic keyboard $CLASSIC: types the passkey $shown the host shows" "the classic keyboard was not given the digits bt showed"
said "^\[btd\] link 0x[0-9a-f]+: paired with $CLASSIC classic \(Secure Connections, protected against a man in the middle\); bonded" "the classic keyboard was not paired with its passkey"
said "^\[btsim\] classic keyboard $CLASSIC: paired \(passkey entry, key type 8\), bonded" "the classic keyboard's key is not an authenticated P-256 one"
said "^\[btsim\] classic keyboard $CLASSIC: encrypted \(AES-CCM, 16 bytes\)" "the classic keyboard's link was not encrypted"
# SDP (in pieces), then the control and interrupt channels, in order.
said "^\[btsim\] classic keyboard $CLASSIC: its SDP record sent from byte 64" "btd did not read the classic keyboard's SDP record in pieces"
said "^\[btsim\] classic keyboard $CLASSIC: channel to PSM 0x0001 closed by the host" "btd did not close SDP's channel"
order=$(grep -aoE "^\[btsim\] classic keyboard $CLASSIC: channel to PSM 0x00(01|11|13) open" "$LOG.text" | head -3 | grep -oE '0x00[0-9]{2}' | tr '\n' ' ')
[ "$order" = "0x0001 0x0011 0x0013 " ] || fail "the classic keyboard's channels were not opened SDP, control, interrupt ($order)"
said "^\[btd\] link 0x[0-9a-f]+: a classic keyboard \(63 bytes of report descriptor\), typing" "btd did not take the classic keyboard's report descriptor"
said '\[shell\] ran "echo bt-classic-ok"' "what the classic keyboard typed did not reach the shell"
said '^bt-classic-ok$' "the shell did not print what the classic keyboard typed"
# Back (bt-classic-again-1): page scan on, the keyboard's page taken, its
# bond's key, AES-CCM, 16 bytes; no second passkey; its own channels.
said "^\[btd\] radio 0: page scan on" "btd did not page scan with a classic bond"
said "^\[btsim\] classic keyboard $CLASSIC: goes away" "the classic keyboard did not go away"
said "^\[btsim\] classic keyboard $CLASSIC: pages the host$" "the classic keyboard did not page the host (or it did not page scan)"
said "^\[btd\] link 0x[0-9a-f]+: $CLASSIC classic is back \(it connected to this host\): securing it with its bond" "btd did not take the classic keyboard's page"
said "^\[btsim\] classic keyboard $CLASSIC: back on link 0x[0-9a-f]+, authenticated with its bond's key, encrypted \(AES-CCM, 16 bytes\)" "the classic keyboard did not come back with its bond's key and AES-CCM"
said "^\[btd\] link 0x[0-9a-f]+: $CLASSIC classic connected, encrypted with its bond \(protected against a man in the middle\)" "btd did not secure the classic keyboard back with its bond"
[ "$(grep -ac "^\[btsim\] classic keyboard $CLASSIC: types the passkey" "$LOG.text")" -eq 1 ] || fail "the classic keyboard was paired again when it came back (a second passkey)"
[ "$(grep -acE '^Type [0-9]{6} on the device' "$LOG.text")" -eq 1 ] || fail "bt showed a second classic passkey"
said "^\[btd\] link 0x[0-9a-f]+: a keyboard back: its channels awaited \(its report descriptor kept\)" "btd did not wait for the classic keyboard's own channels"
said "^\[btsim\] classic keyboard $CLASSIC: asks the host for PSM 0x0011" "the classic keyboard did not open its own control channel"
said "^\[btsim\] classic keyboard $CLASSIC: asks the host for PSM 0x0013" "the classic keyboard did not open its own interrupt channel"
grep -aq "^\[btsim\] classic keyboard $CLASSIC: its own channel to PSM" "$LOG.text" && fail "btd refused the classic keyboard's own channel"
[ "$(grep -ac "^\[btsim\] classic keyboard $CLASSIC: its SDP record sent from byte 0" "$LOG.text")" -eq 1 ] || fail "btd read the classic keyboard's SDP record again"
said '\[shell\] ran "echo bt-classic-again-ok"' "what the classic keyboard typed when back did not reach the shell"
said '^bt-classic-again-ok$' "the shell did not print what the classic keyboard typed when back"
# Classic Just Works: closed, forgotten; its own channel refused.
said "^\[btd\] link 0x[0-9a-f]+: paired with $CLASSIC_JW classic \(Just Works: not protected against a man in the middle\); bonded" "the classic Just Works keyboard did not pair"
said "^\[btd\] $CLASSIC_JW classic: its Just Works bond forgotten" "btd kept the classic Just Works keyboard's bond"
said "^\[btsim\] classic keyboard $CLASSIC_JW: its own channel to PSM 0x0013 refused by the host \(3\)" "btd did not refuse the classic Just Works keyboard's own interrupt channel"
said "^\[btsim\] classic keyboard $CLASSIC_JW: typing its line" "the classic Just Works keyboard did not try to type"
grep -aq "^\[btsim\] classic keyboard $CLASSIC_JW: the host asked for PSM 0x001[13]" "$LOG.text" && fail "btd asked a Just Works keyboard for a HID channel"
grep -aq 'classic-justworks' "$LOG.text" && fail "what the classic Just Works keyboard typed reached the shell"
said "^$CLASSIC classic, protected against a man in the middle$" "bt bonds did not list the classic keyboard as protected"
grep -aq "^$CLASSIC_JW classic, " "$LOG.text" && fail "bt bonds still lists the classic Just Works keyboard"
# Across boots (bt-keyring-1): waited for the ring, said once; kept once
# it was unlocked; read back by a new btd; the keyboard back with its
# bond, never paired again.
[ "$(grep -ac '\[btd\] bonds wait for the keyring to be unlocked' "$LOG.text")" -eq 1 ] || fail "btd did not say once that the bonds wait for the keyring"
said '^keyring: unlocked \(a new ring, made with this passphrase\)$' "keyring unlock < /pass did not make the ring"
said '\[keyd\] made bluetooth.bonds, a seal key' "keyd did not make the bonds' sealing key"
said '\[btd\] bonds kept in /var/bluetooth/bonds: 1 LE, 1 classic, sealed by the keyring$' "btd did not keep the bond once the ring was unlocked"
said '\[btd\] bonds loaded from /var/bluetooth/bonds: 1 LE, 1 classic$' "the restarted btd did not read the bond back"
[ "$(grep -ac "\[btd\] radio 0: a bonded device is back, at $KEYBOARD random: reconnecting" "$LOG.text")" -ge 2 ] || fail "the restarted btd did not reconnect the keyboard"
[ "$(grep -ac "\[btd\] link 0x[0-9a-f]*: $KEYBOARD random connected, encrypted with its bond" "$LOG.text")" -ge 2 ] || fail "the keyboard did not come back to the restarted btd with its bond"
[ "$(grep -ac '^\[btsim\] passkey ' "$LOG.text")" -eq 1 ] || fail "the keyboard was paired again after btd's restart"
[ "$(grep -ac '\[shell\] ran "echo bt-again-ok"' "$LOG.text")" -ge 2 ] || fail "what the keyboard typed after btd's restart did not reach the shell"
[ "$(grep -ac "^$KEYBOARD random, protected against a man in the middle$" "$LOG.text")" -ge 2 ] || fail "bt bonds did not list the bond read back"
grep -aq '\[btd\] \(bonds: \|.*set aside\|no keyring.bluetooth\|no file service\)' "$LOG.text" && fail "btd's bonds failed (see the log)"
grep -aq 'bt-sim-passphrase' "$LOG.text" && fail "the passphrase is in the log"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "/pass was not removed"
# The headset (k219-a2dp-1): found as audio, paired with Just Works and
# kept (a headset has no keys: encryption is what AVDTP asks), A2DP's
# stream agreed and opened, the tone played on bluetooth.audio, every
# frame heard at its level, suspended when over.
said "^$HEADSET classic( -?[0-9]+ dBm)?( \"TaaJ headset\")?( \(.*\))?$" "bt scan did not find the headset"
said "^\[btd\] link 0x[0-9a-f]+: paired with $HEADSET classic \(Just Works: not protected against a man in the middle\); bonded" "the headset did not pair"
said "^\[btd\] link 0x[0-9a-f]+: $HEADSET is an audio device: A2DP, its stream being agreed" "btd did not take the headset for an audio device"
grep -aq "^\[btd\] $HEADSET classic: its Just Works bond forgotten" "$LOG.text" && fail "btd forgot the headset's bond (taken for a keyboard)"
said "^\[btsim\] headset $HEADSET: AVDTP Configured" "the headset was not configured"
said "^\[btsim\] headset $HEADSET: AVDTP Opened" "the headset's stream was not opened"
said "^\[btd\] link 0x[0-9a-f]+: the headset $HEADSET is ready \(A2DP, SBC 48000 Hz, joint stereo, 16 blocks, 8 subbands, bitpool 53, MTU 672\)" "btd did not say the headset's stream is ready"
# PRESENT (k219-present-1): 0 before the headset, 1 once it is ready.
[ "$(grep -acE '^bt: present: ' "$LOG.text")" -eq 2 ] || fail "bt present did not answer twice"
[ "$(grep -aE '^bt: present: ' "$LOG.text" | tr '\n' ';')" = "bt: present: no headset;bt: present: a headset is ready;" ] || fail "PRESENT was not 0 before the headset and 1 once it was ready"
said "^bt: Bluetooth headset $HEADSET \(A2DP\): SBC, 48000 Hz, joint stereo, bitpool 53" "bt play did not find the headset's card"
said "^\[btd\] bluetooth.audio: playing 48000 Hz, 2 channel\(s\), 16-bit, made 48000 Hz on the headset" "the card did not start"
said "^\[btsim\] headset $HEADSET: AVDTP Started" "the headset's stream was not started"
said "^\[btsim\] headset $HEADSET: heard 750 SBC frames \(0 packets lost, 0 not read\), level 5[0-9]{3}$" "the headset did not hear all of the tone, at its level"
said "^\[btd\] bluetooth.audio: played 384000 bytes" "the card did not play it all"
said "^bt: played a 440 Hz tone for 2 s" "bt play did not finish"
said "^\[btsim\] headset $HEADSET: AVDTP Suspended" "the headset was not suspended when the sound was over"
grep -aq "a classic keyboard .*$HEADSET\|$HEADSET.*HID" "$LOG.text" && fail "the headset was taken for a keyboard"
said '\[btd\] bonds kept in /var/bluetooth/bonds: 1 LE, 2 classic, sealed by the keyring$' "btd did not keep the headset's bond"
"$TFSTOOL" get "$DISK" var/bluetooth/bonds > "$WORK/bonds" 2> /dev/null || fail "no /var/bluetooth/bonds on the disk"
[ "$(stat -c %s "$WORK/bonds")" -eq $((8 + 56 + 2 * 28 + 40)) ] || fail "/var/bluetooth/bonds is $(stat -c %s "$WORK/bonds") bytes, not one LE and two classic bonds sealed, bond format 3 (160)"
grep -aq 'TBB' "$WORK/bonds" && fail "/var/bluetooth/bonds holds the table itself, not sealed"
"$TFSTOOL" get "$DISK" var/bluetooth/bonds.new > /dev/null 2>&1 && fail "bonds.new was left on the disk"
rm -rf "$WORK"
# The headset back after btd started again (k219-reconnect-1): its bond
# read back with its class, its page taken, served as a headset - with
# no search since (one `bt scan` in the whole test).
count() { grep -acE "$1" "$LOG.text"; }
[ "$(count '\[btd\] bonds loaded from /var/bluetooth/bonds: 1 LE, 2 classic$')" -eq 1 ] || fail "the second restarted btd did not read the headset's bond back"
[ "$(count '\[shell\] ran "bt scan')" -eq 1 ] || fail "bt scan ran more than once: the headset was searched for again"
said "^\[btsim\] headset $HEADSET: pages the host$" "the headset did not page the restarted btd"
said "^\[btd\] link 0x[0-9a-f]+: $HEADSET classic is back \(it connected to this host\): securing it with its bond" "the restarted btd did not take the headset's page"
said "^\[btsim\] headset $HEADSET: back on link 0x[0-9a-f]+, authenticated with its bond's key" "the headset did not come back with its bond"
said "^\[btd\] link 0x[0-9a-f]+: $HEADSET classic connected, encrypted with its bond \(Just Works: not protected against a man in the middle\)" "the headset was not secured with its bond"
[ "$(count "^\[btd\] link 0x[0-9a-f]+: $HEADSET is an audio device: A2DP")" -eq 2 ] || fail "the restarted btd did not take the headset back for an audio device"
[ "$(count "^\[btd\] link 0x[0-9a-f]+: the headset $HEADSET is ready \(A2DP, SBC 48000 Hz")" -eq 2 ] || fail "the headset's stream was not ready again"
said "^$HEADSET classic, Just Works: not protected against a man in the middle, audio$" "bt bonds did not list the headset's bond as audio"
[ "$(count "^\[btsim\] headset $HEADSET: heard 750 SBC frames \(0 packets lost, 0 not read\), level 5[0-9]{3}$")" -eq 2 ] || fail "the headset back did not hear all of the tone"
[ "$(count '^bt: played a 440 Hz tone for 2 s')" -eq 2 ] || fail "the second bt play did not finish"
[ "$(count "^\[btsim\] headset $HEADSET: AVDTP Suspended")" -ge 2 ] || fail "the headset back was not suspended when the sound was over"

grep -a '^\[btsim\]\|^\[btd\]' "$LOG.text" | grep -v "$JUST_WORKS\|$CLASSIC_JW" | head -60
echo "bt-sim-test: paired with a passkey, typed, away and back with its bond, typed again; a Just Works keyboard closed, its bond forgotten, nothing typed, never reconnected; a classic keyboard paired with a passkey, its HID profile read, typed, away and back by itself with its bond, typed again; a classic Just Works one closed, forgotten, its own channel refused; the bonds listed; kept sealed once the ring was unlocked, read back by a restarted btd, the keyboard back with its bond; a headset found as audio, not present before it is paired, paired with Just Works, its A2DP stream agreed and opened, present, a tone played on bluetooth.audio and every SBC frame heard, suspended when over; btd started again, the headset back by itself with its bond and its class, a headset again with no search, every frame heard again"
