#!/bin/sh
# query-test.sh - indexes and queries (TheTaaJ J112): files found by
# their attributes, from the indexes of the volume, on both CPUs, each
# on a disk of its own.
#
# The host gives three files under docs a `from` attribute and indexes
# it (tfstool setattr, mkindex: the disk is format version 13 before
# the boot). Then, typed at the shell:
#
#   index                                       the index the host made
#   query 'from == "alice"'                     paths from here
#   query -d /docs 'from == "a*"'               from /docs, a pattern
#   index make -t int32 rating                  a second index, made here
#   attr set -t int32 docs/bravo rating 5       ... and a file put in it
#   query -d /docs 'rating > 3 || from == "alice"'
#   cp docs/alpha docs/copy                     a copy is in the indexes
#   mv docs/old docs/archive                    a move is followed
#   query -d /docs 'from == "alice" && name == "c*"'
#   query 'from =='                             not a query: why
#   query 'nothing == 1'                        no index answers it
#   index make -t raw blob                      raw has no order
#   query -d /tmp 'from == "x"'                 /tmp keeps no indexes
#   index make size                             a file's own size, int64:
#                                               the volume becomes 14
#   query -d /docs 'size == 6 && name == "c*"'  answered from it
#   index
#
# After the boots, the host asks the disks the same (tfstool query) and
# tfstool fsck finds the indexes true to the tree.
#
#   usage: query-test.sh ISO A64_IMAGE DISK LOG USER_BIN A64_USER_BIN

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
    for dir in bin docs docs/old; do
        "$TFSTOOL" mkdir "$1" "$dir" > /dev/null || fail "cannot make $dir on $1"
    done
    for program in query index attr cp mv; do
        "$TFSTOOL" put "$1" "bin/$program" "$2/$program" > /dev/null || fail "cannot put $program on $1"
    done
    printf 'Hello\n' > "$1.mail"
    for file in docs/alpha docs/bravo docs/old/charlie top; do
        "$TFSTOOL" put "$1" "$file" "$1.mail" > /dev/null || fail "cannot put $file on $1"
    done
    "$TFSTOOL" setattr "$1" docs/alpha from alice > /dev/null &&
        "$TFSTOOL" setattr "$1" docs/bravo from bob > /dev/null &&
        "$TFSTOOL" setattr "$1" docs/old/charlie from alice > /dev/null || fail "cannot give the files attributes on $1"
    "$TFSTOOL" mkindex "$1" from string > /dev/null || fail "cannot index from on $1"
    # Its /bin signed, as a real disk's is (K106, big-disks-hib-1): the
    # shell checks each program it starts there against /bin/signed.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
}

line() { echo "$(keys "$1") ret ~"; }
KEYS="$(line 'echo == one ==') $(line 'index') $(line 'query '\''from == "alice"'\''')"
KEYS="$KEYS $(line 'query -d /docs '\''from == "a*"'\''') $(line 'index make -t int32 rating')"
KEYS="$KEYS $(line 'attr set -t int32 docs/bravo rating 5') $(line 'query -d /docs '\''rating > 3 || from == "alice"'\''')"
KEYS="$KEYS $(line 'cp docs/alpha docs/copy') $(line 'mv docs/old docs/archive')"
KEYS="$KEYS $(line 'query -d /docs '\''from == "alice" && name == "c*"'\''') $(line 'query '\''from =='\''')"
KEYS="$KEYS $(line 'query '\''nothing == 1'\''') $(line 'index make -t raw blob') $(line 'query -d /tmp '\''from == "x"'\''')"
KEYS="$KEYS $(line 'index make size') $(line 'query -d /docs '\''size == 6 && name == "c*"'\''')"
KEYS="$KEYS $(line 'echo == two ==') $(line 'index') $(line 'echo == end ==')"

echo "Booting x86_64 and AArch64 to check indexes and queries (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5"
disk "$DISK.aarch64" "$6"
DISK="$DISK.x86_64" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 150 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 400 > /dev/null 2>&1

# What the commands typed say, in this order. (Paths with a '/' first
# are answers: no command typed holds one.)
IN_ORDER='== one ==
from  string
docs/old/charlie
/docs/alpha
/docs/old/charlie
/docs/alpha
/docs/bravo
/docs/old/charlie
/docs/archive/charlie
query: not a query: it ends after from, where a value goes
query: no index answers it
index: raw: bytes have no order
query: /tmp: this file system keeps no indexes
/docs/archive/charlie
/docs/copy
== two ==
from  string
rating  int32
size  int64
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

    # The disk, as the boot left it: asked again, by the host.
    image=$DISK.$arch
    "$TFSTOOL" fsck "$image" > "$log.fsck" 2>&1 || fail "$arch: the disk does not check clean (see $log.fsck)"
    # (14 or later: the file service raises a disk to 19 at mount, for
    # its small files - inline-1.)
    grep -Eq "version (1[4-9]|[2-9][0-9]) - live" "$log.fsck" || fail "$arch: index make size did not make the disk version 14 or later (see $log.fsck)"
    alice=$("$TFSTOOL" query "$image" "" 'from == "alice"' 2>&1)
    [ "$alice" = "docs/alpha
docs/archive/charlie
docs/copy" ] || fail "$arch: from == \"alice\" on the disk: $alice"
    rated=$("$TFSTOOL" query "$image" docs 'rating >= 5' 2>&1)
    [ "$rated" = "bravo" ] || fail "$arch: rating >= 5 on the disk: $rated"
    sized=$("$TFSTOOL" query "$image" docs 'size == 6 && name == "c*"' 2>&1)
    [ "$sized" = "archive/charlie
copy" ] || fail "$arch: size == 6 && name == c* on the disk: $sized"
    echo "query-test: $arch: $(echo "$IN_ORDER" | wc -l) answers as they should be; the disk's indexes answer the host and check clean"
done
