#!/bin/sh
# appstore-test.sh - the Software window (TheTaaJ K236, appstore-1;
# docs/design/software-window.md), driven from the keyboard alone, with
# a repository of the test's own in /repo on the disk - a USB stick's
# case: no network needed.
#
# The host makes the packages and the repository with pkgtool and the
# tree's key (the one the test disk trusts), with its `details`:
#
#   tallylib 1.0.0  a data package (share/)
#   tally 1.0.0     a counter with a menu entry ("Tally counter"), uses
#                   windows, needs tallylib
#   memo 1.1.0      uses windows and net, needs memofont (new: an update
#                   that brings a package); memo 1.0.0 (windows alone)
#                   is in use on the disk already
#   liar 1.0.0      uses windows and net, its details saying nothing
#                   (pkgtool details --untrue): refused by softwared
#   broken 1.0.0    a byte changed after the index was signed
#
# and /packages/source is first /nowhere (a source that is not there).
# Two starts of one disk. The first, at the machine's shell (it has
# every name, "software.admin" too):
#
#   software &, Ctrl+R            "Could not reach the repository": the
#                                 list of what is installed still there
#   Installed                     memo 1.0.0
#   the source a host that takes the connection and never answers;
#   software & again, Ctrl+R, and softwared killed (`service kill`)
#   in the middle: "The installer service stopped" - the window does
#                                 not wait for ever; init starts
#                                 softwared again
#   echo /repo > /packages/source, software & again, Ctrl+R
#                                 the list and its descriptions taken
#   "tally" searched, its page    what it may use, in words; tallylib
#                                 installed with it
#   Install                       done; then the menu's "Tally counter"
#                                 starts it (from /system/bin)
#   Updates                       memo 1.0.0 to 1.1.0, "now also: Can
#                                 use the network"; Update all asks
#                                 first; Keep this update asks first
#   tally's page, Remove          asks first; removed
#   broken's page, Install        refused: its SHA-256 is not the
#                                 index's; nothing changed
#   /packages/active, ls /packages, cat /etc/private; two users made
#
# The second: bob (a user) logs in; `software &` in his session is
# read-only ("Only an administrator..."), and /packages/lock is not
# there for him (it is in /etc/private: a read lock on it would hold
# every change still); then ann, an administrator, whose window may
# change.
#
# Screenshots: LOG.page.ppm (tally's page) and LOG.updates.ppm.
#
#   usage: appstore-test.sh ISO DISK LOG KEY USER_BIN
#
# KEY is the tree's signing key, without .seed/.pub (the disk trusts
# KEY.pub); USER_BIN has `counter`, packed as tally and memo.

set -u
ISO=$1
DISK=$2
LOG=$3
# Absolute: the repository is made in a directory of its own.
KEY=$(cd "$(dirname "$4")" && pwd)/$(basename "$4")
BIN=$(cd "$5" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }
text() { tr -d '\r' < "$1"; }
said() { # said LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" || fail "$1: $3"
}
never() { # never LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" && fail "$1: $3"
    return 0
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
[ -f "$KEY.seed" ] || fail "no key at $KEY.seed"

# The repository, and memo 1.0.0 in use.
WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK/repo" || fail "cannot make $WORK"
(
    cd "$WORK" || exit 1
    printf 'the numbers a tally counts\n' > note
    printf 'name Tally counter\nprogram tally\ncategory accessories\n' > tally.entry
    printf 'uses windows\n' > windows.manifest
    printf 'uses windows\nuses net\n' > net.manifest
    pack() { "$PKGTOOL" pack "$@" --key "$KEY.seed" > /dev/null || exit 1; }
    pack repo/tallylib-1.0.0.pkg --name tallylib --version 1.0.0 --summary "Numbers for the tally counter" --file share/tallylib/note=note
    pack repo/tally-1.0.0.pkg --name tally --version 1.0.0 --summary "A counter to tally with" --needs tallylib:1.0.0 \
        --manifest windows.manifest --dir bin --dir apps --file "bin/tally=$BIN/counter" --file apps/tally.entry=tally.entry
    pack memo-1.0.0.pkg --name memo --version 1.0.0 --summary "Short notes" --manifest windows.manifest --dir bin --file "bin/memo=$BIN/counter"
    pack repo/memofont-1.0.0.pkg --name memofont --version 1.0.0 --summary "Letters for memo" --file share/memofont/note=note
    pack repo/memo-1.1.0.pkg --name memo --version 1.1.0 --summary "Short notes, shared" --needs memofont:1.0.0 --manifest net.manifest --dir bin --file "bin/memo=$BIN/counter"
    pack repo/liar-1.0.0.pkg --name liar --version 1.0.0 --summary "Says it needs nothing" --manifest net.manifest --dir bin --file "bin/liar=$BIN/counter"
    pack repo/broken-1.0.0.pkg --name broken --version 1.0.0 --summary "Never installed" --file share/broken/note=note
    cat > about <<'EOF'
tally description Counts up, one click at a time.
tally description The test's program from a repository.
memo category office
memo description Notes, now shared over the network.
broken category games
EOF
    "$PKGTOOL" repo repo --key "$KEY.seed" --name test --sequence 1 --expires 30 || exit 1
    # liar's details say it asks for nothing; its manifest gives windows
    # and net. Signed as any other: only softwared's own check stops it.
    "$PKGTOOL" details repo --key "$KEY.seed" --about about --untrue liar || exit 1
    # A byte of broken's changed after the index was signed.
    size=$(stat -c %s repo/broken-1.0.0.pkg)
    printf 'X' | dd of=repo/broken-1.0.0.pkg bs=1 seek=$((size / 2)) conv=notrunc 2> /dev/null || exit 1
    printf 'memo 1.0.0\n' > active
    printf '/nowhere\n' > source
) > "$WORK/make.log" 2>&1 || fail "cannot make the repository (see $WORK/make.log)"

"$TFSTOOL" mkdir "$DISK" repo > /dev/null 2>&1
for file in index details tallylib-1.0.0.pkg tally-1.0.0.pkg memo-1.1.0.pkg memofont-1.0.0.pkg liar-1.0.0.pkg broken-1.0.0.pkg; do
    "$TFSTOOL" put "$DISK" "repo/$file" "$WORK/repo/$file" > /dev/null || fail "cannot put repo/$file"
done
"$TFSTOOL" mkdir "$DISK" packages > /dev/null 2>&1
"$TFSTOOL" rm "$DISK" packages/active > /dev/null 2>&1
# A certificate to trust, so that an HTTPS source is tried at all: the
# silent host's connection (no certificate is ever shown).
"$TFSTOOL" mkdir "$DISK" packages/anchors > /dev/null 2>&1
"$TFSTOOL" put "$DISK" packages/anchors/test.der "$ROOT/tls/tests/certs/ec-root.der" > /dev/null || fail "cannot put packages/anchors/test.der"
for pair in packages/memo-1.0.0.pkg=memo-1.0.0.pkg packages/active=active packages/source=source; do
    "$TFSTOOL" put "$DISK" "${pair%%=*}" "$WORK/${pair#*=}" > /dev/null || fail "cannot put ${pair%%=*}"
done

# A host that takes a connection and says nothing (the source of the
# request softwared is killed in the middle of): its port in
# $WORK/silent.port; it ends by itself after ten minutes, and at the
# test's end.
python3 -I -c '
import socket, sys, time
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(4)
open(sys.argv[1], "w").write("%d\n" % s.getsockname()[1])
s.settimeout(1)
held, end = [], time.time() + 600
while time.time() < end:
    try:
        held.append(s.accept()[0])
    except socket.timeout:
        pass
' "$WORK/silent.port" > /dev/null 2>&1 &
silent=$!
trap 'kill $silent 2> /dev/null' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do
    [ -s "$WORK/silent.port" ] && break
    sleep 1
done
SILENT=$(cat "$WORK/silent.port" 2> /dev/null) && [ -n "$SILENT" ] || fail "the silent host did not start"

READY='see~~:ready,-,type,a,command'
# From the list (the focus when the window opens): Shift+Tab to the
# search field, then to Refresh, Installed, Updates (the first row).
FIELD='shift-tab'
INSTALLED='shift-tab shift-tab shift-tab'
UPDATES='shift-tab shift-tab shift-tab shift-tab'
# From Updates to the view's first button: Installed, Refresh, the
# field, the list, then it.
UPDATES_TO_FIRST='tab tab tab tab tab'
YES='shift-tab ret'
S="$READY $(keys 'software &') ret see:[software],window see:an,administrator's"
S="$S ctrl-r see~~:[software],answered:,Could,not,reach,the,repository"
S="$S $INSTALLED ret see:[software],list:,Installed esc esc see:[software],closed ~"
# softwared killed in the middle of a request: the window says so (it
# waited for ever before), and init starts softwared again - the
# Refresh after it is answered.
S="$S $(line "echo https://10.0.2.2:$SILENT > /packages/source")"
S="$S $(keys 'software &') ret next:[software],window ctrl-r next~~:[softwared],started alt-tab next:focus:,window,1"
S="$S $(keys 'service kill softwared') ret next~~:[software],answered:,The,installer,service,stopped ~"
S="$S alt-tab next:focus:,window esc next:[software],closed ~"
S="$S $(line 'echo /repo > /packages/source')"
S="$S $(keys 'software &') ret next:[software],window ctrl-r next~~:[software],answered:,Done"
S="$S $FIELD $(keys 'tally') next:[software],list:,Found tab ret next:[software],page,tally !screendump,$LOG.page.ppm"
S="$S tab ret next~~:[software],answered:,Done esc esc esc next:[software],closed ~"
S="$S ctrl-esc see:menu,opened $(keys 'tally') see:chosen,Tally,counter ret next~~:[counter],window alt-f4 ~"
S="$S $(keys 'software &') ret next:[software],window $UPDATES ret next:[software],list:,Updates !screendump,$LOG.updates.ppm"
S="$S $UPDATES_TO_FIRST ret next:[software],asked:,Update $YES next~~:[software],answered:,Done"
S="$S tab ret next:[software],asked:,Keep $YES next~~:[software],answered:,Done"
S="$S $FIELD $(keys 'tally') next:[software],list:,Found tab ret next:[software],page,tally tab ret next:[software],asked:,Remove $YES next~~:[software],answered:,Done"
S="$S esc shift-tab backspace backspace backspace backspace backspace $(keys 'broken') next:[software],list:,Found tab ret next:[software],page,broken"
S="$S tab ret next~~:[software],answered:,Refused"
S="$S esc shift-tab backspace backspace backspace backspace backspace backspace $(keys 'liar') next:[software],list:,Found tab ret next:[software],page,liar"
S="$S tab ret next~~:[software],answered:,Refused alt-f4 ~"
S="$S $(line 'cat /packages/active') $(line 'ls /packages')"
ANN=sesame-ann-7
BOB=sesame-bob-4
pw() { echo "next~~:$1 $(keys "$2") ret"; }
S="$S $(keys 'useradd ann') ret $(pw [login],asking,for,a,new,password $ANN) $(pw [login],asking,for,it,again $ANN) ~~"
S="$S $(keys 'useradd bob') ret $(pw [login],asking,for,a,new,password $BOB) $(pw [login],asking,for,it,again $BOB) ~~"
S="$S $(line 'cat /etc/private') $(keys 'echo == end ==') ret ~ $(keys 'poweroff') ret"

ASK='next~~:[login],ready'
U="$ASK $(keys 'bob') ret $(pw [login],asking,for,the,password $BOB) next~~:ready,in,another,terminal"
U="$U $(keys 'software &') ret see:[software],window see:read-only alt-f4 see:[software],closed ~ $(line 'ls /packages') $(line 'cat /packages/lock')"
U="$U $(keys 'echo == bob ==') ret ~ $(keys 'exit') ret $ASK"
U="$U $(keys 'ann') ret $(pw [login],asking,for,the,password $ANN) next~~:ready,in,another,terminal"
# ann, an administrator, logged in: her session's window may change.
U="$U $(keys 'software &') ret see:[software],window see:an,administrator's alt-f4 see:[software],closed ~ $(keys 'poweroff') ret"

echo "Booting x86_64 twice for the Software window (logs: $LOG.admin, $LOG.user)..."
DISK="$DISK" KEYS="$S" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$LOG.admin" 360 > /dev/null 2> "$LOG.admin.err"
DISK="$DISK" KEYS="$U" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$LOG.user" 200 > /dev/null 2> "$LOG.user.err"

A=$LOG.admin
said "$A" '^== end ==$' "the steps did not all run"
never "$A" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the machine faulted"
never "$A" '\[softwared\] (started without|the packages not looked at)' "softwared did not start as it should"
said "$A" '\[softwared\] ready: software\.admin' "softwared did not start"
said "$A" "\\[software\\] window [0-9]+ open, an administrator's" "the machine's shell's window was not an administrator's"
# No repository: said, and what is installed still listed.
said "$A" '\[software\] answered: Could not reach the repository \(/nowhere/?index: ' "Refresh with no repository did not say it could not be reached"
said "$A" '\[software\] list: Installed: 1 rows: memo 1\.0\.0 \(installed\): .*Short notes' "the Installed view did not list memo offline"
# softwared killed mid-request: the window told, softwared started again.
said "$A" '\[softwared\] started: Refresh' "the Refresh of the silent source did not start"
said "$A" '\[software\] answered: The installer service stopped before it finished; try again' "the window did not say softwared stopped in the middle (it waits for ever)"
[ "$(text "$A" | grep -ac '\[softwared\] ready: software\.admin')" -ge 2 ] || fail "$A: softwared was not started again after it was killed"
# The list taken, described.
said "$A" "\\[softwared\\] test's index 1 taken from /repo" "Refresh did not take the repository's index"
said "$A" '\[softwared\] 6 programs described' "Refresh did not take the repository's descriptions"
# tally's page: the window's words for what it may use, and what comes with it.
said "$A" '\[software\] page tally: Can open windows; Adds an entry to the menu, under a name of its own choosing' "tally's page did not say what it may use"
said "$A" '\[software\] list: Page\("tally"\): .*What it may use \|   - Can open windows \|   - Adds an entry to the menu.* Also installed with it \|   tallylib 1\.0\.0, .*- Carries files other programs may read.*About it, in the repository.s words \|     \| A counter to tally with' "tally's page was not in the design's order: facts, what it may use, what comes with it, then their words"
said "$A" '\[software\] asked softwared: Install \{ names: "(tally 1\.0\.0 tallylib 1\.0\.0|tallylib 1\.0\.0 tally 1\.0\.0)" \}' "Install did not name every package it fetches"
said "$A" '\[softwared\] tally 1\.0\.0 in use' "tally was not installed"
said "$A" '\[softwared\] tallylib 1\.0\.0 in use' "tallylib did not come with it"
said "$A" '\[display\] menu: start tally' "the menu did not start tally"
said "$A" '\[shell\] tally: /system/bin/tally, signed by its package' "tally was not started from its package"
# The update: what it gains, asked first, kept.
said "$A" '\[software\] list: Updates: [0-9]+ rows: memo 1\.0\.0 to 1\.1\.0 - now also: Can use the network.*internet' "Updates did not say what memo's update gains"
said "$A" '\[software\] asked: Update\? This fetches 2: .*memo 1\.0\.0 to 1\.1\.0, which may also: Can use the network and the internet' "Update all did not ask first, with what memo gains"
said "$A" '\[software\] asked: Update\? This fetches 2: .*memofont 1\.0\.0, new, which may: Carries files other programs may read' "Update all did not say what the new need it brings may do"
said "$A" '\[softwared\] memofont 1\.0\.0 in use' "the update's new need was not installed"
said "$A" '\[softwared\] memo 1\.1\.0 in use, in place of 1\.0\.0' "memo was not updated"
said "$A" '\[software\] asked: Keep this update\?' "Keep this update did not ask first"
said "$A" '\[softwared\] confirmed; the set before' "the update was not kept"
# Removed, asked first.
said "$A" '\[software\] asked: Remove tally 1\.0\.0\?' "Remove did not ask first"
said "$A" '\[softwared\] tally 1\.0\.0 no longer in use' "tally was not removed"
# The tampered package: refused, nothing changed.
said "$A" "\\[software\\] answered: Refused: .*broken.*its SHA-256 is not the index's" "the tampered package was not refused"
never "$A" '\[softwared\] broken 1\.0\.0 (in use|fetched)' "the tampered package was taken"
# The list in use (the test disk has no `pkg`: its file, as pkg reads it).
said "$A" '^memo 1\.1\.0$' "memo 1.1.0 is not in use"
said "$A" '^memofont 1\.0\.0$' "memofont, the update's new need, is not in use"
said "$A" '^tallylib 1\.0\.0$' "tallylib is not in use"
# The details that lie: the page says what the details say, and the
# service, holding the package's checked manifest to them, refuses it.
said "$A" '\[software\] page liar: Asks for nothing' "liar's page did not show what its details say"
said "$A" "\\[software\\] answered: Refused: liar 1\\.0\\.0: it asks for other than the repository says it does - not installed" "a package asking for more than its details say was not refused"
never "$A" '\[softwared\] liar 1\.0\.0 in use' "a package asking for more than its details say was put in use"
never "$A" '^(tally|broken|liar) 1\.0\.0$' "a package removed or refused is in use"
never "$A" '^ *[0-9]+  (broken|liar)-1\.0\.0\.pkg(\.part)?$' "a refused package's file was left in /packages"
said "$A" '^packages/lock$' "/etc/private does not hide the packages' lock"

B=$LOG.user
said "$B" '^== bob ==$' "bob's steps did not all run"
never "$B" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the machine faulted"
said "$B" '\[login\] user 1001 logged in' "bob did not log in"
BOBS=$(text "$B" | sed -n '/user 1001 logged in/,/== bob ==/p')
echo "$BOBS" | grep -aEq '\[software\] window [0-9]+ open, read-only' || fail "$B: bob's window was not read-only"
echo "$BOBS" | grep -aEq '\[software\] list: Browse: ' || fail "$B: bob could not browse"
echo "$BOBS" | grep -aEq '/packages/lock: no such file' || fail "$B: bob saw /packages/lock"
echo "$BOBS" | grep -aEq '^ *[0-9]+  lock$' && fail "$B: ls /packages showed bob the lock"
text "$B" | sed -n '/user 1000 logged in/,$p' | grep -aEq "\[software\] window [0-9]+ open, an administrator's" || fail "$B: ann's session, an administrator's, did not have software.admin"
[ -s "$LOG.page.ppm" ] && [ -s "$LOG.updates.ppm" ] || fail "no screenshots"
echo "appstore: offline, softwared killed mid-request (said, started again), refreshed, a page's permissions in words, installed with its need and started from the menu, updated (asked first, kept), removed, a tampered package refused; a user read-only, the lock hidden from them"
