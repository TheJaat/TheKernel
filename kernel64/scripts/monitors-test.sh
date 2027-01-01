#!/bin/sh
# monitors-test.sh - a scale per monitor, windows drawn sharp at it,
# windows placed and moved across monitors, a monitor taken away, and a
# file dropped on a window as the file itself (K232, K233:
# desktop-k232-1).
#
#   usage: monitors-test.sh ISO DISK LOG
#
# One boot, a virtio GPU of two outputs: the first a 2560x1440 panel
# (doubled: its desktop 1280x720), the second off until Ctrl+Alt+P turns
# it on at 1024x768 (scale 1), as screen-test.sh's two-monitor boot.
# DISK holds `sharp` (a window that draws at its monitor's scale and
# takes dropped files) and /k232/note.txt.
#
# The first is doubled by its dpi (desktop-k232-2): a 13.3-inch panel,
# 294x165 mm, 221 dpi. QEMU's EDID says 100 dpi unless its display
# front end tells it the monitor's size in mm, as its GTK window does
# from the host's monitor - and `-display dbus` does when asked over
# D-Bus (org.qemu.Display1.Console's SetUIInfo: mm, then the size).
# So QEMU runs with `-display dbus` on a bus of the test's own (a
# dbus-daemon on a socket beside the log, gone with the test), and a
# watcher gives output 0 those mm as soon as QEMU is on the bus: the
# GPU's driver reads them in the EDID, the display works out the dpi
# and doubles the panel. Without dbus (QEMU built without its module,
# or no dbus-daemon or gdbus on the host) the panel is doubled by hand,
# `display scale 2 0`, and the test says so: the rest is the same.
#
#   sharp &             at (200, 150) by the cascade: told scale 2, its
#                       pixels 480x160 for 240x80 of the desktop; the
#                       screen read back - its stripes one screen pixel
#                       wide (drawn sharp), not two (enlarged)
#   Ctrl+Alt+P          the second monitor on
#   drag (300, 160)     sharp by its title bar, 1200 to the right: on the
#     to (1500, 160)    second monitor (scale 1) - told scale 1, asked for
#                       240x80: as big on the desktop as it was
#   click (1100, 400)   the terminal, given the focus back (it covers
#                       the first monitor, not the second)
#   fileman /k232 &     the file manager, on the pointer's monitor - the
#                       first - by its cascade: (232, 182), the terminal
#                       the first window there
#   click (300, 288)    fileman's second row, note.txt (".." the first)
#   drag it to          sharp's content: sharp is given the file, read-only
#     (1500, 204)       (it reads it; writing it is refused) - no path
#   Ctrl+Esc calc Enter calc, from the menu, the pointer on the second
#                       monitor: it opens there, at (1512, 182)
#   drag (300, 288)     note.txt again, onto calc - which takes no files:
#     to (1520, 288)    its path pasted, the file given to no one
#   click (1600, 190)   calc's title bar; Alt+F4 closes it, so that
#                       nothing lies over sharp below
#   click (1100, 400)   the terminal
#   display scale 2 1   the second monitor doubled by hand: sharp, on it,
#                       told scale 2 and drawn sharp there; read back
#   echo hotplug        then the host changes its monitors, as a monitor
#                       plugged in or pulled out does (vnc-resize.py:
#                       QEMU's VNC server asked for output 0 at 1920x1080;
#                       output 1, which no viewer shows, QEMU reports as
#                       not connected): virtio-gpu's display event, read by
#                       the driver and told the display - the second
#                       monitor gone, sharp moved to the first, still
#                       240x80, at its scale 1 (VNC gives QEMU no mm: its
#                       100 dpi, read again from the new EDID)
#
# x86_64 only: the AArch64 machine's ramfb is one screen.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# A layout line, whole. The display says "[display] N monitor(s):" in
# pieces (print! for the count, one for each monitor, println! for the
# desktop), and another program's line can land between two of them on
# the serial log: "[display] 2 monitor(s): 2560x1440 at 0 (scale 2),
# 1024x768 at 2560 (scale 2),[wm] the screen is 1792x720", then
# " one desktop 1792x720" on a line of its own (stack-batch-2's proofs:
# two of three monitors64 boots; TheJat-WSL's hot-plug wait too). So a
# line another program began in the middle of one is taken out, up to its
# newline, and the two halves joined again before the pattern is looked
# for. Only for these lines: elsewhere a cut line is a finding.
layout_said() {
    sed -zE ':a; s/([^\n])\[[a-z0-9_-]+\] [^\n]*\n/\1/; ta' "$LOG" | grep -aEq "$1" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# PS/2 moves are 127 at most a report: each move here is at most 120.
moves() { # COUNT DX DY
    n=0
    while [ "$n" -lt "$1" ]; do printf '!mouse_move,%s,%s ' "$2" "$3"; n=$((n + 1)); done
}
press() { echo "!mouse_button,1"; }
release() { echo "!mouse_button,0"; }
click() { echo "$(press) $(release)"; }
# A click whose effect is waited for with `next:` is split: the display
# gives the focus at the press (gui::desktop: a button on a window raises
# it and focuses it), and `next:` counts only the log after the last
# event sent. With click, that is the release, 0.2 s after the press, and
# "focus: window N" is often logged in between - so the wait
# never saw it (TheJat-WSL: four `next:focus` waits ran out). So: press, wait
# for the line, then release - as gui-test's panel step (gui64-stall-1).
focus_click() { # WINDOW
    echo "$(press) next:focus:,window,$1 $(release)"
}
AMP="spc shift-7 ret"

# The first output doubled: by its dpi, told over D-Bus; else by hand.
DBUS=""
if qemu-system-x86_64 -display help 2>/dev/null | grep -qx dbus && command -v dbus-daemon > /dev/null && command -v gdbus > /dev/null; then
    DBUS="unix:path=$LOG.bus"
    STEPS="see~~:221,dpi:,scale,2"
else
    echo "  (no -display dbus here: the first monitor doubled by hand, not by its dpi)"
    STEPS="$(keys 'display scale 2 0') ret see:output,0:,scale,2"
fi
STEPS="$STEPS $(keys 'display accel 0') ret see:[display],pointer,acceleration,0"
STEPS="$STEPS $(keys 'sharp') $AMP see:[sharp],drawn,at,480x160 next:animations,ended !screendump,$LOG.one.ppm,gpu0,0"
STEPS="$STEPS ctrl-alt-p see:2,monitor(s)"
# From the middle (640, 360) to sharp's title bar (300, 160), then
# dragged 1200 to the right.
STEPS="$STEPS $(moves 4 -85 -50) !mouse_button,1 $(moves 12 100 0) !mouse_button,0 see:[sharp],drawn,at,240x80"
# To the terminal (1100, 400); fileman started from it.
STEPS="$STEPS $(moves 4 -100 60) $(focus_click 1) $(keys 'fileman /k232') $AMP see:[fileman],icons"
# To fileman's note.txt row (300, 288); clicked, then dragged onto sharp
# (1500, 204).
STEPS="$STEPS $(moves 8 -100 -14) $(click) !mouse_button,1 $(moves 12 100 -7) !mouse_button,0 see:[sharp],note.txt:,writing"
# A program started with the pointer on the second monitor opens there;
# the file dragged onto it, a window that takes no files: its path is
# pasted, the file given to no one. Then calc closed.
STEPS="$STEPS ctrl-esc see:menu,opened $(keys 'calc') ret see:opened,on,output,1"
STEPS="$STEPS $(moves 12 -100 7) !mouse_button,1 $(moves 12 100 0) !mouse_move,20,0 !mouse_button,0 see:takes,no,dropped,files"
STEPS="$STEPS !mouse_move,80,-98 $(focus_click 4) alt-f4 see:window,4,closed"
# To the terminal (1100, 400): the second monitor doubled by hand.
STEPS="$STEPS $(moves 5 -100 42) $(focus_click 1) $(keys 'display scale 2 1') ret see:[sharp],drawn,at,480x160,(scale,2) next:animations,ended !screendump,$LOG.two.ppm,gpu0,1"
# The host's monitors changed (hot-plug): vnc-resize.py, run by the
# watcher below once the shell has run "echo hotplug". The waits name
# the new size: "the GPU's outputs changed" alone is said at the start
# too, when D-Bus gives output 0 its mm, and "1 monitor(s)" at the
# first layout - `see:` takes text anywhere in the log. The layout's
# wait is for its last piece, "one desktop 1920x1080" (said once, by
# one println!): "1 monitor(s): 1920x1080" spans two of the display's
# prints, and another program's line between them made the wait miss
# (TheJat-WSL, batch2-files-fix-1: "[display] 1 monitor(s):[wm] the
# screen is 1920x1080"); see layout_said below.
STEPS="$STEPS $(keys 'echo hotplug') ret ~ see~~:outputs,changed:,0,1920x1080 see:one,desktop,1920x1080"

# The watcher: QEMU's VNC server on a socket of its own, asked for the
# new size once the line has run.
VNC="$LOG.vnc"
# The last boot's log goes first: the watcher starts before qemu-boot.sh
# begins the new one, and found the old boot's "echo hotplug" at once -
# vnc-resize.py ran before QEMU had made its socket (FileNotFoundError),
# so every boot after the first in a tree failed (desktop-k232-2's Bugs).
rm -f "$VNC" "$LOG.resize" "$LOG"
(
    ticks=0
    until grep -aq '\[shell\] ran "echo hotplug"' "$LOG" 2>/dev/null || [ $ticks -ge 3000 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    # -u: its line written at once. It then sleeps a second before it
    # closes the connection, and the boot can end within it: the guest
    # logs the new layout a moment after the request. dash runs the
    # subshell's last command in the subshell's own process, so the
    # `kill $watcher` below then kills vnc-resize.py itself, and a line
    # still in its buffer was lost - an empty $LOG.resize and "the host's
    # monitor was not resized through VNC" although it was (the fix's
    # first boot, desktop-k232-2's Bugs).
    python3 -I -u "$HERE/vnc-resize.py" "$VNC" 1920 1080 > "$LOG.resize" 2>&1
) &
watcher=$!

# The bus, and the watcher that gives output 0 its size in mm once
# QEMU is on it (SetUIInfo: width_mm, height_mm, x, y, width, height).
DISPLAY_ARGS=""
bus=""
told=""
rm -f "$LOG.bus" "$LOG.uiinfo"
if [ -n "$DBUS" ]; then
    printf '%s\n' '<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">' \
        "<busconfig><type>session</type><listen>$DBUS</listen><auth>EXTERNAL</auth>" \
        '<policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>' > "$LOG.bus.conf"
    bus=$(dbus-daemon --config-file="$LOG.bus.conf" --fork --print-pid) || fail "dbus-daemon did not start"
    # The bus answers before QEMU is started on it: a bus that takes
    # connections but sends nothing back (a policy with no receive rule:
    # this test's first boot) makes QEMU wait 25 s and quit.
    DBUS_SESSION_BUS_ADDRESS=$DBUS timeout 10 gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus \
        -m org.freedesktop.DBus.GetId > /dev/null 2>&1 || { kill "$bus"; fail "the test's own D-Bus does not answer"; }
    DISPLAY_ARGS="-display dbus,addr=$DBUS"
    # Its 300 tries counted from QEMU's start, not this line's:
    # qemu-boot.sh first waits for boot slots (boot-slots.sh), and in
    # test64, its parts side by side, that wait alone outran the tries -
    # "The name org.qemu was not provided", in both of stack-batch-2's
    # test64s, never alone. qemu-boot.sh makes $LOG (removed above) just
    # before it starts QEMU; if it never does, the kill after the boot
    # ends this wait.
    (
        until [ -e "$LOG" ]; do sleep 0.1; done
        ticks=0
        until DBUS_SESSION_BUS_ADDRESS=$DBUS gdbus call --session -d org.qemu -o /org/qemu/Display1/Console_0 \
            -m org.qemu.Display1.Console.SetUIInfo 294 165 0 0 2560 1440 > "$LOG.uiinfo" 2>&1; do
            ticks=$((ticks + 1))
            [ $ticks -ge 300 ] && exit 1
            sleep 0.1
        done
    ) &
    told=$!
fi

echo "Booting with a GPU of two outputs: a scale per monitor, sharp windows, a monitor taken away, a file dropped (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$STEPS" \
    QEMU_ARGS="-vga none -device virtio-gpu-pci,id=gpu0,max_outputs=2,xres=2560,yres=1440 -vnc unix:$VNC $DISPLAY_ARGS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 150
kill $watcher $told 2>/dev/null
wait $watcher $told 2>/dev/null
[ -n "$bus" ] && kill "$bus" 2>/dev/null
rm -f "$LOG.bus" "$LOG.bus.conf"

said '\[display\] a screen of many pixels: the desktop is 1280x720, each of its pixels 2x2' "the 2560x1440 output was not doubled"
# Its dpi (desktop-k232-2): the EDID's mm read by the driver, the dpi
# worked out by the display - or, without dbus, the scale by hand.
if [ -n "$DBUS" ]; then
    grep -qx '()' "$LOG.uiinfo" 2>/dev/null || fail "QEMU was not given the monitor's size over D-Bus: $(cat "$LOG.uiinfo" 2>/dev/null)"
    said "\\[gpu\\] output 0's monitor is 294x165 mm" "the GPU's driver did not read the monitor's size in its EDID"
    said '\[display\] output 0: 2560x1440, 294x165 mm, 221 dpi: scale 2' "the 2560x1440 panel of 221 dpi was not doubled by its dpi"
    grep -aoE '\[(gpu|display)\] output 0(.s monitor is|: 2560x1440).*' "$LOG" | head -4 | sed 's/^/  /'
else
    said '\[display\] output 0: scale 2' "display scale 2 0 was not taken"
fi
# Scale 2 told, its pixels twice the window's size.
said '\[display\] window [0-9]+ draws at any scale' "sharp did not say it draws at any scale"
said '\[display\] window [0-9]+ on output 0: its scale 1 -> 2' "sharp, on the doubled monitor, was not given its scale"
said '\[sharp\] scale 2' "sharp was not told scale 2"
said '\[display\] window [0-9]+ resized to 240x80, its pixels 480x160 at scale 2' "sharp's pixels at scale 2 were not taken"
[ -s "$LOG.one.ppm" ] || fail "no picture of the first monitor"
# Where sharp's stripes are on the screen: its content's corner from the
# log ("opened, 240x80 at (X, Y)" is its frame), the stripes 168, 8 in,
# each of the desktop's pixels two of the screen's.
corner=$(grep -aoE '"sharp" opened, 240x80 at \([0-9]+, [0-9]+\)' "$LOG" | head -1 | grep -oE '\([0-9]+, [0-9]+\)' | tr -d '(),')
[ -n "$corner" ] || fail "sharp's window did not open"
set -- $corner
sx=$(( ($1 + 1 + 168) * 2 )); sy=$(( ($2 + 1 + 22 + 8) * 2 + 40 ))
python3 -I - "$LOG.one.ppm" "$sx" "$sy" <<'PY' || fail "sharp is not drawn sharp on the doubled monitor (its stripes are not one screen pixel wide)"
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
x, y = int(sys.argv[2]), int(sys.argv[3])
def at(x, y):
    i = 3 * (y * width + x)
    return tuple(pixels[i:i + 3])
row = [at(x + k, y) for k in range(6)]
blue, white = (0x20, 0x40, 0xA0), (0xF4, 0xF4, 0xF0)
assert row == [blue, white, blue, white, blue, white], row
PY
echo "  sharp at scale 2: its stripes one screen pixel wide"

layout_said '\[display\] 2 monitor\(s\): 2560x1440 at 0 \(scale 2\), 1024x768 at 2560 \(scale 1\), one desktop 2304x768' "the second monitor did not come on"
# Dragged onto the second: scale 1, the same size on the desktop.
said '\[display\] window [0-9]+ on output 1: its scale 2 -> 1' "sharp, dragged onto the second monitor, was not given its scale"
said '\[sharp\] scale 1' "sharp was not told scale 1"
grep -a 'resized to 240x80' "$LOG" | grep -avq 'its pixels' || fail "sharp did not keep its size on the desktop at scale 1"

# The file dropped: the file, read-only, from fileman to sharp.
said '\[fileman\] dragging the file note.txt, read-only' "fileman did not drag the file"
said '\[display\] window [0-9]+ drags the file "note.txt" \(read-only\)' "the display did not take the file's drag"
said '\[display\] dropped the file "note.txt" \(read-only\) from window [0-9]+ on window [0-9]+ "sharp"' "the file was not dropped on sharp"
said '\[sharp\] dropped note.txt \(read-only\): 23 bytes, starting "Dropped as a file, K233"' "sharp did not read the dropped file through its handle"
said '\[sharp\] note.txt: writing it refused' "sharp could write a file dropped read-only"
grep -aq 'the drop gave more than it said' "$LOG" && fail "a read-only drop let the file be written"
# A drag is not a click (stack-batch-2): note.txt, selected by the
# click before, was dragged - twice - and never opened. fileman opens a
# click on the selected row at its release, not at the press.
grep -aq '\[fileman\] asked the desk to open /k232/note.txt' "$LOG" && fail "dragging the selected row opened it in fileman"

# Placed on the pointer's monitor; a window that takes no files.
said '\[display\] window [0-9]+ opened on output 1, the pointer.s' "calc did not open on the pointer's monitor"
calc=$(grep -aoE '"calc" opened, [0-9]+x[0-9]+ at \([0-9]+, ' "$LOG" | tail -1 | grep -oE '\([0-9]+' | tr -d '(')
[ -n "$calc" ] && [ "$calc" -ge 1280 ] || fail "calc's frame is not on the second monitor (x ${calc:-none})"
said '\[display\] window [0-9]+ takes no dropped files: the drag.s text pasted, its file given to no one' "a window that takes no files was given the file"

# The second monitor doubled by hand: sharp on it, told scale 2.
said '\[display\] output 1: scale 2' "display scale 2 1 was not taken"
layout_said '\[display\] 2 monitor\(s\): 2560x1440 at 0 \(scale 2\), 1024x768 at 2560 \(scale 2\), one desktop 1792x720' "the second monitor was not doubled"
said '\[display\] window [0-9]+ on output 1: its scale 1 -> 2' "sharp was not given the second monitor's new scale"
[ -s "$LOG.two.ppm" ] || fail "no picture of the second monitor"
# sharp's own last move (calc's title bar, clicked, is logged as a move too).
sharp=$(grep -aoE 'window [0-9]+ "sharp" opened' "$LOG" | head -1 | grep -oE '[0-9]+' | head -1)
corner=$(grep -aoE "window $sharp moved to \\([0-9]+, [0-9]+\\)" "$LOG" | tail -1 | grep -oE '\([0-9]+, [0-9]+\)' | tr -d '(),')
[ -n "$corner" ] || fail "sharp's move was not logged"
set -- $corner
sx=$(( ($1 + 1 + 168 - 1280) * 2 )); sy=$(( ($2 + 1 + 22 + 8) * 2 + 40 ))
python3 -I - "$LOG.two.ppm" "$sx" "$sy" <<'PY' || fail "sharp is not drawn sharp on the second monitor at scale 2"
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
assert (width, height) == (1024, 768), (width, height)
x, y = int(sys.argv[2]), int(sys.argv[3])
def at(x, y):
    i = 3 * (y * width + x)
    return tuple(pixels[i:i + 3])
row = [at(x + k, y) for k in range(6)]
blue, white = (0x20, 0x40, 0xA0), (0xF4, 0xF4, 0xF0)
assert row == [blue, white, blue, white, blue, white], row
PY
echo "  sharp at scale 2 on the second monitor, chosen by hand: sharp"

# The host's monitors changed: the second gone, its window moved.
grep -aq 'vnc-resize: asked for 1920x1080' "$LOG.resize" || fail "the host's monitor was not resized through VNC: $(cat "$LOG.resize" 2>/dev/null)"
said "\\[gpu\\] the display's configuration changed: output 0 1920x1080 output 1 none" "the GPU's driver did not see the host's monitors change"
said "\\[display\\] the GPU's outputs changed: 0 1920x1080 1 none" "the display was not told the GPU's outputs"
layout_said '\[display\] 1 monitor\(s\): 1920x1080 at 0 \(scale 1\), one desktop 1920x1080' "the desktop was not laid out on the one monitor left"
said "\\[display\\] window $sharp moved to output 0 at \\([0-9]+, [0-9]+\\), still 240x80" "sharp was not moved off the monitor taken away"
said "\\[display\\] window $sharp on output 0: its scale 2 -> 1" "sharp was not given the scale of the monitor it was moved to"
# The new monitor's EDID read again: VNC gives QEMU no mm, so 100 dpi.
said "\\[gpu\\] output 0's monitor is 487x274 mm" "the GPU's driver did not read the new monitor's EDID"
said '\[display\] output 0: 1920x1080, 487x274 mm, 100 dpi: scale 1' "the new monitor's scale was not its dpi's"
grep -aq 'panicked\|PANIC' "$LOG" && fail "something panicked"
grep -aoE '\[display\] (window [0-9]+ (on output|moved to output|opened on output)|output 1:|dropped the file).*' "$LOG" | sed 's/^/  /'
exit 0
