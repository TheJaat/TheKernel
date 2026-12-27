#!/bin/sh
# users-test.sh - users and the log-in (TheTaaJ K108, users-1 to 3): a
# user list made in the shell, a log-in at the next start, an
# administrator's session with the whole disk and a user's with only
# their view of it, the password never shown or logged, and a damaged
# list that never starts without a log-in.
#
#   usage: users-test.sh ISO DISK LOG
#
# Three boots of one machine on one disk (a test disk, make-test-disk):
#   first   no users: the shell as always. useradd ann (the first: an
#           administrator), useradd bob; a name refused before any
#           password is asked; two passwords that differ; users;
#           cat /etc/users (Argon2id at 64 MiB, 3 passes); poweroff.
#   second  the log-in: a wrong password and an unknown name refused
#           alike; bob's session - his home, the system read only, no
#           other home, no user list, /tmp his own; exit; ann's - the
#           whole disk; /etc/users broken: the next log-in from its
#           previous version; that broken too; poweroff. And each user's
#           key ring (users-4): bob's made at his log-in, a key kept in
#           it, locked when he logs out, unlocked with his key at his
#           next; ann's session never sees it; ann's `passwd bob` while
#           he is out sets his ring aside - typed `passwd b` and Tab:
#           an administrator's Tab completes users' names (K267).
#           And a volume per user (K237, small-audio-1): bob sets 30,
#           which is his again at his next log-in; the machine's comes
#           back each time he logs out; he cannot write the log-in's
#           own names (user.*, audio.machine-volume*: guarded).
#   third   the list and its previous version damaged: no log-in, and
#           no shell with everything.

set -u
ISO=$1
DISK=$2
LOG=$3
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
echo "Booting three times on one disk for users and the log-in (logs: $LOG.first, .second, .third)..."
boot() { DISK=$DISK KEYS="$3" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
# Typed where nothing is shown: the passwords are in no log, on no screen.
ANN=sesame-ann-7
BOB=sesame-bob-4
BOB2=sesame-bob-9
# A password asked for: typed when the question is on the screen.
# The log says when one is asked for (the question itself is on the screen).
pw() { echo "next~~:$1 $(keys "$2") ret"; }

READY='see~~:ready,-,type,a,command'
boot "$LOG.first" 150 "$READY $(line 'users') \
$(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~ \
$(line 'useradd Bad') \
$(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~ \
$(keys 'useradd carl') ret $(pw [login],asking,for,a,new,password one) $(pw [login],asking,for,it,again two) ~ \
$(line 'echo secret > /home/ann/mine') $(line 'useradd ann') $(line 'users') $(line 'cat /etc/users') $(line 'cat /etc/private') $(line 'ls /home') $(keys 'poweroff') ret"
has "$LOG.first" '^no users: TheTaaJ starts without a log-in' "users did not say there were none"
has "$LOG.first" '^useradd: ann is user 1000, an administrator, home /home/ann$' "the first user was not made an administrator"
has "$LOG.first" '^From the next start TheTaaJ asks for a name and password\.$' "the first user's making did not say a log-in comes"
has "$LOG.first" '^useradd: bob is user 1001, home /home/bob$' "bob was not made a user"
has "$LOG.first" '^useradd: a name is 1 to 32 lower-case' "a bad name was not refused"
has "$LOG.first" '^the two were not the same: nothing changed$' "two different passwords were not refused"
has "$LOG.first" '^useradd: there is a user of that name$' "a name twice was not refused"
[ "$(text "$LOG.first" | grep -aEc '^\[login\] asking for a new password$')" -eq 3 ] || fail "$LOG.first: a password was asked for a refused name (3 asked for: ann, bob, carl)"
has "$LOG.first" '^ann +1000  administrator$' "users did not list ann"
has "$LOG.first" '^bob +1001  user$' "users did not list bob"
has "$LOG.first" '^ann:1000:admin:\$argon2id\$v=19\$m=65536,t=3,p=1\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$' "ann's line is not an Argon2id hash at 64 MiB and 3 passes"
has "$LOG.first" '^bob:1001:user:\$argon2id\$' "bob's line is not there"
has "$LOG.first" '^etc/users\.made$' "/etc/private does not hide the users' mark"
has "$LOG.first" '^\[login\] user 1000 made \(an administrator\)$' "the log did not say the user was made"
hasnt "$LOG.first" '^useradd: the home' "a home was not made"
hasnt "$LOG.first" 'carl:' "carl was made with two different passwords"
hasnt "$LOG.first" 'ready - asking for a name' "the first start asked for a log-in with no users"

# The log-in. After each refusal, the next question; after each session, the log-in again.
ASK='next~~:[login],ready'
LOGIN="$(keys 'ann') ret $(pw [login],asking,for,the,password wrong-one) next~~:Wrong,name,or,password $ASK \
$(keys 'nobody') ret $(pw [login],asking,for,the,password $ANN) next~~:Wrong,name,or,password $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal \
$(line 'pwd') $(line 'cat /var/session') $(line 'ls /home') $(line 'ls /home/ann') $(line 'cat /etc/users') $(line 'cat /welcome') \
$(line 'cat /system/share/probe') $(line 'echo x > /system/share/probe') $(line 'cat /system/share/probe') \
$(line 'setting set power.lid nothing') $(line 'setting set ssh.admins yes') $(line 'setting set audio.volume 30') \
$(line 'setting set user.1000.volume 5') $(line 'setting set audio.machine-volume 5') $(line 'setting set audio.machine-volume-user 1000') \
$(line 'echo x > /etc/mine') $(line 'echo mine > note') $(line 'cat /home/bob/note') \
$(line 'echo t > /tmp/t') $(line 'cat /tmp/t') $(line 'useradd eve') \
$(line 'with files cfile cat /home/ann/mine') $(line 'with files cfile cat ../ann/mine') $(line 'mv note /home/ann/note') $(line 'ls /home/bob') \
$(line 'keyring make seal notes') $(line 'keyring list') $(line 'keyring lock') $(line 'keyring list') $(line 'keyring unlock < note') \
$(keys 'exit') ret $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal \
$(line 'keyring list') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal \
$(line 'ls /home') $(line 'cat /var/session') $(line 'cat /home/bob/note') $(line 'cat /home/ann/mine') $(line 'keyring list') \
$(keys 'passwd b') tab ret $(pw [login],asking,for,a,new,password $BOB2) $(pw [login],asking,for,it,again $BOB2) ~~ \
$(line 'echo broken > /etc/users') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal \
$(line 'echo broken > /etc/users.old') $(keys 'poweroff') ret"
boot "$LOG.second" 300 "$ASK $LOGIN"
has "$LOG.second" '^\[login\] ready - asking for a name$' "no log-in was asked for"
hasnt "$LOG.second" '\[shell\] ready - type a command' "the first terminal's shell showed its prompt with users made"
[ "$(text "$LOG.second" | grep -aEc '^Wrong name or password\. Try again in [0-9]+ s\.$')" -eq 2 ] || fail "$LOG.second: a wrong password and an unknown name were not refused alike"
has "$LOG.second" '^\[login\] user 1001 logged in$' "bob did not log in"
has "$LOG.second" '^/home/bob$' "bob's session did not start in his home"
# chooser-session-1: the log-in says who is at the keyboard, for the
# file chooser - bob's session, then ann's.
has "$LOG.second" '^user home/bob$' "bob's session did not write who is at the keyboard (/var/session)"
has "$LOG.second" '^admin home/ann$' "ann's session did not write who is at the keyboard (/var/session)"
has "$LOG.second" '^ +dir  bob/$' "ls /home did not show bob's home"
BOBS=$(text "$LOG.second" | sed -n '/user 1001 logged in/,/user 1001.s session ended/p')
echo "$BOBS" | grep -aEq ' dir  ann/' && fail "$LOG.second: bob saw ann's home"
echo "$BOBS" | grep -aEq '/home/ann: no such file or directory' || fail "$LOG.second: bob reached ann's home"
echo "$BOBS" | grep -aEq '/etc/users: no such file or directory' || fail "$LOG.second: bob read the user list"
echo "$BOBS" | grep -aEq 'Hello from the host' || fail "$LOG.second: bob could not read the system's files"
echo "$BOBS" | grep -aEq 'the files are read-only here' || fail "$LOG.second: bob wrote to /etc"
# /system, read-only (users-system-1, the user's decision of
# 2026-12-22): bob reads the probe package's file, before and after a
# write to it, which changed nothing.
[ "$(echo "$BOBS" | grep -aEc '^probe: the system, read only$')" -eq 2 ] || fail "$LOG.second: bob could not read /system, or his write changed it"
echo "$BOBS" | grep -aEq '^x$' && fail "$LOG.second: bob's write to /system was read back"
# The ordinary settings, by an ordinary user at the console
# (user-settings-1, the user's decision of 2026-12-22); never a guarded
# one (settings-guard-1: ssh.admins only on settings.admin).
echo "$BOBS" | grep -aEq '^setting: power.lid=nothing$' || fail "$LOG.second: bob could not change an ordinary setting"
has "$LOG.second" '^\[settings\] power.lid=nothing$' "settingsd did not keep bob's power.lid"
echo "$BOBS" | grep -aEq "^setting: ssh.admins can be changed only in an administrator's session$" || fail "$LOG.second: bob was not refused ssh.admins"
hasnt "$LOG.second" '^\[settings\] ssh.admins=yes$' "bob turned administrators' SSH log-ins on"
# A volume per user (K237, small-audio-1): the machine's (never set: the
# mixer's 100) kept at bob's log-in; his 30 kept as his when he logs out
# and the machine's put back; his 30 on again at his next log-in, the
# machine's back after it. settingsd says a setting only when it changes.
has "$LOG.second" '^\[settings\] audio.machine-volume=100$' "the log-in did not keep the machine's volume"
has "$LOG.second" '^\[settings\] user.1001.volume=30$' "bob's volume was not kept as his"
volumes=$(text "$LOG.second" | grep -aE '^\[settings\] audio.volume=' | sed 's/.*=//' | tr '\n' ' ')
[ "$volumes" = "30 100 30 100 " ] || fail "$LOG.second: the volume went $volumes- not bob's 30, the machine's 100, his 30 again, the machine's 100"
has "$LOG.second" '^\[settings\] user.1000.volume=100$' "ann's volume was not kept as hers"
hasnt "$LOG.second" "^\[login\] user [0-9]+'s volume" "the log-in could not write a volume"
# The session marked open while it has its own volume, cleared at its
# end with the machine's kept volume (a session never ended is ended at
# the next log-in: users' host tests); the log-in's names guarded.
has "$LOG.second" '^\[settings\] audio.machine-volume-user=1001$' "the log-in did not mark bob's session open"
has "$LOG.second" '^\[settings\] audio.machine-volume-user=$' "the log-in did not clear the session's mark"
has "$LOG.second" '^\[settings\] audio.machine-volume=$' "the log-in did not clear the machine's kept volume"
for name in user.1000.volume audio.machine-volume audio.machine-volume-user; do
    echo "$BOBS" | grep -aEq "^setting: $name can be changed only in an administrator's session$" || fail "$LOG.second: bob was not refused $name"
done
hasnt "$LOG.second" '^\[settings\] (user.1000.volume|audio.machine-volume)=5$' "bob wrote the log-in's own volume names"
# A C program's open, through the view (libc's own path, J62's mounts)
# and with ".." worked out by the client; a rename into another home.
echo "$BOBS" | grep -aEq '^cfile: /home/ann/mine: no such file or directory' || fail "$LOG.second: a C program of bob's reached ann's file"
echo "$BOBS" | grep -aEq '^cfile: \.\./ann/mine: no such file or directory' || fail "$LOG.second: a C program of bob's reached ann's file by .."
echo "$BOBS" | grep -aEq 'secret' && fail "$LOG.second: bob read ann's file"
echo "$BOBS" | grep -aEq '^ +[0-9]+  note$' || fail "$LOG.second: bob's note left his home (mv into ann's)"
has "$LOG.second" '^mine$' "bob could not write in his home"
has "$LOG.second" '^t$' "bob had no /tmp of his own"
has "$LOG.second" '^useradd: only an administrator can see or change the users' "bob could change the user list"
has "$LOG.second" '^\[login\] user 1000 logged in \(an administrator\)$' "ann did not log in"
has "$LOG.second" '^secret$' "ann could not read her own file (or it was never there to hide)"
has "$LOG.second" 'list of users was damaged: its previous version is used' "a broken list was not replaced by its previous version"
[ "$(text "$LOG.second" | grep -aEc '^\[login\] user 1000 logged in')" -eq 2 ] || fail "$LOG.second: ann did not log in twice (the second time from the previous list)"
# Each user's key ring (users-4).
has "$LOG.second" '^\[keyd\] user 1001.s session: their ring made$' "bob's key ring was not made at his first log-in"
has "$LOG.second" '^\[login\] user 1001.s key ring made$' "the log-in did not give bob his key ring"
echo "$BOBS" | grep -aEq '^keyring: made notes, a seal key$' || fail "$LOG.second: bob could not keep a key in his ring"
has "$LOG.second" '^\[keyd\] made notes, a seal key, in user 1001.s ring$' "bob's key was not kept in his own ring"
echo "$BOBS" | grep -aEq '^keyring: .*(refused|not a request on a session)' || fail "$LOG.second: bob's session could unlock a ring"
# keyd-lock-1: a session may lock its own ring (as the screen lock does,
# through the log-in) - its keys refused from then on, its session kept -
# but never unlock it: only the log-in's Session, with the password.
echo "$BOBS" | grep -aEq '^keyring: locked$' || fail "$LOG.second: bob's session could not lock its own ring (keyd-lock-1)"
has "$LOG.second" '^\[keyd\] user 1001.s ring locked, their session kept: ' "keyd did not lock bob's ring on his session's channel"
echo "$BOBS" | grep -aEq '^keyring: the keyring is locked$' || fail "$LOG.second: bob's locked ring did not refuse a list with 'locked'"
has "$LOG.second" '^\[keyd\] user 1001.s ring locked: their last session let go of it' "bob's ring was not locked when he logged out"
has "$LOG.second" '^\[login\] user 1001.s key ring unlocked$' "bob's key ring was not unlocked at his next log-in"
[ "$(text "$LOG.second" | grep -aEc '^notes$')" -eq 2 ] || fail "$LOG.second: bob's kept key was not listed in both his sessions"
ANNS=$(text "$LOG.second" | sed -n '/user 1000 logged in/,/user 1000.s session ended/p' | head -n 400)
echo "$ANNS" | grep -aEq '^notes$' && fail "$LOG.second: ann's session saw bob's kept key"
has "$LOG.second" "^passwd: bob is not logged in, so their key ring could not be moved to the new password: it was set aside" "passwd did not set bob's locked ring aside"
has "$LOG.second" '^\[keyd\] user 1001.s ring set aside, as /var/keys/users/1001\.retired$' "keyd did not set bob's ring aside"
hasnt "$LOG.second" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

boot "$LOG.third" 60 ""
has "$LOG.third" '^\[login\] the user list is damaged, and its previous version too' "a damaged list was not said"
has "$LOG.third" 'No one can log in until it is mended' "the damage was not shown on the screen"
hasnt "$LOG.third" '\[shell\] ready|\[login\] ready' "a damaged list gave a prompt or a log-in"

# The passwords: in no log and on no screen, at any boot - the system
# log on the disk is the same lines (logd keeps what the debug log says).
for log in "$LOG.first" "$LOG.second" "$LOG.third"; do
    hasnt "$log" 'sesame' "a password is in the log"
done
echo "users: made in the shell, the first an administrator; a log-in; a user's session sees only its home and the system, and a key ring of its own; a damaged list fails closed; no password logged"
