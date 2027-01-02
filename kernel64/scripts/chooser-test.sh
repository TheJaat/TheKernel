#!/bin/sh
# chooser-test.sh - the file chooser (K279, chooser-1): programs given
# only the file the user picked in the chooser's own window.
#
#   1. `paint` with no FILE (no files of its own): a stroke, Ctrl+S - the
#      chooser's window opens on its choice's channel (the display says
#      it is the chooser's), suggesting picture.png at the top. Four
#      Backspaces make the name "picture"; Enter saves it as picture.png
#      (K279's extension rules, small-power-1: paint takes PNG files
#      only, and a name without .png gets it).
#   2. `paint 641x400`: two strokes, Ctrl+S, Enter - picture.png is
#      there, so the chooser asks; `n` goes back, Escape cancels. Ctrl+S,
#      Enter, `y`: replaced by the 641x400 picture.
#   3. `paint 642x400`, Ctrl+O: typing "picture.png" selects it, Enter
#      opens it - the 641x400 picture comes back.
#   4. `choosecheck twice`: a second request while the first is open is
#      refused by the display; a suggested name with a path is never
#      sent; Escape in the chooser cancels the first.
#   5. `choosecheck abandon picture.png`: given the file, it writes
#      "partial", finds a READ and a MAP on its channel refused (a save's
#      file is written only, k275-chooser-1), and ends without saying it
#      is done, as a crashed program
#      would - the chooser removes picture.png.saving, and picture.png is
#      the picture saved in step 2.
#   6. `edit` with no FILE (chooser-edit-1, K279's rest: no files of its
#      own): "hello chooser" typed, Ctrl+S - the chooser suggests
#      untitled.txt; Enter saves it. " again" typed, Ctrl+O warns of the
#      unsaved change, Ctrl+O again asks the chooser; "untitled.txt",
#      Enter opens it - the saved text, without " again". Ctrl+Q.
#   6a. From C (k275-chooser-1), each given windows and no files:
#      `cchoose` through libc's taaj/window.h - a save of fromc.txt
#      (Enter), an open of it ("fromc.txt", Enter: what it wrote read
#      back), an open cancelled (Escape), and a save picked (Enter, `y`
#      to replace) then said kept before its file was taken - given up
#      for it (fromc.txt left as saved first). Then `notes` through libtaajui:
#      Ctrl+E saves its first note, "Welcome", as Welcome.txt (Enter),
#      Ctrl+O opens fromc.txt as a new note.
#   6b. `choosecheck session` (chooser-session-2): it plays the log-in -
#      registers a session on the display's session door
#      (`windows.sessions`, k279-door-1: SESSION on `windows` is refused)
#      with a chooser channel it reads itself. SESSION through the
#      session's door is refused; a window opened through the session's door has its Ctrl+O
#      passed to the session's chooser - the machine's chooser gets no
#      choice 9; the hold closed, the open choice is answered Cancelled,
#      the chooser told ABANDONED, a new one refused. A second session's
#      chooser ending while it lives: its open choice Cancelled, the next
#      refused, never the machine's chooser (TheJat-WSL's point 3).
#      Then that chooser started again as the log-in does after a crash
#      (k279-restart-1): SESSION_CHOOSER on the hold is taken for session
#      2, and the window's next Ctrl+O reaches the new chooser.
#   Then ann (the first user: an administrator) and bob are made, for
#   the second boot's log-ins.
#
# Then the disk is read here: picture.png a PNG of 641x400 (its magic
# and IHDR), no picture.png.saving; untitled.txt is "hello chooser", no
# untitled.txt.saving; fromc.txt is what cchoose wrote first, no
# fromc.txt.saving; Welcome.txt is notes' first note.
#
# Each step waits on a line seen once only (qemu-boot.sh's see: looks in
# the whole log): the sizes tell the three paints apart, the chooser
# numbers its choices, and the paints close with 1, 2 and 0 strokes left
# to undo.
#
#   usage: chooser-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `paint` and `choosecheck` on it
# (make-test-disk's third argument), and `cchoose` and `notes`.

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
"$TFSTOOL" rm "$DISK" fromc.txt > /dev/null 2>&1
"$TFSTOOL" rm "$DISK" Welcome.txt > /dev/null 2>&1
rm -f "$LOG.png"

# 1. A new picture, saved through the chooser.
steps="$(keys 'display accel 0') ret ~ $(keys 'paint &') ret see:[paint],picture.png:,640x400,(new)"
stroke 380
steps="$steps ctrl-s see:[chooser],choice,1,for,window backspace backspace backspace backspace ret see:[chooser],choice,1:,/picture.png,saved"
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
# 6a. From C: cchoose (libc), then notes (libtaajui).
steps="$steps $(keys 'cchoose &') ret see:[chooser],choice,9,for,window ret see:[cchoose],saved,fromc.txt"
steps="$steps see:[chooser],choice,10,for,window $(keys 'fromc.txt') ret see:[cchoose],opened,fro"
steps="$steps see:[chooser],choice,11,for,window esc see:[cchoose],cancelled:,no,file"
steps="$steps see:[chooser],choice,12,for,window ret y see:[cchoose],gave,up"
steps="$steps $(keys 'notes &') ret see:[notes],window,open ctrl-e see:[chooser],choice,13,for,window ret see:[notes],saved,note,1,as,Welcome.txt"
steps="$steps ctrl-o see:[chooser],choice,14,for,window $(keys 'fromc.txt') ret see:[notes],opened,fromc.txt esc see:[notes],closed"
steps="$steps $(keys 'choosecheck session') ret see:[choosecheck],session:"
# The users for the second boot (as users-test.sh makes them): typed
# where nothing is shown, each password when it is asked for.
ANN=sesame-ann-7
BOB=sesame-bob-4
pw() { echo "next~~:$1 $(keys "$2") ret"; }
steps="$steps $(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~"
steps="$steps $(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~"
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
logged '\[chooser\] choice 1 for window [0-9]+: save "Save the picture", kinds png, starting in /$' "the chooser did not start a save of PNG files at the top"
logged '\[display\] window [0-9]+ asks for a file to save \(kinds png\): passed to the file chooser$' "the display did not pass paint's kinds on (K279's extension rules)"
[ "$(count '\[display\] window [0-9]+ is the file chooser.s, for window [0-9]+')" -eq 14 ] \
    || fail "the display did not know the chooser's window each time (14 windows: choices 1 to 6, edit's two, cchoose's four, notes' two)"
logged '\[chooser\] choice 1: /picture\.png saved' "the first save was not put in place"
logged '\[paint\] saved picture\.png: [0-9]+ bytes' "paint did not write the file the chooser gave"
logged '\[chooser\] choice 2: asks to replace /picture\.png' "the chooser did not ask before replacing picture.png"
logged '\[chooser\] choice 3: asks to replace /picture\.png' "the chooser did not ask the second time"
logged '\[chooser\] choice 2: cancelled' "n, then Escape, did not cancel the replace"
logged '\[paint\] the chooser: cancelled' "paint was not told the save was cancelled"
logged '\[chooser\] choice 3: /picture\.png saved' "the replace was not put in place"
logged '\[chooser\] choice 4 for window [0-9]+: open "Open a picture", kinds png,' "Ctrl+O did not ask the chooser to open a PNG file"
logged '\[paint\] chose picture\.png: 641x400' "paint did not open the saved picture through the chooser"
logged '\[display\] window [0-9]+ asks for a file: refused, it has one open already' "the display did not refuse a second request"
logged '\[choosecheck\] a path is not sent' "a suggested name with a path was sent"
logged '\[choosecheck\] second: refused' "choosecheck was not told its second request was refused"
logged '\[choosecheck\] first: cancelled' "choosecheck was not told the first was cancelled"
logged '\[choosecheck\] given a file, wrote to it \(true\)' "choosecheck was not given a file to write"
logged '\[choosecheck\] the save.s file read through its channel: refused \(true\), mapped: refused \(true\)' "a save's file was read or mapped through its channel (k275-chooser-1: written only)"
logged '\[display\] window [0-9]+: its file choice given up' "the display did not give up the ended program's save"
logged '\[chooser\] choice 6: /picture\.png not saved: /picture\.png\.saving removed' "the chooser did not remove the given-up save"

logged '\[edit\] a new text, no file: files through the chooser only' "edit with no FILE did not start without files (chooser-edit-1)"
logged '\[chooser\] choice 7 for window [0-9]+: save "Save the text"' "edit's Ctrl+S did not ask the chooser to save"
logged '\[chooser\] choice 7: /untitled\.txt saved' "edit's save was not put in place"
logged '\[edit\] saved untitled\.txt through the chooser: 13 bytes, 1 lines' "edit did not write the file the chooser gave"
logged '\[chooser\] choice 8 for window [0-9]+: open "Open a text"' "edit's second Ctrl+O did not ask the chooser to open"
logged '\[edit\] opened untitled\.txt through the chooser: 1 lines, 13 bytes' "edit did not open its saved text through the chooser"

# 6a. From C (k275-chooser-1).
grep -a '\[cchoose\] FAILED' "$LOG.text" && fail "cchoose: a check failed (above)"
logged '\[cchoose\] a path is not sent' "cchoose's checks before asking did not run"
logged '\[chooser\] choice 9 for window [0-9]+: save "Save from C - a title longer than the chooser.s ", starting' "cchoose's save did not reach the chooser, its title cut to 48 bytes"
logged '\[chooser\] choice 9: /fromc\.txt saved' "cchoose's save was not put in place"
logged '\[cchoose\] saved fromc\.txt: 13 bytes' "cchoose did not write the file the chooser gave"
logged '\[chooser\] choice 10 for window [0-9]+: open "Open from C"' "cchoose's open did not reach the chooser"
logged '\[cchoose\] opened fro\.\.\.: 13 bytes, as saved' "cchoose did not read back what it saved"
logged '\[chooser\] choice 11: cancelled' "Escape did not cancel cchoose's third choice"
logged '\[cchoose\] cancelled: no file' "cchoose was not told its choice was cancelled"
logged '\[chooser\] choice 12: /fromc\.txt not saved: /fromc\.txt\.saving removed' "cchoose's save given up was not removed"
logged '\[cchoose\] [0-9]+ checks, all passed' "cchoose did not finish its checks"
logged '\[notes\] libtaajui 1\.4' "notes did not start on libtaajui 1.4 (widgets-1)"
logged '\[notes\] asked where to save note 1, as Welcome\.txt' "notes' Ctrl+E did not ask the chooser"
logged '\[chooser\] choice 13 for window [0-9]+: save "Save the note"' "notes' save did not reach the chooser"
logged '\[chooser\] choice 13: /Welcome\.txt saved' "notes' save was not put in place"
logged '\[notes\] saved note 1 as Welcome\.txt: 36 bytes' "notes did not write its note to the file the chooser gave"
logged '\[chooser\] choice 14 for window [0-9]+: open "Open a file as a note"' "notes' Ctrl+O did not ask the chooser"
logged '\[notes\] opened fromc\.txt: 13 bytes as note 3' "notes did not open cchoose's file as a note"
logged '\[notes\] closed \(ok\)' "notes did not end cleanly"
grep -a '\[notes\].*FAILED' "$LOG.text" && fail "notes failed (above)"

# 6b. A session's own door and chooser (chooser-session-2).
logged '\[choosecheck\] session: done' "the session check did not finish (see its last [choosecheck] line)"
logged '\[choosecheck\] a session through the machine.s windows: refused \(5\)' "SESSION on the machine's windows was not refused (k279-door-1)"
logged '\[display\] a session refused: it was not asked on the display.s session door' "the display did not say why it refused SESSION on windows"
logged '\[display\] session 1 registered' "the display did not register the session"
logged '\[choosecheck\] a session through a session.s door: refused \(1\)' "SESSION through a session's door was not refused"
logged '\[display\] a session refused: it came through a session.s door' "the display did not say why it refused"
logged '\[display\] window [0-9]+ asks for a file to open: passed to the file chooser of session 1' "the session's window's choice was not routed to its session"
logged '\[choosecheck\] the session.s chooser was given window [0-9]+.s choice' "the session's chooser did not get the choice"
count '\[chooser\] choice 15 ' | grep -q '^0$' || fail "the machine's chooser got a session's choice"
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
logged '\[display\] session 2: its file chooser started again: its windows choose through it' "the display did not take the session's chooser started again"
logged '\[choosecheck\] its chooser started again: taken for session 2' "the log-in's new chooser was not answered with its session"
logged '\[display\] window [0-9]+ asks for a file to open: passed to the file chooser of session 2' "a choice after the chooser was started again was not routed to it"
logged '\[choosecheck\] the new chooser was given window [0-9]+.s choice' "the new chooser did not get the window's choice"
logged '^useradd: ann is user 1000, an administrator' "ann was not made (an administrator) for the second boot"
logged '^useradd: bob is user 1001' "bob was not made for the second boot"

"$TFSTOOL" get "$DISK" untitled.txt > "$LOG.txt" 2>/dev/null || fail "untitled.txt is not on the disk"
[ "$(cat "$LOG.txt")" = "hello chooser" ] || fail "untitled.txt is not the text edit saved (see $LOG.txt)"
"$TFSTOOL" get "$DISK" untitled.txt.saving > /dev/null 2>&1 && fail "untitled.txt.saving was left on the disk"
"$TFSTOOL" get "$DISK" fromc.txt > "$LOG.fromc" 2>/dev/null || fail "fromc.txt is not on the disk"
[ "$(cat "$LOG.fromc")" = "written by C" ] || fail "fromc.txt is not what cchoose saved first (see $LOG.fromc)"
"$TFSTOOL" get "$DISK" fromc.txt.saving > /dev/null 2>&1 && fail "fromc.txt.saving was left on the disk"
"$TFSTOOL" get "$DISK" Welcome.txt > "$LOG.welcome" 2>/dev/null || fail "Welcome.txt is not on the disk"
printf 'Notes, in C on libtaajui.\nType here.' | cmp -s - "$LOG.welcome" || fail "Welcome.txt is not notes' first note (see $LOG.welcome)"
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

# 7. Users' sessions, each with its own chooser (chooser-session-2, the
# third boot its journal proposed; it replaces chooser-session-1's second
# boot, which played a user by writing /var/session). A second boot of
# the same disk, now with users: ann's home has a file of hers.
#   - bob logs in, and Super+L locks the screen (K125, k125-lock-1): its
#     password is his own now, checked by the log-in - a wrong one is
#     refused (it said so, after its Argon2id), and after the wait it
#     earned, his password opens it.
#   - then his shell's `fs stall 1 packages`, `fs stall 1 dev`
#     and `fs stall 1 tmp` are refused - no session stops or holds a
#     service all wait on (k275-chooser-1, the last check): none of the
#     three says it was asked to stall.
#   - bob starts `edit` from his shell - through init
#     (TheJat-WSL's point 1): its window comes through his session's
#     door, and its Ctrl+O goes to his session's chooser, never the
#     machine's. Up to the top, "ann", Enter, "secret.txt", Enter: his
#     view has no other home, so nothing of ann's is reached (through
#     the whole disk it would be); Escape cancels. Ctrl+O again:
#     mine.txt, his own, opens. Both start in /home/bob: the log-in
#     names his home to his chooser.
#   - Ctrl+O a third time, and with that choice open, Alt+Tab to the
#     terminal and `exit`: his session ends - the open choice is
#     answered Cancelled, his chooser told ABANDONED, and it exits.
#   - ann (an administrator) logs in. bob's `edit` is still open: Alt+Tab
#     to it, Ctrl+O - refused, its session ended; never ann's whole disk
#     (bob's session's chooser is gone, and the machine's is not asked).
#   - ann's own session (k279-chooser-1): since then an administrator's
#     session has its own door and chooser too - the whole disk, from her
#     home - registered as the display's session 2. In her terminal she
#     makes two links in her home: `to-docs` to /docs, `dead` to nothing.
#     Her own `edit`'s Ctrl+O goes to her session's chooser, starting in
#     /home/ann. `dead`, Enter: it cannot be opened, said in the window,
#     and the choice goes on (before, the choice ended Failed); Up to
#     `to-docs` - a link to a folder, shown as one - Enter walks into it,
#     and `readme`, Enter, opens /docs/readme through the link. Ctrl+Q.
#   - Then `paint` in her session: Ctrl+S, and the same chooser starts in
#     the folder last used, /home/ann/to-docs; Enter saves picture.png
#     there - through the link, so it lands as /docs/picture.png, read
#     off the disk below (an open in one program, a save in another).
for dir in home/ann home/bob; do "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null 2>&1; done
printf "ann's secret\n" > "$LOG.secret"
printf "bob's own\n" > "$LOG.mine"
"$TFSTOOL" put "$DISK" home/ann/secret.txt "$LOG.secret" > /dev/null || fail "cannot put ann's file"
"$TFSTOOL" put "$DISK" home/bob/mine.txt "$LOG.mine" > /dev/null || fail "cannot put bob's file"
ASK='next~~:[login],ready'
steps="$ASK $(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal"
# keyd-lock-1: bob keeps a key, and a wait for one he has not made runs
# in the background when the lock comes - it is answered "locked". After
# his password, his ring is unlocked again: the key is still there.
steps="$steps $(keys 'keyring make seal lockkey') ret see:made,lockkey $(keys 'keyring wait notyet &') ret ~"
steps="$steps meta_l-l next:screen,is,locked next~~:wait:,the,keyring,is,locked $(keys 'not-his') ctrl-j next~~:password:,wrong next~~:wait,after,a,wrong,one,is,over $(keys "$BOB") ctrl-j next~~:unlocked"
steps="$steps next~~:key,ring,unlocked,again $(keys 'keyring wait lockkey') ret see:wait:,unlocked"
for service in packages dev tmp; do
    steps="$steps $(keys "fs stall 1 $service") ret next:[shell],ran,\"fs,stall,1,$service\""
done
steps="$steps $(keys 'edit &') ret see:[edit],window ctrl-o see:[chooser],choice,1,for,window"
steps="$steps backspace ~ $(keys 'ann') ret ~ $(keys 'secret.txt') ret ~ esc see:[chooser],choice,1:,cancelled"
steps="$steps ctrl-o see:[chooser],choice,2,for,window $(keys 'mine.txt') ret see:[edit],opened,mine.txt"
steps="$steps ctrl-o see:[chooser],choice,3,for,window alt-tab next:focus:,window,1, $(keys 'exit') ret"
steps="$steps see:[display],session,1,ended $ASK"
steps="$steps $(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal"
steps="$steps alt-tab next:focus:,window ctrl-o next:[edit],the,chooser:,refused"
steps="$steps alt-tab next:focus:,window,1, $(keys 'ln -s /docs to-docs') ret ~ $(keys 'ln -s /nothing dead') ret ~"
steps="$steps $(keys 'edit &') ret next:[edit],window ctrl-o next:[chooser],choice,1,for,window"
steps="$steps $(keys 'dead') ret next:[chooser],choice,1:,could,not,open up ret next:[chooser],choice,1:,in,/home/ann/to-docs"
steps="$steps $(keys 'readme') ret next:[edit],opened,readme ctrl-q next:[edit],quit"
steps="$steps $(keys 'paint &') ret next:[paint],picture.png: ctrl-s next:[chooser],choice,2,for,window ret next:[chooser],choice,2:"
steps="$steps esc next:[paint],closed: $(keys 'echo == end ==') ret ~"
"$TFSTOOL" rm "$DISK" docs/picture.png > /dev/null 2>&1
echo "Booting again with users: bob's choices through his own session's chooser only (log: $LOG.user)..."
KEYS="$steps" DISK="$DISK" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.user" 150
tr -d '\r' < "$LOG.user" > "$LOG.user.text"
user_logged() { # user_logged PATTERN WHY
    grep -aEq "$1" "$LOG.user.text" || fail "$2 ($LOG.user)"
}
grep -aq '^== end ==$' "$LOG.user.text" || fail "the second boot's steps did not all run ($LOG.user)"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.user.text" && fail "the kernel stopped ($LOG.user)"
user_logged '^\[login\] user 1001 logged in$' "bob did not log in"
# k125-lock-1: the lock's password is bob's, checked by the log-in.
user_logged "^\[login\] user 1001's session: the screen lock opens with their password$" "the log-in did not give the display the lock's check"
user_logged "\[display\] the lock now opens with the password of the session's user, checked by the log-in" "the display did not take the log-in's check"
user_logged '\[display\] Super\+L: lock' "Super+L did not lock bob's screen"
user_logged '^\[login\] the screen lock.s password: wrong$' "a wrong password at the lock was not refused by the log-in"
user_logged '^\[login\] the screen lock.s password: right$' "bob's password did not open the lock"
user_logged '\[display\] the system.s screen: unlocked' "the display did not unlock on the log-in's word"
grep -aEq '(not-his|sesame-bob)' "$LOG.user.text" && fail "a password typed at the lock was logged ($LOG.user)"
# keyd-lock-1: bob's key ring locked with his screen, and opened again by
# his password alone - the wrong one never reached keyd.
user_logged "\[display\] the log-in told the screen is locked: it locks the session's key ring" "the display did not tell the log-in the screen locked"
user_logged "^\[login\] user 1001's key ring locked: the screen is locked$" "the log-in did not lock bob's key ring with the screen"
user_logged "^\[keyd\] user 1001's ring locked, their session kept: [0-9]+ channels to its keys closed, 1 waits answered locked; a hibernation public key kept$" "keyd did not lock bob's ring, left his wait hanging, or kept no hibernation public key (review point 5, k180-hib-1)"
user_logged '^keyring: wait: the keyring is locked: the screen is locked$' "bob's waiting program was not told 'locked'"
grep -aEq "\[keyd\] user 1001's session: a wrong password" "$LOG.user.text" && fail "a wrong password at the lock reached keyd ($LOG.user)"
user_logged "^\[login\] user 1001's key ring unlocked again: the screen lock opened with their password$" "bob's password did not unlock his key ring again"
[ "$(grep -aEc "^\[keyd\] user 1001's session: their ring (made|unlocked)$" "$LOG.user.text")" -eq 2 ] || fail "keyd did not unlock bob's ring at his log-in and again at the lock ($LOG.user)"
user_logged '^keyring: wait: unlocked$' "bob's kept key was not there after the unlock"
sed -n "/user 1001's key ring locked: the screen/,/user 1001's key ring unlocked again/p" "$LOG.user.text" | grep -aEq "the screen lock.s password: right" \
    || fail "the ring was not unlocked after the right password ($LOG.user)"
user_logged "\[display\] the log-in's checker closed: its session ended" "the display was not told bob's session ended (k125-lock-1)"
user_logged "^\[login\] user 1001's session is the display's session 1, with its own file chooser$" "bob's session was not registered with the display"
user_logged '\[display\] session 1 registered' "the display did not register bob's session"
user_logged '\[chooser\] ready \(for a session, through its files only\)' "bob's session's chooser did not start"
for service in packages dev tmp; do
    user_logged "^\[shell\] ran \"fs stall 1 $service\"\$" "bob's shell did not run fs stall 1 $service"
done
# (From bob's log-in on: the kernel's selftest stalls its own fs before.)
sed -n '/^\[login\] user 1001 logged in$/,$p' "$LOG.user.text" | grep -aE '\[[a-z]+\] asked to stall' \
    && fail "a user's session stalled a service it was given ($LOG.user)"
# TheJat-WSL's point 1: a program bob started through init opened its
# window through his session's door, and its choice went to his chooser.
user_logged '\[display\] window [0-9]+ asks for a file to open: passed to the file chooser of session 1$' "edit's Ctrl+O did not go to bob's session's chooser"
# Until ann logs in: her own choice, after, is the machine's chooser's.
sed '/^\[login\] user 1000 logged in/q' "$LOG.user.text" > "$LOG.user.bob"
grep -aEq '\[display\] window [0-9]+ asks for a file to open( \(kinds [a-z0-9,]+\))?: passed to the file chooser$' "$LOG.user.bob" && fail "a choice in bob's session went to the machine's chooser ($LOG.user)"
user_logged '\[chooser\] choice 1 for window [0-9]+: open "Open a text", starting in /home/bob$' "bob's choice did not start in his home"
user_logged '\[chooser\] choice 2 for window [0-9]+: open "Open a text", starting in /home/bob$' "bob's second choice did not start in his home"
grep -aE '\[(chooser|edit)\].*(secret\.txt|/home/ann)' "$LOG.user.bob" && fail "bob reached ann's file through the chooser ($LOG.user)"
user_logged '\[chooser\] choice 1: cancelled' "the first choice was not cancelled by Escape"
user_logged '\[edit\] opened mine\.txt through the chooser: [0-9]+ lines, 10 bytes' "bob's own file did not open through his view"
user_logged '\[chooser\] choice 3 for window [0-9]+: open' "the third choice was not passed to bob's chooser"
# His session ended with that choice open.
user_logged "^\[login\] user 1001's session ended" "bob's session did not end"
user_logged '\[display\] window [0-9]+: its session ended: the choice cancelled' "the open choice was not cancelled at the session's end"
user_logged '\[edit\] the chooser: cancelled' "edit was not told its open choice was cancelled"
user_logged '\[chooser\] its requests ended: done' "bob's chooser did not end with his session"
# ann's session: bob's edit's Ctrl+O refused, never her whole disk.
user_logged '^\[login\] user 1000 logged in' "ann did not log in"
user_logged '\[display\] window [0-9]+ asks for a file: refused, its session ended' "bob's edit's choice after his session's end was not refused"
user_logged '\[edit\] the chooser: refused' "edit was not told its choice was refused"
# ann's own session (k279-chooser-1): its own door and chooser, the
# whole disk, from her home - never the machine's chooser.
user_logged "^\[login\] user 1000's session is the display's session 2, with its own file chooser$" "ann's session was not registered with the display (k279-chooser-1)"
[ "$(grep -aEc '\[chooser\] ready \(for a session, through its files only\)' "$LOG.user.text")" -eq 2 ] || fail "ann's session's chooser did not start ($LOG.user)"
user_logged '\[display\] window [0-9]+ asks for a file to open: passed to the file chooser of session 2$' "ann's edit's Ctrl+O did not go to her session's chooser"
grep -aEq '\[display\] window [0-9]+ asks for a file to (open|save)( \(kinds [a-z0-9,]+\))?: passed to the file chooser$' "$LOG.user.text" && fail "a choice in ann's session went to the machine's chooser ($LOG.user)"
user_logged '\[chooser\] choice 1 for window [0-9]+: open "Open a text", starting in /home/ann$' "ann's choice did not start in her home"
# The walk: a link to nothing said and the choice kept; a link to a
# folder entered; a file opened through it.
user_logged '\[chooser\] choice 1: could not open /home/ann/dead: ' "the link to nothing was not refused in the window"
user_logged '\[chooser\] choice 1: in /home/ann/to-docs$' "the link to a folder was not walked into"
user_logged '\[chooser\] choice 1: picked /home/ann/to-docs/readme$' "readme was not picked through the link"
user_logged '\[edit\] opened readme through the chooser: [0-9]+ lines, 23 bytes' "edit did not open /docs/readme through the link"
# The save in another program, in the folder last used.
user_logged '\[chooser\] choice 2 for window [0-9]+: save "Save the picture", kinds png, starting in /home/ann/to-docs$' "paint's save did not start in the folder last used"
user_logged '\[chooser\] choice 2: /home/ann/to-docs/picture\.png saved' "paint's save through the link was not put in place"
[ "$(grep -aEc '\[chooser\] choice [0-9]+: cancelled' "$LOG.user.text")" -eq 1 ] || fail "only bob's first choice was to be cancelled by Escape ($LOG.user)"
[ "$(grep -aEc '\[chooser\] choice [0-9]+ for window' "$LOG.user.text")" -eq 5 ] \
    || fail "a chooser was given a choice it should not have: only bob's three and ann's two ($LOG.user)"
"$TFSTOOL" get "$DISK" docs/picture.png > "$LOG.user.png" 2>/dev/null || fail "paint's picture did not land in /docs through ann's link"
"$TFSTOOL" get "$DISK" docs/picture.png.saving > /dev/null 2>&1 && fail "docs/picture.png.saving was left on the disk"
head -c 8 "$LOG.user.png" | od -An -tx1 | tr -d ' \n' | grep -q '^89504e470d0a1a0a$' || fail "docs/picture.png is not a PNG ($LOG.user.png)"

echo "chooser: saved, replaced when asked, opened, a second request refused, a given-up save removed; edit saved and opened a text through it; cchoose (libc) and notes (libtaajui) saved and opened files through it with no files of their own; a user's session's choices through its own chooser and their view only, its open choice cancelled at its end, its windows' later choices refused; an administrator's session's own chooser, the whole disk from their home: a link to nothing refused in the window, a link to a folder walked, a file opened in edit and a picture saved in paint through it"
