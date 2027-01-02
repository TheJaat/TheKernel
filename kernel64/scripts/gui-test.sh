#!/bin/sh
# gui-test.sh - the window test: a program's window opened, clicked and
# typed into; the focus given back to the terminal; the terminal
# dragged by its title bar; the window closed by its close box.
#
#   usage: gui-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for screen-test.sh: the PC with its PS/2
# mouse moved through QEMU's monitor, or AArch64 with ramfb, a virtio
# keyboard and a virtio tablet driven through QMP. The disk has
# `counter`, a window with a count and two buttons.
#
# Where things are, on the 1024x768 screen (the window server logs each
# of them, and the test checks the log says so):
#
#   the terminal's frame       at (141, 116), 80x24 cells at most beside
#                              the desktop's icons (ui-polish-1; 71x24
#                              here); its title bar from y 117 to 138
#   counter's frame            at (200, 150), content 240x110 at (201, 173)
#     its "+1" button          content (16, 56) to (112, 92): (265, 247) is on it
#     its close box            (423, 155), 14x14: (430, 162) is in it
#
# The steps:
#
#   counter &                  window 2 opens on top, with the focus
#   click (265, 247)           "+1": clicks 1
#   type + and a               to counter, not the shell: clicks 2
#   hold b for 1.2 s           repeated by the display (K116): b, then
#                              about 17 more after half a second; one up
#   Ctrl+Shift+C               counter copies what it shows, "clicks: 2"
#                              (K120): the display keeps it
#   click (600, 500)           on the terminal: the focus goes back to it
#   echo back                  the shell gets exactly that - no "+a"
#   echo, Ctrl+Shift+V         counter's text pasted: "echo clicks: 2" (K41)
#   drag (152, 154) to (225, 154)  "Welcome", the start of the terminal's
#                              first row, selected; Ctrl+Shift+C copies it,
#                              and "echo" and a paste make "echo Welcome"
#   display layout dvorak      then the keys d i j s spc h . s o a v: the
#                              shell gets "echo dvorak" (K116); and back,
#                              typed on Dvorak's keys: "display layout us"
#   display layout de          then echo AltGr+Q AltGr+E: "echo @€"; and
#                              back, its y on the Z key (k234-k232-rest-1)
#   display crash wm           the window manager crashes (K?-window-manager):
#                              init starts it again, and the display tells
#                              the new one its two windows - so the drag and
#                              the close box below are the new manager's
#   drag (300, 128) to (800, 378)  the terminal by its title bar, to (641, 366)
#   click (394, 162)           counter's minimise box (K40; left of its
#                              maximise box since K119): put away, not drawn
#   click (414, 20)            counter's task bar button, in the panel: back,
#                              on top, with the focus
#   click (412, 162)           counter's maximise box (K119): moved to the
#                              panel's foot, (0, 40), and drawn at 1022x704
#   click (994, 52)            its maximise box there: back at (200, 150),
#                              240x110
#   drag (435, 277) to (495, 317)  counter's grip (K40): asked for 300x150, it
#                              draws at that size; its close box moves with it
#   click (490, 162)           counter's close box: it is asked, and closes
#   echo done                  the focus is the terminal's again
#   terminal                   another terminal (K?-more-terminals): a
#                              window with a shell of its own, with the focus
#   echo two                   run by that shell - another process
#   drag (1007, 611) to (707, 511)  its grip (K40): 480x312 asked, 39x15 cells
#   stty size                  that terminal says 39x15
#   exit                       that shell ends, and its terminal closes
#   echo three                 the first shell's again
#   click (40, 30), (40, 130)  the start button (K119, ui-polish-1): the
#                              menu, its search line, then its second entry:
#                              counter, started by the first shell
#   Alt+Tab, Alt+Tab, Alt+F4   the focus to the terminal and back; counter
#                              closed by key (K127)
#   Ctrl+Escape, Escape        the menu opened and closed by key
#   notify hello from the panel   a notification (K126)
#   counter attention 4 &      a counter that, four seconds after it opens,
#                              asks for attention; the terminal clicked
#                              first, so it has not the focus (K126)
#   Ctrl+Alt+Delete, l         the system's own screen (K125), the lock:
#     abc Ctrl+J abc Ctrl+J    a passphrase chosen twice: locked
#     x Ctrl+J, abc Ctrl+J     not it; it: unlocked - and the shell got none
#                              of it. Between them (k125-lock-1) two more
#                              wrong ones at once: the second too soon after
#                              a wrong one, not checked; then, once the
#                              display says the wait is over, the right one
#   Super+L, echo z Ctrl+J     the lock by Super+L (k125-lock-1): what is
#     abc Ctrl+J               typed is the lock's, never the shell's; not
#                              the passphrase; after the wait, it unlocks
#   display contrast on, display zoom 2, back   high contrast and the
#                              magnifier (K127)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
# The main log, kept: `set -- $ASKS` below takes $4 away, and later boots
# point LOG at their own (widgets-1, bug 9).
MAIN_LOG=$LOG
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# keys TEXT: the QEMU key names that type it (key-names.py, as every
# other boot test has it). Not each character as a name of its own: to
# qemu-boot.sh a "/" is "wait for a new keyboard driver" and a "." no
# key at all - so "/" and "." typed in this test never arrived (the
# finding browse-1 left open; desktop-7's bug 1).
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# The pointer's moves, as tokens for this machine's key list: `go X Y`
# (which leaves its tokens in MOVES), `press`, `release`, `click`.
if [ "$ARCH" = aarch64 ]; then
    go() { MOVES="@at,$1,$2"; }
    press() { echo "@press,left"; }
    release() { echo "@release,left"; }
else
    # The PS/2 mouse moves by steps, 120 at most (QEMU keeps the rest of
    # a bigger one for later): from where the pointer is - the middle,
    # at first - to where it should go. It keeps that place in X and Y,
    # so it runs in this shell, not in a $( ) of its own.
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
    press() { echo "!mouse_button,1"; }
    release() { echo "!mouse_button,0"; }
fi
click() { echo "$(press) $(release)"; }

steps="$(keys 'counter') spc shift-7 ret see:[counter],window"
# The PS/2 mouse's moves land to the pixel only unaccelerated (K46).
[ "$ARCH" = aarch64 ] || steps="$(keys 'display accel 0') ret ~ $steps"
[ "$ARCH" = aarch64 ] && steps="$steps @use,Tablet"
go 265 247; steps="$steps $MOVES $(click) see:clicks:,1 shift-equal a see:key,a"
# Shift alone and Control alone (K42): no byte, but the window is told.
steps="$steps shift next:key,code,42,up ctrl see:key,code,29,up"
# A held key (K116): QEMU holds b down for 1.2 s and repeats nothing
# itself; the display repeats it, the same on every keyboard.
steps="$steps !sendkey,b,1200 see:key,code,48,up"
# The wheel turned up once over counter's content (K46): on the PC
# QEMU's monitor (`mouse_move 0 0 1`: a positive dz is wheel up, which
# QEMU's PS/2 mouse sends as -1 and the decoder reads as +1, Linux's
# sign), on AArch64 the tablet's (`wheel-up`, a button QEMU turns into
# REL_WHEEL).
if [ "$ARCH" = aarch64 ]; then
    steps="$steps @btn,wheel-up next:wheel"
else
    steps="$steps !mouse_move,0,0,1 next:wheel"
fi
# Copy (K120): Ctrl+Shift+C while counter has the focus - it copies
# what it shows; the display keeps it.
steps="$steps ctrl-shift-c see:copied,9,bytes"
go 600 500; steps="$steps $MOVES $(click) see:lost,the,focus"
steps="$steps $(keys 'echo back') ret ~"
# Paste (K41): into the terminal, after "echo " - the shell gets
# counter's text as if typed.
steps="$steps $(keys 'echo ') ctrl-shift-v ret ~"
# The terminal's own selection (K120): the first row is the shell's
# greeting, "Welcome to TheTaaJ..." - nothing has scrolled yet. Its
# cells start at (148, 145), 12x20 each: "Welcome" is columns 0 to 6 of
# row 0, dragged across from (152, 154) to (225, 154).
go 152 154; steps="$steps $MOVES $(press)"
go 225 154; steps="$steps $MOVES $(release) ctrl-shift-c see:copied,7,bytes"
steps="$steps $(keys 'echo ') ctrl-shift-v ret ~"
# The layout (K116): Dvorak, typed on its keys, and back to US.
# Their keys through key-names.py: `keys` above spells only letters and
# spaces, and "." and ";" are QEMU's "dot" and "semicolon".
steps="$steps $(keys 'display layout dvorak') ret ~ $(python3 -I "$HERE/key-names.py" 'dijs h.soav') ret ~"
steps="$steps $(python3 -I "$HERE/key-names.py" 'hg;rpat patsfk f;') ret ~"
# German's AltGr (k234-k232-rest-1, xkb's whole third level): Q is @
# and E is EUR, as on Linux; and back to US - its y is the Z key there.
steps="$steps $(keys 'display layout de') ret ~ $(keys 'echo ') alt_r-q alt_r-e ret ~ $(python3 -I "$HERE/key-names.py" 'displaz lazout us') ret ~"
steps="$steps $(keys 'display crash wm') ret see:told,it,2,windows"
go 300 128; steps="$steps $MOVES $(press)"
go 800 378; steps="$steps $MOVES $(release) see:moved,to"
go 394 162; steps="$steps $MOVES $(click) see:window,2,minimised"
go 414 20; steps="$steps $MOVES $(click) see:window,2,restored"
go 412 162; steps="$steps $MOVES $(click) see:window,2,resized,to,1022x704"
go 994 52; steps="$steps $MOVES $(click) see:window,2,resized,to,240x110"
go 435 277; steps="$steps $MOVES $(press)"
go 495 317; steps="$steps $MOVES $(release) next:window,2,resized"
go 490 162; steps="$steps $MOVES $(click) see:window,2,closed"
steps="$steps $(keys 'echo done') ret ~"
steps="$steps $(keys 'terminal') ret see:another,terminal $(keys 'echo two') ret ~"
go 1007 611; steps="$steps $MOVES $(press)"
go 707 511; steps="$steps $MOVES $(release) see:now,39x15 $(keys 'stty size') ret ~"
# Its shell's EXIT trap (J120) runs as it ends (shell-6): notify logs it.
steps="$steps $(python3 -I "$HERE/key-names.py" "trap 'notify bye from the trap' EXIT") ret ~"
steps="$steps $(keys 'exit') ret see:bye,from,the,trap see:its,shell,has,ended $(keys 'echo three') ret ~"
# The panel, the keys, notifications, the lock (K119, K125-K127).
go 40 30; steps="$steps $MOVES $(click) see:menu,opened"
# The menu starts its program at the press, not the release
# (desktop.rs's `pointer`): counter's window can open in the 0.2 s
# before the release is sent - under KVM it did, nearly every run - so
# the wait is for a window after the press, and the release comes after
# it (gui64-stall-1: `next:` after the release never saw the line).
# The menu's rows are under its search line (ui-polish-1): 44 rows
# from the panel's foot (40), 32 each - the second, counter, at 130.
go 40 130; steps="$steps $MOVES $(press) see:the,panel,asked,for,counter next:[counter],window $(release)"
steps="$steps alt-tab next:focus:,window,1 alt-tab alt-f4 next:closed,by,its,close,box"
# The menu's search (K233, desktop-12): letters narrow the programs,
# Backspace widens them again, Down chooses the next; nothing is started
# here, so the windows' numbers below stay as they are (the row-to-
# program mapping itself is gone through by the click above, nothing
# typed). Each line looked for is one not seen before: a `see` takes any
# earlier line.
# The disk has two packages with menu entries: notes' (k275-capi-1) and
# pcounter's "Package counter" (put-menu-package, j99-system-1). The
# empty search's list ends "Settings" or "Settings, Notes, Package
# counter" (the entries from /system/apps after the system's five,
# sorted by name), if /system/apps was read by then: only the end of the
# line is looked for. The system's entries are named as people say
# them (ui-polish-1: "Files", program fileman), and the search matches
# the program too: "fm" finds Files.
steps="$steps ctrl-esc see:menu,opened $(keys 'fm') see:Files,-,chosen,Files backspace backspace see:,-,chosen,Terminal"
steps="$steps $(keys 'zz') see:nothing,-,chosen,none backspace backspace down see:,-,chosen,Counter esc see:menu,closed"
# Moving and resizing the terminal by keys (K127): there and back again,
# so the clicks after this find it where they did before.
# Keypad Enter ends it: the script's "ret" waits for a shell line. Each
# move ends with a line for the shell, so the next waits for it.
steps="$steps alt-f7 see:by,keys:,arrows right right kp_enter see:moved,to,(673 $(keys 'echo k') ret ~"
steps="$steps alt-f7 left left kp_enter $(keys 'echo k') ret ~ alt-f7 down esc $(keys 'echo k') ret ~"
steps="$steps alt-f8 right down kp_enter $(keys 'echo k') ret ~ alt-f8 left up kp_enter $(keys 'echo k') ret ~"
# Three pictures of it: "[display] notification:" is said as the
# display takes the notification, before it is painted, and on AArch64
# under TCG on a loaded host the first picture came before the paint
# (stack-night-4: the panel at (636, 48) still the desktop, 0e2642).
steps="$steps $(keys 'notify hello from the panel') ret see:notification: !screendump,$LOG.panel.ppm !screendump,$LOG.panel-b.ppm !screendump,$LOG.panel-c.ppm"
# counter asks only while it has not the focus, so the click that
# takes the focus must come within the seconds it waits. The pointer is
# moved to the terminal first, so that after the window opens only the
# click is left (five moves of 0.2 s each were made after it, and with a
# dozen boots on the host one run's click came after the 2 s it had:
# "never saw asks for attention", gui64-stall-1); and it waits 4 s.
go 800 500; steps="$steps $MOVES"
steps="$steps $(keys 'counter attention 4') spc shift-7 ret next:[counter],window"
steps="$steps $(click) see:asks,for,attention"
steps="$steps ctrl-alt-delete see:own,screen l see:choose,a,passphrase a b c ctrl-j see:passphrase,again"
steps="$steps a b c ctrl-j see:screen,is,locked x ctrl-j see:not,the,passphrase x ctrl-j x ctrl-j see:too,soon"
steps="$steps next:wait,after,a,wrong,one,is,over a b c ctrl-j see:unlocked"
# Super+L (k125-lock-1): locked again at once (the passphrase is chosen);
# a line typed then is the lock's guess - not the passphrase, and never
# the shell's; after the wait a wrong guess earns, it opens. The display
# says when a wait is over: a pause made by holding Shift (the first
# runs) left the printf below typed half shifted - wait for the line.
steps="$steps meta_l-l next:screen,is,locked $(keys 'echo z') ctrl-j next:not,the,passphrase next:wait,after,a,wrong,one,is,over a b c ctrl-j next:unlocked"
# The windows' programs are told too (K127): the picture waits for the
# counter and the terminal to have drawn in it.
# The terminal's colours (K269): three cells on xterm's red (SGR 41,
# 205,0,0) - drawn red in the picture after high contrast is off again,
# and not at all while it is on (entry 240: its own colours win).
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[41m   \033[0m\n"') ret ~"
steps="$steps $(keys 'display contrast on') ret see:[counter],high,contrast,on next:window,1:,high,contrast,on !screendump,$LOG.contrast.ppm"
# Three pictures of the magnified screen, a moment apart: in zoom the
# display copies the whole screen again at every change, and on the
# emulated AArch64 a picture can catch that copy half done (the
# zoom-tear journal entry). A torn copy is gone by the next picture; a
# wrong zoom is in all three.
steps="$steps $(keys 'display zoom 2') ret see:[display],zoom,2 !screendump,$LOG.zoom.ppm !screendump,$LOG.zoom-b.ppm !screendump,$LOG.zoom-c.ppm"
steps="$steps $(keys 'display zoom 1') ret see:[display],zoom,1 $(keys 'display contrast off') ret see:[counter],high,contrast,off next:window,1:,high,contrast,off !screendump,$LOG.contrast-off.ppm"
# The terminal's zoom and search (K272, K274), with the terminal's
# focus: Ctrl+= to DejaVu Sans Mono at 20 pixels per em, Ctrl+0 back to
# the bitmap font; Ctrl+Shift+F, "printf" (typed above) found in the
# output, Escape.
steps="$steps ctrl-equal see:zoom:,DejaVu,Sans,Mono,20 !screendump,$LOG.term-zoom.ppm ctrl-0 see:zoom:,the,bitmap,font"
steps="$steps ctrl-shift-f see:window,1:,find $(keys 'printf') see:found,\"printf\" esc"
# Tabs and panes (K271): Ctrl+Shift+T a tab with a shell of its own,
# typed to; Ctrl+Page Up and Down between the tabs; Ctrl+Shift+D a pane
# beside it, whose shell's exit closes it; Ctrl+Shift+W the tab's last.
steps="$steps ctrl-shift-t see:pane,1,opened next:[shell],a,new,pane $(keys 'echo in tab two') ret see:\"echo,in,tab,two\""
# shell-16: tab two's shell moves to /bin; the pane split from it below
# (Ctrl+Shift+D) gets a shell that starts there too.
steps="$steps $(keys 'cd /bin') ret see:[shell],line:,\"cd,/bin\""
# Since term-4 split again: Ctrl+Shift+E puts pane 3 below pane 2, the
# right half split top and bottom; `exit` there closes it.
steps="$steps ctrl-pgup next:tab,1,of,2 ctrl-pgdn next:tab,2,of,2 ctrl-shift-d next:pane,2,opened"
steps="$steps ctrl-shift-e next:pane,below,this,one next:pane,3,opened $(keys 'exit') ret see:pane,3's,shell,has,ended"
# Then `exit` in pane 1 (the keys went back to it), whose shell started
# panes 2 and 3: it closes like any other (term-5), pane 2 taking its
# number; Ctrl+Shift+W closes that, the tab's last.
# stop-1: before Ctrl+Shift+W, that pane's shell traps HUP and runs
# forever in the foreground. Closing the pane is a hang-up: forever (the
# foreground job) gets SIGHUP and ends, then the shell runs its HUP trap
# (notify logs it) and ends.
# term-9: Ctrl+Shift+Right gives the keys to pane 2 beside it, Left
# back to pane 1; Left again, at the window's edge, keeps them there.
steps="$steps ctrl-shift-right next:pane,2,has,the,keys,(Right) ctrl-shift-left next:pane,1,has,the,keys,(Left) ctrl-shift-left"
# term-11: Alt+Shift+Right moves the line between panes 1 and 2 (split
# 0) right, Left back where it was; Up finds no line across pane 1 and
# does nothing. (Not Ctrl+Alt+Shift: the display's.)
steps="$steps alt-shift-right next:split,0,moved,to alt-shift-left next:split,0,moved,to alt-shift-up"
steps="$steps $(keys 'exit') ret see:pane,1's,shell,has,ended"
steps="$steps $(python3 -I "$HERE/key-names.py" "trap 'notify hup in the pane' HUP") ret ~ $(keys 'forever') ret next:started,forever"
steps="$steps ctrl-shift-w see:pane,1,closed see:hup,in,the,pane"
# The light theme (K231, term-4): the terminal's own colours dark on pale,
# drawn again in them; and dark again.
steps="$steps $(keys 'display theme light') ret next:window,1:,light,theme,on"
# The terminal says so before it has drawn in them, and emulated the
# drawing takes longer than a picture: one was taken with a quarter of
# the rows pale (aarch64-gui-test, night-b8). The same picture is taken
# again, 0.2 s apart; the last is looked at.
for _ in 1 2 3 4 5 6 7 8; do steps="$steps !screendump,$LOG.light.ppm"; done
steps="$steps $(keys 'display theme dark') ret next:window,1:,light,theme,off"
# Subpixel text (K231, m8-small-1): the display told, every window
# told (the terminal says it), then grey again.
steps="$steps $(keys 'display text bgr') ret next:window,1:,subpixel,text,bgr"
steps="$steps $(keys 'display text grey') ret next:window,1:,subpixel,text,grey"
# The accent colour (look-1): blue - the start button, the focused
# title bar - in a picture (taken again, 0.2 s apart, as the light
# theme's: the last is looked at), then the amber again.
steps="$steps $(keys 'display accent blue') ret see:[display],accent,#2b6cb0"
for _ in 1 2 3 4 5 6; do steps="$steps !screendump,$LOG.accent.ppm"; done
steps="$steps $(keys 'display accent amber') ret see:[display],accent,#e8a838"
# Transparency (look-1): off - the panel solid - in a picture, then on
# again. The accent's picture above is the frosted one.
steps="$steps $(keys 'display transparency off') ret see:[display],transparency,off"
for _ in 1 2 3 4 5 6; do steps="$steps !screendump,$LOG.solid.ppm"; done
steps="$steps $(keys 'display transparency on') ret see:[display],transparency,on"
# The cursor's and the icons' themes (look-2): the dark cursor at size 2
# - a black arrow outlined in white, 28 pixels - in a picture (taken
# again, 0.2 s apart: the last is looked at), the mono icons, then the
# defaults again (the end's picture checks the plain arrow). Steps
# match no comma (the keys' tool turns each into a space), and only
# the display's line, not the shell's answer.
steps="$steps $(keys 'display cursor dark 2') ret see:[display],themes:,the,cursor,dark,at,size,2"
for _ in 1 2 3 4 5 6; do steps="$steps !screendump,$LOG.cursor.ppm"; done
steps="$steps $(keys 'display icons mono') ret see:size,2;,the,icons,mono"
steps="$steps $(keys 'display cursor thetaaj 1') ret next:[display],themes:,the,cursor,thetaaj,at,size,1"
steps="$steps $(keys 'display icons thetaaj') ret next:size,1;,the,icons,thetaaj"
# Theme packs (look-1): the system's Daylight loaded - the light theme,
# the blue accent, the softer shadow - then a pack that breaks a rule
# refused whole, the look saved as a pack, and TheTaaJ's put back.
steps="$steps $(keys 'setting pack load daylight') ret see:[display],the,shape:,corners,8,shadow,1"
steps="$steps $(keys 'echo pack = 1 > /tmp/bad.pack') ret $(keys 'echo name = x >> /tmp/bad.pack') ret $(keys 'echo shadow = 9 >> /tmp/bad.pack') ret"
steps="$steps $(keys 'setting pack load < /tmp/bad.pack') ret"
steps="$steps $(keys 'setting pack save Day') ret"
steps="$steps $(keys 'setting pack load thetaaj') ret see:[display],the,shape:,corners,8,shadow,2"
# Sticky keys' latches (K127, m8-small-1): shown in the panel and said -
# Shift let go alone latched, again locked, a third time let go; then
# off again. Mouse keys' speed set to the fastest and back to X's.
steps="$steps $(keys 'display sticky on') ret next:sticky,keys,on"
steps="$steps shift next:sticky,keys:,Shift,latched shift next:sticky,keys:,Shift,locked shift next:sticky,keys:,Shift,off"
steps="$steps $(keys 'display sticky off') ret next:sticky,keys,off"
steps="$steps $(keys 'display mousekeys speed 4') ret next:mouse,keys,speed,fastest"
steps="$steps $(keys 'display mousekeys speed 2') ret next:mouse,keys,speed,normal"
# A key held across the keyboard driver's restart (K285, small-display-1):
# Shift's down alone (QMP), then F12, which crashes kbd on purpose; the
# ups of both are lost with it. The new kbd's start lets go of the keys
# kbd said are down - Shift and F12 - so the next line is typed in small
# letters, not "ECHO HELD" (before k285-1 the display held Shift down for
# good). Shift's up is sent at the end, for QEMU's own record. The PC's
# only: kbd is the PS/2 driver.
if [ "$ARCH" != aarch64 ]; then
    steps="$steps hold:shift f12 / next:a,keyboard's,driver,started:,2,keys,held,let,go"
    steps="$steps $(keys 'echo held') ret see:[shell],line:,\"echo,held\" letgo:shift"
fi
# xterm's mouse reports (K273): with 1000 set, a click in the terminal
# is the program's - here the shell's own raw read (`stty raw 2`), which
# ends when it has the press's and the release's reports. (What it says
# of their bytes goes to the terminal's screen; the terminal logs each.)
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[?1000h"') ret ~ $(keys 'stty raw 2') ret see:reading,2,keys"
go 800 500; steps="$steps $MOVES $(click) see:mouse,report,for,the,program:,release $(python3 -I "$HERE/key-names.py" 'printf "\033[?1000l"') ret ~"
# term-6: a report asked for (CSI 5 n) is answered as if typed - the
# shell's raw read takes its four bytes, one piece; and after CSI ? 1 h the Up key
# comes in the application's form, ESC O A.
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[5n"; stty raw 1') ret ~"
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[?1h"; stty raw 1') ret next:reading,1,keys up ~ $(python3 -I "$HERE/key-names.py" 'printf "\033[?1l"') ret ~"
# term-12: with the keypad in the application's form (ESC =), the
# keypad's Enter comes as ESC O M; ESC > puts the keypad back.
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033="; stty raw 1') ret next:reading,1,keys kp_enter ~ $(python3 -I "$HERE/key-names.py" 'printf "\033>"') ret ~"
# term-8: any-motion reports (1003). The terminal asks the desktop for
# every move of the pointer (desktop-11's Window::motion); a move with
# no button held over the pane is the program's - the shell's raw read
# gets it in xterm's first form, ESC [ M and 32 + 3 + 32 = 'C' (0x43),
# then the column and the row. Reset, the terminal gives the moves back.
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[?1003h"; stty raw 1') ret next:every,move,of,the,pointer,asked,for next:reading,1,keys"
go 680 520; steps="$steps $MOVES next:raw:,1b,5b,4d,43 $(python3 -I "$HERE/key-names.py" 'printf "\033[?1003l"') ret next:every,move,of,the,pointer,no,longer,asked,for"
# The counter that asked for attention: Alt+Tab to it, Alt+F4 - and the
# pointer back where the picture at the end looks for it.
steps="$steps alt-tab see:attention,answered alt-f4 see:window,5,closed"
go 707 511; steps="$steps $MOVES"
# The picture the windows are checked in, before the display crashes
# below (its arrow starts again in the middle, the terminal where it
# goes).
steps="$steps !screendump,$LOG.end.ppm"
# A display that crashes (K204): a counter's window is kept in the
# display's hold and comes back with the display init starts again, its
# program never knowing - asked to paint again, and given keys (Alt+Tab
# to it, then +).
# The new counter takes the focus: Alt+Tab back to the terminal before
# typing (else "display crash" goes to counter - seen in the first run).
steps="$steps $(keys 'counter') spc shift-7 ret next:[counter],has,the,focus alt-tab next:focus:,window,1"
# The display's own state survives it too (desktop-19): high contrast
# turned on just before the crash comes back on with the new display,
# which tells counter so and asks it to draw again (Event::Redraw); off
# again at once after (`~`: once the shell has run it), so that what
# follows is drawn as before.
steps="$steps $(keys 'display contrast on') ret ~"
steps="$steps $(keys 'display crash') ret see:kept,across,the,restart see:display,was,replaced"
# The focus put on the terminal on purpose before typing, not left to
# luck: counter's window is kept as 6, so the terminal's new one is 7
# (a new display numbers on past the windows it took back). Alt+Tab
# goes by number, round: to 6, then 7 - its focus line is new, no
# window 7 had the focus before. Checked after the boot, by order.
steps="$steps alt-tab next:focus:,window,6 alt-tab next:focus:,window,7,\"terminal\""
steps="$steps $(keys 'display contrast off') ret ~"
steps="$steps alt-tab next:focus:,window,6 shift-equal next:[counter],key,+"
# The menu's search starts what it found (K233, desktop-12): Ctrl+
# Escape, "calc", Enter - the chosen row's program, through the window
# manager's Choose and the display's row-to-program lookup. Last, after
# every check that counts windows by number: it opens one more. calc is
# started nowhere before in this boot, so its lines here are new ones (a
# `see` takes any earlier line; there is no wait for only the next).
steps="$steps ctrl-esc see:menu,opened $(keys 'calc') see:Calculator,-,chosen,Calculator ret see:menu:,start,calc see:[calc],window"
# A package's program from the menu (j99-system-1, J99 with K275): the
# package pcounter (put-menu-package) carries bin/pcounter, a copy of
# counter, and its menu entry "Package counter". Ctrl+Escape, "pack",
# Enter: the terminal's shell starts pcounter from /system/bin - not in
# / or /bin - its bytes checked against its package's signed hash, and
# given "windows" by its package's manifest, so its window opens. After
# calc, and before view: view runs in the foreground, and the shell takes
# the panel's request only when it is back at its prompt (the first run
# waited for ever behind it). Alt+Tab below still goes round from the
# highest window, now pcounter's, to counter (6) and the terminal (7).
steps="$steps ctrl-esc see:menu,opened $(keys 'pack') see:chosen,Package,counter ret see:menu:,start,pcounter next:[counter],window"
# A wallpaper (K231, desktop-13), after that - it changes every desktop
# pixel the checks above count on. x86_64 only: the picture is the web
# site's (put-site), which only that disk has. Alt+Tab goes to the next
# window by number, round from the highest (pcounter's, 9) to counter (6),
# then the terminal - 7 since the display's crash above, not 1 (night-b8:
# one Alt+Tab had `view ...` typed into counter).
# view's `w` gives the display its picture, `W` takes it away. Each wait
# is for a line only this step makes (view is not run before it). Two
# pictures of each state: the frame may follow its log line.
if [ "$ARCH" = x86_64 ]; then
    steps="$steps alt-tab next:focus:,window,6 alt-tab next:focus:,window,7 $(keys 'view /www/look/tile.png') ret see:[view],/www/look/tile.png: !screendump,$LOG.wall-0.ppm !screendump,$LOG.wall-0b.ppm"
    steps="$steps $(keys 'w') see:[display],wallpaper,64x32 !screendump,$LOG.wall-1.ppm !screendump,$LOG.wall-1b.ppm"
    steps="$steps shift-w see:[display],wallpaper:,none !screendump,$LOG.wall-2.ppm !screendump,$LOG.wall-2b.ppm"
    # view ran in the terminal's foreground, the last line typed: q
    # ends it, so the shell runs that line and the boot ends with it
    # run. Left open, the typer took the machine for stuck - "the last
    # line typed did not run", a stall report and Ctrl+Alt+SysRq at
    # every boot (gui64-stall-1).
    steps="$steps q next:[shell],ran,\"view"
    # The wallpaper's memory must be sealed (desktop-basics-1 round 2):
    # wallcheck (on this disk only) gives a DESK_PICTURE whose memory it
    # still maps writable - refused - then a sealed one, then none. No
    # window of its own, so the windows below open where they did.
    steps="$steps $(keys 'wallcheck') ret see:[wallcheck],done"
fi

# A C program's window (K275, k275-capi-1): notes, written in C on
# libtaajui (taaj/ui.h), started from the panel menu - its entry,
# apps/notes.entry, is the notes package's (the Makefile's put-notes:
# the program in /bin, its entry in a package in use), so this is also
# k275-menu-1's path for an installed app's entry: /system/apps read as
# the menu opens, the search finding "Notes", Enter starting it.
# Windows open 32 pixels apart after the display's restart (calc at
# (200, 150), then pcounter's (j99-system-1) at (232, 182)): notes,
# 520x340, at (296, 246) on the PC (after view), (264, 214) on AArch64;
# its content 1 right and 23 down. Its first
# focus is the list of notes; Tab, then "shop" and Enter in the title
# field make a third note and move to its text; "milk", Enter, "eggs"
# there. Keypad Enter: "ret" is the script's for a shell line. The
# sketch, a drawing area at (216, 252) of the content (notes says so,
# and gui::ui's host test lays the same window out), pressed at
# (100, 40) of it: marked magenta there. Ctrl+S, which no widget takes,
# goes to the window's KEY handler: the notes' titles. Two pictures
# (the frame may follow its log line), then Escape closes it.
if [ "$ARCH" = aarch64 ]; then NOTES_X=264; NOTES_Y=214; else NOTES_X=296; NOTES_Y=246; fi
SKETCH_X=$((NOTES_X + 1 + 216))
SKETCH_Y=$((NOTES_Y + 23 + 252))
# On the PC, view (above) has ended already: its `q` (gui64-stall-1)
# gave the terminal's shell, which the menu's start goes through, its
# prompt back. (k275-capi-1 ended view here with Escape, before
# gui64-stall-1's `q` - one Escape too many, typed into the shell:
# taken out in stack-night-1.)
steps="$steps ctrl-esc see:menu,opened $(keys 'notes') see:\"notes\":,Notes,-,chosen,Notes ret see:menu:,start,notes see:[notes],window,open"
steps="$steps tab $(keys 'shop') kp_enter see:[notes],new,note,3:,shop"
steps="$steps $(keys 'milk') kp_enter $(keys 'eggs') see:[notes],note,3,has,2,lines,and,8,chars"
# The PC's arrow is in the middle again since the display's crash (go
# above still counts from where it was before: its first run here
# clicked at (386, 402), not on the sketch).
[ "$ARCH" = x86_64 ] && X=512 && Y=384
go $((SKETCH_X + 100)) $((SKETCH_Y + 40)); steps="$steps $MOVES $(click) see:[notes],sketch,pressed,at,x,100,y,40"
steps="$steps ctrl-s see:[notes],3,notes:,Welcome,/,Ideas,/,shop see:[notes],kept,3,notes !screendump,$LOG.notes.ppm !screendump,$LOG.notes-b.ppm"
# Copy and paste in C (k275-capi-2): the text view still has the focus
# (the sketch takes none). Ctrl+A selects note 3's "milk\neggs", which
# Ctrl+Shift+C hands the display (9 bytes); Shift+Tab three times to the
# title field (Delete, New, then it), Ctrl+Shift+V there - one line, the
# line end a space - and Enter: note 4 is "milk eggs". Then the window's
# own handlers: Shift+Tab four times to the list (from note 4's text),
# Up to note 3, Ctrl+Shift+C copies its text through the window's COPY
# handler, Ctrl+Shift+V makes note 5 of it (PASTE), and Ctrl+Shift+X
# cuts note 5 (CUT: copied, then deleted). Ctrl+S then lists four.
# Each wait is next: - "copied 9 bytes", "pasted 9 bytes" and "note 3:
# shop" (in "new note 3: shop") are in the log from earlier steps.
steps="$steps ctrl-a ctrl-shift-c next:copied,9,bytes,from,window"
steps="$steps shift-tab shift-tab shift-tab ctrl-shift-v next:pasted,9,bytes,into,window kp_enter next:[notes],new,note,4:,milk,eggs"
steps="$steps shift-tab shift-tab shift-tab shift-tab up next:[notes],note,3:,shop ctrl-shift-c next:[notes],copied,note,3:,9,bytes"
steps="$steps ctrl-shift-v next:[notes],pasted,9,bytes,as,note,5 ctrl-shift-x next:[notes],deleted,note,5:,Pasted,5"
steps="$steps ctrl-s next:[notes],4,notes:,Welcome,/,Ideas,/,shop,/,milk,eggs next:[notes],kept,4,notes"
steps="$steps esc see:[notes],closed"

# The limits (K125, k125-lock-1) - last: they open windows. A program
# may have 3 windows open (the setting, watched by the display): `counter
# windows 5` gets its own two more, and its fourth is refused, with why.
# The last one opened has the focus, and the highest number: Alt+Tab goes
# round from it to 6, then the terminal, 7. A second counter has a door
# of its own, so its window opens all the same - last, with the focus; it
# asks to cover the screen - refused, its manifest does not say
# `fullscreen`. Then the user's Super+F does it for that window (a main
# counter window: the extra ones' events are not read), and
# Ctrl+Alt+Delete leaves it (Escape back). Nothing typed after: the
# focus is counter's.
# First the focus back to the terminal's shell, 7. On the PC it has it
# already: view ended with `q` (gui64-stall-1) and notes closed above,
# and a closed window's focus goes to the top of the stack - the
# terminal, raised by the Alt+Tab before view. (k125-lock-1 closed view
# here with Alt+F4: in the stack, with view and notes gone, that would
# close the terminal - stack-night-1.) On AArch64 the top is pcounter
# (j99-system-1), the highest window, 9: Alt+Tab goes round by number to
# 6, then 7.
if [ "$ARCH" = aarch64 ]; then
    steps="$steps alt-tab next:focus:,window,6 alt-tab next:focus:,window,7,\"terminal\""
fi
steps="$steps $(keys 'setting set desktop.window-limit 3') ret see:a,program,may,have,3,windows"
steps="$steps $(keys 'counter windows 5') spc shift-7 ret see:[counter],extra,window,4,refused"
steps="$steps alt-tab next:focus:,window,6 alt-tab next:focus:,window,7,\"terminal\""
steps="$steps $(keys 'counter fullscreen') spc shift-7 ret see:[counter],full,screen,refused"
steps="$steps meta_l-f see:covers,the,screen,(Super+F) see:[counter],covers,the,screen !screendump,$LOG.full.ppm"
steps="$steps ctrl-alt-delete see:no,longer,covers,the,screen,(Ctrl+Alt+Delete) esc next:back,to,the,windows"
# Files opens a file with a package's program (gaps-1): put-menu-package
# gives pcounter's package bin/video too (a copy of counter) and the disk
# /0films/clip.avi; no gui test disk has the system's video. Files from
# the menu, at the root, its first row 0films/ chosen: Enter goes in
# (".." and clip.avi), Down and Enter open clip.avi with `video`, found
# only in /system/bin, checked against its package's signed hash and
# given "windows" by its package's manifest: its window opens. Before
# gaps-1 Files said "video did not start: no such program on the disk".
# In stack-batch-2, with files-launch-1, Files asks the desk to open it
# and the terminal's shell starts video (J99's /system/bin start), so
# the line waited for is files-launch-1's "asked the desk to open".
steps="$steps ctrl-esc see:menu,opened $(keys 'fm') see:Files,-,chosen,Files ret see:menu:,start,fileman next:[fileman],window"
steps="$steps kp_enter next:[fileman],/0films:,2,entries down kp_enter next:[fileman],asked,the,desk,to,open,/0films/clip.avi,with,video next:[counter],window"
# Files opens a picture in view and a text in edit (files-launch-1):
# the disk has /0open (the root's second row, after gaps-1's 0films, in
# stack-batch-2: Down chooses it) with a.png and b.txt
# (put-open-files). Files from the menu; Enter goes into 0open (".."
# and the two files); Down and Enter open a.png: Files asks the desk
# (window request OpenPath), the desk the terminal's shell, which starts
# view with view's own manifest's rights - its window opens and shows
# the picture. Before, Files started it itself with no names at all,
# and no window came. Files may ask because its manifest says `opens`.
# q ends view; once the display has given the focus back to Files,
# Down and Enter open b.txt in edit the same way (edit says the path
# from the root without its '/': "opened 0open/b.txt").
steps="$steps ctrl-esc see:menu,opened $(keys 'fm') see:Files,-,chosen,Files ret see:menu:,start,fileman next:[fileman],window"
steps="$steps down kp_enter next:[fileman],/0open:,3,entries down kp_enter next:[fileman],asked,the,desk,to,open,/0open/a.png,with,view next:[view],/0open/a.png:"
steps="$steps q next:[view],closed next:focus:,window down kp_enter next:[fileman],asked,the,desk,to,open,/0open/b.txt,with,edit next:[edit],opened,0open/b.txt:"

echo "Booting $ARCH to open, click, type into, drag and close windows (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 90
else
    DISK="$DISK" SMP=1 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90
fi 2> "$LOG.waits"
# What the typer said (its waits that ran out), kept and shown. Every
# wait here is for a line the step must bring: one that runs out is a
# failure, not a warning - "never saw [counter] window" and a stall
# report came with nearly every boot, and the test still passed
# (gui64-stall-1).
# The one exception: on AArch64 the shell's own lines ("stty: reading
# N keys", "raw: ...") go to its window, not to the log, and those
# waits run out on purpose as the keys' pauses (shell_said below).
cat "$LOG.waits" >&2
grep -a 'never saw\|did not run\|stall' "$LOG.waits" | grep -av "never saw 'reading [12] keys'\|never saw 'raw: " > "$LOG.waits.bad"
[ -s "$LOG.waits.bad" ] && fail "a wait of the typer ran out: $(head -1 "$LOG.waits.bad") ($(wc -l < "$LOG.waits.bad") in all, in $LOG.waits)"

said '\[display\] window 1 "terminal" opened, 864x492 at \(141, 116\)' "the terminal is not where the test expects it (ui-polish-1: 71x24 cells beside the desktop's icons)"
said '\[display\] window 2 "counter" opened, 240x110 at \(200, 150\)' "counter's window did not open where expected"
said '\[counter\] window 2 open, 240x110' "counter did not say its window is open"
said '\[display\] focus: window 2 "counter"' "the new window did not get the focus"
said '\[display\] left button at \(265, 247\)' "the click on +1 was not at (265, 247)"
said '\[counter\] clicks: 1' "the click on +1 did not reach counter"
said '\[counter\] key \+' "the + key did not reach counter"
said '\[counter\] clicks: 2' "+ did not count"
said '\[counter\] key a' "the a key did not reach counter"
said '\[counter\] key code 30 down \(modifiers 0\)' "counter was not told the A key went down (K42)"
said '\[counter\] key code 30 up \(modifiers 0\)' "counter was not told the A key came up (K42)"
said '\[counter\] key code 42 down \(modifiers 1\)' "counter was not told Shift alone went down (K42)"
said '\[counter\] key code 42 up \(modifiers 0\)' "counter was not told Shift came up (K42)"
said '\[counter\] key code 29 down \(modifiers 2\)' "counter was not told Control alone went down (K42)"
said '\[counter\] key code 29 up \(modifiers 0\)' "counter was not told Control came up (K42)"
# Repeat (K116): b held 1.2 s - about 17 repeats after the first half
# second; at least 5, for a loaded host, and no more than 40 (the
# keyboard's own repeats, if a PS/2 one sent them, are dropped, so a key
# does not repeat twice over). Each repeat tells the window the key went
# down again; one up.
B_KEYS=$(grep -ac '\[counter\] key b' "$LOG")
B_DOWNS=$(grep -ac '\[counter\] key code 48 down' "$LOG")
B_UPS=$(grep -ac '\[counter\] key code 48 up' "$LOG")
[ "$B_KEYS" -ge 6 ] && [ "$B_KEYS" -le 41 ] || fail "b held for 1.2 s came $B_KEYS times, not 6 to 41: the display did not repeat it (K116)"
[ "$B_DOWNS" -eq "$B_KEYS" ] || fail "b came $B_KEYS times but counter was told it went down $B_DOWNS times (K116)"
[ "$B_UPS" -eq 1 ] || fail "counter was told b came up $B_UPS times, not once (K116)"
# The Enter that started counter went down in the terminal: counter is
# not told it came up (K116; seen in entry 151's first log). Counted, not
# just looked for: a counter may be typed to - an Enter down and up, both
# its own - and that is not this fault (focus-check-1).
ENTER_DOWNS=$(grep -ac '\[counter\] key code 28 down' "$LOG")
ENTER_UPS=$(grep -ac '\[counter\] key code 28 up' "$LOG")
[ "$ENTER_UPS" -le "$ENTER_DOWNS" ] || fail "counter was told Enter came up $ENTER_UPS times but went down $ENTER_DOWNS: a down went to the terminal (K116)"
said '\[counter\] wheel 1 at \(64, 74\)' "counter was not told the wheel turned up once, under the pointer at (265, 247) (K46)"
said '\[display\] focus: window 1 "terminal"' "the click on the terminal did not give it the focus"
said '\[counter\] lost the focus' "counter was not told it lost the focus"
said '\[shell\] line: "echo back"' "the shell did not get exactly the line typed after the focus came back"
said '\[counter\] copied "clicks: 2"' "counter did not copy what it shows when asked (K120)"
said '\[display\] copied 9 bytes from window 2 "counter"' "the display did not keep counter's copy (K120)"
said '\[display\] pasted 9 bytes into window 1' "the display did not paste into the terminal (K41)"
said '\[shell\] line: "echo clicks: 2"' "counter's text, pasted, did not reach the shell as if typed (K41)"
# term-16: pasted at the shell's prompt, bracketed - the shell's line
# editor asked for it by the mode (MODE_PASTE), and it reached the line.
said '\[term\] window 1: the paste bracketed' "a paste at the prompt was not bracketed: the shell's MODE_PASTE did not reach term (term-16)"
said '\[term\] copied 7 bytes' "the terminal did not copy its selection (K120)"
said '\[shell\] line: "echo Welcome"' "the terminal's selection, pasted, was not \"Welcome\" (K120)"
grep -aq '\[shell\] line: ".*[+a]echo back' "$LOG" && fail "keys typed into counter reached the shell"
said '\[display\] keyboard layout: dvorak' "the display did not take the Dvorak layout (K116)"
said '\[shell\] line: "echo dvorak"' "keys typed on Dvorak did not make \"echo dvorak\" (K116)"
said '\[display\] keyboard layout: us' "\"display layout us\", typed on Dvorak's keys, did not bring US back (K116)"
said '\[display\] keyboard layout: de' "the display did not take the German layout"
grep -aqF '[shell] line: "echo @€"' "$LOG" || fail "AltGr+Q and AltGr+E on the German layout did not make \"@€\" (k234-k232-rest-1)"
[ "$(grep -ac '\[display\] keyboard layout: us' "$LOG")" -ge 2 ] || fail "\"display layout us\", typed on German keys, did not bring US back"
said '\[wm\] asked to crash' "the window manager was not asked to crash"
said '\[init\] wm ended with code -?[0-9]+ - restarting it' "init did not start the window manager again"
said '\[display\] a window manager said hello: told it 2 windows' "the new window manager was not told the two windows"
# The focus stays where it was (the terminal's): a new manager is told
# the windows, and decides nothing about them.
sed -n '/a window manager said hello: told it 2 windows/,/window 1 moved to/p' "$LOG" | grep -aq 'focus: window 2' \
    && fail "the focus moved to counter when the new window manager was told the windows"
said '\[display\] window 1 moved to \(641, 366\)' "the terminal was not dragged to (641, 366)"
said '\[display\] window 2 minimised' "counter's minimise box did not put it away (K40)"
said '\[display\] window 2 restored' "counter's task bar button did not bring it back (K40)"
said '\[display\] window 2: its program is asked to draw at 300x150' "counter's grip did not ask for 300x150 (K40)"
said '\[counter\] resized to 300x150' "counter did not draw at its new size (K40)"
said '\[display\] window 2 resized to 300x150' "counter's window did not take its new size (K40)"
said '\[display\] window 2: its program is asked to close it' "the close box did not ask counter to close"
said '\[counter\] closed by its close box' "counter did not hear its close box"
said '\[display\] window 2 closed' "counter's window did not go"
# Its ghost (look-1): its last picture kept to fade and shrink where it
# was - made before its memory was let go.
said '\[display\] window 2 closing: ghost [0-9]+, [0-9]+x[0-9]+' "counter's window closed without its ghost (look-1)"
said '\[process\] [0-9]+ "counter" exited with code 0' "counter did not end cleanly"
said '\[shell\] line: "echo done"' "the keys did not go back to the shell after counter closed"
# Another terminal (K?-more-terminals): its own window and shell, the
# keys going there while it has the focus, and back when it is gone.
said '\[term\] another terminal 64x20, in window [0-9]+' "\"terminal\" did not open another terminal's window"
EXTRA=$(grep -aoE '\[term\] another terminal 64x20, in window [0-9]+' "$LOG" | head -n 1 | grep -oE '[0-9]+$')
said "\\[display\\] focus: window $EXTRA \"terminal\"" "the new terminal did not get the focus"
said '\[shell\] ready in another terminal \(process [0-9]+\)' "the new terminal's shell did not start"
FIRST=$(grep -aoE '\[shell\] line: "echo done" \(process [0-9]+\)' "$LOG" | grep -oE '[0-9]+\)$' | tr -d ')')
SECOND=$(grep -aoE '\[shell\] line: "echo two" \(process [0-9]+\)' "$LOG" | grep -oE '[0-9]+\)$' | tr -d ')')
[ -n "$SECOND" ] || fail "\"echo two\", typed into the new terminal, was not run"
[ "$SECOND" != "$FIRST" ] || fail "\"echo two\" was run by the first terminal's shell (process $FIRST), not the new one's"
said "\\[term\\] window $EXTRA: now 39x15, its text wrapped again" "the new terminal did not take 39x15 cells for its new size, its text wrapped again (K40, term-19)"
said "\\[display\\] window $EXTRA resized to 480x312" "the new terminal's window did not take its new size (K40)"
said "\\[term\\] window $EXTRA: told its size, 39x15" "stty size in the new terminal did not say 39x15 (K40)"
said '\[shell\] exit: this terminal.s shell ends' "\"exit\" did not end the new terminal's shell"
said "\\[term\\] window $EXTRA: its shell has ended - closing" "the new terminal did not close when its shell ended"
said "\\[display\\] window $EXTRA closed" "the new terminal's window did not go"
said "\\[shell\\] line: \"echo three\" \\(process $FIRST\\)" "the keys did not go back to the first shell after the new terminal closed"
# The panel (K119), the keys (K127), notifications and attention (K126),
# the trusted path (K125), high contrast and the magnifier (K127).
said '\[display\] menu opened' "a click on the system's name did not open the menu (K119)"
said '\[display\] menu: start counter, asked of the terminal.s shell' "the menu's second entry did not ask the shell for counter"
said '\[term\] asked to start counter: passed to the shell' "the terminal did not pass the menu's request on"
said '\[shell\] the panel asked for counter: "counter &"' "the shell did not start counter for the menu"
said '\[display\] key for the window manager: Cycle' "Alt+Tab did not reach the window manager"
said '\[display\] key for the window manager: Close' "Alt+F4 did not reach the window manager"
[ "$(grep -ac '\[counter\] closed by its close box' "$LOG")" -ge 2 ] || fail "Alt+F4 did not close the menu's counter"
said '\[display\] key for the window manager: Menu' "Ctrl+Escape did not open the menu"
said '\[display\] menu closed' "Escape did not close the menu"
said '\[display\] key for the window manager: KeyMove' "Alt+F7 did not start moving by keys (K127)"
said '\[display\] key for the window manager: Step\(1, 0\)' "an arrow did not move the window by keys (K127)"
said '\[display\] key for the window manager: EndKeys\(false\)' "Escape did not end moving by keys (K127)"
said '\[display\] key for the window manager: KeyResize' "Alt+F8 did not start resizing by keys (K127)"
# Two steps right with Enter, then two left: moved there, and back.
KEYED=$(grep -aoE '\[display\] window 1 moved to \([0-9]+, [0-9]+\)' "$LOG" | tail -n 2 | tr '\n' ' ')
echo "$KEYED" | grep -qE '\(([0-9]+), ([0-9]+)\) .*\(641, 366\) $' || fail "the terminal was not moved by keys and back to (641, 366) (K127): $KEYED"
# The terminal takes whole cells, so its window may not be the size
# asked for: check the asks - one bigger, then one smaller.
ASKS=$(grep -aoE '\[display\] window 1: its program is asked to draw at [0-9]+x[0-9]+' "$LOG" | tail -n 2 | grep -oE '[0-9]+x[0-9]+' | tr '\n' ' ')
set -- $ASKS
[ $# -eq 2 ] || fail "the terminal was not asked to resize twice by keys (K127): $ASKS"
[ "${1%x*}" -gt "${2%x*}" ] && [ "${1#*x}" -gt "${2#*x}" ] || fail "resizing by keys did not grow, then shrink, the terminal (K127): $ASKS"
said '\[display\] notification: hello from the panel' "notify's text was not shown (K126)"
said '\[counter\] asked for attention' "counter did not ask for attention"
said '\[display\] window [0-9]+ "counter" asks for attention' "the display did not mark counter's button (K126)"
said "\[display\] Ctrl\+Alt\+Delete: the system's own screen" "Ctrl+Alt+Delete did not bring up the system's screen (K125)"
said '\[display\] the system.s screen: a passphrase chosen: the screen is locked' "the passphrase chosen twice did not lock the screen"
said '\[display\] the system.s screen: not the passphrase: still locked' "a wrong passphrase did not keep the screen locked"
said '\[display\] the system.s screen: unlocked' "the passphrase did not unlock the screen"
grep -aE '\[shell\] line: "(abc|x|l|echo z|z)"' "$LOG" && fail "keys typed on the system's screen reached the shell"
# k125-lock-1: the waits after wrong guesses, and Super+L.
said '\[display\] the system.s screen: too soon after a wrong one: not checked - [0-9]+ s left' "a guess right after a wrong one was checked (k125-lock-1)"
said '\[display\] Super\+L: lock' "Super+L did not lock (k125-lock-1)"
[ "$(grep -ac "the system.s screen: unlocked" "$LOG")" -ge 2 ] || fail "the screen locked by Super+L was not unlocked by the passphrase (k125-lock-1)"
# The limits (k125-lock-1): each counter through its own door.
said '\[display\] program door [0-9]+: at most [0-9]+ windows, may cover the screen: no' "no program was given a door of its own (k125-lock-1)"
said '\[display\] a program may have 3 windows open, a user.s session 12 \(desktop.window-limit\)' "the display did not take the window limit's setting (k125-lock-1)"
said '\[counter\] extra window 3 open' "counter's third window was not opened (k125-lock-1)"
said '\[counter\] extra window 4 refused: a program may have at most 3 windows open \(desktop.window-limit\)' "a program's fourth window was not refused, with why (k125-lock-1)"
said '\[display\] a window refused: a program may have at most 3 windows open' "the display did not say it refused the window (k125-lock-1)"
grep -aq '\[counter\] extra window 5 open' "$LOG" && fail "a program opened more windows than its limit (k125-lock-1)"
said '\[counter\] asked to cover the screen' "counter did not ask to cover the screen"
said '\[display\] window [0-9]+ "counter": full screen refused' "the display did not refuse full screen without the permission (k125-lock-1)"
said '\[counter\] full screen refused' "counter was not told full screen was refused (k125-lock-1)"
said '\[display\] window [0-9]+ "counter[^"]*" covers the screen \(Super\+F\)' "Super+F did not make the window cover the screen (k125-lock-1)"
said '\[counter\] covers the screen' "counter was not told it covers the screen (k125-lock-1)"
said '\[display\] window [0-9]+ no longer covers the screen \(Ctrl\+Alt\+Delete\)' "Ctrl+Alt+Delete did not leave full screen (k125-lock-1)"
grep -a 'ctrl-alt-delete\|\[counter\] key code 111' "$LOG" | grep -aq counter && fail "a window was told of Ctrl+Alt+Delete"
said '\[term\] window 1: zoom: DejaVu Sans Mono 20 pixels per em, cells 12x25' "Ctrl+= did not zoom the terminal to DejaVu Sans Mono (K272)"
said '\[term\] window 1: zoom: the bitmap font, cells 12x20' "Ctrl+0 did not bring the bitmap font back (K272)"
# term-13: each zoom kept for the next start, in the machine's settings
# (settingsd writes /etc/settings.new, then renames it over the file).
said '\[settings\] terminal.zoom=20' "Ctrl+= did not keep the zoom in the settings (term-13)"
said '\[settings\] terminal.zoom=bitmap' "Ctrl+0 did not keep the bitmap font in the settings (term-13)"
# term-15: the panes' layout kept for the next start - after Ctrl+Shift+T,
# two tabs (panes 0 and 1), the second shown.
said '\[settings\] terminal.layout=1:5000,5001' "Ctrl+Shift+T's two tabs were not kept in the settings (term-15)"
grep -aq '\[settings\] could not write' "$LOG" && fail "the settings service could not write its file (term-13)"
said '\[term\] found "printf"' "Ctrl+Shift+F did not find printf in the terminal (K274)"
said '\[term\] window 1: pane 1 opened, [0-9]+x[0-9]+, in tab 2 of 2' "Ctrl+Shift+T did not open a tab with a shell (K271)"
said '\[shell\] line: "echo in tab two"' "the new tab's shell did not get its keys (K271)"
said '\[shell\] started in /bin' "the pane split from a shell in /bin did not start there (shell-16)"
# term-18: the tab's shell told its terminal it is in /bin, and the
# terminal kept it as pane 1's directory. A directory is private (home
# paths): settingsd logs only its length (settings-private-1) - "/bin"
# is 4 bytes - and never the path itself.
said '\[settings\] terminal\.directory\.1=\(4 bytes, private\)' "the terminal did not keep pane 1's directory, /bin, or settingsd logged it other than as private (term-18, settings-private-1)"
grep -aq '\[settings\] terminal\.directory\.[0-9]*=/' "$LOG" && fail "settingsd logged a terminal's directory in full (settings-private-1)"
said '\[term\] window 1: tab 1 of 2' "Ctrl+Page Up did not go to the first tab (K271)"
said '\[term\] window 1: pane 2 opened, [0-9]+x[0-9]+, in tab 2 of 2' "Ctrl+Shift+D did not split the tab (K271)"
said '\[term\] window 1: asked for a pane below this one' "Ctrl+Shift+E did not ask for a pane below (term-4)"
# Pane 3 below pane 2: as wide, about half as tall.
python3 -I -c '
import re, sys
log = open(sys.argv[1], "rb").read().decode("latin-1")
size = {int(p): (int(c), int(r)) for p, c, r in re.findall(r"\[term\] window 1: pane (\d) opened, (\d+)x(\d+), in tab 2", log)}
two, three = size.get(2), size.get(3)
ok = two and three and three[0] == two[0] and 2 * three[1] <= two[1] + 1
print("panes 2 and 3 (term-4):", two, three)
sys.exit(0 if ok else 1)
' "$LOG" || fail "Ctrl+Shift+E did not split pane 2 top and bottom (term-4)"
said "\\[term\\] window 1: pane 3's shell has ended - its pane closes" "the lower pane's shell's exit did not close it (term-4)"
said "\\[term\\] window 1: pane 1's shell has ended - its pane closes" "exit in the pane whose shell opened the others did not close it (term-5)"
said '\[term\] window 1: pane 1 closed' "Ctrl+Shift+W did not close the tab's last pane (K271)"
said '\[shell\] the terminal is gone: SIGHUP to the foreground job \(1 programs\)' "closing a pane did not send SIGHUP to its foreground job (stop-1)"
said '\[shell\] a hang-up: HUP.s trap ran' "closing a pane did not run its shell's HUP trap (stop-1)"
said '\[display\] notification: hup in the pane' "the HUP trap's command did not run (stop-1)"
said '\[term\] window 1: light theme on' "display theme light did not reach the terminal (term-4)"
said '\[term\] window 1: light theme off' "display theme dark did not reach the terminal (term-4)"
said '\[display\] subpixel text bgr - told to [1-9][0-9]* windows' "display text bgr did not reach the display (m8-small-1)"
said '\[term\] window 1: subpixel text bgr' "display text bgr did not reach the terminal (m8-small-1)"
said '\[term\] window 1: subpixel text grey' "display text grey did not reach the terminal (m8-small-1)"
said '\[display\] sticky keys: Shift latched' "a Shift let go alone with sticky keys on was not said latched (K127, m8-small-1)"
said '\[display\] sticky keys: Shift locked' "a Shift let go alone twice was not said locked (K127, m8-small-1)"
said '\[display\] sticky keys: Shift off' "a locked Shift pressed again was not said let go (K127, m8-small-1)"
if [ "$ARCH" != aarch64 ]; then
    said "\\[display\\] a keyboard's driver started: 2 keys held let go" "kbd's restart did not let go of the Shift held across it and F12 (K285, small-display-1)"
    said '\[shell\] line: "echo held"' "a Shift held across kbd's restart was still down after it (K285, small-display-1)"
fi
said '\[display\] mouse keys speed fastest' "display mousekeys speed 4 did not reach the display (K127, m8-small-1)"
said '\[settings\] desktop.access=mousespeed-4' "mouse keys' speed was not kept (K127, m8-small-1)"
light_cells() {
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
print(sum(1 for i in range(0, len(pixels) - 2, 3) if pixels[i:i + 3] == b"\xf4\xf6\xfa"))
' "$1"
}
pale=$(light_cells "$LOG.light.ppm"); before=$(light_cells "$LOG.contrast-off.ppm")
echo "the terminal's light theme (term-4): $pale pale pixels, $before before"
[ "$pale" -ge 100000 ] || fail "the light theme did not draw the terminal pale (term-4): $pale pixels"
[ "$before" -lt 1000 ] || fail "the dark theme's picture has the light theme's background (term-4): $before pixels"
accent_cells() {
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
print(sum(1 for i in range(0, len(pixels) - 2, 3) if pixels[i:i + 3] == bytes.fromhex(sys.argv[2])))
' "$1" "$2"
}
said '\[display\] accent #2b6cb0 \(blue\), told to [1-9][0-9]* windows' "display accent blue did not reach the display (look-1)"
said '\[display\] accent #e8a838 \(amber\), told to [1-9][0-9]* windows' "display accent amber did not bring the amber back (look-1)"
blue=$(accent_cells "$LOG.accent.ppm" 2b6cb0); blue_before=$(accent_cells "$LOG.contrast-off.ppm" 2b6cb0)
echo "the accent (look-1): $blue blue pixels, $blue_before before"
[ "$blue" -ge 300 ] || fail "display accent blue did not draw the start button and the focused title bar blue (look-1): $blue pixels"
[ "$blue_before" -lt 50 ] || fail "the amber picture already had the blue accent's colour (look-1): $blue_before pixels"
# The cursor's theme (look-2): in the dark one at size 2 the pure white
# pixels - nothing else on this screen is pure white (check-pointer.py's
# rule) - are its outline, where wholly covered (its edges are mixed):
# a box taller than the plain arrow (19 rows), with pure black inside it
# (the first run: 39 white in 12x21, 38 black).
said '\[display\] themes: the cursor dark at size 2; the icons thetaaj' "display cursor dark 2 did not reach the display (look-2)"
said '\[display\] themes: the cursor dark at size 2; the icons mono' "display icons mono did not reach the display (look-2)"
said '\[display\] themes: the cursor thetaaj at size 1; the icons thetaaj' "the default cursor and icons did not come back (look-2)"
python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
white = [(i // 3 % width, i // 3 // width) for i in range(0, width * height * 3, 3) if pixels[i:i + 3] == b"\xff\xff\xff"]
if not white:
    sys.exit("no cursor outline (pure white) on the screen")
xs, ys = [x for x, _ in white], [y for _, y in white]
left, top, right, bottom = min(xs), min(ys), max(xs), max(ys)
black = sum(1 for y in range(top + 1, bottom) for x in range(left + 1, right) if pixels[(y * width + x) * 3:(y * width + x) * 3 + 3] == b"\0\0\0")
print("the dark cursor (look-2): %d white outline pixels in %dx%d at (%d, %d), %d black inside" % (len(white), right - left + 1, bottom - top + 1, left, top, black))
if not (bottom - top + 1 >= 20 and right - left + 1 <= 40 and bottom - top + 1 <= 40 and black >= 20):
    sys.exit("not the dark cursor at size 2")
' "$LOG.cursor.ppm" || fail "display cursor dark 2 did not draw the dark cursor at size 2 (look-2, $LOG.cursor.ppm)"
# The same picture's counter, without the focus beside the terminal
# (look-1's shadows and corners): its shadow the lighter one, its top
# corners rounded and anti-aliased (look-check.py says what it found).
python3 -I "$HERE/look-check.py" "$LOG.accent.ppm" || fail "the window without the focus is not drawn as look-1 draws it (look-check.py, $LOG.accent.ppm)"
# The panel frosted (look-1): made once, the band's colour over the
# blurred wallpaper - few of its pixels the solid band's exact colour
# (0e1528, the dark theme's), where transparency off draws many.
said '\[display\] the panel frosted: [0-9]+x[0-9]+, its colour at [0-9]+ of 255' "the panel was not frosted (look-1)"
said '\[display\] transparency off' "display transparency off did not reach the display (look-1)"
said '\[display\] transparency on' "display transparency on did not reach the display (look-1)"
band_cells() {
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width, height = map(int, size.split())
rows = min(height // 12, 40) - 1
print(sum(1 for y in range(rows) for x in range(width) if pixels[3 * (y * width + x):3 * (y * width + x) + 3] == bytes.fromhex("0e1528")))
' "$1"
}
frosted=$(band_cells "$LOG.accent.ppm"); solid=$(band_cells "$LOG.solid.ppm")
echo "the panel (look-1): $frosted pixels of the solid band's colour frosted, $solid with transparency off"
[ "$solid" -ge 10000 ] || fail "transparency off did not draw the panel solid (look-1): $solid pixels of its colour"
[ "$frosted" -lt $((solid / 4)) ] || fail "the panel was not frosted (look-1): $frosted pixels of the solid colour, $solid solid"
said '\[term\] window 1: pane 1 closed' "Ctrl+Shift+W did not close the tab's pane (K271)"
said "\\[term\\] a mouse report for the program: press of button 0 at column [0-9]+, row [0-9]+, xterm's form" "a click did not come to the program as xterm's mouse report (K273)"
said "\\[term\\] a mouse report for the program: release of button 0 .*xterm's form" "a release did not come to the program as xterm's mouse report (K273)"
# stty raw 2 ends only when it has read both: after the release's report.
awk '/a mouse report for the program: release/ { r = 1 } r && /ran "stty raw 2"/ { found = 1 } END { exit !found }' "$LOG" || fail "stty raw 2 did not end with the click's two reports (K273)"
said '\[display\] notification: bye from the trap' "a terminal's shell ended without running its EXIT trap (shell-6)"
said '\[term\] found "printf": line [0-9]+ of [0-9]+, column [0-9]+, [1-9][0-9]* in sight' "the search's matches in sight were not counted for highlighting (term-10)"
said '\[term\] window [0-9]*: pane 2 has the keys \(Right\)' "Ctrl+Shift+Right did not give pane 2 the keys (term-9)"
grep -ac 'pane 1 has the keys (Left)' "$LOG" | grep -qx 1 || fail "Ctrl+Shift+Left gave pane 1 the keys other than once: at the window's edge the keys stay (term-9)"
said '\[term\] window [0-9]*: split 0 moved to' "Alt+Shift+Right did not move the line between the panes (term-11)"
[ "$(grep -ac '\[term\] window [0-9]*: split 0 moved to' "$LOG")" -eq 2 ] || fail "Alt+Shift+Right and Left did not each move the line once (term-11)"
first=$(grep -a '\[term\] window [0-9]*: split 0 moved to' "$LOG" | head -1 | sed 's/.* of \([0-9]*\) pixels.*/\1/')
back=$(grep -a '\[term\] window [0-9]*: split 0 moved to' "$LOG" | tail -1 | sed 's/.*moved to \([0-9]*\) of.*/\1/')
# Back at 50%: the even split's size, rounded as `split_at` rounds.
[ -n "$first" ] && [ "$back" = "$(( (first + 1) / 2 ))" ] || fail "Alt+Shift+Left did not put the line back in the middle ($back of $first pixels) (term-11)"
said '\[term\] window [0-9]*: pane [0-9]* answered a report \(4 bytes\)' "the terminal did not answer CSI 5 n (term-6)"
# What the shell says of the bytes is in the PC's log alone: on AArch64
# the log is a screen too, and a shell with a window of its own writes
# there only (`tell`). Its waits for "reading" and "raw:" run out there,
# and are the pauses the keys need (night-b8: never booted before).
shell_said() { [ "$ARCH" = aarch64 ] || said "$1" "$2"; }
shell_said 'raw: 1b 5b 30 6e' "the shell did not read the terminal's answer to CSI 5 n, ESC [ 0 n (term-6)"
shell_said 'raw: 1b 4f 41' "Up did not come as ESC O A after CSI ? 1 h (term-6)"
shell_said 'raw: 1b 4f 4d' "the keypad's Enter did not come as ESC O M after ESC = (term-12)"
said '\[term\] window [0-9]+: every move of the pointer asked for' "the terminal did not ask for the pointer's moves for 1003 (term-8)"
shell_said 'raw: 1b 5b 4d 43' "a move with no button held did not reach the program as a 1003 report (term-8)"
said '\[term\] window [0-9]+: every move of the pointer no longer asked for' "the terminal did not give the pointer's moves back after 1003 was reset (term-8)"
said '\[display\] the shape: corners 8 shadow 1' "setting pack load daylight did not reach the display's shadows (look-1)"
[ "$(grep -ac '\[display\] light theme on' "$LOG")" -ge 2 ] || fail "setting pack load daylight did not turn the light theme on (look-1)"
# The setting program's own lines: on AArch64 its output goes only to the
# screen (shell_said, above).
shell_said 'setting: the pack is refused, nothing changed: line 3: a value out of range' "a pack with shadow = 9 was not refused whole (look-1)"
shell_said 'name = Day' "setting pack save did not write the look as a pack (look-1)"
said '\[display\] the shape: corners 8 shadow 2' "setting pack load thetaaj did not bring the shadows back (look-1)"
said '\[display\] high contrast on' "display contrast on did nothing"
said '\[display\] menu search "fm": Files - chosen Files' "typing in the open menu did not search its programs by name or program (K233, ui-polish-1)"
# Files' Open (files-launch-1): each program asked of the desk, started
# by the shell with its own rights - its window open, its file read.
said '\[display\] window [0-9]+ asked to open /0open/a\.png: asked of the terminal.s shell' "Files did not ask the desk to open the picture (files-launch-1)"
shell_said '\[shell\] the panel asked to open /0open/a\.png' "the shell was not asked to open the picture Files opened (files-launch-1)"
said '\[view\] /0open/a\.png: [0-9]+x[0-9]+, shown at [0-9]+x[0-9]+ in window [0-9]+' "view did not show the picture Files opened (files-launch-1)"
said '\[edit\] opened /?0open/b\.txt: [0-9]+ lines, 23 bytes' "edit did not open the text Files opened (files-launch-1)"
said '\[display\] program door [0-9]+: at most [0-9]+ windows, may cover the screen: no, may ask to open files' "Files' door was not given its manifest's opens (files-launch-1)"
grep -aq 'asked to open .*refused' "$LOG" && fail "the desk refused Files' open: $(grep -a 'asked to open .*refused' "$LOG" | head -1) (files-launch-1)"
# stack-batch-2: the shell starts the program Files named (one table,
# gui::launcher::opener) - a film in video, not edit - and adds each
# such program to its jobs without panicking (the list was borrowed).
shell_said '\[shell\] the terminal asked to open /0films/clip\.avi: video started' "the shell did not open the film Files opened in video (stack-batch-2)"
shell_said '\[shell\] the terminal asked to open /0open/b\.txt: edit started' "the shell did not open the text Files opened in edit (stack-batch-2)"
grep -aq 'panicked at user/src/bin/shell.rs' "$LOG" && fail "the shell panicked: $(grep -a 'panicked at user/src/bin/shell.rs' "$LOG" | head -1) (stack-batch-2)"
said '\[display\] menu search "zz": nothing - chosen none' "a search that matches nothing did not say so (K233)"
# Notes and Package counter, the notes package's entry (k275-capi-1)
# and pcounter's (j99-system-1), after the system's five - if the menu
# had read /system/apps by then: a read not answered in a fifth of a
# second leaves the five until a later opening. Both come from the same
# read, so both or neither.
# The system's optional entries whose programs this disk has in /bin
# (ui-polish-1: edit, view and mail, and on the PC the APP_PROGRAMS
# clock and calendar), told by the first shell through
# desktop.installed - by group, then name - then the packages' (both in
# no group). The shell's own line is in the PC's log only.
# And Video player (gaps-1): pcounter's package carries bin/video too
# (put-menu-package), so /system/bin lists it - an optional entry shown
# for a package's program (ui-polish-1) - from the same read as the
# packages' entries: with them, or neither. Counted in the menu's line.
# The shell's own list may name video too: it looks in /system/bin as
# well (`tell_installed`), so when packages has put pcounter's package
# at /system before the shell's first look, video is found there - "edit,
# view, clock, calendar, video, mail", in stack-batch-2's second test64
# ("[packages] in use at /system" first); alone, the shell looked first.
if [ "$ARCH" = aarch64 ]; then
    INSTALLED='edit, view(, video)?, mail'; OPTIONAL_ROWS='Editor, Pictures(, Video player)?, Mail'; MENU_ENTRIES=11; OPTIONAL_COUNT=4
else
    INSTALLED='edit, view, clock, calendar(, video)?, mail'; OPTIONAL_ROWS='Calendar, Clock, Editor, Pictures(, Video player)?, Mail'; MENU_ENTRIES=13; OPTIONAL_COUNT=6
fi
shell_said "\\[shell\\] the menu.s optional programs: $INSTALLED \\(told\\)" "the shell did not tell the display the optional programs in /bin (ui-polish-1)"
said "\\[display\\] installed programs \\(from the shell\\): $INSTALLED[[:space:]]*\$" "the display did not take the installed programs from desktop.installed (ui-polish-1)"
# Then the power group at the foot of the rows shown (desktop-basics-1):
# Lock, Sleep where the machine can suspend, Restart, Shut down.
said "\\[display\\] menu search \"\": Terminal, Counter, Calculator, Files, Settings, $OPTIONAL_ROWS(, Notes, Package counter)?, Lock(, Sleep)?, Restart, Shut down - chosen Counter" "Down did not choose the next program in the menu (K233), or the optional and packages' entries were not after the system's (K275, ui-polish-1), or the power group not at the foot (desktop-basics-1)"
said '\[display\] menu: start calc, asked of the terminal' "Enter in the menu's search did not start the program it found (K233)"
said '\[calc\] window [0-9]+ open' "calc's window did not open after Enter in the menu's search (K233)"
# A package's program from the menu (j99-system-1): its entry read from
# /system/apps, the program started from /system/bin, signed by its
# package, and given the windows its package's manifest names.
said "\\[display\\] menu: $MENU_ENTRIES entries, 2 from /system/apps, $OPTIONAL_COUNT of the system.s optional ones" "the menu did not read the packages' entries (notes', pcounter's) from /system/apps (K275), or lacks the optional ones (ui-polish-1)"
said '\[display\] menu search "pack": Package counter - chosen Package counter' "the menu's search did not find the package's entry"
said '\[display\] menu: start pcounter, asked of the terminal' "Enter on the package's entry did not ask for pcounter"
said '\[shell\] pcounter: /system/bin/pcounter, signed by its package' "the shell did not start pcounter from /system/bin, signed by its package (J99)"
grep -aq '\[shell\] pcounter is not signed' "$LOG" && fail "pcounter was started with no names: $(grep -a '\[shell\] pcounter is not signed' "$LOG" | head -1)"
sed -n '/menu: start pcounter/,$p' "$LOG" | grep -aqE '\[counter\] window [0-9]+ open' || fail "pcounter's window did not open: its package's manifest's windows were not given (J99)"
said '\[display\] zoom 2' "display zoom 2 did nothing"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
# The pictures: the notification's box at the top right under the
# panel (its foot at 40 since ui-polish-1); the magnifier, every desktop
# pixel a 2x2 square.
for picture in panel contrast contrast-off zoom zoom-b zoom-c; do [ -s "$LOG.$picture.ppm" ] || fail "no picture of the screen: $picture"; done
# In any of the three pictures (taken one after another, above).
drawn=0
for picture in panel panel-b panel-c; do
    [ -s "$LOG.$picture.ppm" ] || continue
    python3 -I "$HERE/check-pixels.py" "$LOG.$picture.ppm" \
        "636,48=E8A838:the notification's amber edge (K126)" \
        "640,80=101830:the notification's navy inside" && { drawn=1; break; }
done
[ $drawn = 1 ] || fail "the notification is not drawn where it should be, in any of three pictures"
python3 -I -c '
import sys
# The pointer is drawn at its size times the zoom, smooth (look-2), not
# in squares: the squares that are not one colour may be only in one
# box no bigger than it (the smallest at zoom 2: 40 pixels, 48 with
# the grid of squares).
def torn(path):
    data = open(path, "rb").read()
    magic, size, depth, pixels = data.split(b"\n", 3)
    width, height = map(int, size.split())
    row = width * 3
    box = None
    for y in range(0, height, 2):
        top, under = pixels[y * row:(y + 1) * row], pixels[(y + 1) * row:(y + 2) * row]
        for x in range(0, row, 6):
            if top[x:x + 6] != under[x:x + 6] or top[x:x + 3] != top[x + 3:x + 6]:
                at = (x // 3, y)
                box = (at[0], at[1], at[0], at[1]) if box is None else (min(box[0], at[0]), min(box[1], at[1]), max(box[2], at[0]), max(box[3], at[1]))
    if box and (box[2] - box[0] + 2 > 48 or box[3] - box[1] + 2 > 48):
        return "%s: the 2x2 squares from (%d, %d) to (%d, %d) are not one colour each - more than the pointer" % ((path,) + box)
    if box:
        print("zoom: %s: squares not one colour only in %dx%d at (%d, %d): the pointer" % (path, box[2] - box[0] + 2, box[3] - box[1] + 2, box[0], box[1]))
    return None
said = [torn(path) for path in sys.argv[1:]]
if all(said):
    sys.exit("; ".join(said))
for why in filter(None, said):
    print("zoom: torn, and another picture whole: " + why)
' "$LOG.zoom.ppm" "$LOG.zoom-b.ppm" "$LOG.zoom-c.ppm" || fail "zoom 2 did not show every desktop pixel as a 2x2 square in any of three pictures (K127)"

red_cells() {
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
print(sum(1 for i in range(0, len(pixels) - 2, 3) if pixels[i:i + 3] == b"\xcd\x00\x00"))
' "$1"
}
red=$(red_cells "$LOG.contrast-off.ppm"); dark=$(red_cells "$LOG.contrast.ppm")
echo "the terminal's red cells (K269): $red pixels in colour, $dark in high contrast"
[ "$red" -ge 100 ] || fail "printf's red cells are not drawn red (K269): $red pixels"
[ "$dark" -eq 0 ] || fail "high contrast shows a program's colours (K269): $dark red pixels"
# K204: the display crashed on purpose; counter's window came back.
said '\[display\] asked to crash: ending, for init to start it again' "display crash did not end the display (K204)"
said '\[init\] display ended with code 1 - restarting it' "init did not start the display again (K204)"
said '\[display\] window [0-9]+ "counter" kept across the restart: 240x110 at \(-?[0-9]+, [0-9]+\)' "counter's window did not come back with the new display (K204)"
said '\[term\] the display was replaced' "the terminal did not open its window on the new display"
# The display's state kept (desktop-19): high contrast on, as it was at
# the crash, and the pointer's acceleration as set at the start (0 on
# x86_64; AArch64's tablet keeps the default, 1).
[ "$ARCH" = aarch64 ] && accel=1 || accel=0
said "\\[display\\] session kept across the restart: contrast 1, light 0, reader 0, zoom 1, acceleration $accel, desktop 1" "the display's own state (high contrast, acceleration) did not survive its restart (desktop-19)"
AFTER=$(sed -n '/kept across the restart/,$p' "$LOG")
# The line typed after the restart went to the terminal: its window is
# 7, and it had the focus before counter heard high contrast go off.
echo "$AFTER" | grep -aqE '\[term\] the display was replaced: [0-9]+ lines shown again in window 7([^0-9]|$)' || fail "the terminal's window after the restart is not 7, as the test's Alt+Tabs expect (desktop-19)"
echo "$AFTER" | python3 -I -c '
import sys
lines = sys.stdin.read().splitlines()
focus = next((n for n, line in enumerate(lines) if "[display] focus: window 7 \"terminal\"" in line), None)
off = next((n for n, line in enumerate(lines) if "[counter] high contrast off" in line), None)
if focus is None:
    sys.exit("never")
if off is not None and off < focus:
    sys.exit("late")
' || fail "the terminal did not get the focus after the restart before \"display contrast off\" was typed (desktop-19): the line went elsewhere"
echo "$AFTER" | grep -aq '\[counter\] high contrast on' || fail "counter was not told the new display's high contrast (desktop-19)"
echo "$AFTER" | grep -aq '\[counter\] asked to draw again' || fail "counter was not asked to draw again after the restart (K204, desktop-19's Event::Redraw)"
echo "$AFTER" | grep -aq '\[counter\] high contrast off' || fail "counter did not hear high contrast turned off after the restart (desktop-19)"
echo "$AFTER" | grep -aq '\[counter\] key +' || fail "counter's kept window did not get the + typed after the restart (K204)"
echo "$AFTER" | grep -aqE '"counter" exited|\[counter\].*no window' && fail "counter ended with the display: its window was not kept (K204)"

[ -s "$LOG.ppm" ] || fail "no picture of the screen"
[ -s "$LOG.end.ppm" ] || fail "no picture of the screen before the display crashed"
# The terminal's title bar, amber (it has the focus), where it was
# dragged; the desktop's gradient where counter was; the arrow on
# where the new terminal's grip was let go (K40), and nowhere else.
# The two desktop pixels below are the desktop's exact colour only if
# no window's frame - nor its shadow (K231), which falls up to 8 pixels
# right of and below its frame, never left or above - lies over them.
# At the picture the only window is the terminal (1), dragged to
# (641, 366): both points are left of it. So, first: every other window
# closed before the picture, and window 1 last moved where those points
# stay clear - otherwise the colour check would test the wrong thing.
sed -n '1,/\[display\] asked to crash/p' "$LOG" | python3 -I -c '
import re, sys
# Up to the picture: the counter for the crash, window 6, is started
# right after it, and stays (counted as open here, it failed every run:
# night-b8).
log, _, _ = sys.stdin.read().rpartition("[shell] line: \"counter &\"")
opened = set(re.findall(r"\[display\] window (\d+) \"[^\"]*\" opened", log))
closed = set(re.findall(r"\[display\] window (\d+) closed", log))
left = sorted(opened - closed - {"1"})
moves = re.findall(r"\[display\] window 1 moved to \((-?\d+), (-?\d+)\)", log)
if left:
    sys.exit("windows open at the picture besides the terminal: " + ", ".join(left))
if not moves:
    sys.exit("the terminal was never moved")
x, y = map(int, moves[-1])
for (px, py) in ((320, 228), (180, 300)):
    if not (px < x or py < y):
        sys.exit("the terminal at (%d, %d), or its shadow, may cover (%d, %d)" % (x, y, px, py))
' || fail "the desktop pixels checked are not clear of every window and its shadow"
python3 -I "$HERE/check-pixels.py" "$LOG.end.ppm" \
    "900,377=EEB449:the terminal's title bar, dragged (its amber gradient, 11 rows down)" \
    "320,228=0F2947:the wallpaper where counter was" \
    "180,300=0F2643:the wallpaper where the terminal was" \
    "300,20=2A385A:the terminal's task bar button, lit: it has the focus (K40)" \
    "414,20=0E1528:the panel where counter's button was (K40)" || fail "the windows are not drawn where they should be"
python3 -I "$HERE/check-pointer.py" "$LOG.end.ppm" 707 511 || fail "the arrow is not where the pointer is"

# The wallpaper (K231): given by view's w, the desk below the band
# (from row 64, below the panel and then some) changed in most of its pixels not under a window;
# taken away by W, the desk as it was. The best of each state's two
# pictures counts. A window drawn late changes at most a window's worth
# (view's is 200x120), far below the bounds.
if [ "$ARCH" = x86_64 ]; then
    said '\[display\] wallpaper 64x32, from window [0-9]+' "view's w did not give the display a wallpaper (K231)"
    said '\[display\] wallpaper: none, from window [0-9]+' "view's W did not take the wallpaper away (K231)"
    said '\[display\] wallpaper: its wallpaper.s memory is not sealed, refused' "a wallpaper whose memory is not sealed was taken (desktop-basics-1)"
    said '\[display\] wallpaper 2x2 \(fill\), from wallpaper' "a sealed desk picture was not taken (desktop-basics-1)"
    said '\[display\] wallpaper: none, from wallpaper' "the desk picture's none was not taken (desktop-basics-1)"
    python3 -I -c '
import sys
def load(name):
    data = open(name, "rb").read()
    parts = data.split(b"\n", 3)
    width, height = map(int, parts[1].split())
    return width, height, parts[3]
def differ(a, b):
    (w, h, p), (_, _, q) = a, b
    start = 64 * w * 3
    return sum(1 for i in range(start, w * h * 3, 3) if p[i:i + 3] != q[i:i + 3])
base = [load(n) for n in sys.argv[1:3]]
wall = [load(n) for n in sys.argv[3:5]]
none = [load(n) for n in sys.argv[5:7]]
changed = max(differ(b, w) for b in base for w in wall)
back = min(differ(b, n) for b in base for n in none)
print("wallpaper: %d desk pixels changed by it, %d left changed after it was taken away" % (changed, back))
if changed < 100000:
    sys.exit("the wallpaper changed only %d desk pixels" % changed)
if back > 30000:
    sys.exit("%d desk pixels still not as before after the wallpaper was taken away" % back)
' "$LOG.wall-0.ppm" "$LOG.wall-0b.ppm" "$LOG.wall-1.ppm" "$LOG.wall-1b.ppm" "$LOG.wall-2.ppm" "$LOG.wall-2b.ppm" || fail "the wallpaper was not drawn, or not taken away (K231)"
fi

# notes, the C program on libtaajui (k275-capi-1): every step said, and
# the sketch on the screen - the mark where it was pressed (3 pixels up
# and left of the pointer's tip, clear of the arrow), a bar for the first
# line ("milk": 4 characters, 32 pixels), the paper away from both.
said '\[display\] menu: [0-9]+ entries, 2 from /system/apps' "the notes package's menu entry was not read from /system/apps (k275-menu-1, k275-capi-1)"
said '\[display\] menu search "notes": Notes - chosen Notes' "the menu's search did not find the notes package's entry (k275-capi-1)"
said '\[display\] menu: start notes' "the menu did not start notes from its package's entry (k275-capi-1)"
said "\\[display\\] window [0-9]+ \"notes\" opened, 520x340 at \\($NOTES_X, $NOTES_Y\\)" "notes' window did not open where expected (K275)"
said '\[notes\] libtaajui 1\.4' "notes did not start, or not on libtaajui 1.4 (K275, widgets-1)"
said '\[notes\] window open, 520x340; sketch at \(216, 252\) 296x80' "notes' sketch is not where the test presses it (K275)"
# The theme by role (k275-theme-1): read through taaj_ui_theme_color
# from the window - the dark theme's text on its window's colour, as
# gui::toolkit::Theme has them; 14 roles in libtaajui 1.3.
said '\[notes\] theme: dark, 14 colour roles; text F0D8A0 on 283044' "notes did not read the dark theme's roles through libtaajui (k275-theme-1)"
said '\[notes\] new note 3: shop' "Enter in notes' title field made no note (K275)"
said '\[notes\] note 3 has 2 lines and 8 chars' "what was typed did not reach notes' text (K275)"
said '\[notes\] sketch pressed at x 100 y 40' "the press on notes' sketch did not reach it, in its own place (K275)"
said '\[notes\] 3 notes: Welcome / Ideas / shop' "Ctrl+S did not reach notes' window (K275)"
said '\[notes\] kept 3 notes' "notes' timer did not run (K275)"
# Copy and paste (k275-capi-2): the text view's selection copied by the
# widget itself, pasted into the entry as one line, then the window's
# COPY, PASTE and CUT handlers (taaj_ui_clipboard_offer_text and
# _paste_text).
said '\[display\] copied 9 bytes from window [0-9]+ "notes"' "notes' text view did not answer Ctrl+Shift+C with its selection (k275-capi-2)"
said '\[notes\] new note 4: milk eggs' "the paste did not reach notes' title field as one line (k275-capi-2)"
said '\[notes\] copied note 3: 9 bytes' "notes' window COPY handler did not offer the note (k275-capi-2)"
said '\[notes\] pasted 9 bytes as note 5' "notes' window PASTE handler did not read the paste (k275-capi-2)"
said '\[notes\] cut note 5: 9 bytes' "notes' window CUT handler did not offer the note (k275-capi-2)"
said '\[notes\] deleted note 5: Pasted 5' "notes' cut did not take the note out (k275-capi-2)"
said '\[notes\] 4 notes: Welcome / Ideas / shop / milk eggs' "notes' notes after the copies and pastes are not as made (k275-capi-2)"
grep -aq '\[notes\] could not copy' "$LOG" && fail "notes: $(grep -a '\[notes\] could not copy' "$LOG" | head -1)"
said '\[notes\] window closed' "notes' window was not destroyed by Escape (K275)"
said '\[notes\] closed \(ok\)' "notes did not end cleanly (K275)"
grep -aq '\[notes\].*FAILED' "$LOG" && fail "notes: $(grep -a '\[notes\].*FAILED' "$LOG" | head -1)"
grep -aq 'libtaajui panic' "$LOG" && fail "libtaajui panicked: $(grep -a 'libtaajui panic' "$LOG" | head -1)"
notes_pixels() {
    python3 -I "$HERE/check-pixels.py" "$1" \
        "$((SKETCH_X + 97)),$((SKETCH_Y + 37))=FF00FF:the mark where the sketch was pressed" \
        "$((SKETCH_X + 20)),$((SKETCH_Y + 10))=4CAF50:the bar of the note's first line" \
        "$((SKETCH_X + 280)),$((SKETCH_Y + 70))=16324F:the sketch's paper" \
        "$((SKETCH_X + 1)),$((SKETCH_Y + 60))=90A8C8:the sketch's edge, the dark theme's EDGE role (k275-theme-1)"
}
notes_pixels "$LOG.notes.ppm" > "$LOG.notes.check" 2>&1 || notes_pixels "$LOG.notes-b.ppm" > "$LOG.notes.check" 2>&1 ||
    fail "notes' sketch is not on the screen as it drew it (K275): $(cat "$LOG.notes.check")"
echo "notes: $(grep -ac '\[notes\]' "$LOG") lines, its sketch on the screen as drawn"

# The input method (K234), the software rasteriser's demo (K230) and the
# reader of local pages (K235), on x86_64 (the state machine is the same
# on both, and tested on the host): `ime pinyin &` gives the display its
# window, put away; "echo " typed as ever; Ctrl+Space turns it on, and
# "nihao" is composed in its window - not sent to the terminal - until
# space chooses 你好, which is typed into the terminal; Ctrl+Space turns
# it off, and Enter goes to the shell as ever: it runs "echo 你好拽" (拽
# from the big dictionary, k234-2: no built-in syllable is zhuai). On a
# fresh boot, so that it stands alone (the disk has no Chinese font -
# the window draws boxes, the text is right all the same).
if [ "$ARCH" = x86_64 ]; then
    IME="$LOG.ime"
    echo "Booting again to type Chinese through the input method (log: $IME)..."
    DISK="$DISK" SMP=1 KEYS="see:[shell],ready $(keys 'browse /www/index.html') ret see:[browse],/www/index.html: tab ret see:cannot,read,https://www.thejat.in/ tab see:link,2: ret see:[browse],/www/about/index.html: backspace see:back,to right see:forward,to q see:[browse],quit $(keys 'browse /www/look/index.html') ret see:with,a,look,-,TheTaaJ !mouse_move,0,0 !screendump,$IME.look.ppm q $(keys 'ime pinyin') spc shift-7 ret see:Ctrl+Space,turns,it,on $(keys 'echo') spc ctrl-spc see:[ime],on $(keys 'nihao') spc see:[ime],committed $(keys 'zhuai') spc see:[ime],committed,\"拽\" ctrl-spc see:[ime],off ret see:[shell],line: $(keys 'gldemo 120') ret see~~:[gldemo],done $(keys 'gldemo scene 60') ret see~~:[gldemo],scene:,60,frames $(keys 'gldemo text 20') ret see~~:[gldemo],text: $(keys 'calendar 2026 2') ret see:starts,on,Sunday pgdn see:March,2026: right right ret see:2026-03-02,chosen left left see:February,2026:,28,days ret see:2026-02-28,chosen esc see:[calendar],closed $(keys 'clock timer 2') ret see:timer,of,2,s,started see:[clock],the,timer,of,2,s,is,done t spc see:stopwatch,started spc see:stopwatch,stopped esc see:[clock],closed $(keys 'kill 1') ret ~ $(keys 'ime devanagari') spc shift-7 ret see:devanagari,in,window $(keys 'echo') spc ctrl-spc $(keys 'namaste') spc see:नमस्ते ctrl-spc !mouse_move,0,0 ret see:[shell],line:,\"echo,न $(keys 'kill 1') ret $(keys 'ime hangul kana tamil oriya') spc shift-7 ret see:hangul,in,window $(keys 'echo') spc ctrl-spc $(keys 'wnd') f9 4 see:[ime],committed,\"衆\" $(keys 'gksrnr') see:[ime],committed,\"한\" $(keys 'rk') f8 see:[ime],kana,now $(keys 'ka') ret see:[ime],committed,\"か\" $(keys 'nihon') 1 see:[ime],committed,\"日本\" $(keys 'watashiha') 1 see:[ime],committed,\"私\" spc see:[ime],committed,\"は\" $(keys 'chuu') 1 see:[ime],committed,\"中\" f8 see:[ime],tamil,now $(keys 'vaNakkam') spc see:[ime],committed,\"வணக்கம்,\" f8 see:[ime],oriya,now $(keys 'oRiA') spc see:[ime],committed,\"ଓଡ଼ିଆ,\" ctrl-spc !mouse_move,0,0 ret see:[shell],line:,\"echo,衆한국가か日本私は中வண ~" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$IME" 60
    LOG=$IME
    said '\[display\] window [0-9]+ is the input method: Ctrl\+Space turns it on' "ime did not become the display's input method"
    said '\[display\] input method on, typing into window 1' "Ctrl+Space did not turn the input method on for the terminal"
    grep -aqF '[ime] committed "你好"' "$LOG" || fail "the input method did not make 你好 of \"nihao\""
    grep -aqF '[display] the input method typed "你好" into window 1' "$LOG" || fail "你好 was not typed into the terminal"
    said '\[display\] input method off' "Ctrl+Space did not turn the input method off"
    grep -aqF '[shell] line: "echo 你好拽"' "$LOG" || fail "the shell did not get \"echo 你好拽\" (the letters went through, or the characters did not)"
    # The second input method (ime-2): pinyin's ended (kill 1, its job),
    # `ime devanagari &` the display's input method in its place; "echo "
    # typed, Ctrl+Space, "namaste" turned into Devanagari as typed, space
    # commits नमस्ते and a space into the terminal; Ctrl+Space off, and
    # Enter runs it. (Its words shape as HarfBuzz shapes them: ttf's
    # tests/ime_words.rs, on the host.)
    said '\[ime\] devanagari in window [0-9]+: Ctrl\+Space to turn it on' "ime devanagari did not start"
    [ "$(grep -ac '\[display\] window [0-9]* is the input method' "$LOG")" -ge 2 ] || fail "ime devanagari did not become the display's input method after pinyin's ended"
    grep -aqF '[ime] committed "नमस्ते "' "$LOG" || fail "the Devanagari input method did not make नमस्ते of \"namaste\""
    # The shell logs its line with Rust's {:?}, which escapes the
    # combining marks (virama U+094D, vowel sign E U+0947): the line it
    # got is "echo नमस\u{94d}त\u{947} " in the log, not the plain word.
    grep -aqF '[shell] line: "echo नमस\u{94d}त\u{947} "' "$LOG" || fail "the shell did not get \"echo नमस्ते\" from the Devanagari input method"
    # Several methods in one ime (ime-5): devanagari's ended by `kill 1`,
    # `ime hangul kana &` the input method, Korean in use; "rk" composes
    # 가, F8 commits it and turns to kana, "ka" and Enter commit か
    # (Enter: the kana as typed; space would convert it with the words);
    # then (ime-6) "nihon" offers 1.日本 and the digit commits it;
    # Ctrl+Space off and Enter runs "echo 衆가か日本中" (衆 and 中 from the
    # big dictionary, k234-2) - since k234-ime-2 with 한국, 私は and,
    # from a third method, Tamil's வணக்கம் among them.
    # Job 1 is known, not guessed: the shell numbers a job one more than
    # the highest in use, and pinyin's job 1 was reported stopped (at the
    # prompt after its kill) before `ime devanagari &` ran - so
    # devanagari's is 1 too. The shell's own lines in the log prove each
    # step: devanagari started as [1], [1] reported stopped, no job
    # refused, and hangul kana started as [1] in its turn. `kill` waits
    # until the program has ended, so the next line starts only after.
    grep -aqF '[1] ime devanagari' "$LOG" || fail "ime devanagari was not job 1: kill 1 would not end it"
    grep -aqF '[1] killed  ime devanagari' "$LOG" || fail "kill 1 did not end ime devanagari"
    grep -aqF 'kill: no job' "$LOG" && fail "a kill found no such job"
    grep -aqF '[1] ime hangul kana tamil oriya' "$LOG" || fail "ime hangul kana tamil oriya did not start as job 1, devanagari's ended"
    said '\[ime\] hangul in window [0-9]+: Ctrl\+Space to turn it on, F8 for kana tamil oriya' "ime hangul kana tamil oriya did not start with its four methods"
    [ "$(grep -ac '\[display\] window [0-9]* is the input method' "$LOG")" -ge 3 ] || fail "ime hangul kana did not become the display's input method after devanagari's ended"
    grep -aqF '[ime] committed "가" before turning to kana' "$LOG" || fail "F8 did not commit the Hangul composed before turning to kana"
    said '\[ime\] kana now' "F8 did not turn ime to kana"
    grep -aqF '[ime] committed "か"' "$LOG" || fail "kana, after F8, did not commit か (Enter: the kana as typed)"
    grep -aqF '[ime] committed "日本"' "$LOG" || fail "kana's 1 did not commit the dictionary's 日本 for \"nihon\""
    # The big dictionary from the disk (k234-2): read at the first key,
    # then pinyin past the built-in syllables, F9's hanja, single kanji.
    grep -aqE '\[ime\] dictionary: [0-9]+ pinyin, [0-9]+ kana, [0-9]+ hangul readings' "$LOG" || fail "ime did not read the dictionary (/fonts/ime/unihan.imedict)"
    grep -aqF '[ime] committed "拽"' "$LOG" || fail "pinyin did not offer the dictionary's 拽 for \"zhuai\""
    grep -aqF '[ime] committed "衆"' "$LOG" || fail "Hangul's F9 did not offer the hanja of 중 (4: 衆)"
    grep -aqF '[ime] committed "中"' "$LOG" || fail "kana did not offer the dictionary's 中 for \"chuu\""
    # k234-ime-2: a Korean word, 한국 ("gksrnr": 한 committed as the
    # ㄱ of the next syllable is typed, 국 by the ㄱ of "rk"); a phrase a
    # word at a time ("watashiha": 1 commits 私 and leaves "ha", which
    # space commits as は); and a third method, Tamil, by F8 after kana:
    # "vaNakkam" and space commit வணக்கம் (its last consonant's virama,
    # its doubled k joined) - the shell logs the virama (U+0BCD) escaped.
    grep -aqF '[ime] committed "한"' "$LOG" || fail "Hangul did not commit 한 as the next syllable began (\"gksrnr\")"
    grep -aqF '[ime] committed "국"' "$LOG" || fail "Hangul did not commit 국 as the next syllable began"
    grep -aqF '[ime] committed "私"' "$LOG" || fail "kana's 1 did not commit 私, the first word of \"watashiha\" (k234-ime-2)"
    grep -aqF '[ime] committed "は"' "$LOG" || fail "kana's space did not commit は, the rest of \"watashiha\""
    # This disk has no kana words (languages64-test types a sentence
    # with them, k234-k232-rest-1): a word at a time, as before.
    grep -aqE '\[ime\] words: [0-9]+ readings' "$LOG" && fail "ime read kana words this disk does not have"
    # k234-k232-rest-1: Oriya by F8 after Tamil: "oRiA" is ଓଡ଼ିଆ (the
    # nukta decomposed, escaped in the shell's line as the virama is).
    said '\[ime\] tamil now' "F8 did not turn ime from kana to tamil"
    grep -aqF '[ime] committed "வணக்கம் "' "$LOG" || fail "the Tamil input method did not make வணக்கம் of \"vaNakkam\""
    said '\[ime\] oriya now' "F8 did not turn ime from tamil to oriya"
    grep -aqF '[ime] committed "ଓଡ଼ିଆ "' "$LOG" || fail "the Oriya input method did not make ଓଡ଼ିଆ of \"oRiA\""
    grep -aqF '[shell] line: "echo 衆한국가か日本私は中வணக\u{bcd}கம\u{bcd} ଓଡ\u{b3c}\u{b3f}ଆ "' "$LOG" || fail "the shell did not get \"echo 衆한국가か日本私は中வணக்கம் ଓଡ଼ିଆ \" from the four methods, one after the other"
    # The software rasteriser (K230) in a window: gldemo's turning cube,
    # 120 frames - twelve triangles each; in perspective one to three
    # faces show, so how many are culled varies (gl-1's bug 3). Its speed
    # is printed, not checked (KVM and TCG differ tenfold).
    said '\[gldemo\] window [0-9]+ open, 320x240' "gldemo did not open its window"
    said '\[gldemo\] 120 frames, 320x240: [0-9]+ us a frame drawn, [0-9]+ frames a second shown; 720 triangles, [0-9]+ culled, [1-9][0-9]* pixels written' "gldemo did not draw its 120 frames"
    # Paced by the display's answers to its frame requests
    # (window-frames-1, taaj::window's present): the display said it
    # showed some of them, and how long from present to screen.
    said '\[gldemo\] 120 frames, 320x240: .*; the display: [1-9][0-9]* shown, [0-9]+ us present to screen' "the display did not answer gldemo's frame requests"
    grep -ao '\[gldemo\] [0-9]* frames.*' "$LOG" | sed 's/^/  /'
    # gl-2's second demo: the scene through GL ES 2's API with a program
    # of its own - 52 triangles a frame, the grate's holes discarded
    # (`see` matches any line before, so it waits on the scene's own).
    said '\[gldemo\] window [0-9]+ open, 320x240: a lit scene through GL ES 2.s API' "gldemo scene did not open its window"
    said '\[gldemo\] scene: 60 frames, 320x240: [0-9]+ us a frame drawn, [0-9]+ frames a second shown; 3120 triangles, [0-9]+ culled, [1-9][0-9]* pixels written, [1-9][0-9]* discarded' "gldemo scene did not draw its 60 frames"
    grep -ao '\[gldemo\] scene: [0-9]* frames.*' "$LOG" | sed 's/^/  /'
    # hardfloat-1: TrueType glyphs' cost, printed (soft float against hard
    # in hardfloat-1's journal entry), not checked against a number.
    said '\[gldemo\] text: [1-9][0-9]* glyphs at 9-14 px, 20 rounds: [0-9]+ ns a glyph \([1-9][0-9]* pixels\)' "gldemo text did not time its glyphs"
    grep -ao '\[gldemo\] text: .*' "$LOG" | sed 's/^/  /'
    # Two everyday applications on the toolkit (K236): the calendar's
    # February 2026 (28 days from a Sunday) in the toolkit's Grid (1.1,
    # desktop-9); Page Down to March, Right twice and Enter: the 2nd
    # chosen; Left off the 1st: February again, its 28th selected, and
    # Enter chooses it. The clock's
    # two-second timer done (its window asks for attention), then T to
    # its stopwatch, started and stopped with Space (Space alone works
    # the timer shown - desktop-7's bug 3); Escape closes each.
    said '\[calendar\] window [0-9]+ open, 340x300' "calendar did not open its window"
    said '\[calendar\] February 2026: 28 days, starts on Sunday' "calendar did not lay out February 2026"
    said '\[calendar\] March 2026: 31 days, starts on Sunday' "Page Down did not take the calendar to March"
    said '\[calendar\] 2026-03-02 chosen, a Monday' "Right, Right and Enter in the calendar's grid did not choose 2 March"
    [ "$(grep -ac '\[calendar\] February 2026: 28 days' "$LOG")" -ge 2 ] || fail "Left off the 1st did not take the calendar's grid back to February"
    said '\[calendar\] 2026-02-28 chosen, a Saturday' "Left off the month did not select February's last day"
    said '\[calendar\] closed' "Escape did not close the calendar"
    # 300x230 since toolkit 1.1: the large time (Label::draw_large) needs
    # 30 more pixels than the label it replaced.
    said '\[clock\] window [0-9]+ open, 300x230' "clock did not open its window"
    said '\[clock\] the timer of 2 s is done' "the clock's two-second timer was not done"
    said '\[display\] notification: clock: the timer is done' "the clock's timer did not notify (App::notify, toolkit 1.1)"
    said '\[clock\] stopwatch started at 0:00.0' "Space did not start the clock's stopwatch"
    said '\[clock\] stopwatch stopped at [0-9]+:[0-9]{2}\.[0-9]' "Space did not stop the clock's stopwatch"
    said '\[clock\] closed' "Escape did not close the clock"
    # The reader of local pages (K235's first step): the site's front
    # page laid out; Tab to its first link (https: not followed - no
    # HTTP yet, K228), Tab to the second and Enter: the about page, its
    # path from the site's root; Backspace: back.
    grep -aqF '[shell] line: "browse /www/index.html"' "$LOG" || fail "\"browse /www/index.html\" did not reach the shell as typed (its \"/\" and \".\")"
    said '\[browse\] /www/index.html: "TheTaaJ", [0-9]+ bytes, [0-9]+ nodes, [0-9]+ words, 2 links' "browse did not lay out the site's front page"
    # A link to the web (browse-3) is fetched now; this machine has no
    # network card, so it fails, and the page stays.
    said '\[browse\] cannot read https://www\.thejat\.in/: ' "browse did not try the link to the web, or did not say it could not fetch it"
    said '\[browse\] following /about/ to /www/about/index.html' "browse did not follow the site's link from its root"
    said '\[browse\] /www/about/index.html: "About this server - TheTaaJ"' "browse did not lay out the about page"
    said '\[browse\] back to /www/index.html' "Backspace did not go back"
    said '\[browse\] forward to /www/about/index.html' "Right did not go forward again (browse-2)"
    # The look page (browse-2): its linked sheet and its own, a PNG and a
    # JPEG; on the screen, the banner's background, the PNG's two colours
    # and the narrow box's background, counted on a screendump of it.
    said '\[browse\] picture /www/look/tile.png: 64x32' "browse did not decode the look page's PNG"
    # Width by height, as browse logs it: photo.jpg is 37 wide, 29 high.
    said '\[browse\] picture /www/look/photo.jpg: 37x29' "browse did not decode the look page's JPEG"
    said '\[browse\] /www/look/index.html: 1 style sheet\(s\) linked, [0-9]+ CSS rules in all, 2 picture\(s\)' "browse did not read the look page's style sheets and pictures"
    said '\[browse\] /www/look/index.html: "A page with a look - TheTaaJ"' "browse did not lay out the look page"
    [ -s "$IME.look.ppm" ] || fail "no picture of the look page"
    python3 -I - "$IME.look.ppm" <<'PY' || fail "the look page's colours are not on the screen (CSS backgrounds, the PNG)"
import sys
data = open(sys.argv[1], "rb").read()
# P6, width, height, 255, then the pixels.
fields, at = [], 0
while len(fields) < 4:
    while data[at:at + 1].isspace():
        at += 1
    end = at
    while not data[end:end + 1].isspace():
        end += 1
    fields.append(data[at:end])
    at = end
pixels = data[at + 1:]
count = {}
for i in range(0, len(pixels) - 2, 3):
    rgb = pixels[i:i + 3]
    count[rgb] = count.get(rgb, 0) + 1
want = {"the banner's background": (bytes.fromhex("1e5a3c"), 5000), "the PNG's red": (bytes.fromhex("e03030"), 1000), "the PNG's blue": (bytes.fromhex("3060e0"), 1000), "the narrow box's background": (bytes.fromhex("303848"), 3000)}
bad = [f"{name}: {count.get(rgb, 0)} pixels, not {least}" for name, (rgb, least) in want.items() if count.get(rgb, 0) < least]
for line in bad:
    print("  " + line)
sys.exit(1 if bad else 0)
PY
    grep -ao '\[browse\] /www/[a-z/]*index.html: .*' "$LOG" | sed 's/^/  /'
fi

# The toolkit's elements (widgets-1), on a fresh boot of its own on both
# machines, by the keys alone: `widgets` opens its window, the drop-down
# focused. Down chooses orange at once; Enter opens its list - a MENU
# popup of the display's (K233), pictured - where Down, Down and Enter
# choose green; Enter opens it again and Escape closes it, the window
# staying. Tab to the name field: its tooltip shows 600 ms later, in a
# TOOLTIP popup (pictured); typing sends it away; "Ada" and Enter say
# what was chosen. Ctrl+Tab shows the tabs' second page (the field,
# hidden, gives the focus to the tabs); Tab reaches its radio buttons,
# said with their label and state, and Down chooses the next; then the
# check box (Space checks it). The third page's text area takes two
# lines; the fourth's scroll area is walked by Tab to its twelfth button,
# scrolled into sight, and Enter presses it. The fifth: a password field,
# said as one, whose text never reaches the log, and a split pane's
# divider, reached by Tab and moved by Right. The sixth: a slider moved
# by Right, a spin box stepped by Up, a busy bar that moves (reduce
# motion is off), a toolbar whose third button (Right, Right, Enter)
# sets the volume to 100. The seventh: a date picker on today, said with
# its weekday, moved a day by Right; a colour picker, said with the
# accent palette's name, whose Right chooses the next swatch (blue).
# Ctrl+Page Up back to the first page; Escape then closes the window.
WIDGETS="$MAIN_LOG.widgets"
# A see: or next: word's commas stand for spaces: the words waited for
# hold no comma of their own (the checks below read the whole lines).
W_STEPS="$(keys 'widgets') ret see:[widgets],window see:[widgets],says:,Colour"
W_STEPS="$W_STEPS down see:[widgets],colour:,orange"
W_STEPS="$W_STEPS kp_enter see:[app],list,shown,in,a,popup !screendump,$WIDGETS.list.ppm !screendump,$WIDGETS.list-b.ppm"
W_STEPS="$W_STEPS down down kp_enter see:[widgets],colour:,green"
W_STEPS="$W_STEPS kp_enter next:[app],list,shown,in,a,popup esc next:[app],list,closed,by,Escape"
W_STEPS="$W_STEPS tab see:[app],tooltip,shown !screendump,$WIDGETS.tip.ppm !screendump,$WIDGETS.tip-b.ppm"
W_STEPS="$W_STEPS $(keys 'Ada') kp_enter see:[widgets],ok:,green,for,Ada"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,Adjust tab see:[widgets],says:,Size down see:[widgets],size:,Medium"
W_STEPS="$W_STEPS tab see:not,checked spc see:[widgets],bold:,on"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,Notes tab see:line,1,of,1 $(keys 'hi') kp_enter $(keys 'yo') see:[widgets],notes:,hi|yo"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,List tab see:Item,1 tab tab tab tab tab tab tab tab tab tab tab see:Item,12 kp_enter see:[widgets],item:,12 !screendump,$WIDGETS.list-page.ppm"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,Panes tab next:empty $(keys 'q7zx') kp_enter see:[widgets],password:,4,characters"
W_STEPS="$W_STEPS tab see:and,right right see:[widgets],split: !screendump,$WIDGETS.panes.ppm"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,Values tab see:0,to,100 right see:[widgets],volume:,5 tab see:spin,box up see:[widgets],copies:,2 tab see:toolbar,button right right kp_enter see:[widgets],toolbar:,Full see:[widgets],volume:,100 !screendump,$WIDGETS.values.ppm"
W_STEPS="$W_STEPS ctrl-tab see:[widgets],page:,Pick tab see:date,picker right see:[widgets],date: tab see:colour,picker right see:[widgets],picked,colour: !screendump,$WIDGETS.pick.ppm"
W_STEPS="$W_STEPS ctrl-pgup next:[widgets],page:,Values ctrl-pgup next:[widgets],page:,Panes ctrl-pgup next:[widgets],page:,List ctrl-pgup next:[widgets],page:,Notes ctrl-pgup next:[widgets],page:,Adjust ctrl-pgup see:[widgets],page:,Choose esc see:[widgets],closed"
echo "Booting $ARCH again for the toolkit's elements (log: $WIDGETS)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$W_STEPS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$WIDGETS" 90
else
    DISK="$DISK" SMP=1 KEYS="$W_STEPS" "$HERE/qemu-boot.sh" "$IMAGE" "$WIDGETS" 60
fi 2> "$WIDGETS.waits"
cat "$WIDGETS.waits" >&2
grep -a 'never saw\|did not run\|stall' "$WIDGETS.waits" | grep -av "never saw 'reading [12] keys'\|never saw 'raw: " > "$WIDGETS.waits.bad"
LOG=$WIDGETS
[ -s "$WIDGETS.waits.bad" ] && fail "a wait of the typer ran out: $(head -1 "$WIDGETS.waits.bad") (widgets-1)"
said '\[widgets\] window [0-9]+ open, 640x360' "widgets did not open its window (widgets-1)"
said '\[widgets\] says: Colour, orange, combo box, 2 of 6' "the drop-down was not said with its label, role and place (widgets-1)"
said '\[widgets\] colour: orange' "Down did not choose the next item of the drop-down (widgets-1)"
said '\[display\] popup [0-9]+ \(menu\) of window [0-9]+ opened' "the drop-down's list was not a popup of the display's (widgets-1)"
said '\[widgets\] colour: green' "Down, Down and Enter in the open list did not choose green (widgets-1)"
said '\[app\] list closed by Escape' "Escape did not close the open list (widgets-1)"
# The window stayed: the tooltip and the name came after that Escape.
esc_at=$(grep -an '\[app\] list closed by Escape' "$LOG" | head -1 | cut -d: -f1)
ok_at=$(grep -an '\[widgets\] ok: green for Ada' "$LOG" | head -1 | cut -d: -f1)
[ -n "$ok_at" ] && [ "$ok_at" -gt "$esc_at" ] || fail "Escape in the open list closed the window, not the list (widgets-1)"
said '\[display\] popup [0-9]+ \(tool tip\) of window [0-9]+ opened' "the name field's tooltip was not a popup of the display's (widgets-1)"
said '\[widgets\] ok: green for Ada' "the name typed and Enter did not reach widgets (widgets-1)"
said '\[widgets\] page: Adjust' "Ctrl+Tab did not show the second page of the tabs (widgets-1)"
said '\[widgets\] says: Size, Small, radio button, checked, 1 of 3' "Tab did not reach the radio buttons on the page shown, or they were not said (widgets-1)"
said '\[widgets\] size: Medium' "Down did not choose the next radio button (widgets-1)"
said '\[widgets\] says: Size, Bold, check box, not checked' "Tab did not reach the check box, or it was not said (widgets-1)"
said '\[widgets\] bold: on' "Space did not check the check box (widgets-1)"
said '\[widgets\] notes: hi\|yo' "the text area did not take two lines (widgets-1)"
said '\[widgets\] says: Items, Item 12, button' "Tab did not walk the scroll area to its last button (widgets-1)"
said '\[widgets\] item: 12' "Enter on the scroll area's last button was not said (widgets-1)"
said '\[widgets\] says: Password, password field, empty' "Tab did not reach the password field, or it was not said as one (widgets-1)"
said '\[widgets\] password: 4 characters' "the password typed and Enter did not reach widgets (widgets-1)"
grep -aq 'q7zx' "$LOG" && fail "the password's text reached the log (widgets-1)"
said '\[widgets\] says: left and right, split, [0-9]+ percent' "Tab did not reach the split pane's divider, or it was not said (widgets-1)"
said '\[widgets\] split: [0-9]+' "Right did not move the split pane's divider (widgets-1)"
said '\[widgets\] busy bar: moving' "widgets did not start its busy bar moving (widgets-1)"
said '\[widgets\] busy bar: a frame drawn' "the busy bar never drew a frame on the Values page (widgets-1)"
said '\[widgets\] says: Volume, 0, slider, 0 to 100' "Tab did not reach the slider, or it was not said (widgets-1)"
said '\[widgets\] volume: 5' "Right did not move the slider a step (widgets-1)"
said '\[widgets\] says: Copies, 1, spin box, 1 to 99' "Tab did not reach the spin box, or it was not said (widgets-1)"
said '\[widgets\] copies: 2' "Up did not step the spin box (widgets-1)"
said '\[widgets\] says: (.*, )?Mute, toolbar button, 1 of 3' "Tab did not reach the toolbar, or it was not said (widgets-1)"
said '\[widgets\] toolbar: Full' "Right, Right and Enter did not press the toolbar's third button (widgets-1)"
said '\[widgets\] volume: 100' "the toolbar's button did not set the volume (widgets-1)"
said '\[widgets\] says: Date, [0-9]{4}-[0-9]{2}-[0-9]{2}, [A-Z][a-z]+day, date picker' "Tab did not reach the date picker, or it was not said (widgets-1)"
said '\[widgets\] date: [0-9]{4}-[0-9]{2}-[0-9]{2}' "Right did not move the date picker a day (widgets-1)"
said '\[widgets\] says: Colour, #e8a838, amber, colour picker' "Tab did not reach the colour picker, or it was not said (widgets-1)"
said '\[widgets\] picked colour: #2b6cb0' "Right did not choose the colour picker's next swatch (widgets-1)"
said '\[widgets\] page: Choose' "Ctrl+Page Up did not show the first page again (widgets-1)"
said '\[widgets\] closed' "Escape did not close widgets (widgets-1)"
# The pictures: the list's popup where the display said it put it, its
# edge all round one colour (the theme's border), not the colour inside
# it, and more than one colour within (its lit row, its text); the
# tooltip's popup the same, its edge round the button's face.
popup_check() {
    python3 -I -c '
import re, sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
width = int(size.split()[0])
kind = sys.argv[3]
found = [m for m in re.finditer(rb"\[display\] popup [0-9]+ \(" + kind.encode() + rb"\) of window [0-9]+ opened, ([0-9]+)x([0-9]+) at \((-?[0-9]+), (-?[0-9]+)\)", open(sys.argv[2], "rb").read())]
w, h, x, y = (int(v) for v in found[-1].groups())
at = lambda px, py: pixels[3 * (py * width + px):3 * (py * width + px) + 3]
edge = at(x, y)
ring = [at(px, y) for px in range(x, x + w)] + [at(px, y + h - 1) for px in range(x, x + w)] + [at(x, py) for py in range(y, y + h)] + [at(x + w - 1, py) for py in range(y, y + h)]
inside = set(at(px, py) for px in range(x + 1, x + w - 1) for py in range(y + 1, y + h - 1))
panel = at(x + w // 2, y + h - 2)
ok = all(p == edge for p in ring) and edge != panel and len(inside) >= 2
verdict = "ok" if ok else "WRONG"
print(f"{kind} at ({x}, {y}) {w}x{h}: edge #{edge.hex()}, {len(inside)} colours inside: {verdict}")
sys.exit(0 if ok else 1)
' "$1" "$2" "$3"
}
popup_check "$WIDGETS.list.ppm" "$LOG" menu || popup_check "$WIDGETS.list-b.ppm" "$LOG" menu || fail "the drop-down's list is not drawn in its popup as the toolkit draws it (widgets-1, $WIDGETS.list.ppm)"
popup_check "$WIDGETS.tip.ppm" "$LOG" "tool tip" || popup_check "$WIDGETS.tip-b.ppm" "$LOG" "tool tip" || fail "the tooltip is not drawn in its popup (widgets-1, $WIDGETS.tip.ppm)"
LOG=$MAIN_LOG

# term-15: the panes' layout put back at a start on purpose - a third
# boot on the same disk (x86_64, as the second; Track C's lid-setting-1
# boots thermal-test again the same way). The first boot's terminal
# wrote its layout to /etc/settings as it changed, and ended with one
# pane (Ctrl+Shift+W closed the last other one): its own last value,
# whole on the disk - settingsd's write-then-rename leaving no
# settings.new. The value is then made two tabs, the second split
# (panes 1 and 2 side by side), and shown - as a terminal that was split
# would have left it - and the terminal must open three panes, a new
# shell in each, and put the shapes back.
if [ "$ARCH" = x86_64 ]; then
    TFSTOOL=${TFSTOOL:-tools/tfstool-rs/target/release/tfstool}
    SETTINGS="$LOG.settings"
    "$TFSTOOL" get "$DISK" etc/settings > "$SETTINGS" 2> /dev/null || fail "/etc/settings cannot be read off the disk (term-15)"
    grep -aq '^terminal\.layout=0:5000$' "$SETTINGS" || fail "the terminal's last layout, one pane, is not on the disk (term-15): $(grep -a '^terminal' "$SETTINGS")"
    "$TFSTOOL" ls "$DISK" etc | grep -q 'settings\.new' && fail "settingsd left /etc/settings.new behind (term-13)"
    grep -av '^terminal\.layout=\|^terminal\.directory\.' "$SETTINGS" > "$SETTINGS.new"
    echo 'terminal.layout=1:5000,4250015002' >> "$SETTINGS.new"
    # term-18: panes 1 and 2 were in /bin and /etc - and a pane 3 kept
    # from a layout with more panes, which this one does not read.
    # term-20: and pane 0 in /docs, which its shell - started before the
    # terminal reads the settings - is told after.
    printf 'terminal.directory.0=/docs\nterminal.directory.1=/bin\nterminal.directory.2=/etc\nterminal.directory.3=/nowhere\n' >> "$SETTINGS.new"
    # term-wait-1: settingsd made to answer 1.5 s late, as a loaded start
    # once made it (J95 round 18): the terminal must wait for it, and
    # still put the kept layout back - it once gave up after 250 ms.
    echo 'test.settingsd.start-delay-ms=1500' >> "$SETTINGS.new"
    "$TFSTOOL" rm "$DISK" etc/settings > /dev/null && "$TFSTOOL" put "$DISK" etc/settings "$SETTINGS.new" > /dev/null || fail "/etc/settings cannot be written (term-15)"
    # term-17: a file whose text sets a title (OSC 2, with a bidi
    # override to be taken out) and the clipboard (OSC 52, "hello") -
    # cat before and after `terminal.clipboard-write=allow`.
    printf '\033]2;osc\342\200\256 title\007\033]52;c;aGVsbG8=\007done\n' > "$LOG.osc"
    "$TFSTOOL" put "$DISK" osc "$LOG.osc" > /dev/null || fail "cannot put osc on the disk (term-17)"
    # term-23: a program saying where it is (OSC 7), and one saying
    # another machine's directory, which is not kept.
    printf '\033]7;file:///docs\007\033]7;file://elsewhere/x\007seven\n' > "$LOG.osc7"
    "$TFSTOOL" put "$DISK" osc7 "$LOG.osc7" > /dev/null || fail "cannot put osc7 on the disk (term-23)"
    # term-24: a link (OSC 8). Its address is never logged; `cat osc7`
    # after it waits on a log line, so the link has been read by then.
    printf 'see \033]8;;file:///docs/hidden-address\033\\linktext\033]8;;\033\\ after\n' > "$LOG.osc8"
    "$TFSTOOL" put "$DISK" osc8 "$LOG.osc8" > /dev/null || fail "cannot put osc8 on the disk (term-24)"
    # By their whole names: the pane with the keys is one put back in
    # /bin, not in / (term-18; night-b8).
    OSC_KEYS="$(keys 'cat /osc8') ret $(keys 'cat /osc7') ret see:said,its,directory $(keys 'cat /osc') ret see:clipboard,(5,bytes):,refused $(keys 'setting set terminal.clipboard-write allow') ret ~ $(keys 'cat /osc') ret see:set,the,clipboard:,5,bytes"
    LAYOUT="$LOG.layout"
    echo "Booting again: the terminal opens the panes it kept (log: $LAYOUT)..."
    DISK="$DISK" SMP=1 KEYS="see:[shell],ready see~~:kept,layout,put,back $(keys 'echo restored') ret see:[shell],line:,\"echo,restored\" $OSC_KEYS" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LAYOUT" 60
    LOG=$LAYOUT
    said '\[settings\] asked to start late: 1500 ms' "settingsd was not made to start late (term-wait-1)"
    said '\[term\] the settings service answered after (1[0-9]{3}|[2-4][0-9]{3}) ms' "the terminal did not wait for the late settings service (term-wait-1)"
    said '\[term\] the layout kept in the settings has 3 panes in 2 tabs: a new shell asked for each, 2 in the directory kept' "the terminal did not read the kept layout, with its panes' directories (term-15, term-18)"
    # term-18: each new shell started where its pane's was.
    said '\[shell\] started in /bin' "pane 1's shell did not start in its kept directory, /bin (term-18)"
    said '\[shell\] started in /etc' "pane 2's shell did not start in its kept directory, /etc (term-18)"
    grep -aq 'directory asked for a new pane is not one' "$LOG" && fail "a kept directory was refused (term-18)"
    # term-20: the first pane's shell moved to its kept directory before
    # its first line.
    said '\[term\] the first pane.s shell told its kept directory' "the terminal did not tell the first pane's shell its kept directory (term-20)"
    said '\[shell\] started in /docs, the terminal.s kept directory' "the first pane's shell did not go to its kept directory, /docs (term-20)"
    said '\[term\] window 1: the kept layout put back: 3 panes in 2 tabs' "the terminal did not put the kept layout back (term-15)"
    said '\[shell\] line: "echo restored"' "the keys did not reach a shell in the restored layout (term-15)"
    grep -a '\[term\] layout:' "$LOG" && fail "the kept layout was refused (term-15)"
    said '\[term\] window 1: pane [0-9]+.s program said its directory \(5 bytes\)' "the terminal did not record the directory OSC 7 said, /docs (term-23)"
    grep -aq 'program said a directory that is not one' "$LOG" && fail "another machine's OSC 7 directory reached the terminal's check (term-23)"
    # The terminal's and the display's own lines: what cat writes is in
    # the PC's log as it is, its escapes and the address among it.
    grep -aEq '^\[(term|display)\].*hidden-address' "$LOG" && fail "the terminal logged a link's address (OSC 8) (term-24)"
    said '\[term\] window 1: pane [0-9]+.s title: "osc title"' "the terminal did not take OSC 2's title, cleaned of its bidi override (term-17)"
    said '\[term\] window 1: pane [0-9]+.s program asked to set the clipboard \(5 bytes\): refused' "OSC 52 was not refused while terminal.clipboard-write was not allow (term-17)"
    said '\[term\] window 1: pane [0-9]+.s program set the clipboard: 5 bytes' "OSC 52 did not set the clipboard once allowed (term-17)"
    "$TFSTOOL" get "$DISK" etc/settings | grep -aq '^terminal\.layout=1:5000,4250015002$' || fail "the restored layout was not kept as it was (term-15)"
fi
exit 0
