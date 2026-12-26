#!/bin/sh
# user-keys-test.sh - per-user keys on a system disk (TheTaaJ K184,
# k184-2): a user's files sealed with a key from their own key ring,
# which the log-in gives the file service for their session only.
#
#   usage: user-keys-test.sh ISO DISK LOG
#
# The disk is a test disk (make-test-disk) made on the host with
# `mkfs --encrypt=users --user-keys` as ann's. TFSTOOL is the host's
# tfstool, with TFSTOOL_USER and TFSTOOL_PASSWORD_FILE set to open it
# as ann.
#
#   host    carl's home made here first, a file in it - sealed with the
#           disk's key, as a home made before per-user keys.
#   first   ann's password unlocks the disk; useradd ann (an
#           administrator: her home given her key too, k184-rest-3),
#           useradd bob (his home given his key), useradd carl (his home
#           there already: not given it); poweroff.
#   second  bob logs in: his ring made, his key given with his session's
#           hold; a file written in his home and read; exit - his key
#           taken back by his session's number. ann logs in: his file is
#           there, but Locked to her; her own ring made and her key
#           given (k184-rest-3), a file written in her home and read;
#           holdcheck (k184-rest-1) - the
#           file service's session holds, its last left open for the
#           file service to count out when holdcheck exits, as when a
#           log-in is killed; poweroff.
#   third   bob logs in again: his ring unlocked, the same key, his file
#           read; exit. carl logs in (k184-wipe-1): his key given, his
#           home sealed with it file by file by the file service, his old
#           file read; poweroff.
#   host    the disk's own key (ann's slot) opens neither bob's file
#           nor ann's own, nor carl's old one now: each is sealed with
#           its user's key.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
: "${TFSTOOL:?TFSTOOL names tfstool on the host}"

fail() {
    echo "FAIL: $*" >&2
    exit 1
}
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" || fail "$1: $3"
}
hasnt() { # hasnt LOG PATTERN WHY
    if text "$1" | grep -aEq -- "$2"; then fail "$1: $3"; fi
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
# carl's home, from before per-user keys: made here, its file sealed with
# the disk's key (k184-wipe-1).
CARLWORDS=carls-old-letter-from-before-23
python3 -I -c 'import sys; open(sys.argv[1], "w").write((sys.argv[2] + "\n") * 40)' "$LOG.carl" "$CARLWORDS"
"$TFSTOOL" mkdir "$DISK" home > /dev/null 2>&1
"$TFSTOOL" mkdir "$DISK" home/carl > "$LOG.carl.made" 2>&1 || fail "carl's home could not be made on the host (log: $LOG.carl.made)"
"$TFSTOOL" put "$DISK" home/carl/old "$LOG.carl" >> "$LOG.carl.made" 2>&1 || fail "carl's file could not be put on the host (log: $LOG.carl.made)"
"$TFSTOOL" get "$DISK" home/carl/old 2>> "$LOG.carl.made" | grep -aqF "$CARLWORDS" || fail "carl's file is not read back with the disk's key before the boot"
rm -f "$LOG.carl"
"$TFSTOOL" dump "$DISK" > "$LOG.dump" 2>&1 || fail "tfstool dump failed on the disk (log: $LOG.dump)"

echo "Booting three times on one disk with per-user keys (logs: $LOG.first, .second, .third)..."
# boot LOG SECONDS KEYS
boot() { DISK=$DISK KEYS="$3" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
ANN=sesame-ann-7
BOB=sesame-bob-4
CARL=sesame-carl-9
WORDS=bobs-diary-page-one-42
ANNWORDS=anns-own-note-17
pw() { echo "next~~:$1 $(keys "$2") ret"; }
LOCKED='next~~:[login],the,disk,is,locked'
unlock() { echo "$LOCKED $(keys "$1") ret $(pw [login],asking,for,the,password "$2")"; }
ASK='next~~:[login],ready'

boot "$LOG.first" 240 "$(unlock ann $ANN) next~~:ready,-,type,a,command \
$(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~ \
$(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~ \
$(keys 'useradd carl') ret $(pw [login],asking,for,a,new,password $CARL) $(pw [login],asking,for,it,again $CARL) ~~ \
$(keys 'poweroff') ret"
has "$LOG.first" '^useradd: ann is user 1000, an administrator, home /home/ann$' "ann was not made the first user"
has "$LOG.first" '^useradd: bob is user 1001, home /home/bob$' "bob was not made a user"
has "$LOG.first" "^\[login\] user 1001's home is sealed with their own key$" "bob's home was not given his key"
has "$LOG.first" "^\[login\] user 1000's home is sealed with their own key$" "ann's home, an administrator's, was not given her key"
has "$LOG.first" '^useradd: carl is user 1002, home /home/carl$' "carl was not made a user"
hasnt "$LOG.first" "^\[login\] user 1002's home is sealed" "carl's home, not empty, was said to be given his key"
hasnt "$LOG.first" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

boot "$LOG.second" 300 "$(unlock bob $BOB) next~~:ready,in,another,terminal \
$(line "echo $WORDS > /home/bob/diary") $(line 'cat /home/bob/diary') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal \
$(line 'ls /home/bob') $(line 'cat /home/bob/diary') $(line "echo $ANNWORDS > /home/ann/note") $(line 'cat /home/ann/note') \
$(line 'holdcheck') $(keys 'poweroff') ret"
has "$LOG.second" '^\[login\] user 1001 logged in$' "bob was not logged in"
has "$LOG.second" "^\[login\] user 1001's key ring made$" "bob's key ring was not made"
has "$LOG.second" "^\[login\] user 1001's files' key given to the file service$" "bob's files' key was not given"
has "$LOG.second" "^\[[a-z.]+\] user 1001's key loaded: their files open$" "the file service did not load bob's key"
BOBS=$(text "$LOG.second" | sed -n '/user 1001 logged in/,/user 1001.s session ended/p')
echo "$BOBS" | grep -aEq "^$WORDS\$" || fail "$LOG.second: bob could not read the file he wrote in his home"
has "$LOG.second" "^\[login\] user 1001's files locked again$" "bob's files' key was not taken back at his session's end"
has "$LOG.second" "^\[[a-z.]+\] user 1001's key let go" "the file service did not let bob's key go"
# His log-in held his session (k184-rest-1) and ended it by its number.
has "$LOG.second" "^\[[a-z.]+\] user 1001's session [0-9]+ logged out: counted out$" "bob's log-out did not end his session by its number"
# holdcheck's: its checks, then its last session counted out by the file
# service when its hold closed - with no log-out - and the key let go.
has "$LOG.second" '^\[holdcheck\] [0-9]+ checks, all passed; session [0-9]+ left open$' "holdcheck's checks did not all pass"
hasnt "$LOG.second" '^\[holdcheck\] FAILED' "a holdcheck check failed"
has "$LOG.second" "^\[[a-z.]+\] user 64000's session [0-9]+ logged out: counted out$" "holdcheck's first session was not ended by its number"
GONE=$(text "$LOG.second" | grep -anE "^\[[a-z.]+\] user 64000's session [0-9]+ ended without its log-out: counted out$" | head -1 | cut -d: -f1)
[ -n "$GONE" ] || fail "$LOG.second: the file service did not count out the session whose hold closed"
LET=$(text "$LOG.second" | grep -anE "^\[[a-z.]+\] user 64000's key let go" | head -1 | cut -d: -f1)
[ -n "$LET" ] && [ "$LET" -gt "$GONE" ] || fail "$LOG.second: user 64000's key was not let go when its last session's hold closed"
[ "$(text "$LOG.second" | grep -acE "^\[[a-z.]+\] user 64000's key let go")" -eq 1 ] || fail "$LOG.second: user 64000's key let go more than once - at the first of two sessions"
ANNS=$(text "$LOG.second" | sed -n '/user 1000 logged in/,$p')
# An administrator's own key (k184-rest-3): her ring made at her first
# log-in, her files' key given for her session, her note read back.
has "$LOG.second" "^\[login\] user 1000's key ring made$" "ann's key ring, an administrator's, was not made"
has "$LOG.second" "^\[login\] user 1000's files' key given to the file service$" "ann's files' key was not given"
has "$LOG.second" "^\[[a-z.]+\] user 1000's key loaded: their files open$" "the file service did not load ann's key"
echo "$ANNS" | grep -aEq "^$ANNWORDS\$" || fail "$LOG.second: ann could not read the note she wrote in her home"
echo "$ANNS" | grep -aEq '^ *[0-9]+ +diary$' || fail "$LOG.second: bob's file was not listed to ann (its name is not sealed with his key)"
echo "$ANNS" | grep -aEq 'locked: the disk until someone logs in, or a file until its user does' \
    || fail "$LOG.second: bob's file was not Locked to ann while he was logged out"
echo "$ANNS" | grep -aEq "^$WORDS\$" && fail "$LOG.second: ann read bob's file while he was logged out"
hasnt "$LOG.second" "files' key: " "a step of bob's files' key failed"
hasnt "$LOG.second" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

boot "$LOG.third" 300 "$(unlock bob $BOB) next~~:ready,in,another,terminal \
$(line 'cat /home/bob/diary') $(keys 'exit') ret $ASK \
$(keys 'carl') ret $(pw [login],asking,for,the,password $CARL) next~~:ready,in,another,terminal \
see~~:home,sealed,with,their,own,key: $(line 'cat /home/carl/old') $(keys 'poweroff') ret"
has "$LOG.third" "^\[login\] user 1001's key ring unlocked$" "bob's key ring was not unlocked at his second log-in"
has "$LOG.third" "^$WORDS\$" "bob's file was not read at his second log-in: his key was not the same"
# carl's home from before (k184-wipe-1): his log-in gave his key, then
# asked the file service to seal his home with it; it did, between
# requests, and he reads his file as before.
has "$LOG.third" "^\[login\] user 1002's files' key given to the file service$" "carl's files' key was not given"
has "$LOG.third" "^\[login\] user 1002's home: its files are being sealed with their own key$" "carl's home was not asked to be sealed with his key"
has "$LOG.third" "^\[[a-z.]+\] user 1002's home sealed with their own key: 1 files written again$" "the file service did not seal carl's home with his key"
CARLS=$(text "$LOG.third" | sed -n '/user 1002 logged in/,$p')
echo "$CARLS" | grep -aEq "^$CARLWORDS\$" || fail "$LOG.third: carl could not read his old file after it was sealed with his key"
hasnt "$LOG.third" "home: not sealed with their key|sealing it with their key stopped" "carl's home's re-seal failed"
hasnt "$LOG.third" "files' key: " "a step of bob's files' key failed"
hasnt "$LOG.third" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

# On the host, with the disk's own key (ann's slot): bob's file is
# there, and refused - sealed with a key the disk's slots do not hold.
"$TFSTOOL" ls "$DISK" home/bob > "$LOG.host" 2>&1 || fail "tfstool could not list bob's home (log: $LOG.host)"
grep -aq 'diary' "$LOG.host" || fail "bob's file is not on the disk (log: $LOG.host)"
if "$TFSTOOL" get "$DISK" home/bob/diary >> "$LOG.host" 2>&1; then
    fail "the disk's own key opened bob's file (log: $LOG.host)"
fi
grep -aqF "$WORDS" "$LOG.host" && fail "bob's words came out with the disk's own key (log: $LOG.host)"
grep -aqF "$WORDS" "$DISK" && fail "bob's words are on the disk as he wrote them"
# ann's note too (k184-rest-3): an administrator's home is sealed with her
# own key, which the disk's slots (hers among them) do not hold.
"$TFSTOOL" ls "$DISK" home/ann >> "$LOG.host" 2>&1 || fail "tfstool could not list ann's home (log: $LOG.host)"
if "$TFSTOOL" get "$DISK" home/ann/note >> "$LOG.host" 2>&1; then
    fail "the disk's own key opened ann's note (log: $LOG.host)"
fi
grep -aqF "$ANNWORDS" "$LOG.host" && fail "ann's words came out with the disk's own key (log: $LOG.host)"
grep -aqF "$ANNWORDS" "$DISK" && fail "ann's words are on the disk as she wrote them"
# carl's old file (k184-wipe-1): read here with the disk's key before the
# boot, refused now - sealed with his.
"$TFSTOOL" ls "$DISK" home/carl >> "$LOG.host" 2>&1 || fail "tfstool could not list carl's home (log: $LOG.host)"
grep -aq 'old' "$LOG.host" || fail "carl's file is not on the disk (log: $LOG.host)"
if "$TFSTOOL" get "$DISK" home/carl/old >> "$LOG.host" 2>&1; then
    fail "the disk's own key opened carl's old file: his home was not sealed with his key (log: $LOG.host)"
fi
grep -aqF "$CARLWORDS" "$LOG.host" && fail "carl's words came out with the disk's own key (log: $LOG.host)"

for log in "$LOG.first" "$LOG.second" "$LOG.third"; do
    hasnt "$log" 'sesame' "a password is in the log"
done
echo "user-keys: a user's home sealed with their own key - an administrator's too, and one made before per-user keys at its user's log-in - given for their session and taken back after; locked to an administrator meanwhile; the same key at the next log-in; not opened by the disk's key"
