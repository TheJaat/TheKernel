#!/bin/sh
# hibernate-user-test.sh - a hibernated session resumed only at its own
# user's log-in (TheTaaJ K245, k245-user-1, with TheJat-WSL's
# k245-keyd-1).
#
#   usage: hibernate-user-test.sh ISO DISK LOG
#
# Needs TFSTOOL (the host's tfstool) to mark the disk as a test disk:
# `hibernate` writes nothing to a disk without the file hibernate-test.
# One CPU and 384 MiB throughout: the log-ins' Argon2id takes 64 MiB.
# (One CPU was needed until k245-smp-1; hibernate-test.sh now makes and
# resumes an image with two, and this test keeps the one-CPU case.)
#
#   first   no users: power.button set to hibernate (kept by settingsd);
#           useradd ann (the first: an administrator) and bob; poweroff.
#   second  ann logs in, sets a shell variable, and the power button is
#           pressed: init starts `hibernate image --keyring`, which finds
#           her at the keyboard (/var/session) and seals the image with
#           her own ring (keyd's HibernateUser, image version 4) - an
#           administrator's ring, kept unlocked by the log-in through her
#           session since k220-k245-1 (until then: no image for an
#           administrator); written, the machine switches itself off.
#   third   init starts `hibernate resume --keyring` (at every boot; with
#           no image it ends at once, saying nothing), which waits for
#           ann's log-in (keyd's WaitUser); the log-in's screen says so
#           (k220-k245-1). bob logs in first: nothing is resumed, and the
#           power button gives no image - ann's waiting session would be
#           written over. He logs out; ann logs in: the image is opened
#           with her ring, the machine is restored and her shell is back
#           with its variable. She logs out; bob logs in, sets a variable
#           and the button is pressed: his image, sealed with his ring.
#   fourth  the log-in's screen says bob's session waits. ann logs in
#           first: nothing is resumed, and her session works. She logs
#           out; bob logs in: his session is back with its variable.
#   fifth   bob's session hibernated again (one CPU).
#   sixth   two CPUs: bob logs in, and his image - made with one - is
#           refused for good: put aside as /var/hibernate.failed, so the
#           log-in no longer says it waits, and ann's press writes her
#           own image (review of k220-k245-1: it stayed in
#           /var/hibernate, and every other user's hibernation failed
#           with "holds bob's session").

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.first, .second, .third, .fourth, .fifth, .sixth)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq -- "$2" || fail "$1: $3"; }
hasnt() {
    text "$1" | grep -aEq -- "$2" && fail "$1: $3"
    return 0
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }
# A password: typed when the log-in asks for it (it is on no screen).
pw() { echo "next~~:$1 $(keys "$2") ret"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
# No apostrophe in the words: bash reads a quote inside ${VAR:?WORD} even
# within double quotes, and then cannot parse the file (dash can) - found
# by TheJat-WSL (mail 269), full-1218-mak-fix-1.
: "${TFSTOOL:?TFSTOOL must name the tfstool of the host}"
printf 'this disk is a test disk: hibernate may write var/hibernate\n' > "$LOG.mark"
"$TFSTOOL" put "$DISK" hibernate-test "$LOG.mark" > /dev/null || fail "cannot mark the disk"

boot() { DISK=$DISK SMP=${CPUS:-1} MEMORY=384M KEYS="$3" "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"; }
ANN=sesame-ann-7
BOB=sesame-bob-4
READY='see~~:ready,-,type,a,command'
ASK='next~~:[login],ready'
IN='next~~:ready,in,another,terminal'

echo "Booting to make two users (log: $LOG.first)..."
boot "$LOG.first" 150 "$READY $(line 'setting set power.button hibernate') \
$(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~ \
$(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~ \
$(keys 'poweroff') ret"
has "$LOG.first" '^setting: power\.button=hibernate$' "power.button was not set"
has "$LOG.first" '^useradd: ann is user 1000, an administrator' "ann was not made"
has "$LOG.first" '^useradd: bob is user 1001' "bob was not made"

echo "Booting for ann's session, hibernated by the power button (log: $LOG.second)..."
boot "$LOG.second" 360 "$ASK $(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) $IN \
$(line 'KEPT=anns-tea') !system_powerdown"
has "$LOG.second" '^\[login\] user 1000 logged in \(an administrator\)$' "ann did not log in"
has "$LOG.second" '^\[power\] the power button was pressed - power\.button is hibernate: asking init$' "the power button did not ask init to hibernate"
has "$LOG.second" '^hibernate: ann is logged in: the image is sealed with their own ring \(user 1000\)$' "the image was not sealed with ann's ring"
has "$LOG.second" '^hibernate: [0-9]+ pages \([0-9]+ MiB\) of a 3[0-9]{2} MiB machine copied in [0-9]+ ms with nothing else running, sealed and written to /var/hibernate' "no image was written"
has "$LOG.second" '^\[init\] power asks to hibernate: the image is written - switching off$' "init did not switch off after the image"
hasnt "$LOG.second" 'the user.s ring is locked|no ring of its own' "ann's ring was not unlocked through her session"
ANN_WRITTEN=$(text "$LOG.second" | grep -aoE '^hibernate: [0-9]+ pages' | head -n 1 | grep -aoE '[0-9]+')

echo "Booting again: bob's log-in resumes nothing and may not write over ann's image; ann's resumes hers; bob's session hibernated (log: $LOG.third)..."
boot "$LOG.third" 480 "$ASK $(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) $IN \
!system_powerdown see~~:no,image,,staying,on $(line 'echo bob is here') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) see~~:hibernate:,resumed see~~:restarted,after,the,resume ~ \
$(line 'echo the shell kept $KEPT') $(keys 'exit') ret $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) $IN \
$(line 'KEPT=bobs-tea') !system_powerdown"

has "$LOG.third" '^hibernate: /var/hibernate holds ann.s session: it is resumed when ann logs in$' "the resume did not wait for ann"
has "$LOG.third" '^\[keyd\] a resume waits for user 1000.s log-in$' "keyd did not keep the wait"
has "$LOG.third" '^\[login\] a hibernated session waits for user 1000.s log-in$' "the log-in did not say that ann's session waits"
# bob's session: his own, nothing resumed, and ann's image kept.
BOBS=$(text "$LOG.third" | sed -n '/user 1001 logged in/,/user 1001.s session ended/p' | head -n 400)
echo "$BOBS" | grep -aEq '^bob is here$' || fail "$LOG.third: bob's session did not work"
echo "$BOBS" | grep -aEq 'resuming|pages opened and checked' && fail "$LOG.third: bob's log-in resumed ann's session"
has "$LOG.third" '^hibernate: /var/hibernate holds ann.s session, waiting for their log-in: no image$' "bob's press would have written over ann's image"
has "$LOG.third" '^\[init\] power asks to hibernate: hibernate ended with code 1 - no image, staying on$' "init did not stay on without an image"
# ann's: her ring opens it, the machine is restored, her shell goes on.
has "$LOG.third" '^hibernate: ann logged in: resuming their session$' "ann's log-in did not end the wait"
has "$LOG.third" "^hibernate: $ANN_WRITTEN pages opened and checked; /var/hibernate put aside" "the image was not opened with ann's ring"
has "$LOG.third" '^\[hibernate\] resumed: the snapshot made at [0-9]+ ms of uptime goes on' "the image's kernel did not go on"
has "$LOG.third" '^hibernate: resumed - this machine is back where it was when the image was made$' "the program that made the image did not go on"
has "$LOG.third" '^the shell kept anns-tea$' "ann's shell did not keep its variable through the resume"
has "$LOG.third" '^\[init\] resumed from the hibernation image: restarted after the resume: .*(blk|ahci|nvme).* fs' "init did not restart the disk's driver and the file service after the resume"
# Then bob's session, hibernated with his ring.
has "$LOG.third" '^hibernate: bob is logged in: the image is sealed with their own ring \(user 1001\)$' "the image was not sealed with bob's ring"
has "$LOG.third" '^\[init\] power asks to hibernate: the image is written - switching off$' "init did not switch off after bob's image"
# Said at each prompt while it waits (before bob's log-in and after it),
# and no more once resumed: the image is put aside.
[ "$(text "$LOG.third" | grep -ac '^\[login\] a hibernated session waits for user 1000.s log-in$')" = 2 ] || fail "$LOG.third: the log-in did not say at each prompt that ann's session waits"
text "$LOG.third" | sed -n '/^hibernate: resumed - /,$p' | grep -aq 'a hibernated session waits' && fail "$LOG.third: the log-in said a session waits after it was resumed"
WRITTEN=$(text "$LOG.third" | grep -aoE '^hibernate: [0-9]+ pages \(' | tail -n 1 | grep -aoE '[0-9]+')

echo "Booting again: ann's log-in resumes nothing, bob's resumes his session (log: $LOG.fourth)..."
boot "$LOG.fourth" 360 "$ASK $(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) $IN \
$(line 'echo ann is here') $(keys 'exit') ret $ASK \
$(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) see~~:hibernate:,resumed ~ \
$(line 'echo the shell kept $KEPT') $(line 'echo written-after-the-resume > after.txt') $(line 'cat after.txt')"

has "$LOG.fourth" '^hibernate: /var/hibernate holds bob.s session: it is resumed when bob logs in$' "the resume did not wait for bob"
has "$LOG.fourth" '^\[keyd\] a resume waits for user 1001.s log-in$' "keyd did not keep the wait"
has "$LOG.fourth" '^\[login\] a hibernated session waits for user 1001.s log-in$' "the log-in did not say that bob's session waits"
# ann's session: her own, and nothing resumed during it.
ANNS=$(text "$LOG.fourth" | sed -n '/user 1000 logged in/,/user 1000.s session ended/p')
echo "$ANNS" | grep -aEq '^ann is here$' || fail "$LOG.fourth: ann's session did not work"
echo "$ANNS" | grep -aEq 'resuming|pages opened and checked' && fail "$LOG.fourth: ann's log-in resumed bob's session"
# bob's: his ring opens it, the machine is restored, his shell goes on.
has "$LOG.fourth" '^hibernate: bob logged in: resuming their session$' "bob's log-in did not end the wait"
has "$LOG.fourth" "^hibernate: $WRITTEN pages opened and checked; /var/hibernate put aside" "the image was not opened with bob's ring"
has "$LOG.fourth" '^\[hibernate\] resumed: the snapshot made at [0-9]+ ms of uptime goes on' "the image's kernel did not go on"
has "$LOG.fourth" '^the shell kept bobs-tea$' "bob's shell did not keep its variable through the resume"
# power-5, by init this time (the run was its own): the drivers, and
# what uses them, restarted; then the disk works again.
has "$LOG.fourth" '^\[init\] resumed from the hibernation image: restarted after the resume: .*(blk|ahci|nvme).* fs' "init did not restart the disk's driver and the file service after the resume"
has "$LOG.fourth" '^written-after-the-resume$' "a file could not be written and read after the resume"
hasnt "$LOG.fourth" 'hibernate: no key|the user.s ring is locked' "the resume asked for the key before bob's log-in"

echo "Booting for bob's session, hibernated again (log: $LOG.fifth)..."
boot "$LOG.fifth" 360 "$ASK $(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) $IN \
$(line 'echo bob again') !system_powerdown"
has "$LOG.fifth" '^hibernate: bob is logged in: the image is sealed with their own ring \(user 1001\)$' "the image was not sealed with bob's ring"
has "$LOG.fifth" '^\[init\] power asks to hibernate: the image is written - switching off$' "init did not switch off after bob's image"

echo "Booting with two CPUs: bob's image refused for good and put aside, ann's press writes hers (log: $LOG.sixth)..."
CPUS=2 boot "$LOG.sixth" 480 "$ASK $(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) $IN ~ \
$(line 'echo bob is here') $(keys 'exit') ret $ASK \
$(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) $IN \
$(line 'echo ann is here') !system_powerdown"
has "$LOG.sixth" '^hibernate: the image was made with 1 CPU and this boot runs 2 - it is resumed only with as many: nothing done$' "the resume was not refused for its CPUs"
has "$LOG.sixth" '^hibernate: /var/hibernate can never be resumed: put aside as /var/hibernate.failed - another session may hibernate now$' "the refused image was not put aside"
text "$LOG.sixth" | sed -n '/put aside as .var.hibernate.failed/,$p' | grep -aq 'a hibernated session waits' && fail "$LOG.sixth: the log-in still said a session waits after it was put aside"
hasnt "$LOG.sixth" 'holds bob.s session, waiting for their log-in: no image' "ann's press was refused for bob's image"
has "$LOG.sixth" '^hibernate: ann is logged in: the image is sealed with their own ring \(user 1000\)$' "ann's image was not sealed with her ring"
has "$LOG.sixth" '^\[init\] power asks to hibernate: the image is written - switching off$' "init did not switch off after ann's image"

echo "hibernate-user-test: ann's session (an administrator's, $ANN_WRITTEN pages) and bob's ($WRITTEN pages) each sealed with their own ring, resumed only at their own log-in, said on the log-in's screen, and not written over by another's; an image refused for good put aside, and another's hibernation not held off by it"
