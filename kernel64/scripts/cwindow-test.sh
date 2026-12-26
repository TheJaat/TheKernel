#!/bin/sh
# cwindow-test.sh - a window from C (c-window-1): libc's taaj/window.h,
# through cwindow (libc/programs/cwindow.c), on the desktop.
#
#   usage: cwindow-test.sh IMAGE DISK LOG CWINDOW
#
# Boots IMAGE with DISK (made here: bin/cwindow) and types `cwindow` in
# the terminal. cwindow checks the calls' errors, opens a 440x240 window
# whose title a 4-byte character crosses at byte 32, draws two blocks
# and times a 300 ms wait; the screen is taken (cwindow-check.py first).
# g: it tries a resize the display did not ask for (refused). Alt+F8,
# Left, Enter (the window manager's resize by keys, K127): the display
# asks for a smaller window, cwindow answers with new pixels drawn blue;
# the screen is taken again (second, at the size cwindow says). q: it
# closes, and counts its checks.
#
# Checked: every check passed; the display was asked for the title cut
# before the character (31 bytes); both screens; the display took the
# new size; the window closed.
set -u
IMAGE=$1
DISK=$2
LOG=$3
CWINDOW=$4

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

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
# The first of a step's two screens that passes: the frame may follow
# its log line (as gui-test.sh takes two).
screen() {
    python3 -I "$HERE/cwindow-check.py" "$1" "$LOG.$2.ppm" ${3:-} > "$LOG.$2.check" ||
        python3 -I "$HERE/cwindow-check.py" "$1" "$LOG.$2b.ppm" ${3:-} > "$LOG.$2.check" ||
        fail "the $1 screen: $(cat "$LOG.$2.check")"
    cat "$LOG.$2.check"
}

rm -f "$DISK" "$LOG.1.ppm" "$LOG.1b.ppm" "$LOG.2.ppm" "$LOG.2b.ppm"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/cwindow "$CWINDOW" > /dev/null || fail "cannot put cwindow on the disk"
# Its /bin signed, as a real disk's is (K106, k133-k106-1): the shell then
# checks each program against /bin/signed rather than nothing.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

STEPS="see:[shell],ready $(keys 'cwindow') ret see:[cwindow],waiting,for,g \
!screendump,$LOG.1.ppm !screendump,$LOG.1b.ppm \
$(keys 'g') see:[cwindow],waiting,for,a,resize alt-f8 left kp_enter next:resized,to \
see:[cwindow],waiting,for,q !screendump,$LOG.2.ppm !screendump,$LOG.2b.ppm \
$(keys 'q') next:failed"

echo "Booting to open, draw in, resize and close a window from C (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

said '\[cwindow\] open' "cwindow could not open its window"
said '\[display\] window [0-9]+ "cwindow x{23}" opened, 440x240' \
    "the display was not asked for the title cut before the 4-byte character (31 bytes)"
said '\[cwindow\] drawn 440x240' "cwindow did not draw"
said '\[cwindow\] waited [0-9]+ ms for 300' "cwindow did not time its wait"
screen first 1
said '\[cwindow\] key g' "the g key did not reach cwindow"
said '\[cwindow\] waiting for a resize' "cwindow did not get past its refused resize"
said '\[cwindow\] asked for [0-9]+x[0-9]+' "the display did not ask cwindow to resize (Alt+F8)"
SIZE=$(grep -aoE '\[cwindow\] resized [0-9]+x[0-9]+' "$LOG" | tail -n 1 | sed 's/.* //')
[ -n "$SIZE" ] || fail "cwindow did not resize"
said "\\[display\\] window [0-9]+ resized to $SIZE" "the display did not take cwindow's new pixels ($SIZE)"
screen second 2 "$SIZE"
said '\[cwindow\] key q' "the q key did not reach cwindow"
said '\[cwindow\] closed' "cwindow did not close its window"
if grep -aq '\[cwindow\] FAILED' "$LOG"; then
    fail "$(grep -a '\[cwindow\] FAILED' "$LOG" | head -3 | tr '\n' ' ')"
fi
said '\[cwindow\] [0-9]+ checks, 0 failed' "cwindow did not finish its checks"
echo "cwindow-test: $(grep -a '\[cwindow\] [0-9]* checks' "$LOG" | tail -1 | sed 's/.*\[cwindow\] //')"
