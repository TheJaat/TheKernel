#!/bin/sh
# trimdisk-test.sh - TRIM through the file service (TheTaaJ J117, trim-2):
# blocks TaajFS frees are discarded on the disk, once no tree needs them.
#
# The system's disk is given to QEMU with discard=unmap, so a discarded
# range of the raw image becomes a hole, read as zeros. On it, the host
# puts `pattern`, 2 MiB of the text TRIMDISK. Then, typed at the shell:
#
#   cp pattern big        2 MiB more, written by the file service
#   rm big                freed: discarded at the next commit
#   rm pattern
#   echo one > after      the commits that discard what the two freed
#   echo two > after2
#
# After the boot, the host reads the image: no block holds TRIMDISK any
# more - neither the copy's nor the pattern's - and most of the
# pattern's blocks are zeros (a few may hold what the commits after
# wrote into them); tfstool fsck finds nothing wrong. On virtio-blk,
# and on NVMe.
#
#   usage: trimdisk-test.sh ISO DISK LOG USER_BIN

set -u
ISO=$1
DISK=$2
LOG=$3
BIN=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
line() { echo "$(keys "$1") ret ~"; }

disk() { # disk FILE
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 4096 > /dev/null && truncate -s 16M "$1" || fail "cannot make $1"
    "$TFSTOOL" mkdir "$1" bin > /dev/null || fail "cannot make bin on $1"
    for program in cp rm; do
        "$TFSTOOL" put "$1" "bin/$program" "$BIN/$program" > /dev/null || fail "cannot put $program on $1"
    done
    # Its /bin signed, as a real disk's is (K106, k133-k106-1): the shell then
    # checks each program against /bin/signed rather than nothing.
    "$HERE/sign-disk.sh" "$1" || fail "cannot sign $1"
    python3 -I -c '
import sys
open(sys.argv[1], "wb").write(b"".join(b"TRIMDISK %07d\n" % n for n in range(2 * 1024 * 1024 // 17))[: 2 * 1024 * 1024])
' "$1.pattern" || fail "cannot make the pattern"
    "$TFSTOOL" put "$1" pattern "$1.pattern" > /dev/null || fail "cannot put the pattern on $1"
    rm -f "$1.pattern"
}

# The blocks of FILE holding TRIMDISK, one number a line.
marked() {
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
for n in range(len(data) // 4096):
    if b"TRIMDISK" in data[n * 4096:(n + 1) * 4096]:
        print(n)
' "$1"
}

KEYS="$(line 'cp pattern big') $(line 'rm big') $(line 'rm pattern') $(line 'echo one > after')"
KEYS="$KEYS $(line 'echo two > after2') $(line 'echo == end ==')"

for kind in blk nvme; do
    image=$DISK.$kind
    log=$LOG.$kind
    disk "$image"
    marked "$image" > "$image.before"
    before=$(wc -l < "$image.before")
    [ "$before" -ge 500 ] || fail "$kind: the pattern takes $before blocks, not 512"
    case $kind in
        blk) device="-device virtio-blk-pci,drive=d0" ;;
        nvme) device="-device nvme,serial=taajtrim,drive=d0" ;;
    esac
    echo "Booting with the system's disk on $kind, discard=unmap (log: $log)..."
    KEYS="$KEYS" SMP=2 QEMU_ARGS="-drive file=$image,format=raw,if=none,cache=unsafe,id=d0,discard=unmap $device" \
        "$HERE/qemu-boot.sh" "$ISO" "$log" 120 > /dev/null 2>&1

    grep -aq '\[fs\] the disk takes discards: units of [0-9]* sectors' "$log" || fail "$kind: fs did not say the disk takes discards (log: $log)"
    grep -aq '== end ==' "$log" || fail "$kind: the commands did not all run (log: $log)"
    grep -aE 'FAILED|KERNEL PANIC|CPU EXCEPTION|panicked' "$log" && fail "$kind: something failed (log: $log)"
    left=$(marked "$image" | wc -l)
    [ "$left" -eq 0 ] || fail "$kind: $left blocks still hold the deleted files' data"
    zeros=$(python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
blocks = [int(n) for n in open(sys.argv[2])]
print(sum(1 for n in blocks if data[n * 4096:(n + 1) * 4096] == bytes(4096)))
' "$image" "$image.before")
    [ "$zeros" -ge $((before * 9 / 10)) ] || fail "$kind: only $zeros of the pattern's $before blocks are zeros"
    "$TFSTOOL" fsck "$image" > "$image.fsck" 2>&1 || { cat "$image.fsck"; fail "$kind: fsck found the volume damaged"; }
    grep -q "fsck: clean" "$image.fsck" || { cat "$image.fsck"; fail "$kind: fsck is not clean"; }
    "$TFSTOOL" ls "$image" | grep -q after2 || fail "$kind: after2 is not on the disk"
    echo "trimdisk: $kind: $zeros of the pattern's $before blocks are zeros again, no copy's block left; fsck clean"
    rm -f "$image" "$image.before" "$image.fsck"
done
