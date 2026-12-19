#!/bin/sh
# cmake-test.sh - CMake on TheTaaJ (K263): cmake configures a C project
# there with tcc as its compiler and Ninja as its generator, ninja builds
# it - a static library (tcc -ar, Platform/TheTaaJ.cmake) and a program
# linked with it - and the program runs; ctest runs its two tests, and
# cpack packs it. CMake starts the compiler and ninja itself - to find
# out what the compiler is and that it works - through libuv's
# posix_spawn (ports/cmake/cmake-taaj.patch). Its scripts (-P), -E
# commands, --version and --help are checked too.
#
#   usage: cmake-test.sh ARCH IMAGE DISK LOG TCC_DIR LIBC_A CMAKE SOURCE
#
# CMAKE is cmake built for ARCH (make cmake64, cmake-aarch64), SOURCE the
# patched release it was built from (its Modules go on the disk); NINJA
# and SH, in the environment, ninja and sh for ARCH. TheTaaJ runs, in
# /proj:
#
#   with files cmake --version  cmake version 4.2.3
#   with files cmake --help     its usage, and Ninja among the generators
#   with files cmake -P check.cmake
#                               arithmetic, strings, lists, a file written
#                               and read back, a regular expression; its
#                               version; a file(DOWNLOAD) from https
#                               refused, and said so (curl is built
#                               without TLS); one from a file:// URL
#                               copied; a small tree packed by
#                               file(ARCHIVE_CREATE) as tar.gz, tar.bz2,
#                               tar.xz, tar.zst, zip, 7z and pax, each
#                               unpacked by file(ARCHIVE_EXTRACT) the
#                               same (and read by the host's tools)
#   with files cmake -E ...     make_directory, copy, sha256sum (the
#                               host's sum), echo
#   with programs cmake -G Ninja -S . -B out ...
#                               the compiler found to be TinyCC and to
#                               work; "Build files have been written"
#   with programs ninja -C out  the two files compiled, util.c's archived
#                               (libutil.a) and prog linked with it
#   out/prog                    "prog: 42"
#   with programs ninja -C out  ninja: no work to do.
#   append util.c, ninja        util.c alone compiled again, and the link
#   with programs ctest --test-dir out   (CTEST_RUNS times, default 10;
#                               every second run with -j3)
#                               three tests: "runs" passed, "fails"
#                               (prog fail: exit code 1) failed, "slow"
#                               (prog sleep) stopped at its TIMEOUT of
#                               3 s; each run ended (a hang is named)
#   with programs cpack -G TGZ --config out/CPackConfig.cmake -B pkg
#                               pkg/proj-1.0.tar.gz, which the host's tar
#                               lists: bin/prog, lib/libutil.a,
#                               include/util.h
#   with programs cmake -E chdir unpacked cmake -E tar xvf ../pkg/...
#                               cpack's package unpacked on TheTaaJ, its
#                               prog run, its files' sums those ninja
#                               built; cmake -E tar cJf and --format=zip
#                               archives made there, which the host reads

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
CTEST_RUNS=${CTEST_RUNS:-10}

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
# A static library and a program linked with it, built with tcc by
# ninja; two tests for ctest, and a package for cpack.
cmake_minimum_required(VERSION 3.20)
project(proj VERSION 1.0 LANGUAGES C)
add_library(util STATIC util.c)
add_executable(prog main.c)
target_link_libraries(prog PRIVATE util)
enable_testing()
add_test(NAME runs COMMAND prog)
add_test(NAME fails COMMAND prog fail)
# Never ends by itself: ctest stops it at its limit (SIGSTOP, SIGKILL).
add_test(NAME slow COMMAND prog sleep)
set_tests_properties(slow PROPERTIES TIMEOUT 3)
install(TARGETS prog util RUNTIME DESTINATION bin ARCHIVE DESTINATION lib)
install(FILES util.h DESTINATION include)
set(CPACK_PACKAGE_FILE_NAME proj-1.0)
include(CPack)
EOF
printf '#include <stdio.h>\n#include <string.h>\n#include <unistd.h>\n#include "util.h"\n\nint main(int argc, char **argv)\n{\n    if (argc > 1 && strcmp(argv[1], "sleep") == 0) {\n        printf("prog: sleeping\\n");\n        fflush(stdout);\n        for (;;)\n            sleep(1);\n    }\n    if (argc > 1) {\n        printf("prog: asked to fail\\n");\n        return 1;\n    }\n    printf("prog: %%d\\n", twice(21));\n    return 0;\n}\n' > "$WORK/main.c"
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
# curl is built without TLS: a download from https is refused, with a
# status saying why - not a crash, not a hang.
file(DOWNLOAD "https://example.invalid/none" "${CMAKE_CURRENT_LIST_DIR}/none" STATUS status)
list(GET status 0 code)
list(GET status 1 why)
message("script: download from https: ${code}, ${why}")
# curl's FILE protocol: a file:// URL is copied, byte for byte.
file(DOWNLOAD "file://${CMAKE_CURRENT_LIST_DIR}/written.txt" "${CMAKE_CURRENT_LIST_DIR}/fetched.txt" STATUS status)
list(GET status 0 code)
file(SHA256 "${CMAKE_CURRENT_LIST_DIR}/written.txt" want)
file(SHA256 "${CMAKE_CURRENT_LIST_DIR}/fetched.txt" got)
if(got STREQUAL want)
  set(same same)
else()
  set(same differs)
endif()
message("script: download from file: ${code}, ${same}")
# The archive libraries (libarchive, with zlib, bzip2, liblzma and zstd):
# a small tree packed in each format and compression, unpacked again
# elsewhere and compared file by file. Relative paths are the working
# directory's (/proj).
file(MAKE_DIRECTORY tree/sub)
file(WRITE tree/a.txt "alpha\n")
string(REPEAT "TheTaaJ packs and unpacks this line.\n" 200 long)
file(WRITE tree/sub/b.txt "${long}")
foreach(kind gnutar:GZip:tar.gz gnutar:BZip2:tar.bz2 gnutar:XZ:tar.xz gnutar:Zstd:tar.zst zip:None:zip 7zip:None:7z paxr:None:tar)
  string(REPLACE ":" ";" kind "${kind}")
  list(GET kind 0 format)
  list(GET kind 1 compression)
  list(GET kind 2 extension)
  if(compression STREQUAL None)
    file(ARCHIVE_CREATE OUTPUT packed.${extension} PATHS tree FORMAT ${format})
  else()
    file(ARCHIVE_CREATE OUTPUT packed.${extension} PATHS tree FORMAT ${format} COMPRESSION ${compression})
  endif()
  file(REMOVE_RECURSE unpacked-${extension})
  file(ARCHIVE_EXTRACT INPUT packed.${extension} DESTINATION unpacked-${extension})
  set(result same)
  foreach(name tree/a.txt tree/sub/b.txt)
    if(NOT EXISTS unpacked-${extension}/${name})
      set(result "no ${name}")
      break()
    endif()
    file(SHA256 ${name} want)
    file(SHA256 unpacked-${extension}/${name} got)
    if(NOT got STREQUAL want)
      set(result "${name} differs")
      break()
    endif()
  endforeach()
  file(SIZE packed.${extension} size)
  message("archive: ${extension} (${format}, ${compression}): ${result}, ${size} bytes")
endforeach()
EOF

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 32768 > /dev/null && truncate -s 128M "$DISK" || fail "cannot make the disk"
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
steps="$steps $(step version 'with files cmake --version' 'with files cmake --help')"
steps="$steps $(step script 'with files cmake -P /proj/check.cmake')"
steps="$steps $(step e 'with files cmake -E make_directory made' 'with files cmake -E copy util.h made/copy.h' 'with files cmake -E sha256sum made/copy.h' 'with files cmake -E echo e: echoed')"
steps="$steps $(step configure 'with programs cmake -G Ninja -S . -B out -DCMAKE_C_COMPILER=/bin/tcc -DCMAKE_MAKE_PROGRAM=/bin/ninja')"
steps="$steps $(step build 'with programs ninja -C out' 'out/prog')"
steps="$steps $(step again 'with programs ninja -C out')"
if [ -n "$APPEND" ]; then
    steps="$steps $(step source 'with files append util.c "int unused;"' 'with programs ninja -C out')"
fi
# ctest CTEST_RUNS times (cmake-3 saw it hang about 1 run in 3: a lost
# wake-up after a child's end), every second run with three tests at once.
ctest_runs=""
run=1
while [ "$run" -le "$CTEST_RUNS" ]; do
    if [ $((run % 2)) = 0 ]; then jobs=' -j3'; else jobs=''; fi
    ctest_runs="$ctest_runs $(keys "with programs ctest --test-dir out$jobs") ret ~~ $(keys "echo ctest: ended $run") ret ~"
    run=$((run + 1))
done
steps="$steps $(keys 'echo == ctest ==') ret ~ $ctest_runs"
steps="$steps $(step cpack 'with programs cpack -G TGZ --config out/CPackConfig.cmake -B pkg')"
# cpack's package unpacked on TheTaaJ by cmake -E tar, and its program
# run from it; then a tar.xz and a zip made there, for the host to read.
steps="$steps $(step tar 'with files cmake -E make_directory unpacked' 'with programs cmake -E chdir unpacked cmake -E tar xvf ../pkg/proj-1.0.tar.gz' \
    'unpacked/proj-1.0/bin/prog' 'with files cmake -E sha256sum unpacked/proj-1.0/bin/prog out/prog unpacked/proj-1.0/lib/libutil.a out/libutil.a unpacked/proj-1.0/include/util.h' \
    'with files cmake -E tar cJf made.tar.xz made' 'with files cmake -E tar tvf made.tar.xz' 'with files cmake -E tar cf made.zip --format=zip made')"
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
has version '^cmake version 4\.2\.3$' "cmake --version did not say 4.2.3"
has version '^  cmake \[options\] <path-to-source>$' "cmake --help did not give its usage"
has version '^  Ninja +=' "cmake --help did not list the Ninja generator"
has script '^script: CMake 4\.2\.3$' "cmake -P did not say it is CMake 4.2.3"
has script '^script: download from https: 1, "?Unsupported protocol"?$' "file(DOWNLOAD) from https was not refused as an unsupported protocol"
has script '^script: 42 TAAJ 4:cmake a,b,c 2$' "cmake -P did not compute what the script asks"
has script '^script: on TheTaaJ, CMAKE_ROOT /share/cmake-4\.2$' "cmake -P: not TheTaaJ, or CMake's files not where they were put"
has script '^script: download from file: 0, same$' "file(DOWNLOAD) from a file:// URL did not copy the file"
for kind in 'tar\.gz \(gnutar, GZip\)' 'tar\.bz2 \(gnutar, BZip2\)' 'tar\.xz \(gnutar, XZ\)' 'tar\.zst \(gnutar, Zstd\)' \
    'zip \(zip, None\)' '7z \(7zip, None\)' 'tar \(paxr, None\)'; do
    has script "^archive: $kind: same, [0-9]+ bytes\$" "file(ARCHIVE_CREATE) and file(ARCHIVE_EXTRACT): $kind did not come back the same"
done
sum=$(sha256sum "$WORK/util.h" | cut -d' ' -f1)
has e "^$sum  made/copy\.h$" "cmake -E sha256sum of a copy made by cmake -E copy is not the host's sum of util.h"
has e '^e: echoed$' "cmake -E echo"
has configure 'The C compiler identification is TinyCC' "cmake did not find the compiler to be tcc (TinyCC)"
has configure 'Check for working C compiler: /bin/tcc - skipped|Detecting C compiler ABI info - done' "cmake did not check the compiler with a build of its own"
has configure '^-- Configuring done' "cmake did not finish configuring"
has configure '^-- Build files have been written to: /proj/out$' "cmake did not write the build"
has build 'Linking C static library libutil\.a$' "ninja did not archive libutil.a (tcc -ar)"
has build 'Linking C executable prog$' "ninja did not link prog"
[ "$(count build '^\[[0-9]+/[0-9]+\] Building C object')" = 2 ] || fail "ninja did not compile both files: $(count build '^\[[0-9]+/[0-9]+\] Building C object')"
has build '^prog: 42$' "the program cmake and ninja built did not run"
has again '^ninja: no work to do\.$' "a second ninja did not say there was no work to do"
if [ -n "$APPEND" ]; then
    [ "$(count source 'Building C object.*util\.c\.o$')" = 1 ] && [ "$(count source 'Building C object.*main\.c\.o$')" = 0 ] \
        || fail "after util.c changed, ninja did not compile util.c alone"
    has source 'Linking C executable prog$' "after util.c changed, ninja did not link again"
fi
# Each run: its summary, and its end. The first run that did not end is
# where ctest hung: the log's lines before the next run's mark say where.
ended=0
run=1
while [ "$run" -le "$CTEST_RUNS" ]; do
    if ! part ctest | grep -aqx "ctest: ended $run"; then
        echo "ctest run $run of $CTEST_RUNS did not end; its last lines:"
        part ctest | awk -v n="$((run - 1))" 'BEGIN { on = (n == 0) } $0 == "ctest: ended " n { on = 1; next } on' | tail -n 15
        fail "ctest hung in run $run of $CTEST_RUNS (runs before it: $ended ended)"
    fi
    ended=$run
    run=$((run + 1))
done
for what in "Test +#1: runs \.+ +Passed|the test that runs did not pass" \
    "Test +#2: fails \.+\*\*\*Failed|the test that fails did not fail" \
    "Test +#3: slow \.+\*\*\*Timeout +[0-9.]+ sec|the test that sleeps did not time out" \
    "^33% tests passed, 2 tests failed out of 3\$|the summary is not one passed and two failed" \
    "^[[:space:]]+2 - fails \(Failed\)\$|the failed test is not named" \
    "^[[:space:]]+3 - slow \(Timeout\)\$|the test that timed out is not named"; do
    [ "$(count ctest "${what%%|*}")" = "$CTEST_RUNS" ] \
        || fail "ctest, in $(count ctest "${what%%|*}") of its $CTEST_RUNS runs, not every one: ${what#*|}"
done
# ctest stopped the sleeping test at its limit of 3 s, not much later.
slowest=$(part ctest | sed -nE 's/.*Test +#3: slow \.+\*\*\*Timeout +([0-9.]+) sec.*/\1/p' | sort -n | tail -n 1)
awk -v t="$slowest" 'BEGIN { exit !(t >= 3 && t < 10) }' || fail "the test that sleeps was stopped after $slowest s (its limit: 3 s)"
has cpack 'CPack: - package: /proj/pkg/proj-1\.0\.tar\.gz generated\.$' "cpack did not make pkg/proj-1.0.tar.gz"
for name in bin/prog lib/libutil.a include/util.h; do
    has tar "^x proj-1\\.0/$name\$" "cmake -E tar xvf did not unpack $name from cpack's package"
done
has tar '^prog: 42$' "the program unpacked from cpack's package by cmake -E tar did not run"
sums() { part tar | sed -nE "s#^([0-9a-f]{64})  $1\$#\1#p"; }
for pair in "unpacked/proj-1.0/bin/prog out/prog" "unpacked/proj-1.0/lib/libutil.a out/libutil.a"; do
    unpacked=$(sums "${pair% *}")
    [ -n "$unpacked" ] && [ "$unpacked" = "$(sums "${pair#* }")" ] \
        || fail "cmake -E tar: ${pair% *} is not the same as ${pair#* } (sha256: $unpacked, $(sums "${pair#* }"))"
done
[ "$(sums unpacked/proj-1.0/include/util.h)" = "$(sha256sum "$WORK/util.h" | cut -d' ' -f1)" ] \
    || fail "cmake -E tar: the unpacked util.h is not the one put on the disk"
has tar ' made/copy\.h$' "cmake -E tar tvf did not list made/copy.h in the tar.xz it made"
grep -aE '"(cmake|ctest|cpack|ninja|tcc|sh)" killed' "$WORK/log" && fail "cmake, ctest, cpack, ninja, tcc or sh was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" proj/out/build.ninja > "$WORK/build.ninja" || fail "cmake wrote no build.ninja"
grep -q '^# This file contains all the build statements describing the' "$WORK/build.ninja" || fail "proj/out/build.ninja is not CMake's"
"$TFSTOOL" get "$DISK" proj/out/CMakeCache.txt > "$WORK/CMakeCache.txt" || fail "cmake wrote no CMakeCache.txt"
grep -Eq '^CMAKE_C_COMPILER:[A-Z]+=/bin/tcc$' "$WORK/CMakeCache.txt" || fail "the cache does not name tcc"
grep -Eq '^CMAKE_AR:FILEPATH=/bin/tcc$' "$WORK/CMakeCache.txt" || fail "the cache does not name tcc as the archiver"
"$TFSTOOL" get "$DISK" proj/pkg/proj-1.0.tar.gz > "$WORK/proj-1.0.tar.gz" || fail "cpack's package is not on the disk"
tar -tzf "$WORK/proj-1.0.tar.gz" > "$WORK/listed" || fail "the host's tar cannot read cpack's package"
for name in proj-1.0/bin/prog proj-1.0/lib/libutil.a proj-1.0/include/util.h; do
    grep -qx "$name" "$WORK/listed" || fail "cpack's package has no $name (it has: $(tr '\n' ' ' < "$WORK/listed"))"
done
mkdir -p "$WORK/unpacked" && tar -xzf "$WORK/proj-1.0.tar.gz" -C "$WORK/unpacked" || fail "the host's tar cannot unpack cpack's package"
cmp -s "$WORK/unpacked/proj-1.0/include/util.h" "$WORK/util.h" || fail "util.h in cpack's package is not the one put on the disk"

# What libarchive wrote on TheTaaJ, read by the host's tools: cmake -E
# tar's tar.xz and zip, and file(ARCHIVE_CREATE)'s tar.gz, tar.xz, zip
# (and tar.zst if the host has zstd).
mkdir -p "$WORK/made" || fail "cannot make $WORK/made"
"$TFSTOOL" get "$DISK" proj/made.tar.xz > "$WORK/made/made.tar.xz" || fail "cmake -E tar cJf made no made.tar.xz"
tar -xJf "$WORK/made/made.tar.xz" -C "$WORK/made" && cmp -s "$WORK/made/made/copy.h" "$WORK/util.h" \
    || fail "the host's tar cannot unpack cmake -E tar's made.tar.xz, or its copy.h is not util.h"
"$TFSTOOL" get "$DISK" proj/made.zip > "$WORK/made/made.zip" || fail "cmake -E tar --format=zip made no made.zip"
python3 -I -c 'import sys, zipfile; sys.stdout.buffer.write(zipfile.ZipFile(sys.argv[1]).read("made/copy.h"))' "$WORK/made/made.zip" \
    | cmp -s - "$WORK/util.h" || fail "the host's zipfile cannot read made/copy.h from cmake -E tar's made.zip, or it is not util.h"
extensions="tar.gz tar.xz tar.bz2"
command -v zstd > /dev/null && extensions="$extensions tar.zst"
for extension in $extensions zip; do
    "$TFSTOOL" get "$DISK" "proj/packed.$extension" > "$WORK/made/packed.$extension" || fail "file(ARCHIVE_CREATE) left no packed.$extension"
    case $extension in
        zip) python3 -I -c 'import sys, zipfile; sys.stdout.buffer.write(zipfile.ZipFile(sys.argv[1]).read("tree/sub/b.txt"))' "$WORK/made/packed.zip" ;;
        *) tar -xOf "$WORK/made/packed.$extension" tree/sub/b.txt ;;
    esac > "$WORK/made/b.$extension" || fail "the host cannot read tree/sub/b.txt from file(ARCHIVE_CREATE)'s packed.$extension"
    [ "$(wc -l < "$WORK/made/b.$extension")" = 200 ] && [ "$(sort -u "$WORK/made/b.$extension")" = "TheTaaJ packs and unpacks this line." ] \
        || fail "tree/sub/b.txt in packed.$extension is not the 200 lines written"
done

echo "cmake on TheTaaJ ($ARCH) configured a project with tcc (TinyCC) - a static library (tcc -ar) and a program linked with it - ninja built it and it ran; ctest ran its three tests $CTEST_RUNS times (one failed and one timed out, as they should; slowest stop ${slowest} s), cpack packed it, cmake -E tar unpacked it there and its program ran (the host's tar read it too); file(ARCHIVE_*) in seven formats, cmake -E tar's tar.xz and zip read back by the host; cmake --version, --help, -P (an https download refused, a file:// one copied) and -E too"
