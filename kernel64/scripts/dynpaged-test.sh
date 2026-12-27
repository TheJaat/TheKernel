#!/bin/sh
# dynpaged-test.sh - linked programs paged in from their files
# (j29-paged-2), on both CPUs:
#
#   usage: dynpaged-test.sh ARCH IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk, with TEST_LIBC_PACKAGE=yes: the
# base libc package in use, the build's key trusted, sh and pkg in /bin
# and signed). From the environment:
#   C_DIR     the C build directory: dynamic/dynbig, linked with libc.so
#             and dynamic/libbig.so (tools/build-libc-so.sh)
#   SIGNING   the build's key (its .seed signs the test's packages)
#   PKGTOOL   pkgtool
#
# Put on DISK here: dynbig; bigso 1.0.0 in use (lib/libbig.so, 6 MiB of
# constants: past one MAP, so imaged maps it paged from packages); and
# /bigso-2.0.0.pkg - the same library with its marker word changed, as a
# real upgrade's bytes would be.
#
# TheTaaJ runs, each in `with programs sh -c '...'` (sh in /bin, signed):
#
#   == timed ==     `dynbig time` twice, each timed by the shell's `time`
#                   (and libc's spawn times, and dynbig's own): imaged
#                   links it with libbig.so paged - its pages composed
#                   into the image, never read by imaged - then starts it
#                   from the image kept. Not the marker's page.
#   == upgrade ==   `dynbig wait upgraded` in the background (the image
#                   kept, of the first libbig.so), `pkg add
#                   /bigso-2.0.0.pkg`, dynbig again: linked with the
#                   second version, marker 2; then the file the first
#                   waits for: it reads its marker and pages nothing read
#                   before the upgrade - each asked of packages after it -
#                   and has the first version's, marker 1
#   == late ==      `dynbig late liblatedep.so` (k261-rest-1): a program
#                   linked with a big library loads another later - imaged
#                   links it against an image composed of libbig.so's file
#                   pages, which cannot be mapped: it reads it (MEMORY_READ
#                   of a mixed object); before, every such load was refused
#
# packages says, when each paged object of libbig.so is let go, how many
# of its pages were asked for and read ahead: fewer than it has.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
C_DIR=${C_DIR:?the C build directory, with dynamic/dynbig and dynamic/libbig.so}
SIGNING=${SIGNING:?the key of the build, which signs the test packages}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
for file in dynamic/dynbig dynamic/libbig.so dynamic/liblatedep.so; do
    [ -f "$C_DIR/$file" ] || fail "no $C_DIR/$file (make libc-shared64 or libc-shared-aarch64)"
done
[ -f "$SIGNING.seed" ] || fail "no $SIGNING.seed"

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

# The second version: the marker word (libbig.c's MARKER, three quarters
# into the table) made "BIGMARK2". Its old value is found once in the
# file, or the test cannot be made.
python3 -I - "$C_DIR/dynamic/libbig.so" "$WORK/libbig-2.so" <<'PY' || fail "cannot make libbig.so's second version"
import struct, sys
data = bytearray(open(sys.argv[1], "rb").read())
words = 6 << 17
marker = (words // 512 * 3 // 4) * 512
old = struct.pack("<Q", marker * 4097 + 11)
at = data.find(old)
assert at >= 0 and data.find(old, at + 1) < 0, "the marker word is not in the file once"
data[at:at + 8] = b"BIGMARK2"
open(sys.argv[2], "wb").write(data)
PY
for version in 1 2; do
    library=$C_DIR/dynamic/libbig.so
    [ "$version" = 2 ] && library=$WORK/libbig-2.so
    "$PKGTOOL" pack "$WORK/bigso-$version.0.0.pkg" --key "$SIGNING.seed" --name bigso --version "$version.0.0" \
        --summary "dynpaged-test's big library" --needs libc --dir lib --file "lib/libbig.so=$library" --file "lib/liblatedep.so=$C_DIR/dynamic/liblatedep.so" > "$WORK/pack.log" 2>&1 \
        || fail "cannot pack bigso $version.0.0 (see $WORK/pack.log)"
done

put() {
    "$TFSTOOL" rm "$DISK" "$1" > /dev/null 2>&1
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
put dynbig "$C_DIR/dynamic/dynbig"
put bigso-2.0.0.pkg "$WORK/bigso-2.0.0.pkg"
put packages/bigso-1.0.0.pkg "$WORK/bigso-1.0.0.pkg"
"$TFSTOOL" get "$DISK" packages/active > "$WORK/active" 2> /dev/null || fail "the disk has no packages/active (TEST_LIBC_PACKAGE=yes)"
grep -q '^libc ' "$WORK/active" || fail "libc is not in use on the disk"
echo "bigso 1.0.0" >> "$WORK/active"
put packages/active "$WORK/active"

# Timed by the shell's `time` (whole hundredths of a second), by libc's
# spawn times, and by dynbig itself (its reading of the table).
steps="see~~:in,use,at,/system: $(keys 'echo == timed ==') ret ~ $(keys "time with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; dynbig time; echo first \$?'") ret ~~"
steps="$steps $(keys "time with programs sh -c 'TAAJ_SPAWN_TIMES=1; export TAAJ_SPAWN_TIMES; dynbig time; echo second \$?'") ret ~~"
steps="$steps $(keys 'echo == upgrade ==') ret ~"
# `read go` after `pkg add`, typed once packages has said the new
# version is in use (imaged-restart-test says why).
steps="$steps $(keys "with programs sh -c 'dynbig wait upgraded & pkg add /bigso-2.0.0.pkg; echo added \$?; read go; dynbig; echo after \$?; echo yes > upgraded; wait \$!; echo waited \$?'") ret"
steps="$steps see~~:in,use,at,/system:,bigso,2.0.0 $(keys go) ret ~~"
# The old library's paged object is let go when the waiting dynbig's
# process is: that is held by the `sh -c` that waited for it, and that
# one by the native shell until its next line - so after `echo == end ==`,
# and waited for there, or on a fast CPU the boot ended before the line.
steps="$steps $(keys 'echo == end ==') ret see~~:its,paged,object,let,go ~"
steps="$steps $(keys 'echo == late ==') ret ~ $(keys "with programs sh -c 'dynbig late liblatedep.so; echo late \$?'") ret ~~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH: a linked program paged in from its big library, the library upgraded while it runs (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=512M KEYS="$steps" SLOTS=3 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
else
    MEMORY=512M DISK="$DISK" SMP=2 SLOTS=3 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
fi

tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | sed 's/^taaj:[^>]*> //' | grep -aEq "$2" || fail "$3"
}

grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$WORK/log" && fail "the kernel stopped"
grep -aq '\[imaged\] ready' "$WORK/log" || fail "imaged did not start"
grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
USED=$(grep -ao '\[packages\] in use at /system: .*' "$WORK/log" | head -1)
case "$USED" in *"bigso 1.0.0"*) ;; *) fail "bigso 1.0.0 was not in use at the start (${USED:-no line})" ;; esac

# Linked with libbig.so paged: its pages composed into the image.
has timed '\[imaged\] linked /dynbig with libbig\.so, libc\.so ahead of time: .*, [1-9][0-9]* paged from their files, kept$' "imaged did not link dynbig with libbig.so paged (and keep it)"
has timed '^dynbig: marker not read, [0-9]+ of its [0-9]+ table pages read, 0 words wrong, in [0-9]+ us$' "dynbig did not read libbig.so right"
has timed '^first 0$' "dynbig did not exit 0"
has timed '\[imaged\] /dynbig from its kept image' "the second dynbig was not started from the image kept"
has timed '^second 0$' "dynbig, from its kept image, did not exit 0"

# The upgrade: the running one keeps the old bytes, the next start the new.
has upgrade '^dynbig: started' "dynbig wait did not start"
has upgrade '^added 0$' "pkg add did not put bigso 2.0.0 in use"
has upgrade '\[imaged\] linked /dynbig with libbig\.so, libc\.so ahead of time: .*paged from their files' "dynbig was not linked again with the second libbig.so, paged"
has upgrade '^dynbig: marker 2, [0-9]+ of its [0-9]+ table pages read, 0 words wrong, in [0-9]+ us$' "the start after the upgrade did not have the second libbig.so"
has upgrade '^after 0$' "dynbig did not exit 0 after the upgrade"
has upgrade '^dynbig: marker 1, [0-9]+ of its [0-9]+ table pages read, 0 words wrong, in [0-9]+ us$' "dynbig, started before the upgrade, did not keep the first libbig.so"
has upgrade '^waited 0$' "dynbig wait did not exit 0"

# Each paged object of libbig.so let go: fewer pages asked for, with those
# read ahead, than it has. The first version's goes once nothing has it:
# its image put out, its library let go, the waiting dynbig ended.
lines=$(grep -aoE '\[packages\] /lib/libbig\.so: its paged object let go: [0-9]+ of its [0-9]+ pages asked for, [0-9]+ more read ahead' "$WORK/log")
[ -n "$lines" ] || fail "packages did not say how many pages of libbig.so's paged object were asked for"
echo "$lines" | sed -E 's/.*let go: ([0-9]+) of its ([0-9]+) pages asked for, ([0-9]+) more.*/\1 \2 \3/' | while read -r asked pages ahead; do
    [ $((asked + ahead)) -lt "$pages" ] || { echo "FAIL: libbig.so: $asked pages asked for and $ahead read ahead, of $pages: all read (log: $LOG)"; exit 1; }
done || exit 1

# A library loaded later into a program whose image holds libbig.so's
# file pages (k261-rest-1).
grep -aq '^== late ==$' "$WORK/log" || fail "the late step did not run"
has late '\[imaged\] linked liblatedep\.so for a running process, against its [0-9]+ images' "imaged did not link liblatedep.so against dynbig's image (composed of libbig.so's pages)"
has late '^dynbig: liblatedep\.so loaded later: dep_add\(41\) = 42$' "dynbig could not load liblatedep.so later, or call it"
has late '^dynbig: marker 2, [0-9]+ of its [0-9]+ table pages read, 0 words wrong, in [0-9]+ us$' "dynbig late did not read libbig.so right"
has late '^late 0$' "dynbig late did not exit 0"
part late | grep -a 'refused loading' && fail "imaged refused a late load into dynbig"

grep -aE '"(dynbig|sh|pkg)" killed' "$WORK/log" && fail "a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

echo "$lines"
part timed | grep -a 'spawn times\|took\|\[imaged\]\|dynbig' | sed 's/^/dynpaged-test: /'
part upgrade | grep -a '\[imaged\]\|^dynbig' | sed 's/^/dynpaged-test: /'
part late | grep -a '\[imaged\]\|^dynbig' | sed 's/^/dynpaged-test: /'
echo "$ARCH: a linked program paged in from its big library; the library upgraded under a running one, which kept the old bytes while the next start had the new; a library loaded later into it"
