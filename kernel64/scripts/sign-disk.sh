#!/bin/sh
# sign-disk.sh DISK - the programs in DISK's /bin signed (TheTaaJ K106,
# k133-k106-1), for a test script that makes its disk itself with
# `tfstool mkfs` rather than through make's make-test-disk.
#
# Since k106-2 the shell gives a program its manifest's names only if
# the disk's /bin/signed lists it, signed by a key in
# /packages/trusted. A disk with no /packages/trusted is checked not at
# all (every program given its names, as before K106) - which is what
# the disks these scripts made were, so their boots never ran the check
# that every real disk has. This does for such a disk what make's
# sign-run-disk does for the run disks: every file now in /bin signed
# into /bin/signed by the tree's key, and the key's public half put in
# /packages/trusted/build.pub.
#
# Call it once the script has put its programs in /bin, before booting.
# The key and pkgtool come from make (the Makefile exports them):
#   TAAJ_SIGN_KEY  the tree's key, its path without .seed and .pub
#                  (build/signing)
#   TAAJ_PKGTOOL   pkgtool
#   TFSTOOL        tfstool (tfstool-rs), as the scripts take it
# Run by hand without either, the disk is left as it was: unsigned, and
# so not checked. With only one of the two set, or with both but either
# file missing, it fails (k133-k106-2): a test that meant to be signed
# would otherwise pass unchecked.
set -eu
DISK=$1
KEY=${TAAJ_SIGN_KEY:-}
PKGTOOL=${TAAJ_PKGTOOL:-}
TFSTOOL=${TFSTOOL:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/tfstool-rs/target/release/tfstool}
fail() { echo "FAIL: sign-disk.sh $DISK: $1" >&2; exit 1; }
[ -z "$KEY" ] && [ -z "$PKGTOOL" ] && exit 0
[ -n "$KEY" ] || fail "TAAJ_PKGTOOL is set but TAAJ_SIGN_KEY is not: both, or neither"
[ -n "$PKGTOOL" ] || fail "TAAJ_SIGN_KEY is set but TAAJ_PKGTOOL is not: both, or neither"
[ -f "$KEY.seed" ] && [ -f "$KEY.pub" ] || fail "no key $KEY.seed and $KEY.pub (make makes them on its first build)"
[ -x "$PKGTOOL" ] || fail "no pkgtool at $PKGTOOL (make pkgtool)"

# Each file in /bin (not its directories, links or an old list), got
# back under its own name: sign-bin lists a program by its file's name,
# its size and its SHA-256.
WORK=$DISK.sign
rm -rf "$WORK"
mkdir -p "$WORK/bin"
names=$("$TFSTOOL" ls "$DISK" bin | awk 'NF == 2 && $2 ~ /^[0-9]+$/ && $1 !~ /\/$/ && $1 != "signed" { print $1 }') \
    || fail "cannot list its /bin"
[ -n "$names" ] || fail "no programs in its /bin"
files=
for name in $names; do
    "$TFSTOOL" get "$DISK" "bin/$name" > "$WORK/bin/$name" || fail "cannot get bin/$name"
    files="$files $WORK/bin/$name"
done
# shellcheck disable=SC2086 # the names are /bin's, no spaces
"$PKGTOOL" sign-bin "$WORK/signed" --key "$KEY.seed" $files > /dev/null || fail "pkgtool sign-bin failed"
"$TFSTOOL" rm "$DISK" bin/signed > /dev/null 2>&1 || true
"$TFSTOOL" put "$DISK" bin/signed "$WORK/signed" > /dev/null || fail "cannot put bin/signed (the disk full?)"
for dir in packages packages/trusted; do
    "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null 2>&1 || true
done
"$TFSTOOL" rm "$DISK" packages/trusted/build.pub > /dev/null 2>&1 || true
"$TFSTOOL" put "$DISK" packages/trusted/build.pub "$KEY.pub" > /dev/null || fail "cannot put packages/trusted/build.pub"
rm -rf "$WORK"
