#!/bin/sh
# paged-hostile-test.sh - memory a pager of the client's own fills,
# handed to trusted services (paged-hang-fix-1). Anyone may make such an
# object; a service that touched a mapping of it, its pager never
# answering, would wait for ever. Each must refuse it and go on.
#
#   usage: paged-hostile-test.sh IMAGE DISK LOG PAGEDHOSTILE
#
# Boots IMAGE with DISK (made here: bin/pagedhostile) and types
# `pagedhostile &` in the terminal. pagedhostile (user/src/bin/
# pagedhostile.rs) checks taaj's copy helpers, then asks the file
# service READ_INTO and WRITE_FROM with paged objects, small and big,
# and the display for a window, a dialog and a tool tip of one; then, as the keys
# come: Alt+F8, Left, Enter (a resize, answered with paged memory, then
# plain pixels); the left button held in its window (a drag of paged
# memory, then of plain text), let go; Ctrl+Shift+C (a copy answered with
# paged memory); Ctrl+Shift+V (that paste into its own window: nothing).
# Its window closes, its pagers still open: `echo `, Ctrl+Shift+V (the
# same clipboard into the terminal: nothing) and `alive` - the shell
# gets "echo alive".
#
# Checked: every check of pagedhostile's passed; the file service said
# each refusal (WrongType, nothing mapped); the display refused the
# paged resize and took the plain one, refused the paged tool tip and the
# paged drag and took the plain drag, took the copy; the shell's line,
# so the terminal answered after its paste.
set -u
IMAGE=$1
DISK=$2
LOG=$3
PAGEDHOSTILE=$4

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

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/pagedhostile "$PAGEDHOSTILE" > /dev/null || fail "cannot put pagedhostile on the disk"
# Its /bin signed, as a real disk's is (K106): the shell checks each
# program it starts there against /bin/signed.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# The PS/2 mouse moves by steps, 120 at most, from the middle of the
# 1024x768 screen; unaccelerated, they land to the pixel (cwindow-test.sh's
# `go`). The first window's content is at (201, 173).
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
go 241 223

STEPS="see:[shell],ready $(keys 'display accel 0') ret ~ $(keys 'pagedhostile') spc shift-7 ret \
see~~:[pagedhostile],waiting,for,a,resize alt-f8 left kp_enter \
see:[pagedhostile],waiting,for,a,press $MOVES !mouse_button,1 \
see:[pagedhostile],waiting,for,a,copy !mouse_button,0 ctrl-shift-c \
see:[pagedhostile],waiting,for,a,paste ctrl-shift-v \
see:[pagedhostile],closed $(keys 'echo ') ctrl-shift-v $(keys 'alive') ret ~"

echo "Booting to hand the file service and the display paged memory nobody fills (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120

if grep -aq '\[pagedhostile\] FAILED' "$LOG"; then
    fail "$(grep -a '\[pagedhostile\] FAILED' "$LOG" | head -3 | tr '\n' ' ')"
fi
# The file service: each refusal said, nothing mapped or touched.
said '\[fs\] a READ_INTO.s [0-9]+ bytes could not be mapped: WrongType' "the file service did not refuse a big READ_INTO into paged memory"
said '\[fs\] a READ_INTO.s [0-9]+ bytes could not be copied: WrongType' "the file service did not refuse a small READ_INTO into paged memory"
said '\[fs\] a WRITE_FROM.s [0-9]+ bytes could not be mapped: WrongType' "the file service did not refuse a big WRITE_FROM from paged memory"
said '\[fs\] a WRITE_FROM.s [0-9]+ bytes could not be copied: WrongType' "the file service did not refuse a small WRITE_FROM from paged memory"
# The display.
said '\[display\] window [0-9]+: a tool tip refused - the window.s memory cannot be read' "the display did not refuse a tool tip of paged memory"
said '\[display\] window [0-9]+: its new pixels cannot be used' "the display did not refuse a resize answered with paged memory"
said '\[display\] window [0-9]+ resized to [0-9]+x[0-9]+' "the display did not take the plain pixels after it"
said '\[display\] window [0-9]+: a drag refused - its text cannot be read' "the display did not refuse a drag of paged memory"
said '\[display\] window [0-9]+ drags 15 bytes' "the display did not take the plain drag after it"
said '\[display\] copied 100 bytes from window [0-9]+ "pagedhostile"' "the display did not take the copy"
said '\[pagedhostile\] pasted 0 bytes of 100 from paged memory' "the paste into pagedhostile's window was not refused"
said '\[pagedhostile\] [0-9]+ checks, 0 failed' "pagedhostile did not finish its checks"
# The terminal, its paste of the same clipboard refused: still answering.
said '\[shell\] line: "echo alive"' "the terminal did not answer after a paste of paged memory"
echo "paged-hostile-test: $(grep -a '\[pagedhostile\] [0-9]* checks' "$LOG" | tail -1 | sed 's/.*\[pagedhostile\] //')"
