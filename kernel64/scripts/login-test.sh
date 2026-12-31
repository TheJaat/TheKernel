#!/bin/sh
# login-test.sh - the log-in screen and Log off (TheTaaJ K108,
# login-screen-1, docs/design/login-screen.md).
#
#   usage: login-test.sh ISO DISK LOG CSTAY   (TFSTOOL in the environment)
#
# Two boots of one machine on one disk (a test disk with cstay on it):
#   first   no users: the shell as always - no log-in screen. useradd
#           ann (an administrator), useradd bob; poweroff.
#   second  the log-in screen (screenshot); a wrong password, the wait
#           said; bob's session: cstay (a program that ignores SIGTERM,
#           and a child of it in a group of its own), a pane, counter (a
#           window); a half line typed and left; Log off by
#           Ctrl+Alt+Delete, O: every process of the session ended, its
#           window closed, the clipboard emptied, the log-in screen again
#           (screenshot); ann logs in (an administrator): nothing of bob's
#           runs (ps), nothing he typed reached her shell; she locks the
#           screen and opens it with her password; Log off from the
#           panel's menu, after its question; poweroff from the machine's
#           shell is not there: the log-in screen asks again.
#   third   bob logs in and crashes the terminal until init gives up on
#           it; his Log off still lets the next user in: init wiped what
#           the terminal kept and closed its screen, so there is nothing
#           left to forget (a log-in waiting for an answer that cannot
#           come would keep everyone out).
#   fourth  (login-followups-1) the log-in screen's Restart, reached by
#           Tab - Enter held (its repeats answer nothing), Escape, then
#           its question answered with Enter: the machine starts
#           again (QEMU resets it) and the log-in screen asks again; then
#           its Shut down, the question cancelled with Escape once and
#           asked again: the machine switches off.
#   fifth   bob's session, edit with unsaved work: Shut down from the
#           panel's menu - its question counts the unsaved window; the
#           log-off's grace (edit asks about its work), then every
#           process ended, then the machine switches off.

set -u
ISO=$1
DISK=$2
LOG=$3
CSTAY=$4
TFSTOOL=${TFSTOOL:-tfstool}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1"
    exit 1
}
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" || fail "$1: $3"
}
hasnt() { # hasnt LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" && fail "$1: $3"
    return 0
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
"$TFSTOOL" put "$DISK" bin/cstay "$CSTAY" > /dev/null || fail "cannot put cstay"
echo "Booting five times on one disk for the log-in screen, Log off, Restart and Shut down (logs: $LOG.first to .fifth)..."
boot() { DISK=$DISK KEYS="$3" SMP=2 QEMU_ARGS="${4:-}" "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
ANN=sesame-ann-7
BOB=sesame-bob-4
pw() { echo "next~~:$1 $(keys "$2") ret"; }

READY='see~~:ready,-,type,a,command'
boot "$LOG.first" 150 "$READY \
$(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~ \
$(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~ \
$(keys 'poweroff') ret"
has "$LOG.first" '^useradd: bob is user 1001, home /home/bob$' "bob was not made"
hasnt "$LOG.first" 'the log-in screen' "a log-in screen came up with no users"

ASK='next~~:[login],ready,-,asking,for,a,name'
SHOWN='next~~:[display],the,log-in,screen:,asking,for,the,name'
STEPS="$SHOWN $ASK !screendump,$LOG.greeter.ppm \
$(keys 'bob') ret $(pw [login],asking,for,the,password wrong-one) next~~:Wrong,name,or,password $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal \
$(keys 'with programs cstay &') ret next~~:cstay:,child next:cstay:,parent pause \
$(keys 'echo leaked') \
ctrl-shift-e next~~:pane,below,this,one pause $(keys 'counter &') ret next~~:[counter],window pause \
ctrl-alt-delete next:own,screen o next~~:every,process,of,it,ended $ASK !screendump,$LOG.off.ppm \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal \
$(line 'echo first') $(line 'ps') \
$(line 'display crash terminal') next~~:[term],console pause \
ctrl-alt-delete next:own,screen l next~~:locked $(keys "$ANN") ctrl-j next~~:unlocked pause \
ctrl-esc next:menu,opened $(keys 'log') next:chosen,Log,off ret next:the,question:,Log,off ret next~~:every,process,of,it,ended $ASK"
boot "$LOG.second" 300 "$STEPS"
L=$LOG.second
has "$L" '^\[login\] the log-in screen is the display.s$' "the log-in did not use the display's log-in screen"
has "$L" '^\[display\] the log-in screen: asking for the name$' "the log-in screen did not ask for a name"
[ -s "$LOG.greeter.ppm" ] || fail "no screenshot of the log-in screen"
has "$L" '^Wrong name or password\. Try again in [0-9]+ s\.$' "a wrong password was not refused"
has "$L" '^\[display\] the log-in screen: waiting [0-9]+ s$' "the log-in screen did not show the wait"
has "$L" '^\[login\] user 1001 logged in$' "bob did not log in"
has "$L" '^\[display\] the log-in screen: gone - the session is on$' "the log-in screen did not go for bob's session"
has "$L" '^cstay: child [0-9]+ stays$' "cstay's child did not start"
# Bob's Log off: asked at the display, his window asked to close, the
# screen covered, the start channel sealed, his ring locked, every
# process ended - cstay and its child in a group of its own among them.
BOBS=$(text "$L" | sed -n '/user 1001 logged in/,/user 1000 logged in/p')
echo "$BOBS" | grep -aEq '^\[display\] Log off: the log-in told$' || fail "$L: Ctrl+Alt+Delete O did not log off"
echo "$BOBS" | grep -aEq "^\[login\] user 1001's session: logging off \(asked at the display\)$" || fail "$L: the log-in did not take bob's Log off"
echo "$BOBS" | grep -aEq '^\[display\] session [0-9]+: logging off - its [1-9][0-9]* windows? asked to close$' || fail "$L: bob's windows were not asked to close"
echo "$BOBS" | grep -aEq '^\[display\] the log-in screen: busy$' || fail "$L: the screen was not covered while bob's session ended"
# Let go of (login-followups-1: keyd's Leave), and locked by keyd: no
# other session of his holds it.
echo "$BOBS" | grep -aEq "^\[login\] user 1001's key ring let go of: logging off \(locked unless another session of theirs holds it\)$" || fail "$L: bob's key ring was not let go of at his Log off"
echo "$BOBS" | grep -aEq '^\[keyd\] a session of user 1001 left their ring$' || fail "$L: keyd did not take bob's session's Leave"
echo "$BOBS" | grep -aEq "^\[login\] user 1001's session: every process of it ended$" || fail "$L: bob's session's processes did not all end"
echo "$BOBS" | grep -aEq '^\[display\] session [0-9]+ ended: [0-9]+ windows? closed, the clipboard emptied$' || fail "$L: the display did not end bob's session"
echo "$BOBS" | grep -aEq 'still counted after they were killed' && fail "$L: a process of bob's outlived its kill"
# What the terminal keeps for a crash forgotten, and written down,
# before the log-in screen asks anyone again - no window in which a
# terminal crash brings bob's text back.
echo "$BOBS" | grep -aEq "^\[term\] window [0-9]+: the session's text forgotten: written down$" || fail "$L: the terminal did not forget bob's text"
echo "$BOBS" | sed -n "/^\[login\] the terminal forgot the session's text: written down$/,\$p" | grep -aq '^\[login\] ready - asking for a name$' \
    || fail "$L: the log-in screen asked again before the terminal had forgotten bob's text"
echo "$BOBS" | sed -n "/^\[login\] user 1001's session: every process of it ended$/,/^\[login\] the terminal forgot the session's text: written down$/p" | grep -aq '^\[login\] ready - asking for a name$' \
    && fail "$L: the log-in screen asked again before the terminal had forgotten bob's text"
[ -s "$LOG.off.ppm" ] || fail "no screenshot after the Log off"
# Ann's session: nothing of bob's runs, nothing he typed reached her.
ANNS=$(text "$L" | sed -n '/user 1000 logged in/,$p')
echo "$ANNS" | grep -aEq '^first$' || fail "$L: ann's first command did not run alone (something bob typed reached her shell)"
echo "$ANNS" | grep -aq 'leaked' && fail "$L: what bob typed reached ann's shell"
echo "$ANNS" | grep -aEq '\bcstay\b' && fail "$L: bob's cstay ran on into ann's session"
echo "$ANNS" | grep -aEq '\bcounter\b' && fail "$L: bob's counter ran on into ann's session"
# The terminal crashed in ann's session: nothing of bob's put back - not
# his pane, nor the layout it made, nor a line he typed.
CRASHED=$(echo "$ANNS" | sed -n '/^\[term\] asked to crash$/,$p')
[ -n "$CRASHED" ] || fail "$L: the terminal was not crashed in ann's session"
echo "$CRASHED" | grep -aEq '^\[term\] console [0-9]+x[0-9]+, in window' || fail "$L: no terminal came back after the crash"
echo "$CRASHED" | grep -aEq 'more panes were kept through the crash' && fail "$L: bob's pane came back after a terminal crash"
echo "$CRASHED" | grep -aEq 'the layout kept in the settings has' && fail "$L: bob's layout came back after a terminal crash"
echo "$CRASHED" | grep -aEq "^\[term\] the first pane's line discipline was kept: mode 0x[0-9a-f]+, [1-9][0-9]* bytes typed" && fail "$L: a half line came back after a terminal crash"
echo "$ANNS" | grep -aEq '^\[login\] the screen lock.s password: right$' || fail "$L: ann's lock did not open with her password"
echo "$ANNS" | grep -aEq '^\[display\] the question: Log off\?' || fail "$L: the menu's Log off did not ask first"
echo "$ANNS" | grep -aEq "^\[login\] user 1000's session: every process of it ended$" || fail "$L: ann's Log off did not end her session"
echo "$ANNS" | sed -n "/^\[login\] user 1000's session: every process of it ended$/,\$p" | sed -n "/^\[login\] the terminal forgot the session's text: written down$/,\$p" | grep -aq '^\[login\] ready - asking for a name$' \
    || fail "$L: the log-in screen asked again before the terminal had forgotten ann's text"
echo "$ANNS" | sed -n "/^\[login\] user 1000's session: every process of it ended$/,/^\[login\] the terminal forgot the session's text: written down$/p" | grep -aq '^\[login\] ready - asking for a name$' \
    && fail "$L: the log-in screen asked again before the terminal had forgotten ann's text"
# Never a password in the log.
for secret in "$ANN" "$BOB" wrong-one; do
    hasnt "$L" "$secret" "a password is in the log"
done
hasnt "$L" '\[shell\] ready - type a command' "the machine's shell showed its prompt with users made"

# The third boot: the terminal given up on during a session.
# Six ends in init's 30 s (term's restarts: 5 in 30 s): typed once, then
# taken back from the line's history (Up), each as soon as the new
# terminal is there - quick enough on a busy host.
AGAIN="up ret ~ next~~:[term],console"
STEPS="$SHOWN $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal \
$(line 'display crash terminal') next~~:[term],console $AGAIN $AGAIN $AGAIN $AGAIN \
up ret ~ next~~:term,given,up,on pause \
ctrl-alt-delete next:own,screen o next~~:every,process,of,it,ended $ASK"
boot "$LOG.third" 300 "$STEPS"
L=$LOG.third
has "$L" '^\[init\] term ended .* giving up on it$' "init did not give up on the crashing terminal"
has "$L" '^\[init\] term given up on: its kept text wiped and let go of, the shell.s screen closed$' "init did not wipe the given-up terminal's text"
text "$L" | sed -n "/^\[login\] user 1001's session: every process of it ended$/,\$p" | grep -aq '^\[login\] the terminal was given up on, its kept text gone: nothing to forget$' \
    || fail "$L: the log-in did not go on past a terminal given up on"
text "$L" | sed -n "/^\[login\] the terminal was given up on/,\$p" | grep -aq '^\[login\] ready - asking for a name$' \
    || fail "$L: the log-in screen did not ask again after a log off with the terminal given up on"

# The fourth boot (login-followups-1): the log-in screen's power
# buttons, by the keyboard. Name, password, Restart, Shut down: Tab
# twice from the name is Restart. Enter asks the log-in, which has the
# question put; Enter again restarts ("/": the machine's second start).
# Then Shut down: Escape cancels its question (the button keeps the
# focus), Enter asks it again, Enter switches the machine off.
# Restart's button first with Enter held 1.5 s (its repeats - the
# display's own - must not answer the question it asks), then Escape,
# then asked again and answered. The repeats are not logged, so this
# check counts on the display repeating a held key as it does in every
# window; the greeter's host tests and the display's filter (repeats
# only type into a field) are the rest of it.
STEPS="$SHOWN $ASK tab tab !sendkey,ret,1500 next:the,question,-,Restart,the,computer? pause esc pause \
ret next:the,question,-,Restart,the,computer? pause ret next~~:restarting:,init,asked \
/ $SHOWN $ASK tab tab tab ret next:the,question,-,Shut,down,the,computer? pause esc pause \
ret next:the,question,-,Shut,down,the,computer? pause ret"
boot "$LOG.fourth" 300 "$STEPS" "-action reboot=reset"
L=$LOG.fourth
has "$L" '^\[display\] the log-in screen: Restart - the question asked of the log-in$' "the log-in screen's Restart did not ask the log-in"
has "$L" '^\[login\] the log-in screen: Restart chosen - asked first$' "the log-in did not have Restart's question put"
has "$L" '^\[display\] the log-in screen: Restart chosen - told the log-in$' "Restart's question did not go to the log-in when answered"
BEFORE=$(text "$L" | sed -n '1,/^\[login\] restarting: init asked$/p')
[ "$(echo "$BEFORE" | grep -ac '^\[display\] the log-in screen: the question - Restart the computer?$')" -eq 2 ] || fail "$L: Restart's question was not put twice (a held Enter, Escape, asked again)"
[ "$(echo "$BEFORE" | grep -ac '^\[display\] the log-in screen: Restart chosen - told the log-in$')" -eq 1 ] || fail "$L: a held Enter answered Restart's question"
has "$L" '^\[login\] restarting: init asked$' "the log-in did not ask init to restart"
has "$L" '^\[init\] resetting: stopping the services$' "init did not reset the machine"
[ "$(text "$L" | grep -ac '^\[display\] the log-in screen: asking for the name$')" -ge 2 ] || fail "$L: the log-in screen did not ask again after the restart"
AFTER=$(text "$L" | sed -n '/^\[login\] restarting: init asked$/,$p')
[ "$(echo "$AFTER" | grep -ac '^\[display\] the log-in screen: the question - Shut down the computer?$')" -eq 2 ] || fail "$L: Shut down's question was not put twice (asked, cancelled, asked again)"
echo "$AFTER" | grep -aEq '^\[display\] the log-in screen: Shut down chosen - told the log-in$' || fail "$L: Shut down's question did not go to the log-in when answered"
echo "$AFTER" | grep -aEq '^\[login\] shutting down: init asked$' || fail "$L: the log-in did not ask init to shut down"
echo "$AFTER" | grep -aEq '^\[init\] switching off: stopping the services$' || fail "$L: init did not switch the machine off"
[ "$(echo "$AFTER" | grep -ac '^\[display\] the log-in screen: Shut down chosen - told the log-in$')" -eq 1 ] || fail "$L: the cancelled question shut down"
hasnt "$L" 'refused - ' "init refused the log-in screen's Restart or Shut down"

# The fifth boot: Shut down from bob's session with unsaved work - the
# question says so, the log-off's grace lets edit ask, then everything
# of the session ended before init is asked.
STEPS="$SHOWN $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal \
$(keys 'edit &') ret next~~:[edit],window pause $(keys 'work') pause \
ctrl-esc next:menu,opened $(keys 'shut') next:chosen,Shut,down ret next:the,question:,Shut,down pause ret"
boot "$LOG.fifth" 300 "$STEPS"
L=$LOG.fifth
has "$L" '^\[display\] the question: Shut down the computer\? \([0-9]+ windows? open, 1 with unsaved work, 0 sessions over SSH\)$' "the menu's Shut down did not count the unsaved window and the sessions over SSH"
has "$L" '^\[display\] menu: Shut down - the log-in told$' "the menu's Shut down did not go to the log-in"
has "$L" "^\[login\] user 1001's session: logging off \(Shut down asked at the display\)$" "the log-in did not log bob off for the Shut down"
has "$L" '^\[edit\] the close box: unsaved changes, asked again$' "edit was not asked to close (its unsaved work)"
OFF=$(text "$L" | sed -n "/logging off (Shut down asked at the display)/,\$p")
echo "$OFF" | sed -n "/^\[login\] user 1001's session: every process of it ended$/,\$p" | grep -aq '^\[login\] shutting down: init asked$' \
    || fail "$L: init was asked to shut down before bob's session had ended"
echo "$OFF" | grep -aEq '^\[init\] switching off: stopping the services$' || fail "$L: init did not switch the machine off"
hasnt "$L" "$BOB" "a password is in the log"
echo "login-test: the log-in screen, a wrong password, three sessions and three Log offs, one with the terminal given up on; Restart and Shut down from the log-in screen, by the keyboard; Shut down from a session with unsaved work, after its log-off"
