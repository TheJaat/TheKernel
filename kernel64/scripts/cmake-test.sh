#!/bin/sh
# cmake-test.sh - CMake on TheTaaJ (K263): cmake configures a C project
# there with tcc as its compiler and Ninja as its generator, ninja builds
# it, and the program runs. CMake starts the compiler and ninja itself -
# to find out what the compiler is and that it works - through libuv's
# posix_spawn (ports/cmake/cmake-taaj.patch). Its scripts (-P) and -E
# commands are checked too.
#
#   usage: cmake-test.sh ARCH IMAGE DISK LOG TCC_DIR LIBC_A CMAKE SOURCE
#
# CMAKE is cmake built for ARCH (make cmake64, cmake-aarch64), SOURCE the
# patched release it was built from (its Modules go on the disk); NINJA
# and SH, in the environment, ninja and sh for ARCH. TheTaaJ runs, in
# /proj:
#
#   with files cmake -P check.cmake
#                               arithmetic, strings, lists, a file written
#                               and read back, a regular expression; its
#                               version (this cmake, the bootstrap's kind,
#                               has no --version: CMake's documentation
#                               code is not in it)
#   with files cmake -E ...     make_directory, copy, sha256sum (the
#                               host's sum), echo
#   with programs cmake -G Ninja -S . -B out ...
#                               the compiler found to be TinyCC and to
#                               work; "Build files have been written"
#   with programs ninja -C out  the two files compiled and linked
#   out/prog                    "prog: 42"
#   with programs ninja -C out  ninja: no work to do.
#   append util.c, ninja        util.c alone compiled again, and the link

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
TCC_DIR=$(cd "$5" && pwd)
LIBC_A=$6
CMAKE=$7
SOURCE=$(cd "$8" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
NINJA=${NINJA:?ninja, built for $ARCH}
SH=${SH:?the sh program, built for $ARCH}
APPEND=${APPEND:-}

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
cat > "$WORK/CMakeLists.txt" <<'EOF'
# A program of two files and a header, built with tcc by ninja.
cmake_minimum_required(VERSION 3.20)
project(proj C)
add_executable(prog main.c util.c)
EOF
printf '#include <stdio.h>\n#include "util.h"\n\nint main(void)\n{\n    printf("prog: %%d\\n", twice(21));\n    return 0;\n}\n' > "$WORK/main.c"
printf '#include "util.h"\n\nint twice(int x)\n{\n    return 2 * x;\n}\n' > "$WORK/util.c"
printf 'int twice(int x);\n' > "$WORK/util.h"
cat > "$WORK/check.cmake" <<'EOF'
# What a CMake script does, without a project: run by cmake -P.
math(EXPR product "6 * 7")
string(TOUPPER "taaj" upper)
string(REGEX REPLACE "([a-z]+)-([0-9]+)" "\\2:\\1" swapped "cmake-4")
list(APPEND items c a b)
list(SORT items)
list(JOIN items "," joined)
file(WRITE "${CMAKE_CURRENT_LIST_DIR}/written.txt" "line one\nline two\n")
file(STRINGS "${CMAKE_CURRENT_LIST_DIR}/written.txt" lines)
list(LENGTH lines count)
message("script: ${product} ${upper} ${swapped} ${joined} ${count}")
message("script: on ${CMAKE_HOST_SYSTEM_NAME}, CMAKE_ROOT ${CMAKE_ROOT}")
message("script: CMake ${CMAKE_VERSION}")
EOF

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 16384 > /dev/null && truncate -s 64M "$DISK" || fail "cannot make the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-tcc.sh" "$DISK" "$TCC_DIR" "$LIBC_A" || fail "cannot put tcc on the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-cmake.sh" "$DISK" "$CMAKE" "$SOURCE" || fail "cannot put cmake on the disk"
put bin/ninja "$NINJA"
put bin/sh "$SH"
[ -n "$APPEND" ] && put append "$APPEND"
"$TFSTOOL" mkdir "$DISK" proj > /dev/null || fail "cannot make proj on the disk"
for file in CMakeLists.txt main.c util.c util.h check.cmake; do put "proj/$file" "$WORK/$file"; done

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~~"; done
    echo "$out"
}
steps="$(keys 'cd proj') ret ~"
steps="$steps $(step script 'with files cmake -P /proj/check.cmake')"
steps="$steps $(step e 'with files cmake -E make_directory made' 'with files cmake -E copy util.h made/copy.h' 'with files cmake -E sha256sum made/copy.h' 'with files cmake -E echo e: echoed')"
steps="$steps $(step configure 'with programs cmake -G Ninja -S . -B out -DCMAKE_C_COMPILER=/bin/tcc -DCMAKE_MAKE_PROGRAM=/bin/ninja')"
steps="$steps $(step build 'with programs ninja -C out' 'out/prog')"
steps="$steps $(step again 'with programs ninja -C out')"
if [ -n "$APPEND" ]; then
    steps="$steps $(step source 'with files append util.c "int unused;"' 'with programs ninja -C out')"
fi
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH to configure and build a project with cmake, ninja and tcc, there (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 MEMORY=1G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" SMP=2 SLOTS=3 MEMORY=1G KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

# The log without the serial line's \r, and each step's part of it.
tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}
count() { # count NAME PATTERN: how many lines match
    part "$1" | grep -aEc "$2"
}

grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
has script '^script: CMake 4\.2\.3$' "cmake -P did not say it is CMake 4.2.3"
has script '^script: 42 TAAJ 4:cmake a,b,c 2$' "cmake -P did not compute what the script asks"
has script '^script: on TheTaaJ, CMAKE_ROOT /share/cmake-4\.2$' "cmake -P: not TheTaaJ, or CMake's files not where they were put"
sum=$(sha256sum "$WORK/util.h" | cut -d' ' -f1)
has e "^$sum  made/copy\.h$" "cmake -E sha256sum of a copy made by cmake -E copy is not the host's sum of util.h"
has e '^e: echoed$' "cmake -E echo"
has configure 'The C compiler identification is TinyCC' "cmake did not find the compiler to be tcc (TinyCC)"
has configure 'Check for working C compiler: /bin/tcc - skipped|Detecting C compiler ABI info - done' "cmake did not check the compiler with a build of its own"
has configure '^-- Configuring done' "cmake did not finish configuring"
has configure '^-- Build files have been written to: /proj/out$' "cmake did not write the build"
has build 'Linking C executable prog$' "ninja did not link prog"
[ "$(count build '^\[[0-9]+/[0-9]+\] Building C object')" = 2 ] || fail "ninja did not compile both files: $(count build '^\[[0-9]+/[0-9]+\] Building C object')"
has build '^prog: 42$' "the program cmake and ninja built did not run"
has again '^ninja: no work to do\.$' "a second ninja did not say there was no work to do"
if [ -n "$APPEND" ]; then
    [ "$(count source 'Building C object.*util\.c\.o$')" = 1 ] && [ "$(count source 'Building C object.*main\.c\.o$')" = 0 ] \
        || fail "after util.c changed, ninja did not compile util.c alone"
    has source 'Linking C executable prog$' "after util.c changed, ninja did not link again"
fi
grep -aE '"(cmake|ninja|tcc|sh)" killed' "$WORK/log" && fail "cmake, ninja, tcc or sh was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" proj/out/build.ninja > "$WORK/build.ninja" || fail "cmake wrote no build.ninja"
grep -q '^# This file contains all the build statements describing the' "$WORK/build.ninja" || fail "proj/out/build.ninja is not CMake's"
"$TFSTOOL" get "$DISK" proj/out/CMakeCache.txt > "$WORK/CMakeCache.txt" || fail "cmake wrote no CMakeCache.txt"
grep -Eq '^CMAKE_C_COMPILER:[A-Z]+=/bin/tcc$' "$WORK/CMakeCache.txt" || fail "the cache does not name tcc"

echo "cmake on TheTaaJ ($ARCH) configured a project with tcc (TinyCC), ninja built it and it ran; cmake -P and -E too"
