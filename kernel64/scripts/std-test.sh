#!/bin/sh
# std-test.sh - Rust's std on TheTaaJ (TheTaaJ J15): a program built
# with std for TheTaaJ (ports/rust/hello, rusthello) run on it:
#
#   with programs rusthello   files, directories, the environment and
#                             the program's own file, four threads,
#                             mutexes, channels, a condition's time limit
#                             (the monotonic clock), sleep and the time
#                             of day, the processors, and a child started
#                             with Command (posix_spawn): its arguments,
#                             environment, output and exit code
#
#   usage: std-test.sh ARCH IMAGE DISK LOG PROGRAM
#
# DISK is a test disk; PROGRAM is put on it as /bin/rusthello.
#
# With DYN_PROGRAM (K216 step 7, k216-shared-7: `make std64-test` sets
# it), rusthello built -C prefer-dynamic against Rust's std as a shared
# library goes on too, as /bin/drusthello, and runs the same checks:
#
#   with programs sh -c drusthello
#                             started by sh, whose posix_spawn asks
#                             imaged: linked ahead of time with
#                             /system/lib's STD_SO (libstd-HASH.so, the
#                             rust-std package), libc.so and libunwind.so;
#                             its child (Command, itself) too, from the
#                             image imaged kept
#   ... TAAJ_SPAWN_TIMES      both started twice, timed, for the journal
#
# With LATE_PROGRAM too (k261-macros-1), rustlate goes on as
# /bin/rustlate - std inside, libc.so and libunwind.so shared, the shape
# of rustc - and loads liblatea.so and liblateb.so (the rust-late
# package), Rust libraries built against STD_SO, as rustc loads
# proc-macros:
#
#   with programs sh -c rustlate
#                             each library's thread-locals, std's and
#                             latea's named from lateb's later image, a
#                             panic caught inside each, from three threads
#
# The disk must have the libc, libunwind and rust-std packages in use
# (the Makefile puts them there), and rust-late for LATE_PROGRAM.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PROGRAM=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
[ -f "$PROGRAM" ] || fail "no program at $PROGRAM"
"$TFSTOOL" put "$DISK" bin/rusthello "$PROGRAM" > /dev/null || fail "cannot put rusthello on the disk"
DYN=""
if [ -n "${DYN_PROGRAM:-}" ]; then
    [ -f "$DYN_PROGRAM" ] || fail "no program at $DYN_PROGRAM"
    [ -n "${STD_SO:-}" ] || fail "DYN_PROGRAM, and no STD_SO (the shared std's name)"
    "$TFSTOOL" put "$DISK" bin/drusthello "$DYN_PROGRAM" > /dev/null || fail "cannot put drusthello on the disk"
    DYN="$(keys 'echo == dynamic ==') ret ~ $(keys "with programs sh -c 'drusthello; echo drusthello \$?'") ret ~~"
    DYN="$DYN $(keys 'echo == timed ==') ret ~ $(keys "with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; rusthello child a; drusthello child a; rusthello child a; drusthello child a'") ret ~"
fi

LATE=""
if [ -n "${LATE_PROGRAM:-}" ]; then
    [ -n "$DYN" ] || fail "LATE_PROGRAM, and no DYN_PROGRAM"
    [ -f "$LATE_PROGRAM" ] || fail "no program at $LATE_PROGRAM"
    "$TFSTOOL" put "$DISK" bin/rustlate "$LATE_PROGRAM" > /dev/null || fail "cannot put rustlate on the disk"
    LATE="$(keys 'echo == late ==') ret ~ $(keys "with programs sh -c 'rustlate; echo rustlate \$?'") ret ~~"
fi

KEYS="see:[shell],ready $(keys 'with programs rusthello') ret see~~:[rusthello] $DYN $LATE $(keys 'echo == end ==') ret ~"
echo "Booting $ARCH: Rust's std, from a program (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 180 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$KEYS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180 > /dev/null 2> "$LOG.err"
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { grep -aEq "$1" "$LOG.text" || fail "$2"; }

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aq '^\[rusthello\] FAILED' "$LOG.text" && fail "$(grep -a '^\[rusthello\] FAILED' "$LOG.text" | head -1)"
grep -aq 'panicked at' "$LOG.text" && fail "a Rust program panicked: $(grep -a -A1 'panicked at' "$LOG.text" | tail -1)"
if [ -z "$DYN" ]; then
    has '"/bin/rusthello" exited with code 7' "the child Command started did not end with its code"
    has '^\[rusthello\] [0-9]+ checks, all passed$' "rusthello's checks did not all pass"
    grep -a '^\[rusthello\] ' "$LOG.text"
else
    # The static program's lines are those before the dynamic part.
    awk '/== dynamic ==$/ { exit } { print }' "$LOG.text" > "$LOG.static"
    awk '/== dynamic ==$/ { on = 1 } on' "$LOG.text" > "$LOG.dynamic"
    grep -aq '"/bin/rusthello" exited with code 7' "$LOG.static" || fail "the child Command started did not end with its code"
    STATIC=$(grep -aE '^\[rusthello\] [0-9]+ checks, all passed$' "$LOG.static" | head -1)
    [ -n "$STATIC" ] || fail "rusthello's checks did not all pass"
    grep -a '^\[rusthello\] ' "$LOG.static"
    USED=$(grep -ao '\[packages\] in use at /system: .*' "$LOG.text" | tail -1)
    for package in libc libunwind rust-std; do
        echo "$USED" | grep -q "[:,] $package [0-9]" || fail "the package $package is not in use (${USED:-no line})"
    done
    grep -aEq "\[imaged\] linked /bin/drusthello with $STD_SO, libc\.so, libunwind\.so ahead of time" "$LOG.dynamic" ||
        fail "imaged did not link drusthello with $STD_SO, libc.so and libunwind.so: $(grep -a 'imaged' "$LOG.dynamic" | head -3)"
    # The same checks, all passed, from the shared std.
    DYNAMIC=$(grep -aE '^\[rusthello\] [0-9]+ checks, all passed$' "$LOG.dynamic" | head -1)
    [ -n "$DYNAMIC" ] || fail "drusthello's checks did not all pass: $(grep -a '^\[rusthello\] FAILED' "$LOG.dynamic" | head -3)"
    [ "$DYNAMIC" = "$STATIC" ] || fail "drusthello said \"$DYNAMIC\", rusthello \"$STATIC\""
    grep -aq '^drusthello 0$' "$LOG.dynamic" || fail "drusthello did not exit with 0"
    grep -aq '"/bin/drusthello" exited with code 7' "$LOG.dynamic" || fail "drusthello's child (itself, through Command) did not end with its code"
    grep -aq '\[imaged\] /bin/drusthello from its kept image' "$LOG.dynamic" || fail "imaged did not start drusthello from its kept image"
    # For the journal: the image's pages and the starts.
    grep -a '\[imaged\] linked /bin/drusthello' "$LOG.dynamic" | sed 's/^/std-test: /'
    awk '/== timed ==$/ { on = 1 } on' "$LOG.dynamic" | grep -a 'spawn times:\|\[imaged\]' | sed 's/^/std-test: /'
    echo "$ARCH: rusthello with Rust's std as a shared library ($STD_SO), linked ahead of time by imaged: $DYNAMIC"
fi
if [ -n "$LATE" ]; then
    awk '/== late ==$/ { on = 1 } on' "$LOG.text" > "$LOG.late"
    grep -a '^\[rustlate\] \|\[imaged\] linked liblate' "$LOG.late" | sed 's/^/std-test: /'
    grep -aq '^\[rustlate\] FAILED' "$LOG.late" && fail "rustlate: $(grep -a '^\[rustlate\] FAILED' "$LOG.late" | head -3)"
    grep -aEq "\[imaged\] linked liblatea\.so for a running process, .*with \[$STD_SO\]" "$LOG.late" ||
        fail "imaged did not link liblatea.so with $STD_SO for rustlate: $(grep -a 'imaged' "$LOG.late" | head -3)"
    grep -aEq '\[imaged\] linked liblateb\.so for a running process, .*with \[\]' "$LOG.late" ||
        fail "imaged did not link liblateb.so against the images before it: $(grep -a 'imaged\|liblateb' "$LOG.late" | head -3)"
    LATE_DONE=$(grep -aE '^\[rustlate\] [0-9]+ checks, all passed$' "$LOG.late" | head -1)
    [ -n "$LATE_DONE" ] || fail "rustlate's checks did not all pass"
    grep -aq '^rustlate 0$' "$LOG.late" || fail "rustlate did not exit with 0"
    echo "$ARCH: Rust libraries loaded later into a program with std inside (the shape of rustc and its proc-macros): $LATE_DONE"
fi
echo "$ARCH: a Rust program with std - files, the environment, threads, time, a child process - on TheTaaJ"
