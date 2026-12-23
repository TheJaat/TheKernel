#!/bin/sh
# cmake-cxx-test.sh - a C++ project under CMake on TheTaaJ (cmake-3): cmake
# configures it with TheTaaJ's own clang++ - found, identified and its ABI
# read by CMake itself, with no variable set by hand (the patch's
# Platform/TheTaaJ-Initialize.cmake and TheTaaJ-Clang-CXX.cmake) - ninja
# builds it, a static library and a program using it, and ctest tests it.
# The program uses std::map, std::vector, std::string and std::sort, and
# throws and catches an exception (libc++, libc++abi and libunwind:
# libc++.a).
#
#   usage: cmake-cxx-test.sh ARCH IMAGE DISK LOG LLVM_BIN CXX_DIR TCC_DIR LIBC_A CMAKE SOURCE
#
#   LLVM_BIN  where tools/build-llvm.py built clang and lld for ARCH
#             (LLVM_BIN/../lib/clang/23/include: clang's own headers)
#   CXX_DIR   tools/build-cxx.sh's directory for ARCH: libc++.a, and its
#             headers in include/c++/v1 (libunwind's in include)
#   TCC_DIR   tcc for ARCH: the archiver (tcc -ar) static libraries are
#             made with, as Platform/TheTaaJ.cmake says when there is no ar
#   CMAKE     cmake for ARCH (ctest beside it), SOURCE the patched release
#             it was built from (its Modules go on the disk)
#
# NINJA, MAKE and SH, in the environment: ninja, make and sh for ARCH.
# The disk:
#
#   /clang, /clang++           clang, under both its names (one file, two
#                              names): as clang++ it is C++'s driver
#   /ld.lld                    lld, which clang runs to link
#   /lib/clang/23/include      clang's own headers
#   /include, /include/c++/v1  the C library's headers (and libunwind's);
#                              libc++'s
#   /lib/libc.a, /lib/libc++.a, /lib/user.ld, /lib/cxx.ld
#   /bin/cmake, ctest, cpack, ninja, make, sh, tcc; /share/cmake-4.2
#   /proj                      the project
#
# TheTaaJ runs, in /proj:
#
#   with files clang++ --version          TheTaaJ clang 23.1.5
#   with programs cmake -G Ninja -S . -B out
#                                         clang++ found at /clang++ and
#                                         identified as Clang 23.1.5, its
#                                         ABI read, its features found
#   with programs ninja -C out            two C++ files compiled, the
#                                         library archived, the program
#                                         linked
#   out/count one two one three           one: 2, three: 1, two: 1
#   out/count                             an exception, caught
#   with programs ctest --test-dir out    both tests passed
#   with programs cmake -G "Unix Makefiles" -S . -B mk
#   with programs make -C mk              the same project, by CMake's
#   mk/count one two one three            Makefile generator and
#                                         TheTaaJ's make (pdpmake)
#
# Both of CMake's generators that TheTaaJ has a tool for: Ninja, the one
# CMake is used with here (cmake-1, cmake-2) and the faster; and Unix
# Makefiles, CMake's default on a Unix, with POSIX make (ports/pdpmake,
# with cmake-3's change: see its UPSTREAM).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
LLVM_BIN=$(cd "$5" && pwd)
CXX_DIR=$(cd "$6" && pwd)
TCC_DIR=$(cd "$7" && pwd)
LIBC_A=$8
CMAKE=$9
SOURCE=$(cd "${10}" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
NINJA=${NINJA:?ninja, built for $ARCH}
SH=${SH:?the sh program, built for $ARCH}
MAKE=${MAKE:?make (pdpmake), built for $ARCH}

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
# A C++ library and a program using it, built with TheTaaJ's clang++ by
# ninja, and tested by ctest. Nothing about the compiler is said here.
cmake_minimum_required(VERSION 3.20)
project(words VERSION 1.0 LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
add_library(tally STATIC tally.cpp)
add_executable(count main.cpp)
target_link_libraries(count PRIVATE tally)
enable_testing()
add_test(NAME counts COMMAND count one two one three)
set_tests_properties(counts PROPERTIES PASS_REGULAR_EXPRESSION "one: 2")
add_test(NAME throws COMMAND count)
set_tests_properties(throws PROPERTIES PASS_REGULAR_EXPRESSION "caught: no words")
EOF
cat > "$WORK/tally.hpp" <<'EOF'
#pragma once
#include <map>
#include <string>
#include <vector>

// How many times each word comes: std::invalid_argument if there are none.
std::map<std::string, int> tally(const std::vector<std::string> &words);
EOF
cat > "$WORK/tally.cpp" <<'EOF'
#include "tally.hpp"

#include <stdexcept>

std::map<std::string, int> tally(const std::vector<std::string> &words)
{
    if (words.empty())
        throw std::invalid_argument("no words");
    std::map<std::string, int> counts;
    for (const std::string &word : words)
        ++counts[word];
    return counts;
}
EOF
cat > "$WORK/main.cpp" <<'EOF'
#include "tally.hpp"

#include <algorithm>
#include <cstdio>
#include <exception>

int main(int argc, char **argv)
{
    std::vector<std::string> words(argv + 1, argv + argc);
    std::sort(words.begin(), words.end());
    try {
        for (const auto &[word, count] : tally(words))
            std::printf("%s: %d\n", word.c_str(), count);
    } catch (const std::exception &error) {
        std::printf("caught: %s\n", error.what());
    }
    return 0;
}
EOF

put() {
    "$TFSTOOL" rm "$DISK" "$1" > /dev/null 2>&1 || true
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
tree() { # tree HOST_DIR DISK_DIR: every directory and file below it
    directory "$2"
    for d in $(cd "$1" && find . -mindepth 1 -type d | sort); do directory "$2/${d#./}"; done
    for f in $(cd "$1" && find . -type f | sort); do put "$2/${f#./}" "$1/${f#./}"; done
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 98304 > /dev/null && truncate -s 384M "$DISK" || fail "cannot make the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-tcc.sh" "$DISK" "$TCC_DIR" "$LIBC_A" || fail "cannot put tcc on the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-cmake.sh" "$DISK" "$CMAKE" "$SOURCE" || fail "cannot put cmake on the disk"
put bin/ninja "$NINJA"
put bin/sh "$SH"
put bin/make "$MAKE"
put clang "$LLVM_BIN/clang"
"$TFSTOOL" link "$DISK" clang clang++ > /dev/null || fail "cannot give clang its second name, clang++"
put ld.lld "$LLVM_BIN/lld"
directory lib/clang
directory lib/clang/23
tree "$LLVM_BIN/../lib/clang/23/include" lib/clang/23/include
directory include/c++ # tfstool makes one level at a time
tree "$CXX_DIR/include/c++/v1" include/c++/v1
for f in "$CXX_DIR"/include/*.h; do put "include/$(basename "$f")" "$f"; done
put lib/libc++.a "$CXX_DIR/libc++.a"
put lib/user.ld "$ROOT/user/user.ld"
put lib/cxx.ld "$ROOT/user/cxx.ld"
directory proj
for file in CMakeLists.txt tally.hpp tally.cpp main.cpp; do put "proj/$file" "$WORK/$file"; done

# Each step is marked in the log by a line of its own, "== NAME ==". A
# "~~" waits until the command is over, up to ninety seconds; compiling
# C++ takes several, more on an emulated CPU.
step() { # step WAITS NAME COMMAND...
    waits=$1
    out="$(keys "echo == $2 ==") ret ~"
    shift 2
    for command in "$@"; do
        out="$out $(keys "$command") ret"
        n=0; while [ $n -lt "$waits" ]; do out="$out ~~"; n=$((n + 1)); done
    done
    echo "$out"
}
if [ "$ARCH" = aarch64 ]; then WAITS=12; else WAITS=4; fi
steps="$(keys 'cd proj') ret ~"
steps="$steps $(step 1 version 'with files clang++ --version')"
steps="$steps $(step "$WAITS" configure 'with programs cmake -G Ninja -S . -B out')"
steps="$steps $(step "$WAITS" build 'with programs ninja -C out')"
steps="$steps $(step 1 run 'out/count one two one three' 'out/count')"
steps="$steps $(step 2 ctest 'with programs ctest --test-dir out')"
steps="$steps $(step "$WAITS" makefiles 'with programs cmake -G "Unix Makefiles" -S . -B mk' 'with programs make -C mk' 'mk/count one two one three')"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH to configure, build and test a C++ project with cmake, clang++ and ninja, there (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 MEMORY=2G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" SMP=2 SLOTS=3 MEMORY=2G KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}
said() { # said NAME: what the programs of part NAME printed, on one line -
    # the system's own lines ("[process] 149 ... exited", "[shell] ran")
    # left out, as the serial log can put one between a program's lines
    # (aarch64-cmake-cxx-test, test64 of 2026-12-22: "one: 2", then the
    # process's exit, then "three: 1"); a program's line never starts with "["
    part "$1" | grep -av '^\[' | tr '\n' ' '
}

grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
has version '^TheTaaJ clang version 23\.1\.5' "clang++ --version did not say it is TheTaaJ's clang 23.1.5"
has configure 'The CXX compiler identification is Clang 23\.1\.5$' "cmake did not find clang++ to be Clang 23.1.5"
has configure 'Detecting CXX compiler ABI info - done$' "cmake could not read clang++'s ABI (a program built with it)"
has configure 'Check for working CXX compiler: /+clang\+\+ - skipped$' "cmake did not find /clang++ by itself"
has configure 'Detecting CXX compile features - done$' "cmake could not find clang++'s C++ features"
has configure '^-- Build files have been written to: /proj/out$' "cmake did not write the build"
has build 'Building CXX object CMakeFiles/tally\.dir/tally\.cpp\.o$' "ninja did not compile tally.cpp"
has build 'Building CXX object CMakeFiles/count\.dir/main\.cpp\.o$' "ninja did not compile main.cpp"
has build 'Linking CXX static library libtally\.a$' "ninja did not archive libtally.a"
has build 'Linking CXX executable count$' "ninja did not link count"
said run | grep -aq 'one: 2 three: 1 two: 1 ' || fail "count did not count its words with std::map: $(said run)"
has run '^caught: no words$' "count did not catch the exception tally threw (libc++abi, libunwind)"
has ctest '^100% tests passed, 0 tests failed out of 2$' "ctest did not pass both tests"
has makefiles '^-- Build files have been written to: /proj/mk$' "cmake did not write Makefiles"
has makefiles 'Linking CXX static library libtally\.a$' "make did not archive libtally.a"
has makefiles '\[100%\] Built target count$' "make did not build count"
said makefiles | grep -aq 'one: 2 three: 1 two: 1 ' || fail "count, built by make, did not count its words: $(said makefiles)"
grep -aE '"(cmake|ctest|ninja|make|clang|clang\+\+|ld\.lld|sh)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" proj/out/CMakeCache.txt > "$WORK/CMakeCache.txt" || fail "cmake wrote no CMakeCache.txt"
grep -Eq '^CMAKE_CXX_COMPILER:[A-Z]+=/+clang\+\+$' "$WORK/CMakeCache.txt" || fail "the cache does not name /clang++"
grep -Eq '^CMAKE_MAKE_PROGRAM:[A-Z]+=/bin/ninja$' "$WORK/CMakeCache.txt" || fail "the cache does not name /bin/ninja"
grep -Eq '^CMAKE_AR:FILEPATH=/bin/tcc$' "$WORK/CMakeCache.txt" || fail "the cache does not name tcc as the archiver"
"$TFSTOOL" get "$DISK" proj/mk/CMakeCache.txt > "$WORK/mk-CMakeCache.txt" || fail "cmake wrote no CMakeCache.txt for the Makefiles"
grep -Eq '^CMAKE_MAKE_PROGRAM:[A-Z]+=/bin/make$' "$WORK/mk-CMakeCache.txt" || fail "the Makefiles' cache does not name /bin/make"

echo "cmake on TheTaaJ ($ARCH) configured a C++ project with TheTaaJ's clang++ (found and identified by itself), ninja built a static library and a program with std::map, std::vector and an exception, which ran, and ctest passed its two tests; and the same with CMake's Makefiles and make"
