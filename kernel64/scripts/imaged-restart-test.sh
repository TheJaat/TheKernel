#!/bin/sh
# imaged-restart-test.sh - prepared images survive what happens to imaged
# and to the libraries (K216 step 7, docs/shared-libraries.md §7):
#
#   usage: imaged-restart-test.sh ARCH IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk, with TEST_LIBC_PACKAGE=yes: the
# base libc package in use, the build's key trusted, sh, service, pkg and
# memuser in /bin and signed). From the environment:
#   C_DIR     the C build directory: dynamic/chello and dynamic/dynwait,
#             linked with libc.so (tools/build-libc-so.sh), and libc.so
#   SIGNING   the build's key (its .seed signs the upgrade's package)
#   PKGTOOL   pkgtool
#   LIBC_PKG  the base libc package on DISK (its name gives the version)
#
# Put on DISK here: dchello and dynwait, and libc-next.pkg - libc's
# package again, a major version up, signed by the build's key, whose
# libc.so is the same library with 16 bytes after its end: a different
# file, so a different signed hash, as a real upgrade's.
#
# TheTaaJ runs, each in `with programs sh -c '...'` (sh in /bin, signed):
#
#   == first ==     dchello twice: linked with libc.so and kept, then
#                   started from the image kept
#   == restart ==   `service restart imaged`, dchello: the new imaged
#                   has kept nothing, links it again, it runs
#   == stopped ==   `service stop imaged`: chello (static) starts as
#                   always, dchello cannot (no image: ENOEXEC after libc's
#                   wait), and nothing hangs
#   == started ==   `service start imaged`, dchello: runs again
#   == upgrade ==   dynwait in the background (started from an image of
#                   the old libc.so), dchello from its kept image, then
#                   `pkg add /libc-next.pkg`: libc's new version in use;
#                   dchello again - its old image put out, linked with the
#                   new libc.so, runs; then the file dynwait waits for,
#                   and dynwait, still on the old pages, finishes right
#   == pressure ==  dchello (kept again), then `memuser hold &` takes
#                   memory until the kernel says it runs low: imaged lets
#                   every kept image and library go; the holder ended,
#                   dchello is linked again on demand, and runs
#
# Not judged: how long each part took (printed for the journal).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
C_DIR=${C_DIR:?the C build directory, with libc.so and dynamic/}
SIGNING=${SIGNING:?the key of the build, which signs the upgraded libc package}
LIBC_PKG=${LIBC_PKG:?the base libc package on the disk}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
for file in libc.so dynamic/chello dynamic/dynwait; do
    [ -f "$C_DIR/$file" ] || fail "no $C_DIR/$file (make libc-shared64 or libc-shared-aarch64)"
done
[ -f "$SIGNING.seed" ] || fail "no $SIGNING.seed"
LIBC_VERSION=$(basename "$LIBC_PKG" .pkg)
LIBC_VERSION=${LIBC_VERSION#libc-}
NEXT=$((${LIBC_VERSION%%.*} + 1)).0.0

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

# The upgrade: the same three files as the base package (the Makefile's
# libc-package), libc.so with 16 bytes after its end - nothing reads
# past an ELF file's last section header, so it links and runs as
# before, but its SHA-256, and so the hash its package is signed with,
# is new.
cp "$C_DIR/libc.so" "$WORK/libc.so" && printf 'shlib-13 upgrade' >> "$WORK/libc.so" || fail "cannot make the upgraded libc.so"
"$PKGTOOL" pack "$WORK/libc-next.pkg" --key "$SIGNING.seed" --name libc --version "$NEXT" \
    --summary "the C library for dynamic programs (imaged-restart-test's upgrade)" --dir lib \
    --file "lib/libc.so=$WORK/libc.so" --file "lib/libc_nonshared.a=$C_DIR/libc_nonshared.a" \
    --file "lib/library_note.o=$C_DIR/pic/library_note.o" > "$WORK/pack.log" 2>&1 \
    || fail "cannot pack the upgraded libc package (see $WORK/pack.log)"

put() {
    "$TFSTOOL" rm "$DISK" "$1" > /dev/null 2>&1
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
put dchello "$C_DIR/dynamic/chello"
put dynwait "$C_DIR/dynamic/dynwait"
put libc-next.pkg "$WORK/libc-next.pkg"

steps="see~~:in,use,at,/system: $(keys 'echo == first ==') ret ~ $(keys "with programs sh -c 'dchello; echo first \$?; dchello; echo again \$?'") ret ~~"
steps="$steps $(keys 'echo == restart ==') ret ~ $(keys 'service restart imaged') ret ~~ see~~:[imaged],ready"
steps="$steps $(keys "with programs sh -c 'dchello; echo restarted \$?'") ret ~~"
steps="$steps $(keys 'echo == stopped ==') ret ~ $(keys 'service stop imaged') ret ~~"
steps="$steps $(keys "with programs sh -c 'chello; echo static \$?; dchello; echo stopped \$?'") ret ~~"
steps="$steps $(keys 'echo == started ==') ret ~ $(keys 'service start imaged') ret ~~"
steps="$steps $(keys "with programs sh -c 'dchello; echo started \$?'") ret ~~"
steps="$steps $(keys 'echo == upgrade ==') ret ~"
# `read go` after `pkg add`: pkg's "in use" is said when the list is
# written; the packages service takes the new tree on its next look
# (its watch, then 0.2 s for the rest of the change), and a dchello
# run before that was linked with the old libc.so again (m4-all-1's
# night test, both machines). The line is typed only once packages
# has said the new version.
steps="$steps $(keys "with programs sh -c 'dynwait upgraded & dchello; echo before \$?; pkg add /libc-next.pkg; echo added \$?; read go; dchello; echo after \$?; echo yes > upgraded; wait \$!; echo waited \$?'") ret"
steps="$steps see~~:in,use,at,/system:,libc,$NEXT $(keys go) ret ~~"
steps="$steps $(keys 'echo == pressure ==') ret ~ $(keys "with programs sh -c 'dchello; echo kept \$?'") ret ~~"
steps="$steps $(keys 'memuser hold &') ret ~ see~~:memory,low see~~:[imaged],memory,runs,low $(keys 'kill %1') ret ~~"
steps="$steps $(keys "with programs sh -c 'dchello; echo rebuilt \$?'") ret ~~"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH with 256 MiB to restart and stop imaged, upgrade libc under a running program, and run memory low (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=256M KEYS="$steps" SLOTS=3 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
else
    MEMORY=256M DISK="$DISK" SMP=2 SLOTS=3 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
fi

tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    # Less a prompt first on the line: a background program's line comes
    # after it (memuser's, aarch64, m4-all-1's night test).
    part "$1" | sed 's/^taaj:[^>]*> //' | grep -aEq "$2" || fail "$3"
}

grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$WORK/log" && fail "the kernel stopped"
# Not anchored, here and below: a typed key's echo may come first on a
# log line (aarch64, m4-all-1's night test).
grep -aq '\[imaged\] ready' "$WORK/log" || fail "imaged did not start"
grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
# Not anchored: a typed key's echo may land first on the line.
USED=$(grep -ao '\[packages\] in use at /system: .*' "$WORK/log" | head -1)
case "$USED" in *"libc $LIBC_VERSION"*) ;; *) fail "libc $LIBC_VERSION was not in use at the start (${USED:-no line})" ;; esac

# Kept, then taken (cache.rs).
has first '\[imaged\] linked /dchello with libc\.so ahead of time: .*, kept$' "imaged did not link and keep dchello's image"
has first '^first 0$' "dchello did not run"
has first '\[imaged\] /dchello from its kept image' "the second dchello was not started from the image kept"
has first '^again 0$' "dchello, from its kept image, did not run"

# A new imaged: nothing kept, everything made again on demand.
[ "$(grep -ac '\[imaged\] ready' "$WORK/log")" -ge 3 ] || fail "imaged was not started three times (the boot, the restart, the start)"
has restart '\[imaged\] linked /dchello with libc\.so ahead of time' "the restarted imaged did not link dchello again"
has restart '^restarted 0$' "dchello did not run after imaged's restart"

# Stopped: a static program never needs it; a dynamic one is refused,
# not left waiting.
has stopped '^static 0$' "chello, static, did not start while imaged was stopped"
has stopped '^stopped [1-9][0-9]*$' "dchello did not fail while imaged was stopped (or sh did not go on)"
part stopped | grep -aq '\[imaged\] linked /dchello' && fail "dchello was linked while imaged was stopped"
has started '^started 0$' "dchello did not run once imaged was started again"

# The upgrade.
has upgrade '^dynwait: started' "dynwait did not start"
has upgrade '^before 0$' "dchello did not run before the upgrade"
has upgrade '^added 0$' "pkg add did not put the new libc package in use"
grep -aq "\\[packages\\] in use at /system: .*libc $NEXT" "$WORK/log" || fail "libc $NEXT was not in use at /system after pkg add"
has upgrade '\[imaged\] /dchello: 1 kept image\(s\) of it put out' "dchello's image of the old libc.so was not put out after the upgrade"
has upgrade '\[imaged\] linked /dchello with libc\.so ahead of time: .*, kept$' "dchello was not linked with the new libc.so and kept"
has upgrade '^after 0$' "dchello did not run with the new libc.so"
has upgrade '^dynwait: still right after the upgrade' "dynwait, started before the upgrade, did not finish right: $(part upgrade | grep -a '^dynwait:' | tail -1)"
has upgrade '^waited 0$' "dynwait did not exit 0"

# Memory low: the cache let go, and made again.
has pressure '^kept 0$' "dchello did not run before memory ran low"
has pressure '^memuser: holding [0-9]+ MiB, memory low' "memuser did not run memory low"
has pressure '\[imaged\] memory runs low: [1-9][0-9]* kept images' "imaged did not let its kept images go when memory ran low"
has pressure '\[imaged\] linked /dchello with libc\.so ahead of time' "dchello was not linked again after its image was let go"
has pressure '^rebuilt 0$' "dchello did not run after its image was let go"

grep -aE '"(dchello|dynwait|chello|sh)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
grep -a '\] sh is not signed' "$WORK/log" && fail "sh, in /bin and signed, was refused its manifest (K106)"

grep -ao '\[imaged\].*' "$WORK/log" | sed 's/^/imaged-restart-test: /'
echo "imaged on TheTaaJ ($ARCH): restarted and stopped without a static start failing, libc upgraded under a running program that finished on its old pages while new starts got the new one, and its images let go when memory ran low and made again on demand"
