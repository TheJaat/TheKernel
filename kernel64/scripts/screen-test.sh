#!/bin/sh
# screen-test.sh - the screen and pointer test: a line typed, the
# pointer moved and clicked, and the screen read back.
#
#   usage: screen-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE an ISO; the PS/2 keyboard and mouse, moved
# through QEMU's monitor) or aarch64 (IMAGE the kernel; a ramfb screen,
# a virtio keyboard, a virtio mouse and a virtio tablet, driven through
# QMP). DISK is the test disk, for the shell's programs.
#
# The pointer starts in the middle of the 1024x768 screen. The display
# service logs every button press with where the pointer was, so each
# click below checks one position; the screen saved at the end must
# show the arrow where the last click was, and only there.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# keys WORDS: a command line of letters and spaces, as key names.
keys() {
    # key-names.py, as every boot test should: a lone "/" or "." is a
    # qemu-boot.sh step, not a key (desktop-7's bug 1).
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# The mouse's moves are checked to the pixel, so its acceleration (K46)
# is off for them; at the end one move at level 2, whose length the
# rule gives exactly: 20 counts are 4 + (20 - 4) * 2 = 36 pixels.
TYPED="$(keys 'echo pointer') ret ~ $(keys 'display accel 0') ret see:[display],pointer,acceleration,0"
FAST="$(keys 'display accel 2') ret see:[display],pointer,acceleration,2"
echo "Booting $ARCH with a screen and a pointer (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    # The mouse moves by steps and the tablet jumps to places; both move
    # the one pointer. The tablet's 0..32767 is scaled to the screen:
    # 16384 x 8192 is (511, 191).
    # Buttons go to the device "@use" names (qmp-type.py says why).
    MOVES="@use,Mouse @btn,left @rel,100,50 @btn,right \
@use,Tablet @abs,16384,8192 @btn,middle @abs,0,0 @btn,right @abs,32767,32767 @btn,left \
@use,Mouse @rel,-240,-240 @btn,left $FAST @rel,20,0 @btn,left"
    WANT="left (512, 384);right (612, 434);middle (511, 191);right (0, 0);left (1023, 767);left (783, 527);left (819, 527)"
    SCREEN=1 KEYS="$TYPED $MOVES" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-mouse-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    # QEMU's PS/2 mouse sends at most 127 a packet and keeps the rest of
    # a bigger move for later, so the moves are 120 at most. Six of
    # them go past the corner: the pointer stops at the screen's edge.
    click() { echo "!mouse_button,$1 !mouse_button,0"; }
    far="!mouse_move,120,120"
    back="!mouse_move,-120,-120"
    MOVES="$(click 1) !mouse_move,100,50 $(click 2) $far $far $far $far $far $far $(click 4) $back $back $(click 1) $FAST !mouse_move,20,0 $(click 1)"
    WANT="left (512, 384);right (612, 434);middle (1023, 767);left (783, 527);left (819, 527)"
    DISK="$DISK" SMP=1 KEYS="$TYPED $MOVES" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

said '\[shell\] ran "echo pointer"' "the typed line did not run"
if [ "$ARCH" = aarch64 ]; then
    said '\[screen\] ramfb: 1024x768, 32 bits a pixel' "the kernel did not switch on the ramfb screen"
    said '\[hid\] virtio keyboard at .*"QEMU Virtio Keyboard"' "no virtio keyboard driver"
    said '\[hid\] virtio mouse at ' "no virtio mouse driver"
    said '\[hid\] virtio tablet at ' "no virtio tablet driver"
else
    said '\[irq\] PS/2 mouse on GSI 12' "the mouse's interrupt was not routed"
    said '\[kbd\] PS/2 keyboard ready .*; the mouse too' "the mouse was not started"
fi
got=$(grep -aoE '\[display\] [a-z]+ button at \([0-9]+, [0-9]+\)' "$LOG" | sed -e 's/\[display\] //' -e 's/ button at//' | paste -sd ';')
[ "$got" = "$WANT" ] || fail "the clicks were seen at: $got; expected: $WANT"
echo "clicks: $got"
[ -s "$LOG.ppm" ] || fail "no picture of the screen"
python3 -I "$HERE/check-screen.py" "$LOG.ppm" || fail "the screen is not what the display painted"
python3 -I "$HERE/check-pointer.py" "$LOG.ppm" 819 527 || fail "the arrow is not where the pointer is"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# The screen's own size, and a screen of many pixels (K39, K124): on
# the PC, a screen whose EDID says it is 2560x1600. The loader takes
# that mode, not 1024x768; the display lays the desktop out at
# 1280x800 and shows each of its pixels as a 2x2 square - the
# terminal where it goes on a 1280x800 screen, a click unaccelerated
# 100 right and 50 down from the middle at (740, 450) of the desktop,
# and every 2x2 square of the picture one colour.
if [ "$ARCH" = x86_64 ]; then
    BIG="$LOG.big"
    cp "$DISK" "$BIG.disk" || fail "cannot copy the disk"
    echo "Booting again with a 2560x1600 screen (log: $BIG)..."
    DISK="$BIG.disk" SMP=1 KEYS="$(keys 'display accel 0') ret see:[display],pointer,acceleration,0 !mouse_move,100,50 !mouse_button,1 !mouse_button,0 see:left,button !screendump,$BIG.ppm" \
        QEMU_ARGS="-vga none -device VGA,edid=on,xres=2560,yres=1600,vgamem_mb=32" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$BIG" 60
    LOG=$BIG
    said 'framebuffer +2560x1600, 32 bpp' "the loader did not take the screen's own size, 2560x1600"
    said '\[display\] a screen of many pixels: the desktop is 1280x800, each of its pixels 2x2' "the 2560x1600 screen was not scaled twice"
    # Its EDID's size, QEMU's 100 dpi, said and not used (k234-k232-rest-1):
    # the standard VGA is only an emulator's, the size rule stays.
    said '\[bochs\] its size, [0-9]+x[0-9]+ mm, is an emulator.s: the display keeps the size rule' "bochs did not say its EDID's size and the rule kept for it"
    said '\[display\] window 1 "terminal" opened, [0-9]+x[0-9]+ at \(215, 126\)' "the terminal is not where a 1280x800 desktop puts it (ui-polish-1: 80x24 cells beside the desktop's icons)"
    said '\[display\] left button at \(740, 450\)' "the click was not at (740, 450) of the desktop"
    [ -s "$BIG.ppm" ] || fail "no picture of the 2560x1600 screen"
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
assert (width, height) == (2560, 1600), (width, height)
row = width * 3
for y in range(0, height, 2):
    top, under = pixels[y * row:(y + 1) * row], pixels[(y + 1) * row:(y + 2) * row]
    if top != under or any(top[x:x + 3] != top[x + 3:x + 6] for x in range(0, row, 6)):
        sys.exit("the 2x2 squares starting on row %d are not one colour each" % y)
' "$BIG.ppm" || fail "the 2560x1600 screen is not the desktop doubled"

    # A screen that is a virtio GPU alone (K123): no VGA, so the loader
    # finds no screen mode and the firmware gives no framebuffer; init
    # starts the GPU's driver, which makes the screen - the device's own
    # size, 1280x800, in the screens' memory the kernel gives a display
    # controller in pieces of at most 2 MiB (K232; until then the
    # biggest that fitted 2 MiB, 800x600) - and the display draws into
    # it, each change flushed to the host. QEMU's screendump reads the
    # GPU's scanout: the panel's navy there is the flushes arriving.
    GPU="$LOG.gpu"
    cp "$DISK" "$GPU.disk" || fail "cannot copy the disk"
    echo "Booting again with a virtio GPU for a screen (log: $GPU)..."
    # Then its driver ended nine times (desktop-8: `service restart gpu`,
    # init's kill), each time started again by init on the same screen:
    # the same memory and size, the display none the wiser - more times
    # than the kernel's budget would have allowed fresh screens (eight
    # of 1280x800 in 32 MiB) had they been asked for again and not
    # given back. A picture after the last.
    RESTARTS=""
    for n in 1 2 3 4 5 6 7 8 9; do
        RESTARTS="$RESTARTS $(keys 'service restart gpu') ret see:[gpu],started,again,($n)"
    done
    DISK="$GPU.disk" SMP=1 KEYS="$(keys 'echo gpu') ret ~ see:first,flush !screendump,$GPU.ppm$RESTARTS $(keys 'echo after') ret ~ !screendump,$GPU.again.ppm" \
        QEMU_ARGS="-vga none -device virtio-gpu-pci" "$HERE/qemu-boot.sh" "$IMAGE" "$GPU" 120
    LOG=$GPU
    said '\[gpu\] virtio GPU at [0-9a-f:.]+: 1 screen\(s\) side by side, 1280x800, one 1280x800 framebuffer in [0-9]+ pieces' "the GPU's driver did not make its 1280x800 screen in pieces"
    # One output, one screen's memory (desktop-7): 1280x800x4 is 4000
    # KiB; until then every GPU had 32 MiB, whatever its outputs.
    kib=$(grep -aoE '1280x800 framebuffer in [0-9]+ pieces \([0-9]+ KiB\)' "$LOG" | grep -oE '[0-9]+ KiB' | head -1 | cut -d' ' -f1)
    [ -n "$kib" ] && [ "$kib" -le 4096 ] || fail "a GPU of one output was given ${kib:-no} KiB for its screen, not one screen's 4000"
    echo "  the screen's memory, one output: $kib KiB"
    # The virtio GPU's BARs hold its registers - one is prefetchable -
    # and stay uncached: only a card named as having video memory in a
    # BAR has it mapped write-combining (K283, kernel64::display).
    grep -aq 'of video memory, for its driver write-combining' "$LOG" && fail "a virtio GPU's BAR was handed over write-combining: its registers are there"
    said '\[display\] painted the 1280x800 screen from ring 3' "the display did not draw on the GPU's screen"
    said '\[gpu\] the display.s first flush shown' "the display's changes were not flushed to the GPU"
    said '\[shell\] ran "echo gpu"' "the shell did not run a line typed on the GPU's screen"
    [ -s "$GPU.ppm" ] || fail "no picture of the GPU's screen"
    # The kernel gives a display controller's screens' budget back when
    # their memory is freed (desktop-8): its own check, before init.
    said '\[selftest\] [0-9a-f:.]+: its screens. memory, a quarter of the budget 9 times, each given back when freed' "the kernel did not give the screens' budget back when their memory was freed"
    for n in 1 2 3 4 5 6 7 8 9; do
        said "\\[init\\] the GPU's driver ended: starting it again \\($n\\), on the same screen" "init did not start the GPU's driver again (restart $n)"
        said "\\[gpu\\] started again \\($n\\): the screen as before, 1280x800 on 1 output\\(s\\), in the same [0-9]+ pieces" "the GPU's driver, started again ($n), did not show the same 1280x800 screen"
    done
    grep -aq "not started again\|would not start again\|could not be shown" "$LOG" && fail "the GPU's driver was not started again on its screen"
    said '\[shell\] ran "echo after"' "the shell did not run a line typed after the GPU's driver restarts"
    [ -s "$GPU.again.ppm" ] || fail "no picture of the GPU's screen after its driver's restarts"
    python3 -I "$HERE/check-pixels.py" "$GPU.again.ppm" "600,20=0E1528:the panel, navy, after nine restarts of the GPU's driver" || fail "the GPU's screen does not show the desktop after its driver's restarts"
    python3 -I "$HERE/check-pixels.py" "$GPU.ppm" "600,20=0E1528:the panel, navy, on the GPU's screen" || fail "the GPU's screen does not show the desktop"

    # Two monitors (K232): a GPU with two outputs, the first a 2560x1440
    # panel (doubled: its desktop 1280x720). QEMU shows nothing on the
    # second until it is given a picture - a monitor it reports as not
    # connected - so Ctrl+Alt+P turns it on, at 1024x768, as `xrandr
    # --auto` does on Linux: the driver lays the screen out again, the
    # two side by side in one resource, each output shown its part, and
    # the desktop spans them - 1280 + 1024 wide, each part at its own
    # monitor's scale. The pointer, moved 1000 to the right from the
    # middle of the first (in ten moves: QEMU's PS/2 mouse sends 127 at
    # most a report and keeps the rest until the next move - in one move
    # of 1000 the pointer went 635), clicks on the second; both outputs
    # are read
    # back; and the benchmark runs on the two.
    # The first is doubled by hand (desktop-k232-2): QEMU's EDID says
    # 100 dpi (650x365 mm), so by its dpi it is 1 - which is checked -
    # and `display scale 2 0` doubles it as before. monitors-test.sh
    # boots the dpi's own doubling, with the mm given over D-Bus.
    TWO="$LOG.two"
    cp "$DISK" "$TWO.disk" || fail "cannot copy the disk"
    echo "Booting again with a GPU of two outputs, a second monitor turned on (log: $TWO)..."
    DISK="$TWO.disk" SMP=1 KEYS="see~~:100,dpi:,scale,1 $(keys 'display scale 2 0') ret see:output,0:,scale,2 $(keys 'display accel 0') ret see:[display],pointer,acceleration,0 ctrl-alt-p see:2,monitor(s) !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_move,100,0 !mouse_button,1 !mouse_button,0 see:left,button !screendump,$TWO.0.ppm,gpu0,0 !screendump,$TWO.1.ppm,gpu0,1 $(keys 'display bench') ret see:part,3: ~" \
        QEMU_ARGS="-vga none -device virtio-gpu-pci,id=gpu0,max_outputs=2,xres=2560,yres=1440" "$HERE/qemu-boot.sh" "$IMAGE" "$TWO" 120
    LOG=$TWO
    said '\[gpu\] virtio GPU at [0-9a-f:.]+: 1 screen\(s\) side by side, 2560x1440,' "the GPU's driver did not make the first output's 2560x1440"
    said '\[display\] a screen of many pixels: the desktop is 1280x720, each of its pixels 2x2' "the 2560x1440 output was not doubled"
    said "\\[gpu\\] output 0's monitor is 650x365 mm" "the GPU's driver did not read the monitor's size in its EDID"
    said '\[display\] output 0: 2560x1440, 650x365 mm, 100 dpi: scale 1' "the 2560x1440 monitor of QEMU's 100 dpi was not at scale 1"
    said '\[display\] output 0: scale 2' "display scale 2 0 was not taken"
    # The terminal's window follows the monitor's scale (k234-k232-rest-1):
    # placed for the whole 2560x1440 at QEMU's 100 dpi, and for 1280x720
    # once doubled by hand. Since ui-polish-1 it is 80x24 cells at most,
    # beside the desktop's icons, so both desktops give it the same size
    # (972x492) and only its place changes: (215, 100) on 1280x720.
    said '\[display\] window 1 "terminal" opened, 972x492 at ' "the terminal's window did not open at 80x24 cells on the 2560x1440 monitor"
    said '\[display\] window 1 moved to \(215, 100\)' "the terminal's window was not placed again when the monitor was doubled by hand"
    grep -aq "the terminal's window fitted to a" "$LOG" && fail "the terminal's window was resized, though 80x24 cells fit both desktops"
    said '\[gpu\] the screen laid out again: 2 output\(s\), 2560x1440 1024x768, 3584x1440 in all' "Ctrl+Alt+P did not lay the GPU's screen out on two outputs"
    # Two outputs, memory for both from the start (desktop-7): the
    # second's turned-on size, 1024x768, beside the first - 3584x1440x4,
    # 20160 KiB - and no more.
    kib=$(grep -aoE 'framebuffer in [0-9]+ pieces \([0-9]+ KiB\)' "$LOG" | grep -oE '[0-9]+ KiB' | head -1 | cut -d' ' -f1)
    [ -n "$kib" ] && [ "$kib" -ge 20160 ] && [ "$kib" -le 20480 ] || fail "a GPU of two outputs was given ${kib:-no} KiB, not the 20160 its two screens need"
    echo "  the screens' memory, two outputs: $kib KiB"
    said '\[display\] 2 monitor\(s\): 2560x1440 at 0 \(scale 2\), 1024x768 at 2560 \(scale 1\), one desktop 2304x768' "the desktop does not span the two monitors, each at its own scale"
    said '\[display\] left button at \(1640, 360\)' "the pointer did not reach the second monitor (a click at (1640, 360) of the desktop)"
    grep -aq 'the new layout could not be shown' "$LOG" && fail "the GPU's driver refused the new layout"
    for head in 0 1; do [ -s "$TWO.$head.ppm" ] || fail "no picture of output $head"; done
    python3 -I - "$TWO.0.ppm" "$TWO.1.ppm" <<'PY' || fail "the outputs do not show the desktop's two parts"
import sys
def size(path):
    return tuple(map(int, open(path, "rb").read().split(b"\n", 3)[1].split()))
assert size(sys.argv[1]) == (2560, 1440), size(sys.argv[1])
assert size(sys.argv[2]) == (1024, 768), size(sys.argv[2])
PY
    python3 -I "$HERE/check-pixels.py" "$TWO.0.ppm" "1200,20=0E1528:the panel on the first monitor (600, 10 of its doubled desktop)" || fail "the first monitor does not show the desktop"
    python3 -I "$HERE/check-pixels.py" "$TWO.1.ppm" "5,20=0E1528:the panel, on across the second monitor" || fail "the second monitor does not show the desktop"
    for part in 1 2 3; do
        grep -aEq "\\[gpu\\] bench part $part: " "$LOG" || fail "the benchmark on two monitors: no part $part"
    done
    echo "  two monitors, 1 CPU:"
    grep -aoE '\[(display|gpu)\] (one composition|dragging|two corners|bench part).*' "$LOG" | sed 's/^/    /'
fi
exit 0
