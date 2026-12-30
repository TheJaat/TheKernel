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
echo "Booting twice on one disk for the log-in screen and Log off (logs: $LOG.first, .second)..."
boot() { DISK=$DISK KEYS="$3" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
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
echo "$BOBS" | grep -aEq "^\[login\] user 1001's key ring locked: logging off$" || fail "$L: bob's key ring was not locked at his Log off"
echo "$BOBS" | grep -aEq "^\[login\] user 1001's session: every process of it ended$" || fail "$L: bob's session's processes did not all end"
echo "$BOBS" | grep -aEq '^\[display\] session [0-9]+ ended: [0-9]+ windows? closed, the clipboard emptied$' || fail "$L: the display did not end bob's session"
echo "$BOBS" | grep -aEq 'still counted after they were killed' && fail "$L: a process of bob's outlived its kill"
[ -s "$LOG.off.ppm" ] || fail "no screenshot after the Log off"
# Ann's session: nothing of bob's runs, nothing he typed reached her.
ANNS=$(text "$L" | sed -n '/user 1000 logged in/,$p')
echo "$ANNS" | grep -aEq '^first$' || fail "$L: ann's first command did not run alone (something bob typed reached her shell)"
echo "$ANNS" | grep -aq 'leaked' && fail "$L: what bob typed reached ann's shell"
echo "$ANNS" | grep -aEq '\bcstay\b' && fail "$L: bob's cstay ran on into ann's session"
echo "$ANNS" | grep -aEq '\bcounter\b' && fail "$L: bob's counter ran on into ann's session"
echo "$ANNS" | grep -aEq '^\[login\] the screen lock.s password: right$' || fail "$L: ann's lock did not open with her password"
echo "$ANNS" | grep -aEq '^\[display\] the question: Log off\?' || fail "$L: the menu's Log off did not ask first"
echo "$ANNS" | grep -aEq "^\[login\] user 1000's session: every process of it ended$" || fail "$L: ann's Log off did not end her session"
# Never a password in the log.
for secret in "$ANN" "$BOB" wrong-one; do
    hasnt "$L" "$secret" "a password is in the log"
done
hasnt "$L" '\[shell\] ready - type a command' "the machine's shell showed its prompt with users made"
echo "login-test: the log-in screen, a wrong password, two sessions and two Log offs"
