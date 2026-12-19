#!/bin/sh
# chooser-test.sh - the file chooser (K279, chooser-1): programs given
# only the file the user picked in the chooser's own window.
#
#   1. `paint` with no FILE (no files of its own): a stroke, Ctrl+S - the
#      chooser's window opens on its choice's channel (the display says
#      it is the chooser's), suggesting picture.png at the top; Enter
#      saves there.
#   2. `paint 641x400`: two strokes, Ctrl+S, Enter - picture.png is
#      there, so the chooser asks; `n` goes back, Escape cancels. Ctrl+S,
#      Enter, `y`: replaced by the 641x400 picture.
#   3. `paint 642x400`, Ctrl+O: typing "picture.png" selects it, Enter
#      opens it - the 641x400 picture comes back.
#   4. `choosecheck twice`: a second request while the first is open is
#      refused by the display; a suggested name with a path is never
#      sent; Escape in the chooser cancels the first.
#   5. `choosecheck abandon picture.png`: given the file, it writes
#      "partial" and ends without saying it is done, as a crashed program
#      would - the chooser removes picture.png.saving, and picture.png is
#      the picture saved in step 2.
#   6. `edit` with no FILE (chooser-edit-1, K279's rest: no files of its
#      own): "hello chooser" typed, Ctrl+S - the chooser suggests
#      untitled.txt; Enter saves it. " again" typed, Ctrl+O warns of the
#      unsaved change, Ctrl+O again asks the chooser; "untitled.txt",
#      Enter opens it - the saved text, without " again". Ctrl+Q.
#   6b. `choosecheck session` (chooser-session-2): it plays the log-in -
#      registers a session on the display's door (SESSION) with a chooser
#      channel it reads itself. SESSION through the session's door is
#      refused; a window opened through the session's door has its Ctrl+O
#      passed to the session's chooser - the machine's chooser gets no
#      choice 9; the hold closed, the open choice is answered Cancelled,
#      the chooser told ABANDONED, a new one refused. A second session's
#      chooser ending while it lives: its open choice Cancelled, the next
#      refused, never the machine's chooser (TheJat-WSL's point 3).
#
# Then the disk is read here: picture.png a PNG of 641x400 (its magic
# and IHDR), no picture.png.saving; untitled.txt is "hello chooser", no
# untitled.txt.saving.
#
# Each step waits on a line seen once only (qemu-boot.sh's see: looks in
# the whole log): the sizes tell the three paints apart, the chooser
# numbers its choices, and the paints close with 1, 2 and 0 strokes left
# to undo.
#
#   usage: chooser-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `paint` and `choosecheck` on it
# (make-test-disk's third argument).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# The pointer, as in paint-test.sh: PS/2 moves are relative, from the
# middle of the screen, at most 120 at a time.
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
stroke() { # stroke Y: dragged from x 450 to 580
    go 450 "$1"; steps="$steps $MOVES !mouse_button,1"
    go 580 "$1"; steps="$steps $MOVES !mouse_button,0"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
"$TFSTOOL" rm "$DISK" picture.png > /dev/null 2>&1
"$TFSTOOL" rm "$DISK" untitled.txt > /dev/null 2>&1
rm -f "$LOG.png"

# 1. A new picture, saved through the chooser.
steps="$(keys 'display accel 0') ret ~ $(keys 'paint &') ret see:[paint],picture.png:,640x400,(new)"
stroke 380
steps="$steps ctrl-s see:[chooser],choice,1,for,window ret see:[chooser],choice,1:,/picture.png,saved"
steps="$steps esc see:[paint],closed:,1,strokes"
# 2. Again: a replace asked - no, then cancelled; then yes.
steps="$steps $(keys 'paint 641x400 &') ret see:[paint],picture.png:,641x400,(new)"
stroke 380
stroke 420
steps="$steps ctrl-s see:[chooser],choice,2,for,window ret n esc see:[chooser],choice,2:,cancelled"
steps="$steps ctrl-s see:[chooser],choice,3,for,window ret y see:[chooser],choice,3:,/picture.png,saved"
steps="$steps esc see:[paint],closed:,2,strokes"
# 3. Opened through the chooser.
steps="$steps $(keys 'paint 642x400 &') ret see:[paint],picture.png:,642x400,(new)"
steps="$steps ctrl-o see:[chooser],choice,4,for,window $(keys 'picture.png') ret see:[paint],chose,picture.png"
steps="$steps esc see:[paint],closed:,0,strokes"
# 4. Two at once, and a path.
steps="$steps $(keys 'choosecheck twice &') ret see:[chooser],choice,5,for,window esc see:[choosecheck],first:"
# 5. A save given up by a program that ends.
steps="$steps $(keys 'choosecheck abandon picture.png &') ret see:[chooser],choice,6,for,window ret y see:[chooser],choice,6:,/picture.png,not,saved"
# 6. edit with no file: saved, and opened again, through the chooser.
steps="$steps $(keys 'edit &') ret see:[edit],window $(keys 'hello chooser') ctrl-s see:[chooser],choice,7,for,window ret see:[chooser],choice,7:,/untitled.txt,saved"
steps="$steps $(keys ' again') ctrl-o see:[edit],unsaved,changes:,ctrl+o ctrl-o see:[chooser],choice,8,for,window $(keys 'untitled.txt') ret see:[edit],opened,untitled.txt"
steps="$steps ctrl-q see:[edit],quit"
steps="$steps $(keys 'choosecheck session') ret see:[choosecheck],session:"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 to save and open files through the chooser (log: $LOG)..."
KEYS="$steps" DISK="$DISK" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
count() { # count PATTERN
    grep -aEc "$1" "$LOG.text"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[chooser\] ready' "the chooser service did not start"
logged '\[chooser\] choice 1 for window [0-9]+: save "Save the picture", starting in /$' "the chooser did not start a save at the top"
[ "$(count '\[display\] window [0-9]+ is the file chooser.s, for window [0-9]+')" -eq 8 ] \
    || fail "the display did not know the chooser's window each time (8 windows: choices 1 to 6, and edit's two)"
logged '\[chooser\] choice 1: /picture\.png saved' "the first save was not put in place"
logged '\[paint\] saved picture\.png: [0-9]+ bytes' "paint did not write the file the chooser gave"
logged '\[chooser\] choice 2: asks to replace /picture\.png' "the chooser did not ask before replacing picture.png"
logged '\[chooser\] choice 3: asks to replace /picture\.png' "the chooser did not ask the second time"
logged '\[chooser\] choice 2: cancelled' "n, then Escape, did not cancel the replace"
logged '\[paint\] the chooser: cancelled' "paint was not told the save was cancelled"
logged '\[chooser\] choice 3: /picture\.png saved' "the replace was not put in place"
logged '\[chooser\] choice 4 for window [0-9]+: open "Open a picture"' "Ctrl+O did not ask the chooser to open"
logged '\[paint\] chose picture\.png: 641x400' "paint did not open the saved picture through the chooser"
logged '\[display\] window [0-9]+ asks for a file: refused, it has one open already' "the display did not refuse a second request"
logged '\[choosecheck\] a path is not sent' "a suggested name with a path was sent"
logged '\[choosecheck\] second: refused' "choosecheck was not told its second request was refused"
logged '\[choosecheck\] first: cancelled' "choosecheck was not told the first was cancelled"
logged '\[choosecheck\] given a file, wrote to it \(true\)' "choosecheck was not given a file to write"
logged '\[display\] window [0-9]+: its file choice given up' "the display did not give up the ended program's save"
logged '\[chooser\] choice 6: /picture\.png not saved: /picture\.png\.saving removed' "the chooser did not remove the given-up save"

logged '\[edit\] a new text, no file: files through the chooser only' "edit with no FILE did not start without files (chooser-edit-1)"
logged '\[chooser\] choice 7 for window [0-9]+: save "Save the text"' "edit's Ctrl+S did not ask the chooser to save"
logged '\[chooser\] choice 7: /untitled\.txt saved' "edit's save was not put in place"
logged '\[edit\] saved untitled\.txt through the chooser: 13 bytes, 1 lines' "edit did not write the file the chooser gave"
logged '\[chooser\] choice 8 for window [0-9]+: open "Open a text"' "edit's second Ctrl+O did not ask the chooser to open"
logged '\[edit\] opened untitled\.txt through the chooser: 1 lines, 13 bytes' "edit did not open its saved text through the chooser"

# 6b. A session's own door and chooser (chooser-session-2).
logged '\[choosecheck\] session: done' "the session check did not finish (see its last [choosecheck] line)"
logged '\[display\] session 1 registered' "the display did not register the session"
logged '\[choosecheck\] a session through a session.s door: refused \(1\)' "SESSION through a session's door was not refused"
logged '\[display\] a session refused: it was not asked on the machine.s door' "the display did not say why it refused"
logged '\[display\] window [0-9]+ asks for a file to open: passed to the file chooser of session 1' "the session's window's choice was not routed to its session"
logged '\[choosecheck\] the session.s chooser was given window [0-9]+.s choice' "the session's chooser did not get the choice"
count '\[chooser\] choice 9 ' | grep -q '^0$' || fail "the machine's chooser got a session's choice"
logged '\[display\] session 1 ended' "the hold closed did not end the session"
logged '\[display\] window [0-9]+: its session ended: the choice cancelled' "the display did not cancel the ended session's choice"
logged '\[choosecheck\] its session ended: the open choice cancelled' "the window was not told Cancelled at its session's end"
logged '\[choosecheck\] the session.s chooser was told: abandoned' "the session's chooser was not told the choice was abandoned"
logged '\[display\] window [0-9]+ asks for a file: refused, its session ended' "a choice after the session's end was not refused"
logged '\[choosecheck\] after its session ended: refused' "the window was not told its choice was refused"
logged '\[display\] session 2: its file chooser ended' "the display did not see the second session's chooser end"
logged '\[choosecheck\] its chooser ended: the open choice cancelled' "the open choice was not cancelled when its chooser ended"
logged '\[display\] window [0-9]+ asks for a file: refused, its session.s file chooser ended' "a choice after the chooser's end was not refused"
logged '\[choosecheck\] its chooser ended: the next refused' "the window was not told its choice was refused"

"$TFSTOOL" get "$DISK" untitled.txt > "$LOG.txt" 2>/dev/null || fail "untitled.txt is not on the disk"
[ "$(cat "$LOG.txt")" = "hello chooser" ] || fail "untitled.txt is not the text edit saved (see $LOG.txt)"
"$TFSTOOL" get "$DISK" untitled.txt.saving > /dev/null 2>&1 && fail "untitled.txt.saving was left on the disk"
"$TFSTOOL" get "$DISK" picture.png > "$LOG.png" 2>/dev/null || fail "picture.png is not on the disk"
"$TFSTOOL" get "$DISK" picture.png.saving > /dev/null 2>&1 && fail "picture.png.saving was left on the disk"
python3 -I - "$LOG.png" <<'PY' || fail "picture.png is not the saved picture (see $LOG.png)"
import struct, sys
b = open(sys.argv[1], "rb").read()
assert b[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG (the given-up save's 'partial'?)"
n, kind = struct.unpack(">I4s", b[8:16])
assert kind == b"IHDR", kind
w, h = struct.unpack(">II", b[16:24])
assert (w, h) == (641, 400), (w, h)
PY

# 7. A user at the keyboard (chooser-session-1, K108): the log-in's
# session file says bob's session, so every choice goes through bob's
# view - his home, the system read-only, no other home - and starts in
# /home/bob (K279). A second boot of the same disk, with ann's home and
# a file of hers there. In edit, Ctrl+O: up to /home, "ann" typed,
# Enter, "secret.txt" typed, Enter - through the whole disk that opened
# ann's file (the control); through bob's view there is no ann to go
# into, and Escape cancels. Then Ctrl+O again: mine.txt, his own, opens.
for dir in home home/ann home/bob var; do "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null 2>&1; done
printf "ann's secret\n" > "$LOG.secret"
printf "bob's own\n" > "$LOG.mine"
printf "user home/bob\n" > "$LOG.session"
"$TFSTOOL" put "$DISK" home/ann/secret.txt "$LOG.secret" > /dev/null || fail "cannot put ann's file"
"$TFSTOOL" put "$DISK" home/bob/mine.txt "$LOG.mine" > /dev/null || fail "cannot put bob's file"
"$TFSTOOL" put "$DISK" var/session "$LOG.session" > /dev/null || fail "cannot put the session file"
steps="$(keys 'edit &') ret see:[edit],window ctrl-o see:[chooser],choice,1,for,window"
steps="$steps backspace ~ $(keys 'ann') ret ~ $(keys 'secret.txt') ret ~ esc ~"
steps="$steps ctrl-o see:[chooser],choice,2,for,window $(keys 'mine.txt') ret see:[edit],opened,mine.txt"
steps="$steps ctrl-q see:[edit],quit $(keys 'echo == end ==') ret ~"
echo "Booting again with bob at the keyboard: choices through his view only (log: $LOG.user)..."
KEYS="$steps" DISK="$DISK" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.user" 120
tr -d '\r' < "$LOG.user" > "$LOG.user.text"
grep -aq '^== end ==$' "$LOG.user.text" || fail "the second boot's steps did not all run ($LOG.user)"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.user.text" && fail "the kernel stopped ($LOG.user)"
grep -aEq '\[chooser\] choice 1 for window [0-9]+: open "Open a text", starting in /home/bob$' "$LOG.user.text" \
    || fail "bob's choice did not start in his home (K279)"
grep -aE '\[(chooser|edit)\].*(secret\.txt|/home/ann)' "$LOG.user.text" && fail "bob reached ann's file through the chooser"
grep -aEq '\[chooser\] choice 1: cancelled' "$LOG.user.text" || fail "the first choice was not cancelled by Escape"
grep -aEq '\[chooser\] choice 2 for window [0-9]+: open "Open a text", starting in /home/bob$' "$LOG.user.text" \
    || fail "bob's second choice did not start in his home"
grep -aEq '\[edit\] opened mine\.txt through the chooser: [0-9]+ lines, 10 bytes' "$LOG.user.text" || fail "bob's own file did not open through his view"
"$TFSTOOL" rm "$DISK" var/session > /dev/null 2>&1

echo "chooser: saved, replaced when asked, opened, a second request refused, a given-up save removed; edit saved and opened a text through it; with a user at the keyboard, choices through their view only, from their home"
