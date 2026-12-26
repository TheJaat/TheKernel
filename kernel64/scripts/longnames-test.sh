#!/bin/sh
# longnames-test.sh - names of 255 bytes on TheTaaJ (TheTaaJ J118,
# names255-2): through the file protocol's version 2, the C library and
# the shell, on a TaajFS disk read back on the host.
#
# Typed at the shell:
#
#   with files clong          names of 64 to 255 bytes made, listed,
#                             renamed, read, removed; 256 refused; a
#                             path of 4095 bytes; it leaves K..., L...
#                             and P..., each 255 bytes of its letter
#   rm K*                     a name of 255 bytes, removed by the shell
#   mv L* MMM...              renamed (to 200 bytes: the shell's line
#                             holds 256)
#   cat P*                    read through the shell's wildcard
#   ls                        listed
#
# After the boot, the host reads the disk with tfstool: P... (255
# bytes) holds what clong wrote, M... is there and K... and L... are
# not, and fsck finds nothing wrong.
#
#   usage: longnames-test.sh ISO DISK LOG USER_BIN CLONG

set -u
ISO=$1
DISK=$2
LOG=$3
BIN=$4
CLONG=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }
letters() { python3 -I -c 'import sys; print(sys.argv[1] * int(sys.argv[2]))' "$1" "$2"; }

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make $DISK"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make bin"
for program in ls mv rm cat; do
    "$TFSTOOL" put "$DISK" "bin/$program" "$BIN/$program" > /dev/null || fail "cannot put $program"
done
"$TFSTOOL" put "$DISK" bin/clong "$CLONG" > /dev/null || fail "cannot put clong"
# Its /bin signed, as a real disk's is (K106, k133-k106-1): the shell then
# checks each program against /bin/signed rather than nothing.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign $DISK"

M=$(letters M 200)
KEYS="$(line 'with files clong') $(line 'rm K*') $(line "mv L* $M") $(line 'cat P*') $(line 'ls') $(line 'echo == end ==')"
echo "Booting to make, list, rename and remove names of 255 bytes (log: $LOG)..."
DISK="$DISK" KEYS="$KEYS" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$LOG" 150 > /dev/null 2>&1

grep -aq '== end ==' "$LOG" || fail "the commands did not all run"
grep -aq 'clong: [0-9]* checks, all passed' "$LOG" || { grep -a 'clong:' "$LOG"; fail "clong did not pass"; }
grep -aq '^kept for the host' "$LOG" || fail "cat P* did not show P's contents"
grep -aE 'FAILED|KERNEL PANIC|CPU EXCEPTION|panicked' "$LOG" && fail "something failed"

P=$(letters P 255)
K=$(letters K 255)
L=$(letters L 255)
listing=$("$TFSTOOL" ls "$DISK") || fail "tfstool ls"
echo "$listing" | grep -q "$P" || fail "P (255 bytes) is not on the disk"
echo "$listing" | grep -q "$M" || fail "the renamed M (200 bytes) is not on the disk"
echo "$listing" | grep -q "$K" && fail "K is still on the disk: rm K* did not remove it"
echo "$listing" | grep -q "$L" && fail "L is still on the disk: mv did not rename it"
[ "$("$TFSTOOL" get "$DISK" "$P")" = "kept for the host" ] || fail "P does not hold what clong wrote"
"$TFSTOOL" fsck "$DISK" > "$DISK.fsck" 2>&1 && grep -q "fsck: clean" "$DISK.fsck" || { cat "$DISK.fsck"; fail "fsck is not clean"; }
rm -f "$DISK" "$DISK.fsck"
echo "names255: clong's checks passed; the shell removed and renamed names of 255 bytes; the host read P back; fsck clean"
