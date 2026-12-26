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
# the screen is taken again (second, at the size cwindow says).
# Popups (k233-popup-1, K233): p opens a tool tip, a menu and its
# submenu (the screen taken: popups); k goes to the submenu; a click on
# the menu's item chooses it; m opens the menu again, Down and Enter
# choose with the keys; m again, and a click outside ends it; d opens a
# dialog and a menu of the dialog; q closes the window, and cwindow
# counts its checks.
#
# Checked: every check passed; the display was asked for the title cut
# before the character (31 bytes); all three screens; the display took
# the new size; the popups placed where they go, the keys at the top
# menu, a click on a menu reaching it, a click outside ending the chain and
# heard by nobody (the window kept the focus); the dialog centred on its
# parent; the dialog and its menu ended with the window.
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

rm -f "$DISK" "$LOG.1.ppm" "$LOG.1b.ppm" "$LOG.2.ppm" "$LOG.2b.ppm" "$LOG.3.ppm" "$LOG.3b.ppm"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/cwindow "$CWINDOW" > /dev/null || fail "cannot put cwindow on the disk"
# Its /bin signed, as a real disk's is (K106, k133-k106-1): the shell then
# checks each program against /bin/signed rather than nothing.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# The PS/2 mouse moves by steps, 120 at most, from where the pointer is
# - the middle of the 1024x768 screen at first; unaccelerated, they land
# to the pixel (gui-test.sh's `go`). Tokens left in MOVES.
X=512
Y=384
go() {
    MOVES=""
    dx=$(($1 - X))
    dy=$(($2 - Y))
    while [ $dx -ne 0 ] || [ $dy -ne 0 ]; do
        sx=$dx; [ $sx -gt 120 ] && sx=120; [ $sx -lt -120 ] && sx=-120
        sy=$dy; [ $sy -gt 120 ] && sy=120; [ $sy -lt -120 ] && sy=-120
        MOVES="$MOVES !mouse_move,$sx,$sy"
        dx=$((dx - sx))
        dy=$((dy - sy))
    done
    X=$1
    Y=$2
}
CLICK="!mouse_button,1 !mouse_button,0"

STEPS="see:[shell],ready $(keys 'display accel 0') ret ~ $(keys 'cwindow') ret see:[cwindow],waiting,for,g \
!screendump,$LOG.1.ppm !screendump,$LOG.1b.ppm \
$(keys 'g') see:[cwindow],waiting,for,a,resize alt-f8 left kp_enter next:resized,to \
see:[cwindow],waiting,for,p !screendump,$LOG.2.ppm !screendump,$LOG.2b.ppm \
$(keys 'p') see:[cwindow],popups,open !screendump,$LOG.3.ppm !screendump,$LOG.3b.ppm \
$(keys 'k') see:[cwindow],key,k,in,sub"
# The window's content is at (201, 173) (its frame at (200, 150)): the
# menu's item at (20, 20) of the menu, which is at (20, 30) of it.
go 241 223
STEPS="$STEPS $MOVES $CLICK see:[cwindow],chose,item,at see:[cwindow],popup,sub,done \
$(keys 'm') next:[cwindow],menu,placed down ret see:[cwindow],chose,item,1,with,the,keys \
$(keys 'm') next:[cwindow],menu,placed"
# Outside every popup, over the terminal: heard by nobody.
go 700 600
STEPS="$STEPS $MOVES $CLICK see:[cwindow],popup,menu,done \
$(keys 'd') see:[cwindow],dmenu,placed $(keys 'q') next:failed"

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
# Popups (k233-popup-1).
said '\[cwindow\] refused: its anchor is outside its window' "a popup's anchor outside its window was not refused for that"
said '\[display\] popup [0-9]+ \(tool tip\) of window [0-9]+ opened, 80x24 at \(501, 203\)' "the tool tip did not go below its anchor"
said '\[display\] popup [0-9]+ \(menu\) of window [0-9]+ opened, 120x80 at \(221, 203\)' "the menu did not go below its anchor"
said '\[display\] popup [0-9]+ \(menu\) of window [0-9]+ opened, 100x60 at \(341, 223\)' "the submenu did not go right of its item"
said '\[cwindow\] tip placed at 300,30' "the tool tip was not told where it went"
said '\[cwindow\] menu placed at 20,30' "the menu was not told where it went"
said '\[cwindow\] sub placed at 120,20' "the submenu was not told where it went"
screen popups 3
said '\[cwindow\] key k in sub' "a key did not go to the top menu"
said '\[cwindow\] chose item at 20,20 with the mouse' "a click on the menu's item did not reach the menu"
said '\[cwindow\] popup sub done 2' "the submenu did not end with its menu"
said '\[cwindow\] popup tip done 1' "a press did not end the tool tip"
said '\[cwindow\] chose item 1 with the keys' "Down and Enter did not reach the menu"
said '\[cwindow\] popup menu done 1' "a click outside did not end the menu"
said '\[display\] popup [0-9]+ ended \(a press outside\)' "the display did not say the click outside ended the menu"
said '\[cwindow\] key d in window' "the click outside moved the focus (d did not reach the window)"
CENTRES=$(grep -aoE 'is a dialog of window [0-9]+: centred at \([0-9]+, [0-9]+\), its parent.s centre \([0-9]+, [0-9]+\)' "$LOG" | head -n 1 | tr -dc '0-9 ,' | tr ',' ' ')
set -- $CENTRES
[ $# -eq 5 ] || fail "the display did not say where the dialog went"
[ "$2" = "$4" ] && [ "$3" = "$5" ] || fail "the dialog is not centred on its parent ($2, $3 against $4, $5)"
said '\[cwindow\] key q in dmenu' "the q key did not reach the dialog's menu"
said '\[cwindow\] closed' "cwindow did not close its window"
said '\[display\] window [0-9]+ ends with window [0-9]+, its parent' "the dialog did not end with its parent"
said '\[cwindow\] popup dmenu done 2' "the dialog's menu did not end with it"
said '\[cwindow\] dialog ended' "cwindow did not see its dialog end"
if grep -aq '\[cwindow\] FAILED' "$LOG"; then
    fail "$(grep -a '\[cwindow\] FAILED' "$LOG" | head -3 | tr '\n' ' ')"
fi
said '\[cwindow\] [0-9]+ checks, 0 failed' "cwindow did not finish its checks"
echo "cwindow-test: $(grep -a '\[cwindow\] [0-9]* checks' "$LOG" | tail -1 | sed 's/.*\[cwindow\] //')"
