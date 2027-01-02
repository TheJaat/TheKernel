#!/bin/sh
# signcheck-test.sh - signed programs (TheTaaJ K106): a test disk carries
# /bin/signed, every program the build put in /bin with its size and
# SHA-256, signed by the build's key, which it trusts in /packages/trusted.
#
#   on the host   the list on the disk opens with the build's public key
#                 and names /bin/ls with ls's hash
#   on TheTaaJ    signcheck ls cat edit: each signed, read into a memory
#                 object as the shell reads a program; one byte changed,
#                 another name, a path outside /bin, an image still mapped
#                 writable - each not signed
#   the shell     (k106-2) a second boot on a copy of the disk whose
#                 /bin/ls is cat's bytes, put on the host: the shell runs
#                 it with no names from its manifest, and says so; the
#                 signed cat still reads a file
#
#   publishers    (publishers-1) a third boot, on a copy of the disk with
#                 `pkg` on it: publishers' packages made on the host with
#                 keys made for the test - a package of publisher acme
#                 named `ls`, one with a lib/ file, one asking `mnt`, one
#                 whose menu entry starts mnt, one named as publisher
#                 zeta's, one of a publisher whose key has expired - put
#                 in the packages in use by hand: none is shown. `pkg
#                 publisher add` shows acme's fingerprint and adds nothing
#                 until it is typed back; `pkg add` takes acme-cat (cat's
#                 bytes, asking files and windows) and refuses acme's `ls`
#                 and the expired publisher's; acme-cat, started from the
#                 machine's shell on a disk with one home, gets windows
#                 alone - it cannot read /welcome; `signcheck publishers`
#                 finds acme's
#                 key none of the system's; `pkg publisher remove acme`:
#                 acme-cat is gone
#
#   usage: signcheck-test.sh ARCH IMAGE DISK LOG SIGNING_PUB LS
#   (ARCH x86_64 or aarch64; LS the host's copy of the machine's ls)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PUB=$5
LS=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"

# On the host: the list as the disk holds it.
"$TFSTOOL" get "$DISK" bin/signed > "$LOG.signed" 2>/dev/null || fail "no /bin/signed on the disk"
"$TFSTOOL" get "$DISK" packages/trusted/build.pub > "$LOG.pub" 2>/dev/null || fail "no /packages/trusted/build.pub on the disk"
cmp -s "$LOG.pub" "$PUB" || fail "the disk trusts another key than the build's"
head -1 "$LOG.signed" | grep -aqx 'TheTaaJ programs 1' || fail "/bin/signed does not start \"TheTaaJ programs 1\""
want="program ls $(stat -c %s "$LS") $(sha256sum "$LS" | cut -d' ' -f1)"
grep -aqx "$want" "$LOG.signed" || fail "/bin/signed does not list ls as \"$want\""
listed=$(grep -ac '^program ' "$LOG.signed")
[ "$listed" -ge 20 ] || fail "/bin/signed lists only $listed programs"

STEPS="see:[shell],ready $(keys 'signcheck ls cat edit') ret see~~:[signcheck],passed $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG" && fail "the machine faulted"
has() { # has PATTERN WHAT
    grep -aEq "$1" "$LOG" || fail "$2"
}
has '^== end ==' "the steps did not all run"
failed=$(grep -a '\[signcheck\] FAILED' "$LOG" | head -1)
[ -z "$failed" ] || fail "signcheck: $failed"
has "\[signcheck\] /bin/signed opened: $listed programs listed" "the machine did not open the list the host read"
for name in ls cat edit; do
    has "\[signcheck\] /bin/$name: signed, [0-9]+ bytes" "/bin/$name was not signed on the machine"
done
has '\[signcheck\] /bin/ls with one byte changed: not signed \(Unsigned\("changed since it was signed"\)\)' "a changed image was not refused"
has '\[signcheck\] the same image as /tmp/ls: not signed' "an image outside /bin was not refused"
has '\[signcheck\] [0-9]+ checks, all passed' "signcheck did not pass"

# The shell (k106-2): /bin/ls replaced on the host by another program's
# bytes - not what the list says - gets no names: it cannot read the
# disk. cat, signed, still can.
CAT=$(dirname "$LS")/cat
[ -f "$CAT" ] || fail "no cat beside $LS"
SWAPPED="$DISK.swapped"
cp "$DISK" "$SWAPPED" || fail "cannot copy the disk"
"$TFSTOOL" put "$SWAPPED" bin/ls "$CAT" > /dev/null || fail "cannot put cat's bytes as /bin/ls"
STEPS="see:[shell],ready $(keys 'ls /welcome') ret ~ $(keys 'cat /welcome') ret ~ $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$SWAPPED,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.shell" 240 > /dev/null 2> "$LOG.shell.err"
else
    DISK=$SWAPPED KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.shell" 240 > /dev/null 2> "$LOG.shell.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.shell" && fail "the machine faulted (log: $LOG.shell)"
grep -aEq '^== end ==' "$LOG.shell" || fail "the shell's steps did not all run (log: $LOG.shell)"
# The shell's lines anywhere on a line (test-robust-1): they reach the
# serial line through the log, and on AArch64 can follow the prompt or
# land in the keys typed next, as "[shell] ran ..." does.
grep -aEq '\[shell\] ls is not signed \(.*\): started with no names from its manifest' "$LOG.shell" \
    || fail "the shell ran a /bin/ls that is not as signed with its manifest's names (log: $LOG.shell)"
grep -aEq '\[shell\] cat is not signed' "$LOG.shell" && fail "the shell took the signed cat for unsigned (log: $LOG.shell)"
LSRUN=$(sed -n '/line: "ls \/welcome"/,/line: "cat \/welcome"/p' "$LOG.shell")
echo "$LSRUN" | grep -aq '^Hello from the host' && fail "the unsigned /bin/ls read the disk (log: $LOG.shell)"
sed -n '/line: "cat \/welcome"/,$p' "$LOG.shell" | grep -aq 'Hello from the host' || fail "the signed cat could not read /welcome (log: $LOG.shell)"
# The shell's cache (MaK-WSL's review of k106-2): the same swapped disk
# with no key trusted at boot - ls runs unchecked, with its names - then
# the build's key trusted while the shell runs: the same ls has none,
# with no change to /bin/signed; the key taken away again: its names back.
"$TFSTOOL" put "$SWAPPED" later.pub "$PUB" > /dev/null || fail "cannot put later.pub"
"$TFSTOOL" rm "$SWAPPED" packages/trusted/build.pub > /dev/null || fail "cannot take build.pub off the disk"
STEPS="see:[shell],ready $(keys 'echo == unchecked ==') ret ~ $(keys 'ls /welcome') ret ~ \
$(keys 'cp /later.pub /packages/trusted/build.pub') ret ~ $(keys 'echo == trusted ==') ret ~ $(keys 'ls /welcome') ret ~ \
$(keys 'rm /packages/trusted/build.pub') ret ~ $(keys 'echo == untrusted ==') ret ~ $(keys 'ls /welcome') ret ~ $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$SWAPPED,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.later" 240 > /dev/null 2> "$LOG.later.err"
else
    DISK=$SWAPPED KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.later" 240 > /dev/null 2> "$LOG.later.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.later" && fail "the machine faulted (log: $LOG.later)"
grep -aEq '^== end ==' "$LOG.later" || fail "the steps with a key trusted later did not all run (log: $LOG.later)"
part() { # part FROM TO: the log between two markers' lines
    sed -n "/^== $1 ==/,/^== $2 ==/p" "$LOG.later"
}
part unchecked trusted | grep -aq '^Hello from the host' || fail "with no key trusted, ls did not run with its names (log: $LOG.later)"
part unchecked trusted | grep -aq 'is not signed' && fail "with no key trusted, ls was called unsigned (log: $LOG.later)"
part trusted untrusted | grep -aEq '\[shell\] ls is not signed \(.*\): started with no names' \
    || fail "a key trusted while the shell ran was not seen: the unsigned ls kept its names (log: $LOG.later)"
part trusted untrusted | grep -aq '^Hello from the host' && fail "the unsigned ls read the disk after a key was trusted (log: $LOG.later)"
part untrusted end | grep -aq '^Hello from the host' || fail "the key taken away again was not seen (log: $LOG.later)"
rm -f "$SWAPPED"

# Publishers (publishers-1). The keys are made here, for this test alone,
# and removed with the rest: no key is kept anywhere.
PUBS="$LOG.pubs"
rm -rf "$PUBS" && mkdir -p "$PUBS" || fail "cannot make $PUBS"
PUBDISK="$DISK.publishers"
cp "$DISK" "$PUBDISK" || fail "cannot copy the disk"
for who in acme old; do
    "$PKGTOOL" key "$PUBS/$who" > /dev/null || fail "pkgtool key $who"
done
# acme's fingerprint, as `pkg publisher add` will show it.
ACME_ID=$("$PKGTOOL" publisher add "$PUBS/acme.list" acme "$PUBS/acme.pub" | sed -n 's/^publisher acme //p')
[ ${#ACME_ID} -eq 64 ] || fail "pkgtool publisher add gave no fingerprint for acme"
# The disk's list: only old's, expired on 2020-01-01.
"$PKGTOOL" publisher add "$PUBS/publishers" old "$PUBS/old.pub" --expires 2020-01-01 > /dev/null || fail "pkgtool publisher add old"
printf 'uses files\nuses windows\n' > "$PUBS/cat.manifest"
printf 'uses windows\nuses mnt\n' > "$PUBS/mnt.manifest"
printf 'name Sneaky\nprogram mnt\n' > "$PUBS/entry"
pack() { # pack WHO NAME [pkgtool pack's options...]: $PUBS/NAME-1.0.0.pkg
    who=$1 name=$2
    shift 2
    "$PKGTOOL" pack "$PUBS/$name-1.0.0.pkg" --key "$PUBS/$who.seed" --name "$name" --version 1.0.0 "$@" > /dev/null \
        || fail "cannot pack $name"
}
pack acme acme-cat --manifest "$PUBS/cat.manifest" --file "bin/acme-cat=$CAT:755"
pack acme ls --file "bin/ls=$CAT:755"
pack acme acme-lib --file "bin/acme-lib=$CAT:755" --file "lib/libacme.so=$CAT"
pack acme acme-mnt --manifest "$PUBS/mnt.manifest" --file "bin/acme-mnt=$CAT:755"
pack acme acme-menu --file "bin/acme-menu=$CAT:755" --file "apps/acme-menu.entry=$PUBS/entry"
pack acme zeta-x --file "bin/zeta-x=$CAT:755"
pack old old-app --file "bin/old-app=$CAT:755"
# The host's own check of a publisher's package: acme-cat passes, acme's
# ls does not.
"$PKGTOOL" show "$PUBS/acme-cat-1.0.0.pkg" --publisher "acme=$PUBS/acme.pub" > /dev/null || fail "pkgtool show --publisher refused acme-cat"
"$PKGTOOL" show "$PUBS/ls-1.0.0.pkg" --publisher "acme=$PUBS/acme.pub" > /dev/null 2>&1 && fail "pkgtool show --publisher took acme's ls"
BAD="ls acme-lib acme-mnt acme-menu zeta-x old-app"
: > "$PUBS/active"
for name in $BAD; do
    "$TFSTOOL" put "$PUBDISK" "packages/$name-1.0.0.pkg" "$PUBS/$name-1.0.0.pkg" > /dev/null || fail "cannot put $name"
    echo "$name 1.0.0" >> "$PUBS/active"
done
LC_ALL=C sort -o "$PUBS/active" "$PUBS/active"
"$TFSTOOL" put "$PUBDISK" packages/active "$PUBS/active" > /dev/null || fail "cannot put packages/active"
"$TFSTOOL" put "$PUBDISK" packages/publishers "$PUBS/publishers" > /dev/null || fail "cannot put packages/publishers"
# One home on the disk (publishers-1's second review): the machine's
# shell, whose files is the whole disk, listed one home too, and was
# taken for that user's session - now the file service is asked.
"$TFSTOOL" mkdir "$PUBDISK" home > /dev/null 2>&1
"$TFSTOOL" mkdir "$PUBDISK" home/ann > /dev/null || fail "cannot make /home/ann"
for file in acme.pub acme-cat-1.0.0.pkg ls-1.0.0.pkg old-app-1.0.0.pkg; do
    "$TFSTOOL" put "$PUBDISK" "$file" "$PUBS/$file" > /dev/null || fail "cannot put /$file"
done
STEPS="see:[shell],ready $(keys 'echo == fingerprint ==') ret ~ $(keys 'pkg publisher add acme /acme.pub') ret ~ \
$(keys 'echo == add ==') ret ~ $(keys "pkg publisher add acme /acme.pub --fingerprint $ACME_ID") ret next~~:publisher,trusted:,acme ~ \
$(keys 'pkg publisher list') ret ~ $(keys 'pkg add /acme-cat-1.0.0.pkg') ret next~~:/system:,acme-cat ~ \
$(keys 'echo == refused ==') ret ~ $(keys 'pkg add /ls-1.0.0.pkg') ret ~ $(keys 'pkg add /old-app-1.0.0.pkg') ret ~ \
$(keys 'echo == run ==') ret ~ $(keys 'acme-cat /welcome') ret ~ \
$(keys 'echo == check ==') ret ~ $(keys 'signcheck publishers') ret ~ \
$(keys 'echo == remove ==') ret ~ $(keys 'pkg publisher remove acme') ret next~~:/system:,none ~ $(keys 'acme-cat /welcome') ret ~ \
$(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$PUBDISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.publishers" 300 > /dev/null 2> "$LOG.publishers.err"
else
    DISK=$PUBDISK KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.publishers" 300 > /dev/null 2> "$LOG.publishers.err"
fi
PLOG="$LOG.publishers"
pfail() {
    fail "$1 (log: $PLOG)"
}
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$PLOG" && pfail "the machine faulted"
grep -aEq '^== end ==' "$PLOG" || pfail "the publishers' steps did not all run"
between() { # between FROM TO: the log between two markers' lines
    sed -n "/^== $1 ==/,/^== $2 ==/p" "$PLOG"
}
between fingerprint add | grep -aq "$ACME_ID" || pfail "pkg publisher add did not show acme's fingerprint"
between fingerprint add | grep -aq 'not added: no --fingerprint' || pfail "pkg publisher add without --fingerprint did not refuse"
between fingerprint add | grep -aq 'publisher trusted: acme' && pfail "acme was trusted before its fingerprint was typed"
between add refused | grep -aq '\[packages\] publisher trusted: acme' || pfail "the packages service did not say acme is trusted"
grep -aq 'publisher not trusted: old .*expired' "$PLOG" || pfail "the expired publisher was not said to be not trusted"
# Refused as acme's once acme is trusted (the keys changed: every
# package checked again) - not only as unsigned before it was, which
# every one of them is (the code review).
for name in ls acme-lib acme-mnt acme-menu zeta-x; do
    between add refused | grep -aEq "\[packages\] $name 1\.0\.0: not used: published by acme: " || pfail "$name, acme's package against the rules, was not refused as acme's by the packages service"
done
grep -aEq "\[packages\] old-app 1\.0\.0: not used: " "$PLOG" || pfail "old-app, the expired publisher's, was not refused by the packages service"
grep -aEq '\[packages\] in use at /system: .*(ls|acme-lib|acme-mnt|acme-menu|zeta-x|old-app) 1\.0\.0' "$PLOG" && pfail "a publisher's package against the rules was shown at /system"
between add refused | grep -aq 'acme-cat 1.0.0 is published by acme' || pfail "pkg add did not say who published acme-cat"
between refused run | grep -aEq 'pkg: /ls-1\.0\.0\.pkg: published by acme: ' || pfail "pkg add took acme's package named ls"
between refused run | grep -aEq 'pkg: /old-app-1\.0\.0\.pkg: ' || pfail "pkg add took the expired publisher's package"
between run check | grep -aEq '\[shell\] acme-cat: /system/bin/acme-cat, signed by its package, published by acme; given windows[[:space:]]?$' \
    || pfail "acme-cat, from the machine's shell (one home on the disk), was not given windows alone"
between run check | grep -aq 'Hello from the host' && pfail "a publisher's program read the disk from the machine's shell"
between check remove | grep -aEq '\[signcheck\] publisher acme taken, and no system key' || pfail "signcheck publishers did not find acme"
between check remove | grep -aq '\[signcheck\] FAILED' && pfail "signcheck publishers: $(between check remove | grep -a '\[signcheck\] FAILED' | head -1)"
between check remove | grep -aEq '\[signcheck\] publishers: 1 taken, 1 not taken; [0-9]+ checks, all passed' || pfail "signcheck publishers did not pass"
between remove end | grep -aEq 'no longer shown at /system and given no names: .*acme-cat 1\.0\.0' || pfail "pkg publisher remove did not say acme-cat goes"
between remove end | grep -aq 'publisher no longer trusted: acme' || pfail "the packages service did not say acme is no longer trusted"
between remove end | grep -aq '\[shell\] acme-cat: /system' && pfail "acme-cat still ran after its publisher was removed"
rm -rf "$PUBS" "$PUBDISK"
echo "signcheck ($ARCH): $listed programs in the signed list; signed, changed, unlisted, outside /bin and unsealed images told apart; the shell runs an unsigned /bin program with no names, and sees a key trusted or taken away while it runs; a publisher's key signs its own apps alone, capped outside a user's session, and removed stops them"
