#!/bin/sh
# cxx-test.sh - C++ on TheTaaJ: programs cross-compiled with LLVM's
# C++ runtimes (libunwind, libc++abi, libc++ - tools/build-cxx.sh) run
# there.
#
#   usage: cxx-test.sh ARCH IMAGE DISK LOG BIN_DIR
#
#   ARCH     x86_64 or aarch64
#   IMAGE    the ISO (x86_64) or the kernel image (aarch64)
#   DISK     the disk to make and boot with
#   BIN_DIR  where the C++ programs for ARCH were built
#
# The steps:
#
# Before booting: cxxlib's thread_local variable is ELF TLS (readelf).
#
#   cxxlib                     every check of the runtime and the library:
#                              exceptions through frames with destructors,
#                              rethrow, std::exception_ptr, bad_alloc;
#                              virtual functions, dynamic_cast, typeid;
#                              over-aligned new; strings, containers,
#                              algorithms, streams, locales by name,
#                              <format>, <regex>, ...
#                              "c++: N checks, all passed" - and after
#                              main, a destructor's last words
#   cxxlib throw               nobody catches it: std::terminate says
#                              what it was, and abort ends it: SIGABRT
#   cxxhello pear apple pear fig
#                              the first C++ program, its usual lines
#   cxxhello antidisestablishmentarianism
#                              an exception thrown and caught
#   with files cxxfs           <filesystem> on TheTaaJ's files,
#                              std::random_device and wide characters
#                              (J40): "c++ files: N checks, all passed"
#   echo done
#
# With DYN_DIR set (K216 step 7, k216-shared-7: `make cxx64-test` sets
# it), the same programs linked with libc++.so (DYN_DIR, from
# `make cxx-shared64`) run too, on a disk that has the libc, libunwind
# and libc++ packages in use (LIBC_PKG, UNWIND_PKG, CXX_PKG, signed by
# the build's key BUILD_PUB) - started by sh (SH), whose posix_spawn asks
# imaged, which links each with /system/lib's libraries ahead of time.
# The Rust shell starts a program as its file, and a dynamic one is
# refused there. sh and top (TOP) go in /bin, signed by a key made for
# the test (K106), so `with programs` and top's manifest hold.
#
#   == dynamic ==   dcxxlib, dcxxlib throw, dcxxhello (both), dcxxfs:
#                   the same lines as the static programs say, from
#                   libc++.so: exceptions thrown through it and caught in
#                   the program (libunwind.so, through dl_iterate_phdr),
#                   std::terminate, its thread-locals, typeinfo
#   == new ==       cxxnew and dcxxnew: the program's own operator new
#                   is what libc++.so's code calls (not -Bsymbolic)
#   == timed ==     each started twice by sh with TAAJ_SPAWN_TIMES: the
#                   static and the shared program's starts, for the journal
#   == held ==      two of each, held, and `top -n 1`: their memory
#
# imaged's line for each dynamic program says how many of its image's
# pages are the libraries' own (shared by every process that maps them)
# and how many its own; all are printed for the journal.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
BIN_DIR=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() { # in the static part of the log (STATIC_LOG, below)
    grep -aEq "$1" "${STATIC_LOG:-$LOG}" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# Real thread-local storage, not emulated (entry 104): in cxxlib's
# object per_thread is a TLS symbol, and nothing calls __emutls.
READELF=$(command -v llvm-readelf || ls /usr/bin/llvm-readelf-* 2>/dev/null | sort -V | tail -1)
if [ -n "$READELF" ]; then
    "$READELF" -s "$BIN_DIR/cxxlib.o" | grep -Eq 'TLS .*per_thread' \
        || fail "cxxlib's thread_local variable is not ELF thread-local storage"
    "$READELF" -s "$BIN_DIR/cxxlib.o" | grep -q '__emutls' && fail "cxxlib still uses emulated TLS (__emutls)"
fi

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
if [ -z "${DYN_DIR:-}" ]; then
    "$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 4M "$DISK" || fail "cannot make the disk"
else
    # The packages (2.5 MB on x86_64) and a second copy of each program.
    "$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
fi
for program in cxxlib cxxhello cxxfs; do
    put "$program" "$BIN_DIR/$program"
done

if [ -n "${DYN_DIR:-}" ]; then
    PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
    for need in SH TOP LIBC_PKG UNWIND_PKG CXX_PKG BUILD_PUB; do
        eval "value=\${$need:-}"
        # shellcheck disable=SC2154 # set by the eval
        [ -n "$value" ] && [ -f "$value" ] || fail "DYN_DIR is set, and $need is not a file (${value:-unset})"
    done
    for program in cxxlib cxxhello cxxfs cxxnew; do
        [ -f "$DYN_DIR/$program" ] || fail "no $DYN_DIR/$program (make cxx-shared64 or cxx-shared-aarch64)"
    done
    [ -f "$BIN_DIR/cxxnew" ] || fail "no $BIN_DIR/cxxnew (make cxx64 or cxx-aarch64)"
    WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
    rm -rf "$WORK" && mkdir -p "$WORK" || fail "cannot make $WORK"
    version() { v=$(basename "$1" .pkg); echo "${v#"$2"-}"; }
    LIBC_VERSION=$(version "$LIBC_PKG" libc)
    UNWIND_VERSION=$(version "$UNWIND_PKG" libunwind)
    CXX_VERSION=$(version "$CXX_PKG" libc++)
    "$PKGTOOL" key "$WORK/trusted" > /dev/null || fail "cannot make the test's key"
    "$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make bin on the disk"
    put bin/sh "$SH"
    put bin/top "$TOP"
    "$PKGTOOL" sign-bin "$WORK/signed" --key "$WORK/trusted.seed" "$SH" "$TOP" > /dev/null || fail "cannot sign sh and top"
    put bin/signed "$WORK/signed"
    for program in cxxlib cxxhello cxxfs cxxnew; do
        put "d$program" "$DYN_DIR/$program"
    done
    put cxxnew "$BIN_DIR/cxxnew"
    for dir in packages packages/trusted; do
        "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null || fail "cannot make $dir on the disk"
    done
    put packages/trusted/test.pub "$WORK/trusted.pub"
    put packages/trusted/build.pub "$BUILD_PUB"
    put "packages/libc-$LIBC_VERSION.pkg" "$LIBC_PKG"
    put "packages/libunwind-$UNWIND_VERSION.pkg" "$UNWIND_PKG"
    put "packages/libc++-$CXX_VERSION.pkg" "$CXX_PKG"
    printf 'libc %s\nlibunwind %s\nlibc++ %s\n' "$LIBC_VERSION" "$UNWIND_VERSION" "$CXX_VERSION" > "$WORK/active"
    put packages/active "$WORK/active"
fi

steps="$(keys 'cxxlib') ret ~~ $(keys 'cxxlib throw') ret ~"
steps="$steps $(keys 'cxxhello pear apple pear fig') ret ~ $(keys 'cxxhello antidisestablishmentarianism') ret ~"
steps="$steps $(keys 'with files cxxfs') ret ~"
if [ -n "${DYN_DIR:-}" ]; then
    steps="$steps $(keys 'echo == dynamic ==') ret ~ $(keys "with programs sh -c 'dcxxlib; echo dcxxlib \$?'") ret ~~"
    steps="$steps $(keys "with programs sh -c 'dcxxlib throw; echo dthrow \$?'") ret ~"
    steps="$steps $(keys "with programs sh -c 'dcxxhello pear apple pear fig; dcxxhello antidisestablishmentarianism; echo dcxxhello \$?'") ret ~"
    steps="$steps $(keys "with programs sh -c 'dcxxfs; echo dcxxfs \$?'") ret ~"
    steps="$steps $(keys 'echo == new ==') ret ~ $(keys "with programs sh -c 'cxxnew; echo cxxnew \$?; dcxxnew; echo dcxxnew \$?'") ret ~"
    steps="$steps $(keys 'echo == timed ==') ret ~ $(keys "with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; cxxnew; dcxxnew; cxxnew; dcxxnew; cxxnew; dcxxnew'") ret ~"
    steps="$steps $(keys 'time with programs sh -c cxxnew') ret ~ $(keys 'time with programs sh -c dcxxnew') ret ~"
    steps="$steps $(keys 'time with programs sh -c cxxnew') ret ~ $(keys 'time with programs sh -c dcxxnew') ret ~"
    steps="$steps $(keys 'echo == held ==') ret ~ $(keys "with programs sh -c 'cxxnew hold 20 & cxxnew hold 20 & dcxxnew hold 20 & dcxxnew hold 20 & cxxnew hold 3'") ret ~"
    steps="$steps $(keys 'top -n 1') ret ~ $(keys 'echo == end ==') ret ~"
fi
steps="$steps $(keys 'echo done') ret ~"

# The boot's time limit, in seconds: longer with the dynamic part (its
# held programs alone wait 20).
LIMIT=40
[ -z "${DYN_DIR:-}" ] || LIMIT=150
echo "Booting $ARCH to run C++ programs (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" "$LIMIT"
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" "$LIMIT"
fi

# With the dynamic programs, the static ones' checks read only what came
# before them: the same lines from libc++.so must not stand in for these.
if [ -n "${DYN_DIR:-}" ]; then
    STATIC_LOG=$WORK/static
    tr -d '\r' < "$LOG" | awk '/== dynamic ==$/ { exit } { print }' > "$STATIC_LOG"
fi
said '\[shell\] line: "cxxlib"' "the keys did not reach the shell"
said '^c\+\+: [0-9]+ checks, all passed' "cxxlib did not pass its checks"
grep -a "cxxlib: FAILED" "$LOG" && fail "cxxlib failed checks"
said '^c\+\+: the objects outside main were destroyed' "the destructors of the objects outside main did not run at exit"
said '"cxxlib" exited with code 0' "cxxlib did not exit with 0"
said "^libc\+\+abi: terminating due to uncaught exception of type std::runtime_error: nobody catches this" \
    "an uncaught exception did not say what it was"
said '"cxxlib" ended by signal 6 \(SIGABRT\)' "an uncaught exception did not end the program by abort's SIGABRT"
said '^Hello from C\+\+' "cxxhello did not say hello"
said '^c\+\+ files: [0-9]+ checks, all passed' "cxxfs did not pass its checks (<filesystem>, random_device, wide characters)"
grep -a "cxxfs: FAILED" "$LOG" && fail "cxxfs failed checks"
said '^4 words, 3 different, in order: apple fig pear pear' "cxxhello did not sort its words"
said '^pear 2, apple 1, fig 1' "cxxhello did not count its words"
said '^caught: no word may be longer than 12 letters, and "antidisestablishmentarianism" is 28' \
    "cxxhello did not catch its exception"
grep -aq '\[shell\] line: "echo done"' "$LOG" || fail "the shell did not get its keys back"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
count=$(grep -aEo '^c\+\+: [0-9]+ checks' "$LOG" | head -1 | grep -Eo '[0-9]+')
if [ -n "${DYN_DIR:-}" ]; then
    tr -d '\r' < "$LOG" > "$WORK/log"
    part() { # part NAME: the lines after "== NAME ==", up to the next mark (imaged-test.sh's)
        awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
    }
    has() { # has NAME PATTERN WHY
        part "$1" | grep -aEq "$2" || fail "$3"
    }
    grep -aq '^== end ==$' "$WORK/log" || fail "the steps with libc++.so did not all run"
    USED=$(grep -ao '\[packages\] in use at /system: .*' "$WORK/log" | tail -1)
    for package in "libc $LIBC_VERSION" "libunwind $UNWIND_VERSION" "libc++ $CXX_VERSION"; do
        case "$USED" in *"$package"*) ;; *) fail "the package $package is not in use (${USED:-no line})" ;; esac
    done
    # The same checks, the same count, from libc++.so as from libc++.a.
    DCOUNT=$(part dynamic | grep -aEo '^c\+\+: [0-9]+ checks, all passed' | grep -Eo '[0-9]+')
    [ -n "$DCOUNT" ] || fail "dcxxlib (libc++.so) did not pass its checks: $(part dynamic | grep -a 'FAILED' | head -3)"
    [ "$DCOUNT" = "$count" ] || fail "dcxxlib (libc++.so) passed $DCOUNT checks, cxxlib (libc++.a) $count"
    part dynamic | grep -a 'cxxlib: FAILED' && fail "dcxxlib failed checks"
    has dynamic '\[imaged\] linked /dcxxlib with libc\+\+\.so, libunwind\.so, libc\.so ahead of time' "imaged did not link dcxxlib with libc++.so, libunwind.so and libc.so"
    has dynamic '^c\+\+: the objects outside main were destroyed' "dcxxlib's destructors after main did not run"
    has dynamic '^dcxxlib 0$' "dcxxlib did not exit with 0"
    has dynamic "^libc\+\+abi: terminating due to uncaught exception of type std::runtime_error: nobody catches this" \
        "an uncaught exception in dcxxlib did not say what it was"
    has dynamic '^dthrow [1-9][0-9]*$' "an uncaught exception in dcxxlib did not end it with a failure"
    has dynamic '^4 words, 3 different, in order: apple fig pear pear' "dcxxhello did not sort its words"
    has dynamic '^caught: no word may be longer than 12 letters, and "antidisestablishmentarianism" is 28' \
        "dcxxhello did not catch its exception (thrown in libc++.so's caller, unwound by libunwind.so)"
    has dynamic '^dcxxhello 0$' "dcxxhello did not exit with 0"
    has dynamic '^c\+\+ files: [0-9]+ checks, all passed' "dcxxfs did not pass its checks"
    has dynamic '^dcxxfs 0$' "dcxxfs did not exit with 0"
    has new '^cxxnew 0$' "cxxnew (libc++.a) did not exit with 0: $(part new | grep -a 'FAILED' | head -1)"
    has new '^dcxxnew 0$' "dcxxnew: libc++.so's allocations did not reach the program's operator new: $(part new | grep -a 'FAILED' | head -1)"
    [ "$(part new | grep -ac "^c++ new: the library's allocations reach the program's operator new")" -eq 2 ] ||
        fail "cxxnew and dcxxnew did not both say their operator new was called"
    has timed '\[imaged\] /dcxxnew from its kept image' "imaged did not start dcxxnew from its kept image"
    has held 'cxxnew' "top did not show the held programs"
    grep -aE '"(sh|dcxx[a-z]*|cxxnew)" killed' "$WORK/log" && fail "a program was killed"
    grep -a '\] sh is not signed\|\] top is not signed' "$WORK/log" && fail "sh or top, in /bin and signed, was refused its manifest (K106)"
    # For the journal: the images' pages, the starts, the memory.
    grep -a '\[imaged\] linked /d' "$WORK/log" | sed 's/^/cxx-test: /'
    part timed | grep -a 'spawn times:\|\[imaged\]\|took' | sed 's/^/cxx-test: /'
    grep -a 'took [0-9]' "$WORK/log" | sed 's/^/cxx-test: /'
    part held | grep -a 'cxxnew\|MEM\|memory' | sed 's/^/cxx-test: /'
    echo "C++ with libc++.so ($ARCH): dcxxlib's $DCOUNT checks passed, as cxxlib's; exceptions through libunwind.so; the program's own operator new from libc++.so's code"
fi
echo "C++ on TheTaaJ ($ARCH): cxxlib's $count checks passed, the destructors ran after main, an uncaught exception ended in std::terminate, cxxhello sorted, counted and caught"
exit 0
