#!/bin/sh
# clipboard-test.sh - copy and paste from C (clipboard-libc-1): libc's
# taaj/window.h, through clipcheck (libc/programs/clipcheck.c), over the
# display's clipboard (K120).
#
#   usage: clipboard-test.sh IMAGE DISK LOG CLIPCHECK
#
# Boots IMAGE with DISK (made here: bin/clipcheck) and types
# `clipcheck &` in the terminal: its window A opens with the focus.
# Ctrl+Shift+V with nothing copied, then n: no paste comes. Ctrl+Shift+X:
# A answers the cut with 0 bytes, and Ctrl+Shift+V pastes them back.
# Ctrl+Shift+C: A answers with 70000 bytes, cut to 65535 at a
# character's edge; Ctrl+Shift+V twice, read whole and then its first
# 10. Ctrl+Shift+C: A answers with "clipcheck says hi", and window B
# opens with the focus: Ctrl+Shift+V pastes exactly that into it. Both
# close; `echo ` and Ctrl+Shift+V in the terminal: the shell gets
# "echo clipcheck says hi" - from a C program to a Rust one.
#
# Checked: every check of clipcheck's passed; the display said each
# step (an empty clipboard, each copy's length, each paste); the shell's
# line.
set -u
IMAGE=$1
DISK=$2
LOG=$3
CLIPCHECK=$4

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
"$TFSTOOL" put "$DISK" bin/clipcheck "$CLIPCHECK" > /dev/null || fail "cannot put clipcheck on the disk"
# Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
# shell checks each program it starts there against /bin/signed,
# rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

STEPS="see:[shell],ready $(keys 'clipcheck') spc shift-7 ret see:[clipcheck],waiting,for,n \
ctrl-shift-v see:clipboard,is,empty $(keys 'n') see:[clipcheck],waiting,for,a,cut \
ctrl-shift-x see:[clipcheck],waiting,for,an,empty,paste see:copied,0,bytes \
ctrl-shift-v see:[clipcheck],waiting,for,a,large,copy \
ctrl-shift-c see:[clipcheck],waiting,for,a,large,paste see:copied,65535,bytes \
ctrl-shift-v see:[clipcheck],waiting,for,the,large,paste,again \
ctrl-shift-v see:[clipcheck],waiting,for,a,copy \
ctrl-shift-c see:[clipcheck],waiting,for,a,paste,into,B see:copied,17,bytes \
ctrl-shift-v see:[clipcheck],closed \
$(keys 'echo ') ctrl-shift-v ret ~"

echo "Booting to copy and paste from C (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

said '\[clipcheck\] A open' "clipcheck could not open its window"
said '\[display\] paste: the clipboard is empty' "the display did not find its clipboard empty"
said '\[clipcheck\] nothing pasted from an empty clipboard' "clipcheck did not get past the empty paste"
said '\[display\] cut: window [0-9]+ "clip A" asked' "the display did not ask clip A for its cut"
said '\[display\] copied 0 bytes from window [0-9]+ "clip A"' "the display did not take the empty selection"
said '\[clipcheck\] pasted 0 bytes' "clipcheck did not read the empty paste"
said '\[clipcheck\] offered 65535 bytes of 70000' "clipcheck did not cut its large offer to 65535"
said '\[display\] copied 65535 bytes from window [0-9]+ "clip A"' "the display did not take the large selection"
said '\[clipcheck\] pasted 65535 bytes' "clipcheck did not read the large paste whole"
said '\[clipcheck\] pasted again: 10 bytes' "clipcheck did not read the start of the large paste"
said '\[display\] copied 17 bytes from window [0-9]+ "clip A"' "the display did not take the text"
said '\[clipcheck\] B pasted "clipcheck says hi" \(17 bytes\)' "B did not get the text"
said '\[clipcheck\] closed' "clipcheck did not close its windows"
if grep -aq '\[clipcheck\] FAILED' "$LOG"; then
    fail "$(grep -a '\[clipcheck\] FAILED' "$LOG" | head -3 | tr '\n' ' ')"
fi
said '\[clipcheck\] [0-9]+ checks, 0 failed' "clipcheck did not finish its checks"
said '\[shell\] line: "echo clipcheck says hi"' "the terminal did not paste clipcheck's text to the shell"
echo "clipboard-test: $(grep -a '\[clipcheck\] [0-9]* checks' "$LOG" | tail -1 | sed 's/.*\[clipcheck\] //')"
