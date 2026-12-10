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
#
# and, built here by the host's clang and ld.lld from dynlink/ (shlib-2):
#
#   dynhello       a position-independent program needing libdyn.so: no
#                  libc, it says "dynhello: 42 from libdyn.so" in the
#                  kernel's log if every reference into and out of its
#                  library was linked right
#   libdyn.so      its library, in a package signed by the test's own key
#                  (/system/lib/libdyn.so)
#   dynmissing     the same program, needing libmissing.so, which no
#                  package has: refused
#
# TheTaaJ runs:
#
#   with programs imagedask chello chello-interp dynmissing
#                  imaged's three answers - not dynamic, an image (sealed),
#                  refused - asked directly, and its version
#   with programs sh -c '...'
#                  posix_spawn's path end to end: chello starts as it
#                  always has (imaged not asked), chello-interp from its
#                  image, dynhello linked with libdyn.so and run, and
#                  dynmissing refused (ENOEXEC, the reason on standard
#                  error)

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
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
case $ARCH in
    aarch64) TRIPLE=aarch64-unknown-none-elf ;;
    *) TRIPLE=x86_64-unknown-none-elf ;;
esac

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
python3 -I - "$CHELLO" "$WORK/chello-interp" <<'PY' || fail "chello's headers could not be changed"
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
PY

# The float ABI of the libc on this disk, as chello's note says it
# (libc/src/imaged.rs, ABI_NOTE): the test's objects say the same.
HARD=$(python3 -I - "$CHELLO" <<'PY'
import struct, sys
data = open(sys.argv[1], "rb").read()
phoff, = struct.unpack_from("<Q", data, 32)
size, count = struct.unpack_from("<HH", data, 54)
for n in range(count):
    kind, = struct.unpack_from("<I", data, phoff + n * size)
    if kind == 4:
        offset, = struct.unpack_from("<Q", data, phoff + n * size + 8)
        names, descs, note = struct.unpack_from("<III", data, offset)
        if note == 1 and data[offset + 12:offset + 20] == b"TheTaaJ\0":
            print(struct.unpack_from("<I", data, offset + 20)[0] & 1)
            break
PY
)
[ -n "$HARD" ] || fail "chello has no float-ABI note"

# dynlink/'s program and library, linked by ld.lld itself (the bare-metal
# driver passes neither -shared nor -pie on); libmissing.so is libdyn.so
# under a name no package has, only to link dynmissing against.
(
    cd "$WORK" || exit 1
    FLAGS="--target=$TRIPLE -O2 -ffreestanding -fno-stack-protector -fno-plt -Wall -Wextra -Werror -DTAAJ_HARD_FLOAT=$HARD"
    clang $FLAGS -fPIC -c "$HERE/dynlink/libdyn.c" -o libdyn.o &&
        clang $FLAGS -fPIE -c "$HERE/dynlink/dynhello.c" -o dynhello.o &&
        ld.lld -shared -z now -z undefs -soname libdyn.so libdyn.o -o libdyn.so &&
        ld.lld -shared -z now -z undefs -soname libmissing.so libdyn.o -o libmissing.so &&
        ld.lld -pie -z now -e _start dynhello.o libdyn.so -o dynhello &&
        ld.lld -pie -z now -e _start dynhello.o libmissing.so -o dynmissing &&
        "$PKGTOOL" key trusted > /dev/null &&
        "$PKGTOOL" pack dynlib.pkg --key trusted.seed --name dynlib --version 1.0.0 --summary "imaged-test's library" \
            --dir lib --file lib/libdyn.so=libdyn.so &&
        printf 'dynlib 1.0.0\n' > active
) > "$WORK/make.log" 2>&1 || fail "cannot build dynlink/'s program and library (see $WORK/make.log)"


put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 2048 > /dev/null && truncate -s 8M "$DISK" || fail "cannot make the disk"
put sh "$SH"
put imagedask "$IMAGEDASK"
put chello "$CHELLO"
put chello-interp "$WORK/chello-interp"
put dynhello "$WORK/dynhello"
put dynmissing "$WORK/dynmissing"
for dir in packages packages/trusted; do
    "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null || fail "cannot make $dir on the disk"
done
put packages/trusted/test.pub "$WORK/trusted.pub"
put packages/active "$WORK/active"
put packages/dynlib-1.0.0.pkg "$WORK/dynlib.pkg"

steps="$(keys 'echo == asked ==') ret ~ $(keys 'with programs imagedask chello chello-interp dynmissing') ret ~~"
steps="$steps $(keys 'echo == spawned ==') ret ~ $(keys "with programs sh -c 'chello; echo static \$?; chello-interp; echo interp \$?; dynhello; echo dyn \$?; dynmissing; echo missing \$?'") ret ~~"
# The start of each, timed by libc (K212): a static program's and a
# prepared image's, for the journal.
steps="$steps $(keys 'echo == timed ==') ret ~ $(keys "with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; chello; dynhello; chello; dynhello'") ret ~~"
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
has asked '^imagedask: dynmissing: refused: its library libmissing.so is not in /system/lib' "imaged did not refuse dynmissing, and say why"
has asked '^imagedask: imaged speaks version 1$' "imaged did not say its version"
has asked '"imagedask" exited with code 0' "imagedask did not exit with code 0"
# Through posix_spawn: chello as always, without imaged.
[ "$(part spawned | grep -ac '^Hello from C')" -eq 2 ] || fail "chello and chello-interp did not both say hello"
has spawned '^static 0$' "chello did not exit with 0"
has spawned '^\[imaged\] prepared /chello-interp: ' "imaged did not prepare chello-interp for posix_spawn"
has spawned '^interp 0$' "chello-interp, started from its image, did not exit with 0"
has spawned '\[imaged\] linked /dynhello with libdyn.so ahead of time' "imaged did not link dynhello with libdyn.so"
has spawned 'dynhello: 42 from libdyn.so' "dynhello, linked with libdyn.so, did not say 42"
has spawned '^dyn 0$' "dynhello did not exit with 0"
has spawned '^posix_spawn: imaged refused /dynmissing: its library libmissing.so is not in /system/lib' "posix_spawn did not say imaged refused dynmissing"
part spawned | grep -aq '^missing 0$' && fail "dynmissing ran, though imaged refused it"
has spawned '^missing [1-9][0-9]*$' "sh did not say dynmissing failed"
# The timings are for the journal: printed, not judged.
part timed | grep -a 'spawn times:\|\[imaged\] linked' | sed 's/^/imaged-test: /'
part spawned | grep -aq '\[imaged\] prepared /chello$' && fail "posix_spawn asked imaged about a static program"
grep -aE '"(imaged|imagedask|sh|chello[a-z-]*)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

echo "imaged on TheTaaJ ($ARCH): not dynamic, a sealed image, and refused, asked directly; through posix_spawn a static program started as always, one naming an interpreter it does not need from its image, a program linked ahead of time with its library from /system/lib, and one needing a library nobody has refused"
