#!/bin/sh
# netsurf-test.sh - NetSurf on TheTaaJ (K235, netsurf-1): the browser
# lays out and draws a page from the disk, into memory (libnsfb's "taaj"
# surface, ports/netsurf), and writes the screen out at its end; the
# host checks the pixels.
#
#   usage: netsurf-test.sh ARCH IMAGE DISK LOG NETSURF RES
#
#   ARCH     x86_64 (the only one built so far)
#   IMAGE    the ISO
#   DISK     the disk to make and boot with
#   NETSURF  tools/build-netsurf.sh's program, RES its resources
#   SH       (in the environment) the sh program, for sh -c
#
# The disk: /bin/netsurf, /bin/sh; its resources in /share/netsurf (the second
# place it looks, NETSURF_FB_RESPATH); the page /www/t.html - a heading,
# an orange block of 200 x 100 by CSS, a paragraph and a link. The
# shell's programs get no environment yet, so sh -c gives NetSurf its
# two settings: where to write the screen (NSFB_TAAJ_DUMP) and when to
# stop (NSFB_TAAJ_SECONDS). NSFB_TAAJ_DUMP is also what keeps the
# surface headless: without it (or NSFB_TAAJ_HEADLESS) it opens a window
# (k235-window-1; netsurf-window-test.sh tests that), and sh -c's names
# have none. The screen goes to the disk, not /tmp, to be
# taken off it after; netsurf-check.py checks it.
set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
NETSURF=$5
RES=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
SH=${SH:?the sh program, built for ARCH}
fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ "$ARCH" = x86_64 ] || fail "NetSurf is built for x86_64 only so far"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"
cat > "$WORK/t.html" <<'EOF'
<!DOCTYPE html>
<html>
<head>
<title>TheTaaJ test page</title>
<style>
body { background: #ffffff; color: #000000; margin: 8px; }
h1 { font-size: 24px; }
#block { width: 200px; height: 100px; background: #ff8000; }
</style>
</head>
<body>
<h1>NetSurf on TheTaaJ</h1>
<div id="block"></div>
<p>A paragraph below the block, and <a href="t.html">a link</a>.</p>
</body>
</html>
EOF
put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
rm -f "$DISK"
# 16 MiB: NetSurf (3 MB), its resources, the screen it writes (1.4 MB).
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
directory bin
put bin/netsurf "$NETSURF"
put bin/sh "$SH"
directory share
directory share/netsurf
for file in "$RES"/*; do
    put "share/netsurf/$(basename "$file")" "$file"
done
directory www
put www/t.html "$WORK/t.html"
directory out
run="NSFB_TAAJ_DUMP=/out/screen.ppm NSFB_TAAJ_SECONDS=15 netsurf -f taaj -w 800 -h 600 -b 32 file:///www/t.html"
steps="$(keys "sh -c '$run'") ret ~~"
steps="$steps $(keys 'echo done') ret ~"
echo "Booting $ARCH to draw a page with NetSurf (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90
said '\[shell\] line: "sh -c ' "the keys did not reach the shell"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
grep -aE 'netsurf.*(exited with code [1-9]|ended by signal)' "$LOG" && fail "NetSurf did not end well"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
"$TFSTOOL" get "$DISK" out/screen.ppm > "$WORK/screen.ppm" 2> /dev/null \
    || fail "NetSurf wrote no screen to /out/screen.ppm"
python3 -I "$HERE/netsurf-check.py" "$WORK/screen.ppm" || fail "the page was not drawn as laid out (screen: $WORK/screen.ppm)"
