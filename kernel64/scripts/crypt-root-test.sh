#!/bin/sh
# crypt-root-test.sh - a system disk encrypted for its users (TheTaaJ
# K109, k109-2): locked until a log-in, unlocked by a user's password,
# each user's slot kept with the user list, and none of its files'
# words on the disk.
#
#   usage: crypt-root-test.sh ISO DISK LOG
#
# The disk is a test disk (make-test-disk) made on the host with
# `mkfs --encrypt=users` as ann's: her slot the first, no user list yet.
# TFSTOOL is the host's tfstool, with TFSTOOL_USER and
# TFSTOOL_PASSWORD_FILE set to open it as ann.
#
#   host    the image holds none of the words of the files put on it,
#           and its superblocks name a slot block.
#   first   the disk locked: a wrong password and an unknown name refused
#           alike, ann's unlocks; no list yet, so the shell as on a disk
#           with no users. Its files are read; useradd ann (her slot
#           changed to the same password), useradd bob (a slot of his);
#           poweroff.
#   second  bob's password unlocks the disk and logs him in, with his
#           view only; exit; ann logs in (the disk open already: the
#           list's own log-in); userdel bob (his slot gone); poweroff.
#   third   bob's password no longer unlocks; ann's does; poweroff.
#   fourth  the current slot block changed on the host: refused as
#           damaged, never as a wrong password; no shell.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
: "${TFSTOOL:?TFSTOOL names tfstool on the host}"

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

# On the host: what was put on the disk is not on it as it was.
# (make-test-disk's files: /welcome, /docs/readme, /long.)
for words in 'Hello from the host' 'Read me, from the host' 'line 150 of 300'; do
    grep -aqF -- "$words" "$DISK" && fail "the disk image holds \"$words\" as it was put: not encrypted"
done
"$TFSTOOL" dump "$DISK" > "$LOG.dump" 2>&1 || fail "tfstool dump failed on the disk (log: $LOG.dump)"
grep -aEq '^ +user slot block at [0-9]+ \(places [0-9]+ and [0-9]+\), generation [0-9]+$' "$LOG.dump" \
    || fail "the superblocks name no user slot block (log: $LOG.dump)"

echo "Booting four times on one encrypted disk (logs: $LOG.first, .second, .third, .fourth)..."
# boot LOG SECONDS KEYS [DISK]
boot() { DISK=${4:-$DISK} KEYS="$3" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
ANN=sesame-ann-7
BOB=sesame-bob-4
# A password asked for: typed when the question is in the log (the
# question itself is on the screen only).
pw() { echo "next~~:$1 $(keys "$2") ret"; }
LOCKED='next~~:[login],the,disk,is,locked'
# Typed to the disk's question: NAME, then the password.
unlock() { echo "$LOCKED $(keys "$1") ret $(pw [login],asking,for,the,password "$2")"; }
WRONG='next~~:Wrong,name,or,password'

boot "$LOG.first" 240 "$(unlock ann wrong-one) $WRONG $(unlock nobody $ANN) $WRONG \
$(unlock ann $ANN) next~~:ready,-,type,a,command \
$(line 'cat /welcome') $(line 'cat /docs/readme') $(line 'users') \
$(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~ \
$(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~ \
$(line 'users') $(keys 'poweroff') ret"
has "$LOG.first" '^\[fs\] the disk is encrypted: every request is answered Locked until a log-in unlocks it' "fs did not start the disk locked"
[ "$(text "$LOG.first" | grep -aEc '^Wrong name or password\. Try again in [0-9]+ s\.$')" -eq 2 ] \
    || fail "$LOG.first: a wrong password and an unknown name were not refused alike"
[ "$(text "$LOG.first" | grep -aEc '^\[fs\] a log-in did not unlock the disk')" -eq 2 ] \
    || fail "$LOG.first: fs did not refuse the two wrong log-ins"
has "$LOG.first" '^\[login\] the disk unlocked$' "ann's password did not unlock the disk"
has "$LOG.first" '^\[fs\] a log-in unlocked the disk \(in [0-9]+ ms, the loop answering meanwhile\)$' "fs did not say the disk was unlocked"
has "$LOG.first" '^\[fs\] ready: TaajFS on the disk' "fs did not serve the disk once unlocked"
has "$LOG.first" '^Hello from the host$' "a file of the disk could not be read once unlocked"
has "$LOG.first" '^Read me, from the host$' "a file in a directory could not be read once unlocked"
has "$LOG.first" '^no users: TheTaaJ starts without a log-in' "a disk with no list did not start as one with no users"
has "$LOG.first" '^useradd: ann is user 1000, an administrator, home /home/ann$' "ann was not made the first user"
has "$LOG.first" '^useradd: bob is user 1001, home /home/bob$' "bob was not made a user"
hasnt "$LOG.first" "user slot was not written" "a user's slot was not written"
hasnt "$LOG.first" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

ASK='next~~:[login],ready'
boot "$LOG.second" 240 "$(unlock bob $BOB) next~~:ready,in,another,terminal \
$(line 'pwd') $(line 'ls /home') $(line 'cat /welcome') $(line 'cat /etc/users') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal \
$(line 'userdel bob') $(line 'users') $(keys 'poweroff') ret"
has "$LOG.second" '^\[login\] the disk unlocked$' "bob's password did not unlock the disk"
has "$LOG.second" '^\[login\] user 1001 logged in$' "bob was not logged in by the password that unlocked the disk"
[ "$(text "$LOG.second" | grep -aEc '^\[login\] the disk is locked - asking for a name$')" -eq 1 ] \
    || fail "$LOG.second: the disk was asked for again after it was unlocked"
BOBS=$(text "$LOG.second" | sed -n '/user 1001 logged in/,/user 1001.s session ended/p')
echo "$BOBS" | grep -aEq '^/home/bob$' || fail "$LOG.second: bob's session did not start in his home"
echo "$BOBS" | grep -aEq 'Hello from the host' || fail "$LOG.second: bob could not read the system's files"
echo "$BOBS" | grep -aEq '/etc/users: no such file or directory' || fail "$LOG.second: bob read the user list"
has "$LOG.second" '^\[login\] user 1000 logged in \(an administrator\)$' "ann did not log in on the open disk"
has "$LOG.second" '^\[login\] user 1001 taken out$' "bob was not taken out"
hasnt "$LOG.second" "user slot was not (written|removed)" "a user's slot was not changed"
hasnt "$LOG.second" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "something failed"

boot "$LOG.third" 180 "$(unlock bob $BOB) $WRONG $(unlock ann $ANN) next~~:ready,in,another,terminal \
$(line 'users') $(keys 'poweroff') ret"
has "$LOG.third" '^Wrong name or password\. Try again in [0-9]+ s\.$' "bob's password still unlocked the disk after userdel"
hasnt "$LOG.third" '^\[login\] user 1001 logged in' "bob logged in after userdel"
has "$LOG.third" '^\[login\] user 1000 logged in \(an administrator\)$' "ann could not log in after bob was taken out"

# The slot block the newest superblock names, changed on the host: one
# byte of its first slot's salt (24 bytes of header, then the salt at 28
# in the slot: taajfs/src/slots.rs). The superblock's hash of the block
# and the block's MAC no longer hold - damage,
# which no password gets past, and which is not called a wrong password.
"$TFSTOOL" dump "$DISK" > "$LOG.dump2" 2>&1 || fail "tfstool dump failed after the boots"
place=$(sed -n 's/^ *user slot block at \([0-9]*\) .*/\1/p' "$LOG.dump2" | tail -1)
[ -n "$place" ] || fail "no slot block in $LOG.dump2"
cp "$DISK" "$DISK.damaged" || fail "cannot copy the disk"
byte=$(( place * 4096 + 24 + 28 ))
old=$(od -An -tu1 -j "$byte" -N1 "$DISK.damaged" | tr -d ' ')
printf "$(printf '\\%03o' $(( (old + 1) % 256 )))" | dd of="$DISK.damaged" bs=1 seek="$byte" conv=notrunc 2> /dev/null \
    || fail "cannot change the slot block"
boot "$LOG.fourth" 90 "$(unlock ann $ANN) ~~" "$DISK.damaged"
has "$LOG.fourth" '^\[fs\] a log-in did not unlock the disk: ' "the damaged slot block was not refused"
hasnt "$LOG.fourth" '^\[login\] the disk unlocked$' "a damaged slot block unlocked the disk"
hasnt "$LOG.fourth" '\[shell\] ready' "a damaged slot block gave a shell"
rm -f "$DISK.damaged"

# The passwords: in no log and on no screen, at any boot.
for log in "$LOG.first" "$LOG.second" "$LOG.third" "$LOG.fourth"; do
    hasnt "$log" 'sesame' "a password is in the log"
done
echo "crypt-root: the disk locked until a log-in; a wrong password and an unknown name refused alike; each user's password unlocks it; slots kept with the users; a damaged slot block refused; none of its files' words on the disk"
