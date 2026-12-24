#!/bin/sh
# clang-test.sh - Clang and lld on TheTaaJ: clang and ld.lld,
# cross-compiled from ports/llvm by tools/build-llvm.py, build TheTaaJ's
# C programs there. clang writes byte for byte what the host's clang of
# the same release (23.1.5) writes from the same files with the same
# options, and ld.lld links them into the very programs TheTaaJ's own
# build makes on the host - and one of them runs.
#
#   usage: clang-test.sh ARCH IMAGE DISK LOG BIN_DIR C_BIN
#
#   ARCH     x86_64 or aarch64
#   IMAGE    the ISO (x86_64) or the kernel image (aarch64)
#   DISK     the disk to make and boot with
#   BIN_DIR  where the LLVM tools for ARCH were built (BIN_DIR/../lib
#            holds the headers clang brings with it)
#   C_BIN    where the build put this machine's C library (libc.a) and
#            its C programs, linked on the host: what TheTaaJ's must be
#
# LLVM_TBLGEN in the environment names the host's LLVM directory, as for
# llvm-test.sh: the host's clang is taken from beside it, and must be
# 23.1.5 too.
#
# Dynamic programs (K216 step 6, shlib-12), from the environment too:
#   LIBC_PKG   the base libc package (make libc-package64 or
#              libc-package-aarch64), in the disk's package store - so
#              /system/lib has libc.so, libc_nonshared.a, library_note.o
#   SIGNING    the build's key (its .seed signs /bin/signed, its .pub is
#              trusted in /packages/trusted, and signed LIBC_PKG)
#   SH, PKGTOOL  sh, in /bin and signed, to start the dynamic program as
#              posix_spawn does (imaged links it), and the tool signing it
# clang -### shows the link clang's driver would run - static by default
# (-Bstatic -lc from /lib), -pie (libc_nonshared.a and libc.so from
# /system/lib, -z now) and -shared (library_note.o) - and clang links
# chello -pie, imaged links it with libc.so when sh starts it, and it is
# what the host's ld.lld makes of the same object with the same files.
#
# clang with no flags at all (K216, libc-dev-1), from the environment:
#   LIBC_DEV_PKG  the libc-dev package (make libc-dev-package64 or
#              libc-dev-package-aarch64), in use beside LIBC_PKG: the C
#              library's headers at /system/include, libc.a and user.ld
#              at /system/lib
# On TheTaaJ's own triple ($ARCH-unknown-taaj, clang's default) the
# driver compiles -fPIE with the stack protector and stack-clash
# protection, finds the headers in /system/include, and links a static
# PIE with -T /system/lib/user.ld and libc.a from /system/lib - what
# TheTaaJ's build gives its C programs. -### shows those jobs; chello is
# compiled and linked with no flags (bin/plain) and run, and is a static
# PIE (read on the host); -H shows a header read from /system/include;
# the defaults turned off (-fno-pie, -fno-stack-protector,
# -fno-stack-clash-protection, -nostdlibinc) are off; -static, -pie and
# -shared on the default triple give their own links.
#
# The disk is laid out as TheTaaJ's clang expects to find it:
#
#   /bin/clang                 the program, in /bin and signed
#                              (clang-manifest-1), as on a run disk
#   /lib/clang/23/include      its headers (stddef.h, stdarg.h, the
#                              intrinsics), found from /bin/clang's own
#                              file (/bin/../lib/clang/23): TheTaaJ tells
#                              a program which it is
#   /include                   the C library's headers
#   /libc/programs/*.c         TheTaaJ's eleven C programs, under the
#                              names the build compiles them by: assert
#                              writes the file's name into the program
#   /cflags, /oflags           the options for this machine and the
#                              other, in response files (clang @cflags):
#                              they would not fit on a line the shell
#                              takes, 256 bytes
#   /sources                   the eleven names, another response file
#   /bad.c                     a mistake
#   /bin/ld.lld                lld, named for the linker it is to be (as
#                              on the host, it decides by its name); in
#                              /bin beside clang, which looks for its
#                              linker there, and signed
#   /bin/llvm-ar               the archiver, signed
#   /lib/libc.a, /user.ld      the C library and the linker script
#   /ldflags                   the options TheTaaJ's build links its C
#                              programs with (the Makefile's TAAJ_LDFLAGS
#                              or TAAJ_A64_LDFLAGS)
#   /lflags                    the same, as clang takes them when it
#                              links (clang @cflags @lflags x.c -o x)
#   /bin                       where the programs go
#   /tmp                       where clang puts the object it compiles
#                              on the way to a program
#
# The steps:
#
#   clang --version                     "TheTaaJ clang version 23.1.5"
#   clang -print-resource-dir           "/lib/clang/23"
#   clang @cflags -c @sources                     all eleven programs, with the
#                                       options TheTaaJ's own build gives
#                                       them (the Makefile's TAAJ_CFLAGS
#                                       for this machine), in one run of
#                                       clang: eleven objects
#   clang @oflags -c libc/programs/cwords.c       and for the other machine
#   clang @cflags -S libc/programs/cwords.c       assembly language
#   clang @cflags -E -P libc/programs/cstdio.c    the C after the preprocessor:
#                                       every header, as it was read
#   clang -c bad.c                      a mistake: where, what, exit 1
#   clang -c nothere.c                  no such file: "clang: error: ...",
#                                       signed with the name it was
#                                       started by (argv[0])
#   ld.lld --version                    "TheTaaJ LLD 23.1.5"
#   ld.lld @ldflags NAME.o lib/libc.a -o bin/NAME
#                                       each of the eleven, linked
#   bin/chello one two                  one of them, run
#   ld.lld cwords.o -o bin/x            without the C library: undefined
#                                       symbols, "ld.lld: error: ...", exit 1
#                                       (not with @ldflags: --gc-sections
#                                       with no _start leaves nothing to
#                                       miss, and only warns)
#   clang @cflags @lflags libc/programs/chello.c lib/libc.a -o bin/chello2
#                                       compiled and linked in one: clang
#                                       starts ld.lld (posix_spawn), as it
#                                       does on the host, and the program
#                                       is the build's chello
#   bin/chello2 one two                 run
#   clang @cflags -nostdlib libc/programs/cwords.c -o bin/y
#                                       without the C library: ld.lld's
#                                       errors, then clang's "ld.lld
#                                       command failed", exit 1
#   with files clang ... -o bin/z       given the files but not the right
#                                       to start programs: clang cannot
#                                       start ld.lld (EPERM)
#
# By name (clang-manifest-1): clang, ld.lld and llvm-ar in /bin, signed
# by the build's key in /bin/signed, get their manifests' names
# (user/manifests/clang.manifest: files, tmp, dev, packages, init;
# ld.lld's and llvm-ar's the same without init) with no `with`:
#
#   clang libc/programs/chello.c -o bin/byname
#                                       compiled and linked with no flags,
#                                       ld.lld started by clang: the same
#                                       bytes as bin/plain, made `with
#                                       programs`; and run
#   ld.lld @ldflags chello.o lib/libc.a -o bin/lldname
#                                       the build's chello, byte for byte
#   llvm-ar rcs lib/libwords.a cwords.o, llvm-ar t lib/libwords.a
#                                       an archive made and listed
#   echo done
#
# The programs are compared with the build's own: its linker script
# leaves .comment out, so a program says nothing of who linked it.
#
# -fno-ident: an object says in .comment which compiler wrote it -
# "TheTaaJ clang version 23.1.5" or "clang version 23.1.5 (the host's,
# tools/build-host-llvm.sh)" - and -fno-ident leaves that out, so that what is compared
# is what was compiled.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
BIN_DIR=$5
C_BIN=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
TBLGEN=${LLVM_TBLGEN:-llvm-tblgen}
HOST_BIN=$(dirname "$(command -v "$TBLGEN")")
RESOURCE=$BIN_DIR/../lib/clang/23/include
WORK=$LOG.work
PROGRAMS="chello cmem cprint cfile cstdio cwords cask cprimes cnet cfloat clib"
LIBC_PKG=${LIBC_PKG:?the libc package (make libc-package64 or libc-package-aarch64)}
SIGNING=${SIGNING:?the signing key of the build, without .seed or .pub}
SH=${SH:?the sh program, built for $ARCH}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
LIBC_VERSION=$(basename "$LIBC_PKG" .pkg)
LIBC_VERSION=${LIBC_VERSION#libc-}
LIBC_DEV_PKG=${LIBC_DEV_PKG:?the libc-dev package (make libc-dev-package64 or libc-dev-package-aarch64)}
LIBC_DEV_VERSION=$(basename "$LIBC_DEV_PKG" .pkg)
LIBC_DEV_VERSION=${LIBC_DEV_VERSION#libc-dev-}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "${PLAIN:-$LOG}" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# The options TheTaaJ's build compiles its C programs with (the
# Makefile's TAAJ_CFLAGS and TAAJ_A64_CFLAGS), the include directory
# where it is on TheTaaJ's disk, or on the host's.
flags() { # flags MACHINE INCLUDE
    case $1 in
        x86_64) echo "--target=x86_64-unknown-none-elf -std=c11 -O2 -Wall -Wextra -Werror -ffreestanding" \
                     "-fstack-protector-strong -Xclang -fstack-clash-protection -fPIE -mno-red-zone -nostdlibinc -isystem $2 -fno-ident" ;;
        aarch64) echo "--target=aarch64-unknown-none-elf -std=c11 -O2 -Wall -Wextra -Werror -ffreestanding" \
                      "-fstack-protector-strong -Xclang -fstack-clash-protection -fPIE -nostdlibinc -isystem $2 -fno-ident" ;;
    esac
}
OTHER=aarch64
[ "$ARCH" = aarch64 ] && OTHER=x86_64

rm -rf "$WORK" "$DISK"
mkdir -p "$WORK/libc/programs"
"$HOST_BIN/clang" --version 2>/dev/null | grep -q 'version 23\.1\.5' \
    || fail "the host's clang (in $HOST_BIN) is not 23.1.5, so its output is not what TheTaaJ's must match"
[ -d "$RESOURCE" ] || fail "no headers for clang in $RESOURCE (tools/build-llvm.py puts them there)"

# 57344 blocks, 224 MiB: clang alone is 89 MB (the PC's) or 72 MB
# (AArch64's), ld.lld 53, llvm-ar 13 (192 MiB before llvm-ar came).
"$TFSTOOL" mkfs "$DISK" 57344 > /dev/null || fail "cannot make the disk"
put_tree() { # put_tree FROM TO: every file under FROM, at TO on the disk
    for directory in $(cd "$1" && find . -type d | sort); do
        directory=${directory#./}
        [ "$directory" = . ] || "$TFSTOOL" mkdir "$DISK" "$2/$directory" > /dev/null 2>&1
    done
    for file in $(cd "$1" && find . -type f | sort); do
        file=${file#./}
        # TaajFS names are at most 64 bytes (27 before version 5, when
        # CUDA's, HIP's, Hexagon's and one AVX-512 header were left
        # out). None of clang's is longer now; one that was would be
        # left out and named at the end.
        if [ "$(basename "$file" | wc -c)" -gt 65 ]; then
            echo "$file" >> "$WORK/left-out"
            continue
        fi
        "$TFSTOOL" put "$DISK" "$2/$file" "$1/$file" > /dev/null || fail "cannot put $2/$file on the disk"
    done
}
for directory in lib lib/clang lib/clang/23 lib/clang/23/include include libc libc/programs bin tmp; do
    "$TFSTOOL" mkdir "$DISK" $directory > /dev/null || fail "cannot make $directory on the disk"
done
# The tools in /bin (clang-manifest-1): signed below with sh, so that
# each runs by name with its manifest's names.
"$TFSTOOL" put "$DISK" bin/clang "$BIN_DIR/clang" > /dev/null || fail "cannot put clang on the disk"
"$TFSTOOL" put "$DISK" bin/ld.lld "$BIN_DIR/lld" > /dev/null || fail "cannot put ld.lld on the disk"
"$TFSTOOL" put "$DISK" bin/llvm-ar "$BIN_DIR/llvm-ar" > /dev/null || fail "cannot put llvm-ar on the disk"
put_tree "$RESOURCE" lib/clang/23/include
put_tree "$ROOT/libc/include" include
sources=""
for program in $PROGRAMS; do
    cp "$ROOT/libc/programs/$program.c" "$WORK/libc/programs/"
    "$TFSTOOL" put "$DISK" libc/programs/$program.c "$WORK/libc/programs/$program.c" > /dev/null \
        || fail "cannot put $program.c on the disk"
    sources="$sources libc/programs/$program.c"
done
flags "$ARCH" /include > "$WORK/cflags"
flags "$OTHER" /include > "$WORK/oflags"
"$TFSTOOL" put "$DISK" cflags "$WORK/cflags" > /dev/null || fail "cannot put cflags on the disk"
"$TFSTOOL" put "$DISK" oflags "$WORK/oflags" > /dev/null || fail "cannot put oflags on the disk"
echo "$sources" > "$WORK/sources"
"$TFSTOOL" put "$DISK" sources "$WORK/sources" > /dev/null || fail "cannot put sources on the disk"
# The build's linker options (TAAJ_LDFLAGS with TAAJ_PIE_LDFLAGS - the
# programs are static-PIE since aslr-c-1 - and for AArch64 the 4 KiB
# pages of TAAJ_A64_LDFLAGS), and what they name. (Still -fno-pic and a
# fixed address here, bin/chello2 was not the build's chello: clang64-test
# of the full test of 2026-12-16.)
echo "-static -nostdlib --gc-sections -s -T user.ld -pie --no-dynamic-linker -z text" > "$WORK/ldflags"
[ "$ARCH" = aarch64 ] && echo "-z max-page-size=4096 --defsym=TAAJ_SEGMENT_SPACING=0x10000" >> "$WORK/ldflags"
"$TFSTOOL" put "$DISK" ldflags "$WORK/ldflags" > /dev/null || fail "cannot put ldflags on the disk"
echo "-static -nostdlib -Wl,--gc-sections -s -T user.ld -Wl,-pie -Wl,--no-dynamic-linker -Wl,-z,text" > "$WORK/lflags"
[ "$ARCH" = aarch64 ] && echo "-Wl,-z,max-page-size=4096 -Wl,--defsym=TAAJ_SEGMENT_SPACING=0x10000" >> "$WORK/lflags"
"$TFSTOOL" put "$DISK" lflags "$WORK/lflags" > /dev/null || fail "cannot put lflags on the disk"
"$TFSTOOL" put "$DISK" user.ld "$ROOT/user/user.ld" > /dev/null || fail "cannot put user.ld on the disk"
"$TFSTOOL" put "$DISK" lib/libc.a "$C_BIN/libc.a" > /dev/null || fail "cannot put libc.a on the disk"
# A dynamic program's link (shlib-12): -pie, and the C library from
# /system/lib, as clang's driver adds it - no -nostdlib, no libc.a.
echo "-pie -Wl,--gc-sections -s -T user.ld" > "$WORK/dflags"
[ "$ARCH" = aarch64 ] && echo "-Wl,-z,max-page-size=4096 -Wl,--defsym=TAAJ_SEGMENT_SPACING=0x10000" >> "$WORK/dflags"
"$TFSTOOL" put "$DISK" dflags "$WORK/dflags" > /dev/null || fail "cannot put dflags on the disk"
# The base libc package in the store, trusted by the build's key; sh in
# /bin, signed by it, so that it may start programs (K106).
for directory in packages packages/trusted; do
    "$TFSTOOL" mkdir "$DISK" $directory > /dev/null || fail "cannot make $directory on the disk"
done
"$TFSTOOL" put "$DISK" packages/trusted/build.pub "$SIGNING.pub" > /dev/null || fail "cannot put the build's key on the disk"
"$TFSTOOL" put "$DISK" "packages/libc-$LIBC_VERSION.pkg" "$LIBC_PKG" > /dev/null || fail "cannot put the libc package on the disk"
"$TFSTOOL" put "$DISK" "packages/libc-dev-$LIBC_DEV_VERSION.pkg" "$LIBC_DEV_PKG" > /dev/null || fail "cannot put the libc-dev package on the disk"
printf 'libc %s\nlibc-dev %s\n' "$LIBC_VERSION" "$LIBC_DEV_VERSION" > "$WORK/active"
"$TFSTOOL" put "$DISK" packages/active "$WORK/active" > /dev/null || fail "cannot put packages/active on the disk"
"$TFSTOOL" put "$DISK" bin/sh "$SH" > /dev/null || fail "cannot put sh on the disk"
# sign-bin takes each program's own file name: links under the names
# they have on the disk (lld is ld.lld there).
# BIN_DIR is the Makefile's, relative to the tree: a link holds its
# target as written and is read from its own directory, so the links name
# it from the root (m4-all-1's first test64: "build/clang64.log.work/as/
# clang: No such file or directory").
BIN_ABS=$(cd "$BIN_DIR" && pwd) || fail "no $BIN_DIR"
mkdir -p "$WORK/as" && ln -sf "$BIN_ABS/clang" "$WORK/as/clang" && ln -sf "$BIN_ABS/lld" "$WORK/as/ld.lld" \
    && ln -sf "$BIN_ABS/llvm-ar" "$WORK/as/llvm-ar" || fail "cannot name the tools to sign"
"$PKGTOOL" sign-bin "$WORK/signed" --key "$SIGNING.seed" "$SH" "$WORK/as/clang" "$WORK/as/ld.lld" "$WORK/as/llvm-ar" > /dev/null \
    || fail "cannot sign sh, clang, ld.lld and llvm-ar"
"$TFSTOOL" put "$DISK" bin/signed "$WORK/signed" > /dev/null || fail "cannot put bin/signed on the disk"
printf 'int f(void) {\n    return x;\n}\n' > "$WORK/bad.c"
"$TFSTOOL" put "$DISK" bad.c "$WORK/bad.c" > /dev/null || fail "cannot put bad.c on the disk"

# What the host's clang writes, from the same names in $WORK: an object
# holds the name of the file it was compiled from.
(
    cd "$WORK" || exit 1
    "$HOST_BIN/clang" $(flags "$ARCH" "$ROOT/libc/include") -c $sources || exit 1
    "$HOST_BIN/clang" $(flags "$OTHER" "$ROOT/libc/include") -c libc/programs/cwords.c -o other.o || exit 1
    "$HOST_BIN/clang" $(flags "$ARCH" "$ROOT/libc/include") -S libc/programs/cwords.c -o cwords.s || exit 1
    "$HOST_BIN/clang" $(flags "$ARCH" "$ROOT/libc/include") -E -P libc/programs/cstdio.c -o cstdio.i || exit 1
) || fail "the host's clang failed on TheTaaJ's C programs"

steps="$(keys 'with readonly clang --version') ret ~~"
steps="$steps $(keys 'with readonly clang -print-resource-dir') ret ~~"
steps="$steps $(keys "time with files clang @cflags -c @sources") ret ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys "time with files clang @oflags -c libc/programs/cwords.c -o other.o") ret ~~ ~~"
steps="$steps $(keys "with files clang @cflags -S libc/programs/cwords.c -o cwords.s") ret ~~ ~~"
steps="$steps $(keys "with files clang @cflags -E -P libc/programs/cstdio.c -o cstdio.i") ret ~~"
steps="$steps $(keys 'with files clang -c bad.c') ret ~~"
steps="$steps $(keys 'with files clang -c nothere.c') ret ~~"
steps="$steps $(keys 'with readonly ld.lld --version') ret ~~"
# Up to six minutes each: on AArch64 one link has taken 59 to 141 s
# alone (on the PC 7.5 s, nearly all of it loading ld.lld). Each wait
# ends as soon as the link does.
for program in $PROGRAMS; do
    steps="$steps $(keys "with files ld.lld @ldflags $program.o lib/libc.a -o bin/$program") ret ~~ ~~ ~~ ~~"
done
steps="$steps $(keys 'bin/chello one two') ret ~~"
steps="$steps $(keys 'with files ld.lld cwords.o -o bin/x') ret ~~ ~~ ~~ ~~"
steps="$steps $(keys 'with programs clang @cflags @lflags libc/programs/chello.c lib/libc.a -o bin/chello2') ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'bin/chello2 one two') ret ~~"
steps="$steps $(keys 'with programs clang @cflags -nostdlib libc/programs/cwords.c -o bin/y') ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys 'with files clang @cflags @lflags libc/programs/cwords.c lib/libc.a -o bin/z') ret ~~ ~~"
# The link alone, with @cflags for the target: its compile options are
# unused, and @cflags' -Werror makes that an error (-fno-ident; the
# first boot of these steps, m4-all-1's test64) - said not to matter.
steps="$steps $(keys 'with readonly clang @cflags -Wno-unused-command-line-argument -### chello.o -o bin/q') ret ~~"
steps="$steps $(keys 'with readonly clang @cflags -Wno-unused-command-line-argument -### -pie chello.o -o bin/q') ret ~~"
steps="$steps $(keys 'with readonly clang @cflags -Wno-unused-command-line-argument -### -shared chello.o -o libq.so') ret ~~"
steps="$steps $(keys 'with programs clang @cflags @dflags libc/programs/chello.c -o bin/dchello') ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys "with programs sh -c 'bin/dchello one two; echo dchello \$?'") ret ~~ ~~"
# libc-dev-1: clang with no flags, on TheTaaJ's own triple.
# With files, not readonly: even with -### clang makes the temporary
# object's name in /tmp, and read-only it said "unable to make
# temporary file" (m4-all-1's test64). -### runs nothing either way.
steps="$steps $(keys 'with files clang -### libc/programs/chello.c -o bin/q') ret ~~"
steps="$steps $(keys 'with readonly clang -### -fno-pie -fno-stack-protector -fno-stack-clash-protection -nostdlibinc -c libc/programs/chello.c -o nopie.o') ret ~~"
steps="$steps $(keys 'with readonly clang -### -static chello.o -o bin/s') ret ~~"
steps="$steps $(keys 'with readonly clang -### -pie chello.o -o bin/d') ret ~~"
steps="$steps $(keys 'with readonly clang -### -shared chello.o -o libd.so') ret ~~"
steps="$steps $(keys 'with programs clang libc/programs/chello.c -o bin/plain') ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys "with programs sh -c 'bin/plain one two; echo plain \$?'") ret ~~ ~~"
steps="$steps $(keys 'with files clang -H -c libc/programs/cwords.c -o hcwords.o') ret ~~ ~~"
# clang-manifest-1: the toolchain by name, with its manifests' names.
steps="$steps $(keys 'clang libc/programs/chello.c -o bin/byname') ret ~~ ~~ ~~ ~~ ~~"
steps="$steps $(keys "with programs sh -c 'bin/byname one two; echo byname \$?'") ret ~~ ~~"
steps="$steps $(keys 'ld.lld @ldflags chello.o lib/libc.a -o bin/lldname') ret ~~ ~~"
steps="$steps $(keys 'llvm-ar rcs lib/libwords.a cwords.o') ret ~~"
steps="$steps $(keys 'llvm-ar t lib/libwords.a') ret ~~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to compile and link TheTaaJ's C programs with clang and lld there (log: $LOG)..."
# Three slots for two CPUs: the third is for QEMU's disk thread, which
# reading these big programs keeps busy (qemu-boot.sh, SLOTS).
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=2 SLOTS=3 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

# clang 23 colours what it says on a terminal (TheTaaJ's is one), as
# on any system: the checks read the log without the colours' escapes.
PLAIN=$LOG.plain
sed 's/\x1b\[[0-9;]*m//g' "$LOG" > "$PLAIN" || fail "cannot read the log"

said '\[shell\] line: "with readonly clang --version"' "the keys did not reach the shell"
said '^TheTaaJ clang version 23\.1\.5' "clang did not say its version"
said "^Target: $ARCH-unknown-taaj" "clang did not say it is for TheTaaJ on $ARCH"
# Found from the file it was started from: /bin/clang, so /lib/clang/23.
said '^/lib/clang/23[[:space:]]*$' "clang did not find its headers from its own file (-print-resource-dir)"
# Seven, shlib-12's four (three -### and the dynamic link),
# libc-dev-1's seven (five -###, plain, -H) and clang-manifest-1's one
# (by name).
[ "$(grep -ac '"clang" exited with code 0' "$PLAIN")" -eq 19 ] \
    || fail "clang did not finish all nineteen of its jobs with exit code 0"
said "^bad\.c:2:12: error: use of undeclared identifier 'x'" "clang did not say what is wrong in bad.c, and where"
# argv[0] is the name clang was started by, as on the host: "clang:".
said "^clang: error: no such file or directory: 'nothere\.c'" "clang did not sign its complaint about nothere.c with its name"
[ "$(grep -ac '"clang" exited with code 1' "$PLAIN")" -eq 4 ] \
    || fail "clang did not fail on bad.c, on nothere.c, linking without the C library and without the right to start ld.lld"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
said '^TheTaaJ LLD 23\.1\.5 \(compatible with GNU linkers\)' "ld.lld did not say its version"
[ "$(grep -ac '"ld.lld" exited with code 0' "$PLAIN")" -eq 13 ] \
    || fail "ld.lld did not say its version and link all eleven programs, and bin/lldname by name, with exit code 0"
# The program linked on TheTaaJ, run there.
said '^Hello from C' "chello, linked on TheTaaJ, did not run"
said '^argv\[2\] two' "chello did not get its arguments"
said '"bin/chello" exited with code 0' "chello, linked on TheTaaJ, did not end well"
said "^ld\.lld: error: undefined symbol: [a-z_]+" "ld.lld did not say which symbols are missing without the C library"
said '"ld.lld" exited with code 1' "ld.lld did not fail without the C library"
# clang starting ld.lld itself: the program it was asked for, run -
# /bin/ld.lld, beside /bin/clang, where its driver looks first.
said '\[init\] started /bin/ld\.lld for a program, from a file' "clang did not start /bin/ld.lld"
[ "$(grep -ac '"/bin/ld.lld" exited with code 0' "$PLAIN")" -eq 4 ] || fail "the ld.lld clang started did not link chello2, dchello, plain and byname"
said '"bin/chello2" exited with code 0' "chello2, compiled and linked by clang on TheTaaJ, did not run"
said '"/bin/ld.lld" exited with code 1' "the ld.lld clang started did not fail without the C library"
# Twice: the link without the C library, and the one clang was not let
# start (clang says "exit code 1" for that too). An exit code read wrong
# would make the first "failed due to signal".
[ "$(grep -ac '^clang: error: linker command failed with exit code 1' "$PLAIN")" -eq 2 ] \
    || fail "clang did not say its linker failed with exit code 1, the code ld.lld exited with"
said '^clang: error: unable to execute command: posix_spawn failed: not permitted' \
    "clang, not given the right to start programs, was not refused"
# shlib-12: the driver's three links, as -### shows them.
# @cflags names *-none-elf, the bare-metal toolchain's on both CPUs
# (LLVM 23's isX86BareMetal and isAArch64BareMetal): its static link is
# that toolchain's own (-Bstatic first, -lc in a group), as before
# shlib-12; a dynamic one goes to TheTaaJ's link job. (shlib-12 expected
# TaajLinker's static link on x86_64, which LLVM 18 gave *-none-elf
# there; libc-dev-1 found it on the host, a driver built with
# -D__TAAJ__.)
said 'ld\.lld" "-Bstatic" .*"chello\.o" .*"-lc" .*"-o" "bin/q"' \
    "clang's link by default for $ARCH-unknown-none-elf is not the bare-metal static one"
said 'ld\.lld" "-pie" "-z" "now" "chello\.o" "/system/lib/libc_nonshared\.a" "-L/system/lib" "-lc" "-o" "bin/q"' \
    "clang -pie does not link with libc_nonshared.a and libc.so from /system/lib, -z now"
said 'ld\.lld" "-shared" "-z" "now" "chello\.o" "/system/lib/library_note\.o" "-L/system/lib" "-lc" "-o" "libq\.so"' \
    "clang -shared does not link with library_note.o and libc.so from /system/lib, -z now"
# The dynamic program: from the libc package, linked by imaged, run.
# packages' line anywhere in a line, as the next: since login-dummy-1 the
# shell is ready sooner, typing starts while packages still says it, and
# it came inside the echo of a typed line ("taaj:/> with re[packages] in
# use ...", aarch64-clang-test, round 3, twice).
said "\\[packages\\] in use at /system: libc $LIBC_VERSION" "the libc package is not in use at /system"
said '\[imaged\] linked /?bin/dchello with libc\.so ahead of time' "imaged did not link dchello, made by clang on TheTaaJ, with libc.so"
said '^dchello 0' "dchello, a dynamic program clang made on TheTaaJ, did not run and exit with 0"
# libc-dev-1: the defaults of TheTaaJ's own triple. The compile job,
# each part looked for on its own (the line is long):
said "\\[packages\\] in use at /system: .*libc-dev $LIBC_DEV_VERSION" "the libc-dev package is not in use at /system"
said '"-triple" "'"$ARCH"'-unknown-taaj"' "clang with no flags did not compile for $ARCH-unknown-taaj"
said '"-pic-level" "2" "-pic-is-pie"' "clang with no flags does not compile -fPIE"
said '"-stack-protector" "2"' "clang with no flags does not compile with -fstack-protector-strong"
said '"-fstack-clash-protection"' "clang with no flags does not compile with stack-clash protection"
said '"-internal-isystem" "/system/include" "-internal-isystem" "/include"' \
    "clang with no flags does not look for headers in /system/include, then /include"
# The link: a static PIE, user.ld and libc.a from the libc-dev package
# (/system/lib), a disk's loose /lib after it; on AArch64 the page flags.
PAGES=""
[ "$ARCH" = aarch64 ] && PAGES=' "-z" "max-page-size=4096" "--defsym=TAAJ_SEGMENT_SPACING=0x10000"'
said 'ld\.lld" "-pie" "--no-dynamic-linker" "-z" "text" "-Bstatic"'"$PAGES"' "[^"]*chello[^"]*\.o" "-T" "/system/lib/user\.ld" "-L/system/lib" "-L/lib" "-lc" "-o" "bin/q"' \
    "clang with no flags does not link a static PIE with /system/lib's user.ld and libc.a"
# Turned off, they are off: the compile job writing nopie.o has none.
NOPIE=$(grep -a '"-cc1"' "$PLAIN" | grep -a '"nopie\.o"') || fail "no compile job for nopie.o (-###)"
for flag in '"-pic-is-pie"' '"-stack-protector"' '"-fstack-clash-protection"' '"/system/include"'; do
    case $NOPIE in *"$flag"*) fail "clang -fno-pie -fno-stack-protector -fno-stack-clash-protection -nostdlibinc still gave $flag" ;; esac
done
said 'ld\.lld" "-Bstatic"'"$PAGES"' "chello\.o" "-T" "/system/lib/user\.ld" "-L/system/lib" "-L/lib" "-lc" "-o" "bin/s"' \
    "clang -static on TheTaaJ's triple does not link at a fixed address with user.ld and libc.a"
said 'ld\.lld" "-pie" "-z" "now"'"$PAGES"' "chello\.o" "-T" "/system/lib/user\.ld" "/system/lib/libc_nonshared\.a" "-L/system/lib" "-lc" "-o" "bin/d"' \
    "clang -pie on TheTaaJ's triple does not link a dynamic program with user.ld, libc_nonshared.a and libc.so"
said 'ld\.lld" "-shared" "-z" "now" "chello\.o" "/system/lib/library_note\.o" "-L/system/lib" "-lc" "-o" "libd\.so"' \
    "clang -shared on TheTaaJ's triple does not link a library as shlib-12 does"
# chello with no flags: linked, run.
said '^plain 0' "bin/plain, made by clang with no flags, did not run and exit with 0"
said '^\. /system/include/[a-z]+\.h' "clang -H did not read a header from /system/include (the libc-dev package)"
# clang-manifest-1: by name, with the manifests' names - none of the
# three refused its names (in /bin, signed), clang let start ld.lld.
grep -aE '\[shell\] (clang|ld\.lld|llvm-ar) is not signed' "$PLAIN" && fail "clang, ld.lld or llvm-ar, in /bin and signed, was refused its manifest"
said '\[shell\] line: "clang libc/programs/chello\.c -o bin/byname"' "the keys for clang by name did not reach the shell"
said '^byname 0' "bin/byname, made by clang started by name, did not run and exit with 0"
[ "$(grep -ac '"llvm-ar" exited with code 0' "$PLAIN")" -eq 2 ] || fail "llvm-ar, by name, did not make and list lib/libwords.a"
said '^cwords\.o[[:space:]]*$' "llvm-ar t did not list cwords.o in lib/libwords.a"
grep -aE '"/?(bin/)?(clang|ld\.lld|llvm-ar)" killed' "$PLAIN" && fail "clang, ld.lld or llvm-ar was killed"
grep -a 'has not answered for' "$PLAIN" && fail "a service stopped answering during the test"

same=""
for output in $(for program in $PROGRAMS; do echo $program.o; done) other.o cwords.s cstdio.i; do
    "$TFSTOOL" get "$DISK" "$output" > "$WORK/got-$output" 2> /dev/null || fail "clang on TheTaaJ wrote no $output"
    cmp -s "$WORK/$output" "$WORK/got-$output" \
        || fail "$output, written by clang on TheTaaJ, is not what the host's clang writes"
    same="$same $output"
done
"$TFSTOOL" get "$DISK" bin/chello2 > "$WORK/got-chello2" 2> /dev/null || fail "clang on TheTaaJ wrote no bin/chello2"
cmp -s "$C_BIN/chello" "$WORK/got-chello2" || fail "bin/chello2, made by clang and ld.lld on TheTaaJ, is not the build's chello"
"$TFSTOOL" get "$DISK" bin/z > /dev/null 2>&1 && fail "clang without the right to start programs still made bin/z"
# dchello: what the host's ld.lld makes of the host's chello.o with the
# same files, in the order clang's driver gives them (-### above).
DFLAGS=""
[ "$ARCH" = aarch64 ] && DFLAGS="-z max-page-size=4096 --defsym=TAAJ_SEGMENT_SPACING=0x10000"
mkdir -p "$WORK/syslib" && cp "$C_BIN/libc.so" "$C_BIN/libc_nonshared.a" "$WORK/syslib/" || fail "no libc.so build in $C_BIN"
# shellcheck disable=SC2086
"$HOST_BIN/ld.lld" -pie -z now --gc-sections $DFLAGS "$WORK/chello.o" -s -T "$ROOT/user/user.ld" \
    "$WORK/syslib/libc_nonshared.a" -L"$WORK/syslib" -lc -o "$WORK/host-dchello" || fail "the host's ld.lld could not link dchello"
"$TFSTOOL" get "$DISK" bin/dchello > "$WORK/got-dchello" 2> /dev/null || fail "clang on TheTaaJ wrote no bin/dchello"
cmp -s "$WORK/host-dchello" "$WORK/got-dchello" || fail "bin/dchello, made by clang -pie on TheTaaJ, is not what the host's ld.lld makes"
# bin/plain: a static PIE as make's programs are - position-independent
# (DYN), no interpreter, no libraries named, no text relocations - with
# chello's output (above: plain 0, and chello's lines once more).
"$TFSTOOL" get "$DISK" bin/plain > "$WORK/got-plain" 2> /dev/null || fail "clang with no flags wrote no bin/plain"
"$HOST_BIN/llvm-readelf" -h -l -d "$WORK/got-plain" > "$WORK/plain.elf" 2>&1 || fail "bin/plain is not an ELF file"
grep -q 'Type:[[:space:]]*DYN' "$WORK/plain.elf" || fail "bin/plain, made by clang with no flags, is not position-independent"
grep -qE 'INTERP|NEEDED|TEXTREL' "$WORK/plain.elf" && fail "bin/plain, made by clang with no flags, is not a static PIE (an interpreter, a library or text relocations)"
# chello's lines five times: bin/chello, chello2, dchello, plain and byname.
[ "$(grep -ac '^argv\[2\] two' "$PLAIN")" -ge 5 ] || fail "bin/plain or bin/byname did not get its arguments (chello's lines)"
# clang-manifest-1: by name, the same program as `with programs` made
# from the same file and flags (none) - the names a program is given
# change nothing in what it writes; and ld.lld by name, the build's own.
"$TFSTOOL" get "$DISK" bin/byname > "$WORK/got-byname" 2> /dev/null || fail "clang by name wrote no bin/byname"
cmp -s "$WORK/got-plain" "$WORK/got-byname" || fail "bin/byname, made by clang started by name, is not bin/plain's bytes"
"$TFSTOOL" get "$DISK" bin/lldname > "$WORK/got-lldname" 2> /dev/null || fail "ld.lld by name wrote no bin/lldname"
cmp -s "$C_BIN/chello" "$WORK/got-lldname" || fail "bin/lldname, linked by ld.lld started by name, is not the build's chello"
"$TFSTOOL" get "$DISK" lib/libwords.a > "$WORK/got-libwords.a" 2> /dev/null || fail "llvm-ar by name wrote no lib/libwords.a"
"$HOST_BIN/llvm-ar" t "$WORK/got-libwords.a" | grep -qx 'cwords.o' || fail "lib/libwords.a, made by llvm-ar on TheTaaJ, does not hold cwords.o"
linked=""
for program in $PROGRAMS; do
    "$TFSTOOL" get "$DISK" "bin/$program" > "$WORK/got-$program" 2> /dev/null || fail "ld.lld on TheTaaJ wrote no bin/$program"
    cmp -s "$C_BIN/$program" "$WORK/got-$program" \
        || fail "bin/$program, linked by ld.lld on TheTaaJ, is not the program the build links on the host ($C_BIN/$program)"
    linked="$linked $program"
done
times=$(grep -aEo '^took [0-9.]+ s' "$PLAIN" | sed 's/took //' | tr '\n' ' ')
echo "clang on TheTaaJ ($ARCH) wrote, byte for byte as the host's:$same"
echo "ld.lld on TheTaaJ ($ARCH) linked, byte for byte as the build's own programs:$linked"
echo "clang on TheTaaJ ($ARCH) compiled and linked chello in one, starting ld.lld itself: the build's chello, byte for byte"
echo "clang -pie on TheTaaJ ($ARCH) made dchello, dynamic: the host's ld.lld's bytes; imaged linked it with the libc package's libc.so, and it ran"
echo "clang with no flags on TheTaaJ ($ARCH) made bin/plain, a static PIE, from the libc-dev package's headers, libc.a and user.ld, and it ran"
echo "clang, ld.lld and llvm-ar on TheTaaJ ($ARCH) ran by name, with their manifests' names: bin/byname as bin/plain, bin/lldname the build's chello, lib/libwords.a an archive"
echo "the timed steps took (s): $times"
[ -s "$WORK/left-out" ] && echo "clang's headers not on the disk (names over 64 bytes): $(tr '\n' ' ' < "$WORK/left-out")"
exit 0
