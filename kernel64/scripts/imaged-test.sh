#!/bin/sh
# imaged-test.sh - prepared images (K216): imaged answers what libc's
# posix_spawn asks about a program, and init starts the image it makes.
#
#   usage: imaged-test.sh ARCH IMAGE DISK LOG CHELLO
#
# CHELLO is chello built for ARCH (a static C program); SH and IMAGEDASK,
# in the environment, the sh and imagedask programs for ARCH. Two copies
# of chello are made here, changed only in their headers:
#
#   chello-interp  its empty PT_DYNAMIC made a PT_INTERP: a program that
#                  names an interpreter and needs nothing of it - imaged
#                  prepares the trivial image (the header made PT_NULL)
#   chello-pie     the same, and an ET_DYN: refused, linking ahead of
#                  time is not built yet
#
# TheTaaJ runs:
#
#   with programs imagedask chello chello-interp chello-pie
#                  imaged's three answers - not dynamic, an image (sealed),
#                  refused - asked directly, and its version
#   with programs sh -c '...'
#                  posix_spawn's path end to end: chello starts as it
#                  always has (imaged not asked), chello-interp from its
#                  image, chello-pie refused (ENOEXEC, the reason on
#                  standard error)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
CHELLO=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
SH=${SH:?the sh program, built for $ARCH}
IMAGEDASK=${IMAGEDASK:?the imagedask program, built for $ARCH}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

# The two copies: the first empty PT_DYNAMIC (every static program here
# has one, from the linker) made PT_INTERP; for the second, ET_DYN too.
python3 -I - "$CHELLO" "$WORK/chello-interp" "$WORK/chello-pie" <<'PY' || fail "chello's headers could not be changed"
import struct, sys
data = bytearray(open(sys.argv[1], "rb").read())
assert data[:4] == b"\x7fELF" and data[4] == 2 and data[5] == 1, "not a 64-bit little-endian ELF file"
phoff, = struct.unpack_from("<Q", data, 32)
size, count = struct.unpack_from("<HH", data, 54)
for n in range(count):
    at = phoff + n * size
    kind, = struct.unpack_from("<I", data, at)
    filesz, = struct.unpack_from("<Q", data, at + 32)
    if kind == 2 and filesz == 0:
        struct.pack_into("<I", data, at, 3)
        break
else:
    sys.exit("no empty PT_DYNAMIC")
open(sys.argv[2], "wb").write(data)
struct.pack_into("<H", data, 16, 3)
open(sys.argv[3], "wb").write(data)
PY

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 2048 > /dev/null && truncate -s 8M "$DISK" || fail "cannot make the disk"
put sh "$SH"
put imagedask "$IMAGEDASK"
put chello "$CHELLO"
put chello-interp "$WORK/chello-interp"
put chello-pie "$WORK/chello-pie"

steps="$(keys 'echo == asked ==') ret ~ $(keys 'with programs imagedask chello chello-interp chello-pie') ret ~~"
steps="$steps $(keys 'echo == spawned ==') ret ~ $(keys "with programs sh -c 'chello; echo static \$?; chello-interp; echo interp \$?; chello-pie; echo pie \$?'") ret ~~"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH to ask imaged for images and start programs from them (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 40
else
    DISK="$DISK" SMP=2 SLOTS=3 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 40
fi

tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}

grep -aq '^\[imaged\] ready' "$WORK/log" || fail "imaged did not start"
grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
SIZE=$(wc -c < "$CHELLO")
has asked '^imagedask: chello: not dynamic$' "imaged did not answer \"not dynamic\" for a static program"
# A memory object is a whole number of pages: the image is the program's
# size rounded up to one, never less.
GOT=$(part asked | sed -n 's/^imagedask: chello-interp: an image of \([0-9]*\) bytes, sealed$/\1/p' | head -1)
[ -n "$GOT" ] && [ "$GOT" -ge "$SIZE" ] && [ "$GOT" -lt $((SIZE + 65536)) ] ||
    fail "imaged did not prepare a sealed image of chello-interp of $SIZE bytes, rounded up to a page (got: ${GOT:-none})"
has asked '^imagedask: chello-pie: refused: a position-independent program' "imaged did not refuse chello-pie, and say why"
has asked '^imagedask: imaged speaks version 1$' "imaged did not say its version"
has asked '"imagedask" exited with code 0' "imagedask did not exit with code 0"
# Through posix_spawn: chello as always, without imaged.
[ "$(part spawned | grep -ac '^Hello from C')" -eq 2 ] || fail "chello and chello-interp did not both say hello"
has spawned '^static 0$' "chello did not exit with 0"
has spawned '^\[imaged\] prepared /chello-interp: ' "imaged did not prepare chello-interp for posix_spawn"
has spawned '^interp 0$' "chello-interp, started from its image, did not exit with 0"
has spawned '^posix_spawn: imaged refused /chello-pie: a position-independent program' "posix_spawn did not say imaged refused chello-pie"
part spawned | grep -aq '^pie 0$' && fail "chello-pie ran, though imaged refused it"
has spawned '^pie [1-9][0-9]*$' "sh did not say chello-pie failed"
part spawned | grep -aq '\[imaged\] prepared /chello$' && fail "posix_spawn asked imaged about a static program"
grep -aE '"(imaged|imagedask|sh|chello[a-z-]*)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

echo "imaged on TheTaaJ ($ARCH): not dynamic, a sealed image, and refused, asked directly; through posix_spawn a static program started as always, one naming an interpreter it does not need started from its image, and a position-independent one refused"
