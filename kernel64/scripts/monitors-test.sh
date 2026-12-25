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
#                       240x80, at its scale 1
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

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# PS/2 moves are 127 at most a report: each move here is at most 120.
moves() { # COUNT DX DY
    n=0
    while [ "$n" -lt "$1" ]; do printf '!mouse_move,%s,%s ' "$2" "$3"; n=$((n + 1)); done
}
click() { echo "!mouse_button,1 !mouse_button,0"; }
AMP="spc shift-7 ret"

STEPS="$(keys 'display accel 0') ret see:[display],pointer,acceleration,0"
STEPS="$STEPS $(keys 'sharp') $AMP see:[sharp],drawn,at,480x160 next:animations,ended !screendump,$LOG.one.ppm,gpu0,0"
STEPS="$STEPS ctrl-alt-p see:2,monitor(s)"
# From the middle (640, 360) to sharp's title bar (300, 160), then
# dragged 1200 to the right.
STEPS="$STEPS $(moves 4 -85 -50) !mouse_button,1 $(moves 12 100 0) !mouse_button,0 see:[sharp],drawn,at,240x80"
# To the terminal (1100, 400); fileman started from it.
STEPS="$STEPS $(moves 4 -100 60) $(click) next:focus:,window,1 $(keys 'fileman /k232') $AMP see:[fileman],icons"
# To fileman's note.txt row (300, 288); clicked, then dragged onto sharp
# (1500, 204).
STEPS="$STEPS $(moves 8 -100 -14) $(click) !mouse_button,1 $(moves 12 100 -7) !mouse_button,0 see:[sharp],note.txt:,writing"
# A program started with the pointer on the second monitor opens there;
# the file dragged onto it, a window that takes no files: its path is
# pasted, the file given to no one. Then calc closed.
STEPS="$STEPS ctrl-esc see:menu,opened $(keys 'calc') ret see:opened,on,output,1"
STEPS="$STEPS $(moves 12 -100 7) !mouse_button,1 $(moves 12 100 0) !mouse_move,20,0 !mouse_button,0 see:takes,no,dropped,files"
STEPS="$STEPS !mouse_move,80,-98 $(click) next:focus:,window,4 alt-f4 see:window,4,closed"
# To the terminal (1100, 400): the second monitor doubled by hand.
STEPS="$STEPS $(moves 5 -100 42) $(click) next:focus:,window,1 $(keys 'display scale 2 1') ret see:[sharp],drawn,at,480x160,(scale,2) next:animations,ended !screendump,$LOG.two.ppm,gpu0,1"
# The host's monitors changed (hot-plug): vnc-resize.py, run by the
# watcher below once the shell has run "echo hotplug".
STEPS="$STEPS $(keys 'echo hotplug') ret ~ see~~:the,GPU's,outputs,changed see:1,monitor(s)"

# The watcher: QEMU's VNC server on a socket of its own, asked for the
# new size once the line has run.
VNC="$LOG.vnc"
rm -f "$VNC" "$LOG.resize"
(
    ticks=0
    until grep -aq '\[shell\] ran "echo hotplug"' "$LOG" 2>/dev/null || [ $ticks -ge 3000 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    python3 -I "$HERE/vnc-resize.py" "$VNC" 1920 1080 > "$LOG.resize" 2>&1
) &
watcher=$!

echo "Booting with a GPU of two outputs: a scale per monitor, sharp windows, a monitor taken away, a file dropped (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$STEPS" \
    QEMU_ARGS="-vga none -device virtio-gpu-pci,id=gpu0,max_outputs=2,xres=2560,yres=1440 -vnc unix:$VNC" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 150
kill $watcher 2>/dev/null
wait $watcher 2>/dev/null

said '\[display\] a screen of many pixels: the desktop is 1280x720, each of its pixels 2x2' "the 2560x1440 output was not doubled"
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

said '\[display\] 2 monitor\(s\): 2560x1440 at 0 \(scale 2\), 1024x768 at 2560 \(scale 1\), one desktop 2304x768' "the second monitor did not come on"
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

# Placed on the pointer's monitor; a window that takes no files.
said '\[display\] window [0-9]+ opened on output 1, the pointer.s' "calc did not open on the pointer's monitor"
calc=$(grep -aoE '"calc" opened, [0-9]+x[0-9]+ at \([0-9]+, ' "$LOG" | tail -1 | grep -oE '\([0-9]+' | tr -d '(')
[ -n "$calc" ] && [ "$calc" -ge 1280 ] || fail "calc's frame is not on the second monitor (x ${calc:-none})"
said '\[display\] window [0-9]+ takes no dropped files: the drag.s text pasted, its file given to no one' "a window that takes no files was given the file"

# The second monitor doubled by hand: sharp on it, told scale 2.
said '\[display\] output 1: scale 2' "display scale 2 1 was not taken"
said '\[display\] 2 monitor\(s\): 2560x1440 at 0 \(scale 2\), 1024x768 at 2560 \(scale 2\), one desktop 1792x720' "the second monitor was not doubled"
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
said '\[display\] 1 monitor\(s\): 1920x1080 at 0 \(scale 1\), one desktop 1920x1080' "the desktop was not laid out on the one monitor left"
said "\\[display\\] window $sharp moved to output 0 at \\([0-9]+, [0-9]+\\), still 240x80" "sharp was not moved off the monitor taken away"
said "\\[display\\] window $sharp on output 0: its scale 2 -> 1" "sharp was not given the scale of the monitor it was moved to"
grep -aq 'panicked\|PANIC' "$LOG" && fail "something panicked"
grep -aoE '\[display\] (window [0-9]+ (on output|moved to output|opened on output)|output 1:|dropped the file).*' "$LOG" | sed 's/^/  /'
exit 0
