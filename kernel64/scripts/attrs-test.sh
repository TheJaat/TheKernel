#!/bin/sh
# attrs-test.sh - attributes (TheTaaJ J111): small named, typed values
# kept with a file on TaajFS, on both CPUs, each on a disk of its own.
#
# The host gives `mail` one attribute (tfstool setattr: the disk is
# format version 10 before the boot). Then, typed at the shell:
#
#   attr mail                         what the host gave it
#   attr set -t int32 mail rating 7   two more, at the shell
#   attr set mail MAIL:subject lunch
#   cp mail copy; attr copy           a copy keeps them all
#   cp mail tmp/m; attr tmp/m         /tmp's memory keeps them too
#   mv copy moved                     a move keeps them (the same file)
#   attr rm mail MAIL:subject         taken away: get says there is none
#   attr set -t int32 mail bad x      not a number
#   attr set docs a b; attr docs      a directory keeps them too (TaajFS
#                                     version 23, taajfs-attrs-2)
#   attr set dev/null a b             /dev keeps none
#   attr set -t double moved score 2.5; attr moved
#
# After the boots, the host reads the disks: each file's attributes as
# they were left, and tfstool fsck finds nothing wrong.
#
#   usage: attrs-test.sh ISO A64_IMAGE DISK LOG USER_BIN A64_USER_BIN

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

disk() { # disk FILE BIN
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" || fail "cannot make $1"
    for dir in bin docs; do
        "$TFSTOOL" mkdir "$1" "$dir" > /dev/null || fail "cannot make $dir on $1"
    done
    for program in attr cp mv; do
        "$TFSTOOL" put "$1" "bin/$program" "$2/$program" > /dev/null || fail "cannot put $program on $1"
    done
    printf 'Hello\n' > "$1.mail" && "$TFSTOOL" put "$1" mail "$1.mail" > /dev/null || fail "cannot put mail on $1"
    "$TFSTOOL" setattr "$1" mail MAIL:from alice > /dev/null || fail "cannot give mail an attribute on $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}

line() { echo "$(keys "$1") ret ~"; }
KEYS="$(line 'attr mail') $(line 'attr set -t int32 mail rating 7') $(line 'attr set mail MAIL:subject lunch')"
KEYS="$KEYS $(line 'cp mail copy') $(line 'attr copy') $(line 'cp mail tmp/m') $(line 'attr tmp/m') $(line 'mv copy moved')"
KEYS="$KEYS $(line 'attr rm mail MAIL:subject') $(line 'attr get mail MAIL:subject') $(line 'attr set -t int32 mail bad x')"
KEYS="$KEYS $(line 'attr set docs a b') $(line 'attr docs') $(line 'attr set dev/null a b') $(line 'attr set -t double moved score 2.5')"
KEYS="$KEYS $(line 'attr moved') $(line 'echo == end ==')"

echo "Booting x86_64 and AArch64 to check attributes (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5"
disk "$DISK.aarch64" "$6"
DISK="$DISK.x86_64" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 150 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 400 > /dev/null 2>&1

# What the commands typed say, in this order.
IN_ORDER='MAIL:from  string  alice
copy: 6 bytes
rating  int32  7
tmp/m: 6 bytes
MAIL:subject  string  lunch
attr: mail: MAIL:subject: no such attribute
attr: x: not a number
a  string  b
attr: dev/null: a: this file system keeps no attributes
score  double  2.5
== end =='
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    grep -aq "== end ==" "$log" || fail "$arch: the test did not finish (log: $log)"
    at=0
    echo "$IN_ORDER" | while IFS= read -r want; do
        found=$(grep -anF -- "$want" "$log" | awk -F: -v after="$at" '$1 > after { print $1; exit }')
        [ -n "$found" ] || { echo "FAIL: $arch: never saw \"$want\" after line $at (log: $log)"; exit 1; }
        at=$found
    done || exit 1
    grep -aq "its attributes were not copied" "$log" && fail "$arch: cp left attributes behind (log: $log)"

    # The disk, as the boot left it.
    image=$DISK.$arch
    "$TFSTOOL" fsck "$image" > "$log.fsck" 2>&1 || fail "$arch: the disk does not check clean (see $log.fsck)"
    "$TFSTOOL" attrs "$image" mail > "$log.mail" 2>&1 || fail "$arch: cannot read mail's attributes"
    "$TFSTOOL" attrs "$image" moved > "$log.moved" 2>&1 || fail "$arch: cannot read moved's attributes"
    "$TFSTOOL" attrs "$image" docs > "$log.docs" 2>&1 || fail "$arch: cannot read docs's attributes"
    [ "$(cat "$log.docs")" = 'a  CSTR  1  b' ] || fail "$arch: docs's attributes on the disk: $(cat "$log.docs")"
    want_mail='MAIL:from  CSTR  5  alice
rating  LONG  4  07000000'
    [ "$(cat "$log.mail")" = "$want_mail" ] || fail "$arch: mail's attributes on the disk: $(cat "$log.mail")"
    grep -q '^MAIL:subject  CSTR  5  lunch$' "$log.moved" && grep -q '^score  DBLE  8  0000000000000440$' "$log.moved" \
        || fail "$arch: moved's attributes on the disk: $(cat "$log.moved")"
    "$TFSTOOL" ls "$image" > "$log.ls" 2>&1
    grep -qE '^  copy +[0-9]+$' "$log.ls" && fail "$arch: copy is still there after mv"
    echo "attrs-test: $arch: $(echo "$IN_ORDER" | wc -l) answers as they should be; the disk keeps them and checks clean"
done
