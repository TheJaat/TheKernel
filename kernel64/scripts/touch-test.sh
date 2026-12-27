#!/bin/sh
# touch-test.sh - the touchscreen test (touch-2, K232): QEMU's virtio
# multitouch device on AArch64, its fingers sent through QMP, made into
# frames by hid (`input::touch::Slots`) and into a mouse's reports by the
# display's gestures (`gui::gesture`, touch-1).
#
#   usage: touch-test.sh IMAGE DISK LOG
#
# AArch64 only: hid drives virtio-mmio input devices, so the device is
# `virtio-multitouch-device` (the PC's virtio input over PCI is not
# driven yet). The machine has ramfb, a virtio keyboard and the
# touchscreen - no tablet and no mouse, so every pointer report comes
# from the fingers.
#
# Where things are on the 1024x768 screen: as gui-test.sh says - counter's
# window at (200, 150), its content 240x110 at (201, 173), its "+1"
# button under (265, 247).
#
# The steps:
#
#   counter &                  window 2 opens, with the focus
#   tap (265, 247)             a left click there: "+1", clicks 1
#   hold (265, 247) 900 ms     a long press: a right click there
#   two fingers on counter's   moved down 120 pixels together, in steps:
#   content, 40 apart          the wheel - counter is told
#   one finger dragged         a left press, moves and a release - no
#                              wheel, no right click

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

steps="$(keys 'counter') spc shift-7 ret see:[counter],window"
# A tap: down and up at once, well inside the slop (12 px) and the long
# press (600 ms).
steps="$steps @touch,0,1,265,247 @lift,0,1 see:clicks:,1"
# A long press: held past 600 ms, then lifted - a right click where the
# finger was. (The gesture may be seen only at the next frame, the lift.)
steps="$steps @touch,0,2,265,247 @wait,900 @lift,0,2 see:right,button"
# Two fingers, 40 pixels apart, over counter's content, moved down
# together 120 pixels in 20-pixel steps: at a click every 40 pixels,
# about three of the wheel, under the point between them.
steps="$steps @touch,0,3,300,190/1,4,340,190"
for y in 210 230 250 270 290 310; do
    steps="$steps @move,0,3,300,$y/1,4,340,$y"
done
steps="$steps @lift,0,3/1,4 see:wheel"
# One finger dragged on the terminal: a left press, moves, a release.
steps="$steps @touch,0,5,600,500 @move,0,5,640,520 @move,0,5,680,540 @lift,0,5"
steps="$steps $(keys 'echo touched') ret ~"
# A pinch (K232, small-display-1): two fingers 40 pixels apart moved
# apart 20 pixels a side at a time, to 200 apart - two steps of zoom in
# (one each 80 pixels the distance grows), the desktop zoomed 3 times;
# then together again to 20 apart, the zoom back to 1.
steps="$steps @touch,0,6,400,400/1,7,440,400"
for d in 20 40 60 80; do
    steps="$steps @move,0,6,$((400 - d)),400/1,7,$((440 + d)),400"
done
steps="$steps see:[display],zoom,3"
for d in 60 40 20 0; do
    steps="$steps @move,0,6,$((400 - d + 10)),400/1,7,$((440 + d - 10)),400"
done
steps="$steps @lift,0,6/1,7 see:[display],zoom,1"

echo "Booting aarch64 with a touchscreen (log: $LOG)..."
SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-multitouch-device" \
    "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 90

said '\[hid\] virtio touchscreen at ' "hid did not take the multitouch device as a touchscreen"
grep -aq '\[hid\] virtio tablet at ' "$LOG" && fail "the multitouch device was taken as a tablet"
said '\[display\] window 2 "counter" opened, 240x110 at \(200, 150\)' "counter's window did not open where expected"
said '\[display\] left button at \(265, 247\)' "the tap was not a left click at (265, 247)"
said '\[counter\] clicks: 1' "the tap on +1 did not reach counter"
said '\[display\] right button at \(265, 247\)' "the long press was not a right click at (265, 247)"
grep -aq '\[counter\] clicks: 2' "$LOG" && fail "the long press clicked +1 too"
said '\[counter\] wheel -?[1-9][0-9]* at ' "two fingers moved over counter did not turn its wheel"
said '\[display\] left button at \(600, 500\)' "the drag did not press where the finger went down"
said '\[shell\] ran "echo touched"' "the line typed after the touches did not run"
said '\[display\] zoom 2' "two fingers moved apart did not zoom in (K232, small-display-1)"
said '\[display\] zoom 3' "a second step of the pinch did not zoom in again (K232, small-display-1)"
said '\[display\] zoom 1' "two fingers moved together did not zoom out again (K232, small-display-1)"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|\[init\] (hid|display) ended' "$LOG" && fail "something failed"
echo "touch: a tap, a long press, two-finger scroll, a drag and a pinch, through hid and the display's gestures"
exit 0
