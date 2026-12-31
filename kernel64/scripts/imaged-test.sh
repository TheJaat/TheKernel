#!/bin/sh
# imaged-test.sh - prepared images (K216): imaged answers what libc's
# posix_spawn asks about a program, and init starts the image it makes.
#
#   usage: imaged-test.sh ARCH IMAGE DISK LOG CHELLO
#
# CHELLO is chello built for ARCH, linked at a fixed address (ET_EXEC,
# with the linker's empty PT_DYNAMIC: the Makefile's chello-fixed). Every
# other C program is position-independent since aslr-c-1, its PT_DYNAMIC
# full of its own relocations, and a copy of one naming an interpreter
# would be refused by imaged, not imaged (imaged-fix-1); SH and IMAGEDASK,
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
# and, from the build (tools/build-libc-so.sh, C_DIR):
#
#   libc.so        the C library as a shared library, in the same package
#                  (/system/lib/libc.so)
#   dchello        chello linked with libc.so: says hello, exits 0
#   clib, dclib    libc's own checks (libc/programs/clib.c), linked with
#                  libc.a and with libc.so: the same checks must give the
#                  same answers - constructors and atexit among them
#                  (libc.so runs the program's, dynamic_start.c)
#   dyntls, libtls.so
#                  thread-locals in a program and in its library (shlib-3):
#                  one block, the library's reached by __tls_get_addr
#                  (x86_64) or a TLS descriptor (AArch64), in two threads;
#                  and libtls.so's constructor and destructor run in the
#                  image's order (shlib-4)
#   dlopentest, liblate.so, liblatedep.so, liblatetls.so, liblatetlsuse.so
#                  a library loaded later (shlib-8): dlopen of liblate.so,
#                  which dlopentest was not linked with - imaged links it
#                  and liblatedep.so against the running process's images,
#                  the kernel maps it; a library nobody has is refused;
#                  liblatetls.so's thread-locals go in the reserve every
#                  thread's area keeps (shlib-9), checked in three threads;
#                  liblatetlsuse.so uses the program's and liblatetls.so's
#                  thread-locals - images loaded before it - in three
#                  threads (k261-macros-1)
#   codeload, codecheck, libunsigned.so
#                  build-code (k261-macros-2, the user's option A for
#                  Rust proc-macros): libunsigned.so is in no package -
#                  at /target, as a proc-macro cargo built. codeload
#                  (static, in /bin, signed; no manifest since
#                  k261-cargo-2's second review) starts codecheck (linked
#                  with libc.so) with what it was given
#   codecarry      a carried name (k261-cargo-1, the user's choice for
#                  cargo): signed, linked with libc.so, as /bin/cargo -
#                  cargo's manifest, `carries build-code` (k261-cargo-2:
#                  no test program's manifest carries it); with codecheck
#                  again as /bin/rustc, signed - the one program build-code
#                  is handed to - which loads libunsigned.so by its path
#                  (liblate.so's copy at /target refused: a signed
#                  library's name) and then starts /codecheck deny, as
#                  rustc its linker, and /bin/rustc deny, as a proc-macro
#                  could: neither given build-code. Since k261-cargo-2's
#                  second review init decides, and says so in its log:
#                  build-code is a startup handle it hands only to a start
#                  asked on carried.build-code's channel, of the signed
#                  and dynamic /bin/rustc
#
# and MAPLATE, in the environment (a Rust program): PROCESS_MAP_IMAGE
# refuses every image imaged did not mark - its own start image, a
# sealed copy it made, an unsealed one - and a mark without the linker
# handle (shlib-8).
#
# TheTaaJ runs:
#
#   with programs imagedask chello chello-interp dynmissing
#                  imaged's three answers - not dynamic, an image (sealed),
#                  refused - asked directly, and its version
#   with programs sh -c '...'
#                  posix_spawn's path end to end: chello starts as it
#                  always has (imaged not asked), chello-interp from its
#                  image, dynhello linked with libdyn.so and run, dchello
#                  linked with libc.so and run, and dynmissing refused
#                  (ENOEXEC, the reason on standard error)
#   with programs sh -c clib, then dclib
#                  the same answers from libc.a's and libc.so's
#   with programs sh -c dyntls
#                  "dyntls: thread-locals right"
#   with programs sh -c dlopentest
#                  "dlopentest: loaded later right"
#   with programs maplate
#                  "maplate: every try refused"
#   with programs codeload deny, codecheck deny
#                  an unsigned library refused (EPERM) without build-code:
#                  started by codeload with nothing, and by name - and
#                  imagedask's LoadFile on "imaged" refused; a clean
#                  paged object of imagedask's own refused AccessDenied
#                  (clean-pager-1: the file services' right), no mixed
#                  image composed of a swap object; a swap object of its
#                  own, its pager never answering, refused within the
#                  second as a Prepare's program file (clean-pager-1)
#                  and as a Load's image (k261-rest-1): imaged neither
#                  waits on that pager nor reads the object; 20 more
#                  such Prepares refused, imaged's log saying them at
#                  most once a second; a Prepare with an unsealed file
#                  refused, and a Load with an unsealed image (loader-
#                  safe-1)
#                  by imaged; codecheck typed by name: the shell starts a
#                  dynamic program from imaged's image (no names)
#   cargo (from /target), echo >> /bin/rustc, cargo unsigned
#                  (codecarry as /bin/cargo) the carrier's own dlopen
#                  refused (EPERM); /codecheck, which it starts, given no
#                  build-code; the signed /bin/rustc given it by init,
#                  loading the library, and its own children (a linker's
#                  place, and /bin/rustc asked on init's channel) given
#                  none - and once /bin/rustc is no longer as /bin/signed
#                  says, given nothing
#   with programs sh -c dynnice
#                  dynnice (linked with libc.so) at nice 7 and under 64
#                  MiB starts itself linked again: the child runs at nice
#                  7 under 64 MiB, its spawner's - not imaged's, the
#                  image's first maker (k212-images-2, K212)
#   TAAJ_SPAWN_TIMES=1 chello, dchello, twice
#                  libc's own timing of each start: printed, for the
#                  journal (K212). dchello's image is the one kept when
#                  it was first linked: its library's package says its
#                  hash (taaj:sha256, pkgfs-hash), and it has not changed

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
MAPLATE=${MAPLATE:?the maplate program, built for $ARCH}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
C_DIR=${C_DIR:?the C build directory, with libc.so and dynamic/ (tools/build-libc-so.sh)}
# The base libc package (K216 step 6, shlib-12): libc.so comes to
# /system/lib from it, as on any disk - not from this test's own package,
# which only says it needs libc (pkgtool's rule: a file has one owner).
# Signed by the build's key, trusted here beside the test's own.
LIBC_PKG=${LIBC_PKG:?the libc package (make libc-package64 or libc-package-aarch64)}
BUILD_PUB=${BUILD_PUB:?the public key of the build, which signed LIBC_PKG}
LIBC_VERSION=$(basename "$LIBC_PKG" .pkg)
LIBC_VERSION=${LIBC_VERSION#libc-}
# Made absolute: the dynamic program's make below runs in $WORK, and the
# Makefile gives a relative build/c (night-b19-fix-9: pkgtool "build/c/libc.so:
# No such file or directory").
C_DIR=$(cd "$C_DIR" && pwd) || { echo "imaged-test: no C build directory" >&2; exit 1; }
[ -f "$LIBC_PKG" ] || fail "no $LIBC_PKG (make libc-package64 or libc-package-aarch64)"
[ -f "$BUILD_PUB" ] || fail "no $BUILD_PUB"
for file in libc.so dynamic/chello dynamic/clib clib dynamic/dlopentest dynamic/dynnice dynamic/liblate.so dynamic/liblatedep.so dynamic/liblatetls.so dynamic/liblatetlsuse.so dynamic/codecheck dynamic/libunsigned.so dynamic/codecarry codeload; do
    [ -f "$C_DIR/$file" ] || fail "no $C_DIR/$file (make libc-shared64 or libc-shared-aarch64)"
done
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

# The two copies: the first empty PT_DYNAMIC (chello-fixed has one, from
# the linker) made PT_INTERP. (One copy: no second one is made.)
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
    sys.exit("no empty PT_DYNAMIC (is CHELLO linked at a fixed address, the Makefile's chello-fixed?)")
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
            --needs libc --dir lib --file lib/libdyn.so=libdyn.so \
            --file "lib/libtls.so=$C_DIR/dynamic/libtls.so" \
            --file "lib/liblate.so=$C_DIR/dynamic/liblate.so" --file "lib/liblatedep.so=$C_DIR/dynamic/liblatedep.so" \
            --file "lib/liblatetls.so=$C_DIR/dynamic/liblatetls.so" \
            --file "lib/liblatetlsuse.so=$C_DIR/dynamic/liblatetlsuse.so" &&
        printf 'libc %s\ndynlib 1.0.0\n' "$LIBC_VERSION" > active
) > "$WORK/make.log" 2>&1 || fail "cannot build dynlink/'s program and library (see $WORK/make.log)"


put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
# 16 MiB (fs-pages-2): at 8 MiB what is put here took 1443 of 2048
# blocks, and clib's file checks - a big file truncated to 1 MiB, then
# mapped, and a private mapping over 4 MiB - had too little room left
# (three of its 919 checks failed). A power of two, as QEMU wants an SD
# card's size.
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
# sh in /bin, signed by the test's own key (K106): the shell grants a
# program its manifest's names only if it is in /bin or /system and
# /bin/signed lists it - "with programs sh" gave sh its names, but
# unsigned it was refused its own.
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make bin on the disk"
put bin/sh "$SH"
# codeload too (k261-macros-2), started `with programs`.
put bin/codeload "$C_DIR/codeload"
# codecarry as /bin/cargo, and codecheck as /bin/rustc (k261-cargo-1): a
# carried name goes only to the signed program at the one path it is
# handed to. The list names a program by its file's name: the copies are
# "cargo" and "rustc" - codecarry gets cargo's manifest (k261-cargo-2: no
# test program's manifest in every shell carries build-code).
cp "$C_DIR/dynamic/codecarry" "$WORK/cargo"
put bin/cargo "$WORK/cargo"
cp "$C_DIR/dynamic/codecheck" "$WORK/rustc"
put bin/rustc "$WORK/rustc"
"$PKGTOOL" sign-bin "$WORK/signed" --key "$WORK/trusted.seed" "$SH" "$C_DIR/codeload" "$WORK/cargo" "$WORK/rustc" > /dev/null || fail "cannot sign sh, codeload, cargo and rustc"
put bin/signed "$WORK/signed"
put imagedask "$IMAGEDASK"
put chello "$CHELLO"
put chello-interp "$WORK/chello-interp"
put dynhello "$WORK/dynhello"
put dynmissing "$WORK/dynmissing"
put dchello "$C_DIR/dynamic/chello"
put clib "$C_DIR/clib"
put dclib "$C_DIR/dynamic/clib"
put dyntls "$C_DIR/dynamic/dyntls"
put dlopentest "$C_DIR/dynamic/dlopentest"
put dynnice "$C_DIR/dynamic/dynnice"
put maplate "$MAPLATE"
# Libraries in no package (k261-macros-2), where cargo would build one:
# libunsigned.so, and a copy of liblate.so - a signed library's name.
"$TFSTOOL" mkdir "$DISK" target > /dev/null || fail "cannot make target on the disk"
put codecheck "$C_DIR/dynamic/codecheck"
put target/libunsigned.so "$C_DIR/dynamic/libunsigned.so"
put target/liblate.so "$C_DIR/dynamic/liblate.so"
# What clib's file checks read: `welcome`, 20 bytes, and a `docs/`.
printf 'Hello from the host\n' > "$WORK/welcome"
put welcome "$WORK/welcome"
"$TFSTOOL" mkdir "$DISK" docs > /dev/null || fail "cannot make docs on the disk"
for dir in packages packages/trusted; do
    "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null || fail "cannot make $dir on the disk"
done
put packages/trusted/test.pub "$WORK/trusted.pub"
put packages/trusted/build.pub "$BUILD_PUB"
put "packages/libc-$LIBC_VERSION.pkg" "$LIBC_PKG"
put packages/active "$WORK/active"
put packages/dynlib-1.0.0.pkg "$WORK/dynlib.pkg"

steps="$(keys 'echo == asked ==') ret ~ $(keys 'with programs imagedask chello chello-interp dynmissing') ret ~~"
steps="$steps $(keys 'echo == spawned ==') ret ~ $(keys "with programs sh -c 'chello; echo static \$?; chello-interp; echo interp \$?; dynhello; echo dyn \$?; dchello; echo dchello \$?; dynmissing; echo missing \$?'") ret ~~"
steps="$steps $(keys 'echo == clib ==') ret ~ $(keys 'with programs sh -c clib') ret ~~"
steps="$steps $(keys 'echo == dclib ==') ret ~ $(keys 'with programs sh -c dclib') ret ~~"
steps="$steps $(keys 'echo == dyntls ==') ret ~ $(keys 'with programs sh -c dyntls') ret ~~"
steps="$steps $(keys 'echo == dlopen ==') ret ~ $(keys 'with programs sh -c dlopentest') ret ~~"
steps="$steps $(keys 'echo == maplate ==') ret ~ $(keys 'with programs maplate') ret ~~"
steps="$steps $(keys 'echo == nice ==') ret ~ $(keys 'with programs sh -c dynnice') ret ~~"
steps="$steps $(keys 'echo == code ==') ret ~ $(keys 'with programs codeload deny') ret ~~ $(keys 'codecheck deny') ret ~~"
# From /target, as cargo runs from a project's directory: the signature
# is checked against the root's keys and list, not the directory's
# (k261-cargo-2: from "" nothing was found there, and nothing checked).
steps="$steps $(keys 'echo == carry ==') ret ~ $(keys 'cd /target') ret ~ $(keys 'cargo') ret ~~ $(keys 'cd /') ret ~ $(keys 'echo changed >> /bin/rustc') ret ~ $(keys 'cargo unsigned') ret ~~"
# The start of each, timed by libc (K212): a static program's and a
# prepared image's, for the journal.
steps="$steps $(keys 'echo == timed ==') ret ~ $(keys "with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; chello; dchello; chello; dchello'") ret ~~"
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

# Anywhere in a line, as [packages]' below (test-robust-1): imaged says
# it is ready at the boot, when the shell's prompt and keys typed early
# share AArch64's serial line.
grep -aq '\[imaged\] ready' "$WORK/log" || fail "imaged did not start"
grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
# The base libc package (shlib-12) and the test's, both in use: the
# package service checked libc's signature by the build's key and
# dynlib's "needs libc" against it (either order).
# Anywhere in a line (m6-all-1's full test): the echo of keys typed
# meanwhile can come first - "ask[packages] in use at /system: ...".
USED=$(grep -ao '\[packages\] in use at /system: .*' "$WORK/log" | tail -1)
case "$USED" in
    *"libc $LIBC_VERSION"*"dynlib 1.0.0"* | *"dynlib 1.0.0"*"libc $LIBC_VERSION"*) ;;
    *) grep -a '^\[packages\]' "$WORK/log" | head -10
       fail "the packages in use are not libc $LIBC_VERSION and dynlib 1.0.0 (${USED:-no line})" ;;
esac
SIZE=$(wc -c < "$CHELLO")
has asked '^imagedask: chello: not dynamic$' "imaged did not answer \"not dynamic\" for a static program"
# A memory object is a whole number of pages: the image is the program's
# size rounded up to one, never less.
GOT=$(part asked | sed -n 's/^imagedask: chello-interp: an image of \([0-9]*\) bytes, sealed$/\1/p' | head -1)
[ -n "$GOT" ] && [ "$GOT" -ge "$SIZE" ] && [ "$GOT" -lt $((SIZE + 65536)) ] ||
    fail "imaged did not prepare a sealed image of chello-interp of $SIZE bytes, rounded up to a page (got: ${GOT:-none})"
has asked '^imagedask: dynmissing: refused: its library libmissing.so is not in /system/lib' "imaged did not refuse dynmissing, and say why"
has asked '^imagedask: imaged speaks version 5$' "imaged did not say its version (5 since loader-safe-1: WORKING)"
has asked '^imagedask: LoadFile on imaged: refused: only a program given build-code' "imaged did not refuse LoadFile asked on \"imaged\" (k261-macros-2)"
has asked '^imagedask: a clean paged object of its own: refused, AccessDenied$' "the kernel made a clean paged object for imagedask, which holds no clean-pages right (clean-pager-1)"
has asked '^imagedask: a mixed image of its own: not composed$' "a mixed image was composed of a swap object (clean-pager-1)"
has asked '^imagedask: Prepare with a paged program file of its own: refused: the program.s file is paged by a program, not a file service \([0-9]+ us\)$' "imaged did not refuse, at once, a Prepare whose program file the asker pages (clean-pager-1)"
has asked '^imagedask: Load with a paged image of its own: refused: an image imaged did not make, or one another program pages \([0-9]+ us\)$' "imaged did not refuse, at once, a Load with a paged image the asker pages (k261-rest-1)"
grep -aq '^\[imaged\] refused /paged: the program.s file is paged by a program' "$WORK/log" || fail "imaged did not say why it refused imagedask's paged program file"
has asked '^imagedask: 20 more Prepares with a paged program file of its own: all refused$' "imaged did not refuse every one of imagedask's repeated Prepares with a paged program file (clean-pager-1)"
SAID=$(grep -ac '^\[imaged\] refused /paged: ' "$WORK/log")
[ "$SAID" -le 2 ] || fail "imaged said $SAID of 21 refusals sent within a second or so; at most one a second (clean-pager-1's review)"
has asked '^imagedask: Prepare with an unsealed program file of its own: refused: the program.s file is not sealed: it could change while imaged reads it \([0-9]+ us\)$' "imaged did not refuse a Prepare whose program file is not sealed (clean-pager-1's review)"
has asked '^imagedask: Load with an unsealed image of its own: refused: an image that is not sealed: it could change while imaged reads it \([0-9]+ us\)$' "imaged did not refuse a Load whose image is not sealed (loader-safe-1)"
has asked '"imagedask" exited with code 0' "imagedask did not exit with code 0"
# Through posix_spawn: chello as always, without imaged.
[ "$(part spawned | grep -ac '^Hello from C')" -eq 3 ] || fail "chello, chello-interp and dchello did not all say hello"
has spawned '^static 0$' "chello did not exit with 0"
has spawned '^\[imaged\] prepared /chello-interp: ' "imaged did not prepare chello-interp for posix_spawn"
has spawned '^interp 0$' "chello-interp, started from its image, did not exit with 0"
has spawned '\[imaged\] linked /dynhello with libdyn.so ahead of time' "imaged did not link dynhello with libdyn.so"
has spawned 'dynhello: 42 from libdyn.so' "dynhello, linked with libdyn.so, did not say 42"
has spawned '^dyn 0$' "dynhello did not exit with 0"
has spawned '\[imaged\] linked /dchello with libc.so ahead of time' "imaged did not link dchello with libc.so"
has spawned '^dchello 0$' "dchello, linked with libc.so, did not exit with 0"
# libc.so against libc.a: the same summary and the same failures, if any
# (the disk is the same for both), and atexit's handlers run by both.
STATIC=$(part clib | grep -a '^library: [0-9]')
DYNAMIC=$(part dclib | grep -a '^library: [0-9]')
[ -n "$STATIC" ] || fail "clib (libc.a) did not finish its checks"
# Each must also have passed all its checks, not only agree (TheJat-WSL,
# mail 290): an early ppoll-1 failed one check in both libcs alike, and
# the test passed. full-1219's aarch64-imaged failure was caught only
# because the two differed.
echo "$STATIC" | grep -qE '^library: [0-9]+ checks, all passed$' || fail "clib (libc.a) said \"$STATIC\", not all its checks passed"
echo "$DYNAMIC" | grep -qE '^library: [0-9]+ checks, all passed$' || fail "dclib (libc.so) said \"$DYNAMIC\", not all its checks passed"
[ "$DYNAMIC" = "$STATIC" ] || fail "dclib (libc.so) said \"$DYNAMIC\", clib (libc.a) \"$STATIC\""
[ "$(part dclib | grep -a '^clib: FAILED' | sort)" = "$(part clib | grep -a '^clib: FAILED' | sort)" ] ||
    fail "dclib (libc.so) and clib (libc.a) failed different checks"
has dclib 'atexit ran its handlers, newest first' "dclib's atexit handlers did not run"
has dclib '\[imaged\] linked /dclib with libc.so ahead of time' "imaged did not link dclib with libc.so"
# shlib-3: thread-locals of the program and of libtls.so in one block.
has dyntls '\[imaged\] linked /dyntls with libtls.so, libc.so ahead of time' "imaged did not link dyntls with libtls.so and libc.so"
has dyntls '^dyntls: thread-locals right' "dyntls's thread-locals were wrong: $(part dyntls | grep -a '^dyntls:' | head -1)"
# shlib-4: libtls.so's constructor ran before dyntls's (dyntls checks it,
# above), and its destructor after main returned.
has dyntls 'libtls: its destructor ran' "libtls.so's destructor did not run (shlib-4)"
# shlib-8: a library loaded later, linked by imaged against the running
# process's images, mapped by the kernel; what is refused, refused.
has dlopen '\[imaged\] linked liblate.so for a running process, against its 1 images, with \[liblatedep.so\]' "imaged did not link liblate.so (with liblatedep.so) for dlopentest"
# shlib-9: liblatetls.so's thread-locals in the reserve, in three threads.
has dlopen '\[imaged\] linked liblatetls.so for a running process' "imaged did not link liblatetls.so (thread-locals, in the reserve)"
has dlopen '^dlopentest: liblatetls.so.s thread-locals right in 3 threads' "liblatetls.so's thread-locals were wrong: $(part dlopen | grep -a 'FAILED' | head -3)"
# k261-macros-1: liblatetlsuse.so uses the program's and liblatetls.so's
# thread-locals (images loaded before it), in three threads.
has dlopen '\[imaged\] linked liblatetlsuse.so for a running process' "imaged did not link liblatetlsuse.so (thread-locals of earlier images): $(part dlopen | grep -a 'liblatetlsuse' | head -2)"
has dlopen '^dlopentest: liblatetlsuse.so reaches the program.s and liblatetls.so.s thread-locals in 3 threads' "liblatetlsuse.so's thread-locals of earlier images were wrong: $(part dlopen | grep -a 'FAILED' | head -3)"
has dlopen '^dlopentest: loaded later right' "dlopentest failed: $(part dlopen | grep -a '^dlopentest: FAILED' | head -3)"
has dlopen 'liblate: its destructor ran' "liblate.so's destructor did not run at exit"
[ "$(part dlopen | grep -ac 'linked liblate.so for a running process')" -eq 1 ] || fail "liblate.so was linked more than once"
has maplate '^maplate: a sealed copy it made itself: refused \(AccessDenied\)' "PROCESS_MAP_IMAGE did not refuse a sealed image the process made itself"
has maplate '^maplate: every try refused' "maplate: $(part maplate | grep -a 'MAPPED\|FAILED' | head -3)"
# k261-macros-2: build-code. Without it, EPERM. (A holder passing it to
# nothing - k261-cargo-2 - is checked in the carrier's runs: the signed
# /bin/rustc's child.)
has code '^codecheck: deny: .*build-code' "codecheck without build-code was not told why"
has code '^codecheck: without build-code an unsigned library is refused$' "an unsigned library was not refused without build-code: $(part code | grep -a '^code' | head -3)"
# And codecheck typed by name: the shell starts a dynamic program from
# imaged's image too (k261-macros-2), as posix_spawn does - unsigned, it
# has no names, so no build-code.
has code '^\[init\] started codecheck for the shell' "the shell did not start codecheck, a dynamic program, by name: $(part code | grep -a 'codecheck' | tail -3)"
[ "$(part code | grep -ac '^codecheck: [0-9]* checks, all passed$')" -eq 2 ] || fail "codecheck did not pass its two runs: $(part code | grep -a 'WRONG\|codeload' | head -3)"
part code | grep -aq 'linked the unsigned file' && fail "an unsigned library was linked without build-code: $(part code | grep -a 'unsigned file' | head -3)"
# k261-cargo-1: a carried name. The carrier cannot use it; what it
# starts gets build-code only as the signed /bin/rustc - once, the first
# run: the second /bin/rustc is no longer as /bin/signed says. That rustc
# loads an unsigned library, its needs from /system/lib; a signed
# library's name refused; and what it starts - a linker's place, and
# /bin/rustc itself - gets no build-code (k261-cargo-2). Since the second
# review init decides, on the object it starts, and its log says why.
has carry '\[registry\] shell gave cargo: .* carried\.build-code( |$)' "the shell did not give /bin/cargo its carried name as itself: $(part carry | grep -a 'shell gave cargo' | head -2)"
# rustc's names: the carrier's but the withheld ones - never build-code,
# nor the carried name (init hands build-code as a startup handle).
part carry | grep -a 'cargo gave rustc:' | grep -q . || fail "the carrier did not give /bin/rustc a namespace of its own: $(part carry | grep -a 'gave' | head -4)"
part carry | grep -a 'cargo gave rustc:' | grep -aq 'build-code' && fail "the carrier handed /bin/rustc a build-code name: $(part carry | grep -a 'cargo gave rustc' | head -2)"
[ "$(part carry | grep -ac '^\[init\] build-code handed to rustc: asked on carried.build-code.s channel, /bin/rustc as /bin/signed lists it, linked against shared libraries$')" -eq 1 ] ||
    fail "init did not hand build-code once, to the signed /bin/rustc the carrier started: $(part carry | grep -a 'init\] build-code' | head -4)"
# rustc's own /bin/rustc child: rustc holds no carried.build-code, so
# libc asks nothing (and init ignores CARRY_CODE on its own channel):
# no line for it at all (the third review).
[ "$(part carry | grep -ac '^\[init\] build-code')" -eq 2 ] || fail "init decided build-code for other than the carrier's two /bin/rustc starts: $(part carry | grep -a 'init\] build-code' | head -4)"
has carry '^\[init\] build-code not handed to rustc: the program is not /bin/rustc as /bin/signed lists it' "init did not refuse build-code to the changed /bin/rustc: $(part carry | grep -a 'init\] build-code' | head -4)"
has carry '\[imaged\] linked the unsigned file libunsigned.so for a running process, against its 1 images, with \[liblatedep.so\]' "imaged did not link the unsigned libunsigned.so (with liblatedep.so) for codecheck: $(part carry | grep -a 'imaged\|code' | head -3)"
has carry '^codecheck: an unsigned library loaded with build-code: 42 from it$' "codecheck did not load the unsigned library with build-code: $(part carry | grep -a '^code' | head -3)"
has carry 'refused loading the unsigned liblate.so later: an unsigned library may not take the name of a library in /system/lib' "imaged did not refuse an unsigned file named as a signed library"
has carry '^codecheck: a program it starts is given no build-code$' "the signed /bin/rustc's children were given build-code: $(part carry | grep -a 'WRONG\|^code' | head -4)"
has carry '^codecarry: carried, not used: .*build-code' "the carrier's own dlopen was not refused for want of build-code: $(part carry | grep -a '^code' | head -3)"
# Its starter cannot debug it (the third review): init answered that
# start with a process handle with KILL alone - codecarry found no handle
# to copy with DEBUG while it ran, and one while /codecheck ran.
has carry '^codecarry: build-code handed to the signed /bin/rustc alone, its starter unable to debug it$' "build-code was not handed to the signed /bin/rustc alone, or its starter could debug it: $(part carry | grep -a 'WRONG\|^code' | head -4)"
has carry '^codecarry: an unsigned /bin/rustc is given nothing carried$' "an unsigned /bin/rustc was given build-code: $(part carry | grep -a 'WRONG\|^code' | head -4)"
[ "$(part carry | grep -ac '^codecarry: all passed$')" -eq 2 ] || fail "codecarry did not pass its two runs: $(part carry | grep -a 'WRONG' | head -3)"
[ "$(part carry | grep -ac '^codecheck: without build-code an unsigned library is refused$')" -eq 5 ] || fail "codecheck was not refused five times in the carrier's runs (two by the carrier, two by rustc's children, one as the unsigned /bin/rustc)"
[ "$(part carry | grep -ac 'linked the unsigned file libunsigned.so')" -eq 1 ] || fail "the carrier's runs linked the unsigned library other than once: $(part carry | grep -a 'unsigned file' | head -3)"
# Typed by name, codecheck - no manifest - asks nothing of init.
grep -a '^\[init\] build-code' "$WORK/log" | grep -av 'to rustc: ' && fail "init was asked for build-code for a program other than rustc"
# A linked program's child, through imaged's image made the spawner's
# own (libc's `mine`): the spawner's nice and limit, not imaged's.
has nice '^dynnice: child at nice 7 under 64 MiB$' "a linked program's child did not run at its spawner's nice 7 under its 64 MiB: $(part nice | grep -a '^dynnice' | head -2)"
has nice '^dynnice: started a child at nice 7 under 64 MiB$' "dynnice did not finish: $(part nice | grep -a 'dynnice' | head -3)"
# spawn-5: both images composed of libc.so's own pages - the same
# frames, from imaged's one sealed copy of it - and a few of their own.
has spawned "\[imaged\] linked /dchello with libc.so ahead of time: .*, [1-9][0-9]* of [0-9]+ pages the libraries' own, [0-9]+ its own" "dchello's image does not share libc.so's pages (spawn-5)"
has dclib "\[imaged\] linked /dclib with libc.so ahead of time: .*, [1-9][0-9]* of [0-9]+ pages the libraries' own, [0-9]+ its own" "dclib's image does not share libc.so's pages (spawn-5)"
echo "imaged-test: libc.a and libc.so: $STATIC"
has spawned '^posix_spawn: imaged refused /dynmissing: its library libmissing.so is not in /system/lib' "posix_spawn did not say imaged refused dynmissing"
part spawned | grep -aq '^missing 0$' && fail "dynmissing ran, though imaged refused it"
has spawned '^missing [1-9][0-9]*$' "sh did not say dynmissing failed"
# Kept (cache.rs): made once, when first started, then taken.
has spawned '\[imaged\] linked /dchello with libc.so ahead of time: .*, kept$' "imaged did not keep dchello's image"
[ "$(part timed | grep -ac '\[imaged\] /dchello from its kept image')" -eq 2 ] || fail "imaged did not start dchello from its kept image twice"
part timed | grep -aq '\[imaged\] linked /dchello' && fail "imaged linked dchello again, though its image was kept"
# The timings are for the journal: printed, not judged.
part timed | grep -a 'spawn times:\|\[imaged\]' | sed 's/^/imaged-test: /'
part spawned | grep -aq '\[imaged\] prepared /chello$' && fail "posix_spawn asked imaged about a static program"
grep -aE '"(imaged|imagedask|sh|chello[a-z-]*|dchello|clib|dclib|dynhello|dlopentest|maplate|dynnice|codeload|codecheck|codecarry|cargo|rustc)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
grep -a '\] sh is not signed' "$WORK/log" && fail "sh, in /bin and signed, was refused its manifest (K106)"

echo "imaged on TheTaaJ ($ARCH): not dynamic, a sealed image, and refused, asked directly; through posix_spawn a static program started as always, one naming an interpreter it does not need from its image, programs linked ahead of time with their libraries from /system/lib - libc.so's giving libc.a's answers - and one needing a library nobody has refused"
