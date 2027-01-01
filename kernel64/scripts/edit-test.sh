#!/bin/sh
# edit-test.sh - the text editor: a new file typed and saved, a long
# file paged through and changed, a click and the close box - and
# afterwards, on the host, the files read back off the disk byte for
# byte.
#
#   usage: edit-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for gui-test.sh. The disk has `edit`, and
# `long`: 300 lines, "line 1 of 300" to "line 300 of 300".
#
# The editor's window is 924x512 (a menu bar, 76 x 23 characters of
# 12x20, a status line, 6 pixels round them); its frame is 926x535. On the 1024x768
# screen the cascade puts each new window 32 pixels further down, and
# pushes it back in from the right edge: window 2 at (98, 150), window
# 3 at (98, 182), window 4 at (98, 214). The test checks the log says
# so before it relies on it.
#
# The steps:
#
#   edit note                  a new file: window 2
#     hello tajj, Backspace twice, aj, Ctrl+J,
#     secnd line, Home, Right three times, o
#                              "hello taaj" and "second line"
#     Ctrl+S, Ctrl+Q           saved (22 bytes); quits at once
#   edit long                  window 3
#     Page Down twice          the view from line 45, the cursor on it
#     XYZ and a space, Ctrl+S  "XYZ line 45 of 300", saved
#     q, Ctrl+Q                warned: q is not saved
#     Ctrl+Q                   quits, q dropped
#   edit note                  window 4
#     click after "hello "     the cursor there
#     big and a space, Ctrl+S  "hello big taaj", saved (26 bytes)
#     z, the close box         warned
#     the close box again      closes, z dropped
#   edit utf8                  window 5 (J49, K43): a file of three
#                              lines, the first beyond ASCII -
#                              "Gr\u00fc\u00dfe \u0416 \u05e9 \u4e2d and more"
#     Shift+End, Ctrl+Shift+C  the first line selected and copied
#     Down, Home, Ctrl+Shift+V pasted at the second line's start
#     Ctrl+Z, Ctrl+Y           the paste undone, and done again
#     Ctrl+F third Ctrl+J      found on line 3
#     Ctrl+L 1 Ctrl+J, Ctrl+W  to line 1; long lines wrapped
#     Ctrl+L 3 Ctrl+J, Shift+End, Ctrl+Shift+X
#                              line 3 cut
#     Ctrl+S, Ctrl+Q           saved; read back off the disk
#   cat utf8                   the terminal draws it, beyond ASCII too
#   calc                       (K121) 12+3*4 Ctrl+J: 24; Alt+F4
#   view pics/pic.jpg          a JPEG (K122) fitted; + at its own size
#   cd pics, fileman           Down twice: pic.jpg's preview; Delete,
#                              Ctrl+J: removed, after asking; Alt+F4;
#                              cd. Started in pics: it lists /pics, not
#                              /pics/pics (fixed 2026-12-04)
#   settings                   Ctrl+J on its first button: pointer speed 0,
#                              done by the display; Alt+F4
#   greet                      (K275) the app guide's example: Ada
#                              Ctrl+J: "Hello, Ada!"; Escape
#   echo done                  the shell has the keys again
#
# Ctrl+J and not Enter for a new line in the editor: they are the same
# byte (10) by the time the editor gets it, but the boot script counts
# every Enter it types as a command for the shell, and waits for the
# shell to have run that many.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")
TFSTOOL=${TFSTOOL:-tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# keys WORDS: as key names.
# (By key-names.py: `edit +2:3 utf8` has keys of other names - a "+" sent
# as it stands is refused, and nothing of it typed.)
keys() { python3 -I "$HERE/key-names.py" "$1"; }

# The pointer, as in gui-test.sh.
if [ "$ARCH" = aarch64 ]; then
    go() { MOVES="@at,$1,$2"; }
    click() { echo "@press,left @release,left"; }
else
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
    click() { echo "!mouse_button,1 !mouse_button,0"; }
fi

MID="$LOG.mid.ppm"
rm -f "$MID"

steps="$(keys 'edit note') ret see:window,2,open"
# The mouse's moves land to the pixel only unaccelerated (K46).
[ "$ARCH" = aarch64 ] || steps="$(keys 'display accel 0') ret ~ $steps"
steps="$steps $(keys 'hello tajj') backspace backspace a j ctrl-j"
steps="$steps $(keys 'secnd line') home right right right o"
steps="$steps ctrl-s see:note:,22,bytes !screendump,$MID ctrl-q see:window,2,closed"

steps="$steps $(keys 'edit long') ret see:window,3,open"
steps="$steps pgdn pgdn see:view,from,line,45 shift-x shift-y shift-z spc ctrl-s see:saved,long"
steps="$steps q ctrl-q see:unsaved,changes ctrl-q see:window,3,closed"

steps="$steps $(keys 'edit note') ret see:window,4,open"
[ "$ARCH" = aarch64 ] && steps="$steps @use,Tablet"
# Window 4's text starts at (99 + 6, 214 + 23 + 20 + 6) - under the
# menu bar's 20 rows: the cell after "hello " - column 6 of row 0 - is
# 72 pixels in.
go 183 273; steps="$steps $MOVES $(click) $(keys 'big ') ctrl-s see:note:,26,bytes z"
# Its close box: 14x14 at (1005, 219).
go 1012 226; steps="$steps $MOVES $(click) next:asked,again $(click) see:window,4,closed"
# J49 and K43, in window 5 (above). The file is put on the disk here.
FIRST='Grüße Ж ש 中 and more'
printf '%s\nsecond line\nthird line' "$FIRST" > "$LOG.utf8"
"$TFSTOOL" put "$DISK" utf8 "$LOG.utf8" > /dev/null || fail "cannot put utf8 on the disk"
steps="$steps $(keys 'edit utf8') ret see:[edit],window,5,open"
steps="$steps shift-end see:selected,from,line,1 ctrl-shift-c see:[edit],copied"
steps="$steps down see:nothing,selected home ctrl-shift-v see:[edit],pasted"
steps="$steps ctrl-z see:[edit],undone ctrl-y see:[edit],redone"
steps="$steps ctrl-f $(keys 'third') ctrl-j see:[edit],found"
steps="$steps ctrl-l 1 ctrl-j see:went,to,a,line ctrl-w see:[edit],wrapped"
steps="$steps ctrl-l 3 ctrl-j shift-end next:to,line,3 ctrl-shift-x see:[edit],cut"
# The menu bar (K118): F10, Right twice to Search, its third entry -
# Go to line, asked in a dialog (K121) - and line 2.
# Each picture after edit says it has drawn what it shows: the log line
# comes before the drawing (the zoom-tear journal entry). The menu's
# dialog is window 5's fourth: find, two go-tos, this one.
steps="$steps f10 see:menu,bar,opened right right down down see:drawn:,the,Search,menu,with,Go,to,line,selected !screendump,$LOG.menu.ppm"
steps="$steps ctrl-j see:menu:,Search,Go,to,line see:drawn:,dialog,4 !screendump,$LOG.dialog.ppm"
steps="$steps 2 ctrl-j see:answered:,2 f10 next:menu,bar,opened esc"
# Replace (edit-1), from line 2: "line" with "LINE" - asked in three
# dialogs, the match replaced, then nothing more to replace.
steps="$steps ctrl-r see:asked,in,a,dialog:,replace $(keys 'line') ctrl-j see:dialog:,replace,with shift-l shift-i shift-n shift-e ctrl-j see:replace,this,one ctrl-j see:nothing,more,to,replace"
# Smart case (edit-2): "line", all lower case, finds the LINE just put
# in - round from the cursor after it to its start: line 2, column 32
# (the first line's 20 letters, "second ", LINE's 4).
steps="$steps ctrl-f $(keys 'line') ctrl-j next:[edit],found:"
steps="$steps ctrl-s see:saved,utf8 ctrl-q see:window,5,closed"
steps="$steps $(keys 'cat utf8') ret ~"
# Opened at a place (edit-3): vi's +LINE:COLUMN, and a compiler's
# NAME:LINE past the text's end - the last line.
# Each editor's end waited for by the shell's "ran" line (`~`), after
# which its window is gone and the terminal has the focus again: `see:`
# finds text anywhere in the log, so the second editor's
# `see:[edit],quit` was met by the first's, and the next command's first
# keys went to the closing editor (stack-night-5's confirmation test64,
# AArch64 under load: "splay contrast on" ran, so calc was never told
# of high contrast).
steps="$steps $(keys 'edit +2:3 utf8') ret see:opened,at,line,2 see:window,6,open ctrl-q see:[edit],quit ~"
# edit-4: everything selected, Tab a stop in, Shift+Tab back out - then
# quit without saving (asked twice: it was changed).
steps="$steps $(keys 'edit utf8:9') ret see:opened,at,line,3 see:window,7,open ctrl-a tab see:[edit],indented shift-tab see:[edit],outdented ctrl-q see:unsaved,changes ctrl-q see:[edit],quit ~"
# The applications (K121) and the pictures (K122): in pics/, a JPEG, a
# PNG and a text, from the image crate's tests.
"$TFSTOOL" mkdir "$DISK" pics > /dev/null || fail "cannot make pics on the disk"
for file in "$HERE/../../../image/testdata/base420.jpg:pic.jpg" "$HERE/../../../image/testdata/rgba8.png:pic.png"; do
    "$TFSTOOL" put "$DISK" "pics/${file#*:}" "${file%%:*}" > /dev/null || fail "cannot put ${file#*:} on the disk"
done
printf 'a note\n' > "$LOG.note.txt"
"$TFSTOOL" put "$DISK" pics/note.txt "$LOG.note.txt" > /dev/null || fail "cannot put note.txt on the disk"
# calc opened in high contrast (K127): told so as it opens, drawn in it.
# Its picture taken once it has worked out a sum (stack-batch-1), not at
# `[app] high contrast on`: the app library says that line when told,
# before calc draws again (`AppEvent::Theme`), so a picture taken at once
# could come before the new colours were drawn and shown - AArch64 under
# test64's load: the frame high contrast, calc's panel still 283044. The
# panel is looked at in its left margin (below), where no button and no
# text of the sum ever is.
steps="$steps $(keys 'display contrast on') ret see:high,contrast,on"
steps="$steps $(keys 'calc') spc shift-7 ret see:[calc],window see:[app],high,contrast,on 1 2 shift-equal 3 shift-8 4 ctrl-j see:12+3*4,=,24 !screendump,$LOG.calc.ppm alt-f4 see:[calc],closed"
steps="$steps $(keys 'display contrast off') ret see:high,contrast,off"
steps="$steps $(keys 'view pics') slash $(keys 'pic') dot $(keys 'jpg') spc shift-7 ret see:[view],pics/pic.jpg: shift-equal see:own,size alt-f4 see:[view],closed"
steps="$steps $(keys 'cd pics') ret ~ $(keys 'fileman') spc shift-7 ret see:[fileman],window down down see:preview,of,pic.jpg !screendump,$LOG.fileman.ppm delete see:asked:,Remove ctrl-j see:removed alt-f4 see:[fileman],closed $(keys 'cd') ret ~"
steps="$steps $(keys 'settings') spc shift-7 ret see:[settings],window ctrl-j see:asked:,Pointer alt-f4 see:[settings],closed"
# The app guide's example (K275), built from docs/app-guide.md.
steps="$steps $(keys 'greet') spc shift-7 ret see:[greet],window shift-a d a ctrl-j see:Ada! esc see:[greet],closed"
steps="$steps $(keys 'echo done') ret ~"

# (Four minutes: the editor's steps, then the applications', K121.)
echo "Booting $ARCH to type, page through and save files in the editor (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240
else
    DISK="$DISK" SMP=1 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240
fi

said '\[display\] window 2 "edit note" opened, 924x512 at \(98, 150\)' "the first editor's window is not where the test expects it"
said '\[edit\] new file note' "edit did not start note as a new file"
said '\[edit\] window 2 open, 924x512: 76 x 23 characters' "edit did not say its window is open"
said '\[edit\] saved note: 22 bytes, 2 lines' "the new file was not saved as typed"
said '\[display\] window 2 closed' "Ctrl+Q on a saved file did not close the editor"
said '\[edit\] opened long: 301 lines, [0-9]+ bytes' "edit did not read long (300 lines and an empty one after the last newline)"
said '\[display\] window 3 "edit long" opened, 924x512 at \(98, 182\)' "the second editor's window is not where the test expects it"
said '\[edit\] view from line 23' "Page Down did not move the view a page"
said '\[edit\] view from line 45' "a second Page Down did not move the view another page"
said '\[edit\] saved long: [0-9]+ bytes, 301 lines' "the long file was not saved"
said '\[edit\] unsaved changes: ctrl\+q again to drop them' "Ctrl+Q with unsaved changes did not warn"
said '\[display\] window 3 closed' "the second Ctrl+Q did not close the editor"
said '\[display\] window 4 "edit note" opened, 924x512 at \(98, 214\)' "the third editor's window is not where the test expects it"
said '\[edit\] opened note: 2 lines, 22 bytes' "edit did not read back the file it saved"
said '\[display\] left button at \(183, 273\)' "the click in the text was not at (183, 273)"
said '\[edit\] saved note: 26 bytes, 2 lines' "the change made after the click was not saved"
said '\[edit\] the close box: unsaved changes, asked again' "the close box with unsaved changes did not warn"
said '\[edit\] closed by its close box' "the second press of the close box did not close the editor"
said '\[display\] window 4 closed' "the editor's window did not go"
said '\[edit\] opened utf8: 3 lines, 49 bytes' "edit did not read the UTF-8 file: 3 lines, 49 bytes"
said '\[edit\] selected from line 1, column 1 to line 1, column 21' "Shift+End did not select the first line: 20 characters"
said '\[edit\] copied 26 bytes' "the first line was not copied: 26 bytes of UTF-8"
said '\[edit\] pasted 26 bytes' "the paste did not bring the 26 bytes back"
said '\[edit\] undone: cursor at line 2, column 1, 3 lines' "Ctrl+Z did not take the paste back"
said '\[edit\] redone: cursor at line 2, column 21, 3 lines' "Ctrl+Y did not paste again"
said '\[edit\] found: cursor at line 3, column 6, 3 lines' "Ctrl+F did not find third on line 3"
said '\[edit\] asked in a dialog: find' "Ctrl+F did not ask in a dialog (K121)"
said '\[edit\] the dialog answered: third' "the find dialog's field did not take third (K121)"
said '\[edit\] menu: Search Go to line' "the menu bar's Search, Go to line was not chosen by keys (K118)"
[ "$(grep -ac '\[edit\] asked in a dialog: go to a line' "$LOG")" -ge 3 ] || fail "Ctrl+L and the menu did not ask for a line in a dialog (K121)"
said '\[edit\] the dialog answered: 2' "the go-to dialog did not take 2 (K121)"
said '\[edit\] went to a line: cursor at line 2, column 1' "the menu's Go to line did not go to line 2 (K118)"
said '\[edit\] wrapped: ' "Ctrl+W did not wrap the long lines"
said '\[edit\] asked in a dialog: replace this one' "Ctrl+R did not select a match and ask (edit-1)"
said '\[edit\] replace: This' "the replace dialog's Replace was not taken (edit-1)"
said '\[edit\] nothing more to replace: ' "the replacing did not end after the one match (edit-1)"
said '\[edit\] found: cursor at line 2, column 32' "find in lower case did not find LINE (edit-2's smart case)"
said '\[edit\] cut 10 bytes' "Ctrl+Shift+X did not cut line 3's 10 bytes"
said '\[edit\] saved utf8: 65 bytes, 3 lines' "the UTF-8 file was not saved as edited"
said '\[display\] cut: window 5' "the display did not ask window 5 for a cut"
said '\[term\] characters beyond ASCII: ' "the terminal did not draw cat's characters beyond ASCII"
said '\[calc\] 12\+3\*4 = 24' "calc did not work out 12+3*4 (K121)"
said '\[view\] pics/pic.jpg: 37x29, shown at 37x29' "view did not decode the JPEG (K122)"
said '\[view\] at its own size' "view did not show the picture at its own size"
said '\[fileman\] /pics: 4 entries' "fileman did not list pics: .., note.txt, pic.jpg, pic.png"
said '\[fileman\] preview of pic.jpg: a picture, 37x29' "fileman did not preview the JPEG"
said '\[fileman\] asked: Remove pic.jpg\?' "fileman did not ask before removing"
said '\[fileman\] removed /pics/pic.jpg' "fileman did not remove pic.jpg"
said '\[settings\] asked: Pointer speed 0' "settings did not ask for pointer speed 0"
said '\[display\] a window asked for a setting: 15 0' "the display did not take the setting from the window"
said '\[edit\] opened at line 2, column 3' "edit +2:3 did not open at line 2, column 3 (edit-3)"
said '\[edit\] opened at line 3, column 1' "edit utf8:9 did not open at the last line (edit-3)"
said '\[edit\] indented: ' "Tab over the lines selected did not indent them (edit-4)"
said '\[edit\] outdented: ' "Shift+Tab did not take the indentation back out (edit-4)"
[ "$(grep -ac '\[process\] [0-9]* "edit" exited with code 0' "$LOG")" -eq 6 ] || fail "edit did not end cleanly six times"
said '\[greet\] window [0-9]+ open, 360x180' "greet, the app guide's example, did not open its window (K275)"
said '\[greet\] Hello, Ada!' "greet did not greet Ada (K275)"
said '\[greet\] closed' "greet did not close on Escape (K275)"
said '\[shell\] line: "echo done"' "the keys did not go back to the shell"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# The files, off the disk.
printf 'hello big taaj\nsecond line' > "$LOG.note"
"$TFSTOOL" get "$DISK" note > "$LOG.note.got" || fail "note cannot be read off the disk"
cmp -s "$LOG.note" "$LOG.note.got" || fail "note on the disk is not what was typed (see $LOG.note.got)"
seq 300 | sed -e 's/.*/line & of 300/' -e '45s/^/XYZ /' > "$LOG.long"
"$TFSTOOL" get "$DISK" long > "$LOG.long.got" || fail "long cannot be read off the disk"
cmp -s "$LOG.long" "$LOG.long.got" || fail "long on the disk is not the file with XYZ on line 45 (see $LOG.long.got)"
# "line" replaced with "LINE" (edit-1).
printf '%s\n%ssecond LINE\n' "$FIRST" "$FIRST" > "$LOG.utf8.want"
"$TFSTOOL" get "$DISK" utf8 > "$LOG.utf8.got" || fail "utf8 cannot be read off the disk"
cmp -s "$LOG.utf8.want" "$LOG.utf8.got" || fail "utf8 on the disk is not the first line, it pasted before the second (its line replaced with LINE), and an empty third (see $LOG.utf8.got)"
"$TFSTOOL" ls "$DISK" pics > "$LOG.pics" || fail "pics cannot be listed off the disk"
grep -q 'pic.jpg' "$LOG.pics" && fail "fileman's removed pic.jpg is still on the disk"
grep -q 'pic.png' "$LOG.pics" || fail "pic.png, not removed, is gone from the disk"

# The screen while note was being typed: window 2's content at (99,
# 173), the menu bar along its top (K118), the text under it at (105,
# 199). The cursor, a block, after "seco" on row 1 - its bottom rows,
# where no letter reaches; the bar past its titles; the status line's
# bar; the empty text.
[ -s "$MID" ] || fail "no picture of the screen while editing"
python3 -I "$HERE/check-pixels.py" "$MID" \
    "156,238=F0D8A0:the cursor after seco" \
    "600,183=405880:the menu bar" \
    "1000,670=405880:the status line" \
    "900,400=283044:the window's empty text" || fail "the editor is not drawn as it should be"
# window 5 (content at (99, 255)): the Search menu open under its title,
# Go to line chosen - its row amber, Find next's not; then the dialog
# that asks for the line (K121), 480 wide, its 2-pixel edge at 222 in.
[ -s "$LOG.menu.ppm" ] && [ -s "$LOG.dialog.ppm" ] || fail "no pictures of the menu and the dialog"
said '\[display\] window 5 "edit utf8" opened, 924x512 at \(98, 232\)' "the utf8 editor's window is not where the pictures expect it"
python3 -I "$HERE/check-pixels.py" "$LOG.menu.ppm" \
    "399,335=E8A838:the menu's Go to line, chosen" \
    "399,311=283044:the menu's Find next" || fail "the menu bar's menu is not drawn as it should be (K118)"
python3 -I "$HERE/check-pixels.py" "$LOG.dialog.ppm" \
    "322,555=E8A838:the dialog's edge" \
    "324,555=283044:inside the dialog" || fail "the go-to dialog is not drawn as it should be (K121)"
# calc in high contrast (K127): its panel black, at its content's corner
# (the frame's + (1, 23)) and 4 in.
said '\[app\] high contrast on' "calc, opened in high contrast, was not told (K127)"
[ -s "$LOG.calc.ppm" ] || fail "no picture of calc in high contrast"
AT=$(grep -aoE '\[display\] window [0-9]+ "calc" opened, [0-9]+x[0-9]+ at \([0-9]+, [0-9]+\)' "$LOG" | tail -n 1 | grep -oE '\([0-9]+, [0-9]+\)' | tr -d '(),')
set -- $AT
[ $# -eq 2 ] || fail "the display did not say where calc's window is"
python3 -I "$HERE/check-pixels.py" "$LOG.calc.ppm" "$(($1 + 5)),$(($2 + 27))=000000:calc's panel, black in high contrast" || fail "calc did not draw in high contrast (K127)"
# fileman's icons (K122), drawn from the PNGs of user/icons: its list at
# (12, 44) in the window, a row 24 high, each icon 16 in and 4 down in
# its row. Where the window is, the display says.
said '\[fileman\] icons from PNGs: 3 decoded \(16x16, 16x16, 16x16\)' "fileman did not decode its icons (K122)"
[ -s "$LOG.fileman.ppm" ] || fail "no picture of the screen with fileman"
AT=$(grep -aoE '\[display\] window [0-9]+ "fileman" opened, 720x460 at \([0-9]+, [0-9]+\)' "$LOG" | tail -n 1 | grep -oE '\([0-9]+, [0-9]+\)' | tr -d '(),')
set -- $AT
[ $# -eq 2 ] || fail "the display did not say where fileman's window is"
FX=$(($1 + 1 + 16)); FY=$(($2 + 23 + 48))
python3 -I "$HERE/check-pixels.py" "$LOG.fileman.ppm" \
    "$((FX + 8)),$((FY + 8))=F0BE46:the folder icon of .." \
    "$((FX + 6)),$((FY + 24 + 4))=FAFAFA:the file icon of note.txt" \
    "$((FX + 3)),$((FY + 48 + 4))=78B4EB:the picture icon of pic.jpg, selected" || fail "fileman's icons are not drawn as they should be (K122)"
exit 0
