#!/bin/sh
# usb-test.sh - USB: an xHCI controller with keyboards and a mouse on
# it, typed on and moved through QEMU's monitor.
#
#   usage: usb-test.sh ISO DISK LOG
#
# Five machines, booted at once:
#   pc      QEMU's PC (BIOS) with qemu-xhci (MSI-X only; 16 ports, so that
#           QEMU puts no hub of its own in), a USB keyboard,
#           a USB mouse and a USB stick. A line is typed on the keyboard;
#           a key is held down for a second, and must repeat; the mouse
#           is moved and clicked, and the display must see the clicks
#           where the pointer is; the stick must be started (the system's
#           disk is the virtio one, so it is not used), and a second one
#           too (K78: usbstorage starts every stick). A smart card
#           reader (a class nothing here drives) is there too: not
#           driven, and named once - not again on every port event, as
#           VMware showed it was. (Until usb-hid-report-1 that device
#           was a tablet; a tablet is driven now, and on q35 - here, once
#           polled, QEMU would give it the mouse's clicks.) And a hub
#           (K2): driven, its ports powered, nothing on them.
#   q35     the q35 under UEFI, with NEC's controller (MSI and MSI-X:
#           MSI is used), and a stick on it - behind a hub (K2), on its first port;
#           on the hub's second, a tablet (usb-hid-report-1): an absolute
#           pointer without the boot protocol, driven by its report
#           descriptor; on its third, a network adapter (usbnet-1): QEMU's
#           usb-net, RNDIS's configuration first and CDC-ECM's second -
#           found in the second, its address read and checked, handed to
#           usbnet and served as "nic.usb". The firmware drives the stick
#           and the tablet before the kernel starts, and the driver must
#           take them over.
#   polled  NEC's controller with MSI and MSI-X off, under nine nested
#           pci-bridges: the driver polls. Since power serves the AML's
#           PCI_Config regions (k13-pci-1) the PC's _PRT evaluates, so a
#           controller on bus 0 gets its pin (wired, usb-pin-1) and is not
#           polled. Nine bridges are past what the kernel follows to a
#           root bus (pci::BRIDGES_MAX, 8): no route, and no machine of
#           QEMU's lacks one otherwise - so the polled path is still run.
#           No disk at all: usb serves the disk's requests, with nothing
#           in the drive, and fs keeps its files in memory.
#   hot     a controller with nothing on it; a keyboard is plugged in
#           while the machine runs, typed on, and pulled out - and the
#           PS/2 keyboard types again.
#   stick   no disk but a USB stick: it is the system's disk. fs finds
#           TaajFS on it; `disk check`, files read, written and copied,
#           programs loaded from it; then usbstorage, the sticks' class
#           driver, goes silent (`disk stall`), init's watchdog restarts
#           it, and the new one is handed the stick again by usb and
#           serves it. Everything is typed on a USB keyboard, on the same
#           controller: it types on through the stick driver's restart -
#           usb, the bus driver, and usbhid are not restarted (K78).
#           Then `poweroff`: usbstorage and usb, the disk's drivers now,
#           are stopped after fs, not with the keyboards. The files
#           written are read off the stick's image on the host.
#
# QEMU sends the keys typed through its monitor to the keyboard that
# came last, and pointer moves to the mouse that came last - here the
# USB ones.
# OVMF, in the environment: the UEFI firmware.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
OVMF=${OVMF:?the UEFI firmware}

fail() {
    echo "FAIL: $1"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq "$2" || fail "$1: $3"
}

# What most machines do first: wait for the USB keyboard, type a line.
TYPED="see:keys,from,0627:0001 $(keys 'echo typed on usb') ret ~"
KBD="-device usb-kbd,bus=xhci.0"

echo "Booting x86_64 six times with USB (logs: $LOG.*)..."
boot() { # boot NAME KEYS QEMU_ARGS [no-disk]
    [ "${4:-}" = no-disk ] && disk= || disk="$DISK.$1"
    DISK="$disk" SMP=2 KEYS="$2" QEMU_ARGS="$3" "$HERE/qemu-boot.sh" "$ISO" "$LOG.$1" 90 > /dev/null 2> "$LOG.$1.err"
}
# Each step on the stick machine is marked in the log by a line of its
# own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}
[ -f "$DISK.long" ] || fail "no test disk at $DISK"
# The size the drivers must report, worked out from the image (night-b3):
# not written here as 24576 sectors, since make-test-disk's size
# (TEST_DISK_BLOCKS) grows with the programs - it went from 12 to 16 MiB
# when night-b3's branches (sh-1, git-1, ninja-1: more of libc in each C
# program, about 50 KiB a tool) left a new disk 35 blocks free.
SECTORS=$(( $(stat -c %s "$DISK") / 512 ))
KIB=$(( SECTORS / 2 ))
MIB=$(( KIB / 1024 ))
# A disk each (QEMU locks an image it writes), and the sticks.
for copy in pc q35 polled hot hothub stick stick2 q35stick sole hotstick hotstick1 hotstick2; do
    cp "$DISK" "$DISK.$copy" || fail "cannot copy the disk"
done
click() { echo "!mouse_button,$1 !mouse_button,0"; }
MOUSE="$(click 1) !mouse_move,100,50 $(click 2) !mouse_move,-120,-120 $(click 4)"
HELD="$(keys 'echo ') !sendkey,a,1000 ret ~"
# The keyboard is named (a `+` stands for the command's comma, as in
# HOTHUB) and unplugged by its name. It was found by QEMU's place for
# devices without one, /machine/peripheral-anon/device[1], after the
# disk; full-1219's unnamed virtconsole (vconsole-2) took a place there
# too, and the boot unplugged it instead (mailbox 384).
HOTPLUG="!device_add,usb-kbd+id=hotkbd see:keys,from,0627:0001 $(keys 'echo the late one') ret ~ !device_del,hotkbd see:unplugged $(keys 'echo ps2 again') ret ~"
boot pc "$TYPED $HELD $(keys 'display accel 0') ret ~ $MOUSE" \
    "-device qemu-xhci,id=xhci,p2=8,p3=8 $KBD -device usb-mouse,bus=xhci.0 -drive if=none,id=stick,format=raw,file=$DISK.stick -device usb-storage,bus=xhci.0,drive=stick -drive if=none,id=stick2,format=raw,file=$DISK.stick2 -device usb-storage,bus=xhci.0,drive=stick2 -device usb-ccid,bus=xhci.0 -device usb-hub,bus=xhci.0 -chardev file,id=usbser,path=$LOG.usbserial -device usb-serial,bus=xhci.0,chardev=usbser" &
boot q35 "$TYPED" "-machine q35 -bios $OVMF -device nec-usb-xhci,id=xhci $KBD -device usb-hub,bus=xhci.0,port=2 -drive if=none,id=stick,format=raw,file=$DISK.q35stick -device usb-storage,bus=xhci.0,port=2.1,drive=stick -device usb-tablet,bus=xhci.0,port=2.2 -netdev user,id=usbnet0 -device usb-net,bus=xhci.0,port=2.3,netdev=usbnet0,mac=52:54:00:12:34:58" &
# The polled machine's controller under nine pci-bridges (see above):
# each in slot 1 of the bus above, the first in slot 9 of bus 0.
DEEP="-device pci-bridge,id=pb1,bus=pci.0,addr=0x9,chassis_nr=1,shpc=off,msi=off"
for n in 2 3 4 5 6 7 8 9; do
    DEEP="$DEEP -device pci-bridge,id=pb$n,bus=pb$((n - 1)),addr=0x1,chassis_nr=$n,shpc=off,msi=off"
done
boot polled "$TYPED" "$DEEP -device nec-usb-xhci,id=xhci,bus=pb9,addr=0x1,msi=off,msix=off $KBD" no-disk &
boot hot "$HOTPLUG" "-device qemu-xhci,id=xhci" &
# K2: plugged in behind a hub, once the hub is driven - QEMU's port 1.3,
# the hub's third - typed on, and pulled out. The hub's status-change
# report is all the driver hears of either.
HOTHUB="see:a,hub,(0409:55aa !device_add,usb-kbd+bus=xhci.0+port=1.3+id=late see:keys,from,0627:0001 $(keys 'echo behind the hub') ret ~ !device_del,late see:unplugged $(keys 'echo ps2 after the hub') ret ~"
boot hothub "$HOTHUB" "-device qemu-xhci,id=xhci -device usb-hub,bus=xhci.0,port=1" &
# K78's rest (usb-disk-1): a stick plugged in while running - not the
# system's disk (the machine has its own), so named usb.disk - pulled
# out (its name withdrawn), and another plugged in (named again). Two
# drives: QEMU deletes a -drive with the device it was given to.
HOTSTICK="!device_add,usb-storage+bus=xhci.0+drive=hs1+id=hs1 see:usb.disk !device_del,hs1 see:withdrawn !device_add,usb-storage+bus=xhci.0+drive=hs2+id=hs2 see:usb.disk $(keys 'echo stick back') ret ~"
boot hotstick "$HOTSTICK" "-device qemu-xhci,id=xhci -drive if=none,id=hs1,format=raw,file=$DISK.hotstick1 -drive if=none,id=hs2,format=raw,file=$DISK.hotstick2" &
# Typed on the USB keyboard (the last one QEMU has): first, wait for it.
SOLE="see:keys,from,0627:0001 $(step info 'disk')"
SOLE="$SOLE $(step check 'disk check')"
SOLE="$SOLE $(step files 'cat welcome' 'wc long' 'cat docs/readme')"
SOLE="$SOLE $(step write 'write saved kept' 'cp long copy' 'wc copy')"
# Silent for 3 s: init gives a disk driver 2. Then the new usbstorage
# says Hello, usb hands it the stick again, and it serves it - typed on
# the same USB keyboard all along.
SOLE="$SOLE $(step stall 'disk stall 3') see:usbstorage,ended,with,code,-1001"
SOLE="$SOLE $(step after 'disk read 0' 'disk check' 'cat saved')"
SOLE="$SOLE $(keys 'echo == end ==') ret ~ $(keys poweroff) ret"
# No DISK: the stick is the only disk. SLOTS=3: QEMU's disk thread.
# (Its QEMU options are made first: in "DISK= ... QEMU_ARGS=...$DISK",
# the second would see DISK already empty.)
SOLE_ARGS="-device qemu-xhci,id=xhci $KBD -drive if=none,id=stick,format=raw,file=$DISK.sole -device usb-storage,bus=xhci.0,drive=stick"
DISK= SMP=2 SLOTS=3 KEYS="$SOLE" QEMU_ARGS="$SOLE_ARGS" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.stick" 90 > /dev/null 2> "$LOG.stick.err" &
wait

for machine in pc q35 polled hot; do
    L="$LOG.$machine"
    has "$L" '^\[usb\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), [0-9]+ KiB DMA at 0x[0-9a-f]+, ' "usb was not given the xHCI controller's registers"
    has "$L" '^\[usb\] xHCI [0-9]+\.[0-9a-f]+ controller at ..:..\..: [0-9]+ ports, [0-9]+ scratchpad pages, ' "the driver did not start the controller"
    has "$L" '^\[usb\] port [0-9]+: keyboard \(0627:0001, [a-zA-Z ]+\) ready$' "the keyboard was not enumerated"
    text "$L" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|\[init\] usb(hid|storage|net)? ended|has not answered for|^\[usb\] .*(fails every time|cannot be asked|refused)' && fail "$L: something failed"
done
for machine in pc q35 polled; do
    has "$LOG.$machine" '^typed on usb$' "the line typed on the USB keyboard did not arrive"
done
has "$LOG.pc" '^\[usb\] xHCI .*, MSI-X interrupts$' "the controller's MSI-X was not used"
has "$LOG.q35" '^\[usb\] xHCI .*, MSI interrupts$' "the controller's MSI was not used"
has "$LOG.polled" '^\[init\] usb: [0-9a-f]{2}:01\.0 has no MSI, and .*: started without INTA#$' "init did not start usb without a pin past nine bridges"
has "$LOG.polled" '^\[usb\] xHCI .*, polled$' "the controller without interrupts was not polled"
has "$LOG.polled" '\[fs\] no disk \(nothing in the drive\): files in memory only' "fs was not told that no stick is in"

# Holding a key: half a second, then 25 a second - at least ten.
text "$LOG.pc" | grep -aEq '^a{10,}$' || fail "$LOG.pc: a held key did not repeat"
# The mouse: the clicks where the pointer was. It starts in the middle
# of the screen (512, 384); 100 right and 50 down; then up and left.
has "$LOG.pc" '^\[usb\] port [0-9]+: mouse \(0627:0001, [a-zA-Z ]+\) ready$' "the mouse was not enumerated"
got=$(grep -aoE '\[display\] [a-z]+ button at \([0-9]+, [0-9]+\)' "$LOG.pc" | sed -e 's/\[display\] //' -e 's/ button at//' | paste -sd ';')
[ "$got" = "left (512, 384);right (612, 434);middle (492, 314)" ] || fail "$LOG.pc: the clicks were seen at: $got"
# The devices not driven: named, once each.
for what in 'a smart card reader \(class 0x0b\)'; do
    count=$(text "$LOG.pc" | grep -acE "^\[usb\] port [0-9]+: [0-9a-f]{4}:[0-9a-f]{4}, [a-z ]+, $what - not driven$")
    [ "$count" = 1 ] || fail "$LOG.pc: \"$what - not driven\" was logged $count times, not once"
done
# The hubs (K2): driven, once each; QEMU's has 8 ports.
for machine in pc q35; do
    count=$(text "$LOG.$machine" | grep -acE '^\[usb\] port [0-9]+: a hub \(0409:55aa, full speed\), 8 ports$')
    [ "$count" = 1 ] || fail "$LOG.$machine: the hub was named $count times, not once"
done
# The sticks: handed by usb to usbstorage (K78), and started there,
# though the system's disk is the virtio one - both on the PC; on q35
# behind the hub, on its first port (K2).
[ "$(text "$LOG.pc" | grep -acE '^\[usb\] port [0-9]+: a stick \(46f4:0001, [a-zA-Z ]+\) - to usbstorage$')" = 2 ] || fail "$LOG.pc: usb did not hand both sticks to usbstorage"
# Both started; neither is the system's disk (that is the virtio one),
# so both are disks of their own (usb-disk-1): named usb.disk and
# usb.disk.2, init registering both names of each (part 6).
[ "$(text "$LOG.pc" | grep -acE '^\[usbstorage\] port [0-9]+: disk "QEMU QEMU HARDDISK" \(46f4:0001, [a-zA-Z ]+\), '"$SECTORS"' sectors \('"$MIB"' MiB\) ready$')" = 2 ] || fail "$LOG.pc: usbstorage did not start both sticks"
has "$LOG.pc" '^\[usbstorage\] port [0-9]+: served as usb\.disk and usb\.disk\.look$' "the first stick was not served as usb.disk"
has "$LOG.pc" '^\[usbstorage\] port [0-9]+: served as usb\.disk\.2 and usb\.disk\.2\.look$' "the second stick was not served as usb.disk.2"
has "$LOG.pc" '^\[init\] usb\.disk and usb\.disk\.look: usbstorage.s$' "init did not register the first stick's names"
has "$LOG.pc" '^\[init\] usb\.disk\.2 and usb\.disk\.2\.look: usbstorage.s$' "init did not register the second stick's names"
text "$LOG.pc" | grep -aq '^\[init\] usbstorage asked for a name it may not have' && fail "$LOG.pc: init refused a stick's name"
# Every name registered (usb-hotplug-fix-1): with the registry's table
# full, a stick's second name was dropped with one line, and only its
# withdrawal said "and was not registered".
for machine in pc hotstick; do
    text "$LOG.$machine" | grep -aq '^\[registry\] a registration was dropped' && fail "$LOG.$machine: the registry dropped a registration"
done
text "$LOG.pc" | grep -aq "^\[usbstorage\] .*the system's disk" && fail "$LOG.pc: a stick was taken for the system's disk beside a virtio one"
# A serial adapter (usbserial-1): QEMU's usb-serial, an FTDI FT232,
# set up by usb and handed to usbserial, which writes the system log
# out of it - into $LOG.usbserial, where QEMU puts what it sends.
has "$LOG.pc" '^\[usb\] port [0-9]+: a serial adapter \(0403:6001, full speed\) - to usbserial$' "usb did not hand the serial adapter to usbserial"
has "$LOG.pc" '^\[usbserial\] port [0-9]+: FTDI adapter \(0403:6001\) - the system log, 115200 8N1, output only$' "usbserial did not take the adapter"
# The stream's start is kept: usbserial reads the log's ring only as
# fast as the adapter's outbox has room, so its first line is never what
# gives way to the ring's backlog (it did: "[lost 6917 bytes]" in its
# place - TheJat-WSL's mailbox 29). It comes before any loss note.
grep -aq "TheTaaJ's system log follows; nothing typed here is read" "$LOG.usbserial" || fail "$LOG.usbserial: the adapter did not send the log's first line"
tr -d '\r' < "$LOG.usbserial" | grep -av '^$' | head -1 | grep -aq "TheTaaJ's system log follows" \
    || fail "$LOG.usbserial: the log's first line is not the stream's first"
# And lines from the ring's backlog: usb's handing the adapter on,
# and usbserial's taking it.
grep -aqE '^\[usb\] port [0-9]+: a serial adapter \(0403:6001, full speed\) - to usbserial' "$LOG.usbserial" || fail "$LOG.usbserial: usb's line about the adapter did not come out of it"
grep -aqE '\[usbserial\] port [0-9]+: FTDI adapter' "$LOG.usbserial" || fail "$LOG.usbserial: the log's lines did not come out of the adapter"
text "$LOG.pc" | grep -aqE '\[usb\] usbserial asked for|\[init\] usbserial ended' && fail "$LOG.pc: usbserial was refused, or ended"
# The tablet behind q35's hub: driven in the report protocol, its
# report descriptor read by usbhid, its reports positions.
has "$LOG.q35" '^\[usb\] port [0-9]+\.2: HID device \(report protocol\) \(0627:0001, [a-z ]+\) ready$' "the tablet was not driven"
has "$LOG.q35" '^\[usbhid\] port [0-9]+\.2: positions from 0627:0001$' "usbhid did not take the tablet as an absolute pointer"
text "$LOG.q35" | grep -aqE '^\[usbhid\] .* - not driven|no pointer this drives' && fail "$LOG.q35: usbhid refused the tablet"
has "$LOG.q35" '^\[usbstorage\] port [0-9]+\.1: disk "QEMU QEMU HARDDISK" \(46f4:0001, full speed\), '"$SECTORS"' sectors \('"$MIB"' MiB\) ready$' "the USB stick behind the hub was not started"
# The network adapter behind q35's hub (usbnet-1): found in its second
# configuration, its address checked, handed to usbnet, which serves it.
has "$LOG.q35" '^\[usb\] port [0-9]+\.3: a network adapter \(0525:a4a2, full speed\), 52:54:00:12:34:58 - to usbnet$' "the network adapter was not handed to usbnet"
has "$LOG.q35" '^\[usbnet\] port [0-9]+\.3: CDC-ECM adapter \(0525:a4a2\), address 52:54:00:12:34:58 - served as nic.usb$' "usbnet did not serve the network adapter"
text "$LOG.q35" | grep -aqE '\[usb\] usbnet asked for|network adapter.* - not driven' && fail "$LOG.q35: the network adapter was refused"
# Plugged in while running, typed on, pulled out.
has "$LOG.hot" '^the late one$' "the line typed on the keyboard plugged in later did not arrive"
has "$LOG.hot" '^\[usb\] port [0-9]+: unplugged$' "the keyboard was not seen to go"
has "$LOG.hot" '^ps2 again$' "the PS/2 keyboard did not type after the USB one went"
# A stick plugged in, pulled out and another plugged in (usb-disk-1):
# named usb.disk, withdrawn, named usb.disk again (the lowest free).
L="$LOG.hotstick"
[ "$(text "$L" | grep -acE '^\[usbstorage\] port [0-9]+: served as usb\.disk and usb\.disk\.look$')" = 2 ] || fail "$L: the stick was not served as usb.disk, then again once put back"
has "$L" '^\[usbstorage\] port [0-9]+: pulled out - usb\.disk withdrawn$' "$L: the stick pulled out did not give its name back"
has "$L" '^\[registry\] usb\.disk withdrawn$' "$L: the registry was not told usb.disk went"
has "$L" '^\[registry\] usb\.disk\.look withdrawn$' "$L: the registry was not told usb.disk.look went"
has "$L" '^stick back$' "$L: the shell did not answer after the stick came back"
text "$L" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|\[init\] usbstorage ended|\[init\] fs ended' && fail "$L: something stopped when the stick was pulled out"
# Plugged in behind a hub while running, typed on, pulled out (K2).
L="$LOG.hothub"
has "$L" '^\[usb\] port [0-9]+: a hub \(0409:55aa, full speed\), 8 ports$' "the hub was not driven"
has "$L" '^\[usb\] port [0-9]+\.3: keyboard \(0627:0001, [a-zA-Z ]+\) ready$' "the keyboard plugged into the hub's third port later was not enumerated"
has "$L" '^behind the hub$' "the line typed on the keyboard behind the hub did not arrive"
has "$L" '^\[usb\] port [0-9]+\.3: unplugged$' "the keyboard behind the hub was not seen to go"
has "$L" '^ps2 after the hub$' "the PS/2 keyboard did not type after the one behind the hub went"
text "$L" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|\[init\] usb(hid|storage|net)? ended|has not answered for|^\[usb\] .*(fails every time|cannot be asked|refused)' && fail "$L: something failed"

# The stick as the system's disk.
tr -d '\r' < "$LOG.stick" > "$LOG.stick.text"
part() { # part NAME: the lines after "== NAME ==", to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$LOG.stick.text"
}
step_has() { # step_has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$LOG.stick: $3"
}
S="$LOG.stick.text"
grep -aq '^== end ==$' "$S" || fail "$S: the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$S" && fail "$S: the kernel stopped"
grep -aEq '\[(blk|ahci|nvme)\]' "$S" && fail "$S: another disk driver ran"
grep -aE '^\[usbstorage\] the disk: |^\[usb\] .*refused' "$S" && fail "$S: the stick reported an error"
has "$S" '^\[usbstorage\] port [0-9]+: disk "QEMU QEMU HARDDISK" \(46f4:0001, [a-zA-Z ]+\), '"$SECTORS"' sectors \('"$MIB"' MiB\) ready$' "the stick was not started"
# The only stick, and init has no other disk: it is the system's (by
# being the only one - usb::disks::choose), and not named as another.
has "$S" "^\\[usbstorage\\] port [0-9]+: the system's disk\$" "the sole stick was not taken for the system's disk"
grep -aq '^\[usbstorage\] port [0-9]+: usb\.disk' "$S" && fail "$S: the system's stick was also named usb.disk"
has "$S" '\[fs\] ready: TaajFS on the disk' "fs did not find TaajFS on the stick"
step_has info '^disk: '"$SECTORS"' sectors of 512 bytes \('"$KIB"' KiB\)$' "the stick's size, from READ CAPACITY, is wrong"
step_has check '^disk check: all 10 checks passed$' "disk check failed through usbstorage"
step_has files '^Hello from the host$' "a file on the stick could not be read"
step_has files '^long: 300 lines, 1200 words, 4692 bytes$' "wc did not count the long file, read in many sectors at once"
step_has files '\[init\] started wc for the shell, from a file' "wc was not loaded from the stick"
step_has write '^copy: 300 lines, 1200 words, 4692 bytes$' "the copy, written to the stick, is not the file it was copied from"
step_has stall '\[usbstorage\] asked to stall' "usbstorage did not stall"
step_has stall '\[init\] usbstorage has not answered for 2 s - stopping it' "init did not notice that usbstorage stopped answering"
step_has stall '\[init\] usbstorage ended with code -1001 - restarting it' "init did not restart usbstorage"
order=$(grep -aoE '^\[init\] stopped (shell|kbd|logd|vconsole|fs|usb|usbhid|usbstorage)$' "$S" | sed 's/.* //' | paste -sd ' ')
# The reverse of the start order (K149), each service first stopped
# before what it uses (stop-order-1): the shell - which uses names of
# services started after it, audio and bluetooth - then the keyboards,
# then the log and its console - vconsole after logd, or logd's last
# batches are never written and the lines before them are lost
# (usb-hotplug-fix-1) - then the file service, and usbstorage and usb -
# the disk's drivers here - after it.
[ "$order" = "shell usbhid kbd logd vconsole fs usbstorage usb" ] || fail "$S: at poweroff the services stopped in the order: $order"
# K78: the stick's driver restarted alone - the bus and the keyboard's
# driver never stopped, and the keyboard typed every step after it.
[ "$(grep -ac '^\[usb\] xHCI ' "$S")" = 1 ] || fail "$S: usb, the bus driver, started more than once"
# ("ended on SIGTERM" is the poweroff's own, since stop-1.)
grep -aEq '\[init\] (usb|usbhid) (ended with code|has not answered)' "$S" && fail "$S: the bus or the keyboard's driver stopped with the stick's"
[ "$(grep -acE '^\[usbstorage\] port [0-9]+: disk "QEMU QEMU HARDDISK" .* ready$' "$S")" = 2 ] || fail "$S: the restarted usbstorage was not handed the stick again"
step_has after '^0000  4a 41 46 53 ' "the restarted usbstorage did not read sector 0 (TaajFS's JAFS)"
step_has after '^disk check: all 10 checks passed$' "disk check failed through the restarted usbstorage"
step_has after '^kept$' "a file written before the restart was not there after it"
[ "$("$TFSTOOL" get "$DISK.sole" saved 2>&1)" = "kept" ] || fail "the stick's image: \"saved\" does not hold \"kept\""
"$TFSTOOL" get "$DISK.sole" copy > "$LOG.copy" 2>&1 && cmp -s "$LOG.copy" "$DISK.long" || fail "the stick's image: \"copy\" is not \"long\""
echo "USB worked: a keyboard typed (MSI-X, MSI under UEFI, polled), a held key repeated, a mouse clicked where it was, a keyboard came and went, two sticks were started, and a stick was the system's disk - across a restart of its class driver, the keyboard on the same controller typing on (K78)"
