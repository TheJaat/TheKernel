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
# place it looks, NETSURF_FB_RESPATH); the fonts in /fonts, as
# tools/put-fonts.sh puts them on every disk with a desktop; the page
# /www/t.html - a heading, an orange block of 200 x 100 by CSS, a
# paragraph and a link, and a line in bold, in italic, in monospace, in
# serif and in Chinese. The
# shell's programs get no environment yet, so sh -c gives NetSurf its
# two settings: where to write the screen (NSFB_TAAJ_DUMP) and when to
# stop (NSFB_TAAJ_SECONDS). NSFB_TAAJ_DUMP is also what keeps the
# surface headless: without it (or NSFB_TAAJ_HEADLESS) it opens a window
# (k235-window-1; netsurf-window-test.sh tests that), and sh -c's names
# have none. The screen goes to the disk, not /tmp, to be
# taken off it after; netsurf-check.py checks it.
#
# The text (k235-fonts-1) is TheTaaJ's TrueType rasteriser's, through
# libc's taaj/font.h (ports/netsurf/taaj-font.c): NetSurf says so at its
# start, and says each font it reads from /fonts when it first wants it.
# The page's text is sans-serif, CSS's default (k235-fonts-2): DejaVu
# Sans from /fonts/sans, its bold face for the heading (h1 is bold), its
# oblique one for the italic; DejaVu Serif from /fonts/serif for the
# serif; the code in the built-in DejaVu Sans Mono; Noto Sans CJK for
# the Chinese. netsurf-check.py
# then finds the heading anti-aliased: grey levels between the text's
# black and the page's white, which the built-in bitmap font never has.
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
<meta charset="utf-8">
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
<p><b>Bold</b>, <i>italic</i>, <code>code</code>, <span style="font-family: serif">serif</span> and 中文.</p>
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
# 24 MiB: NetSurf (4 MB), its resources, the fonts (8.1 MB), the screen
# it writes (1.4 MB).
"$TFSTOOL" mkfs "$DISK" 6144 > /dev/null && truncate -s 24M "$DISK" || fail "cannot make the disk"
directory bin
put bin/netsurf "$NETSURF"
put bin/sh "$SH"
directory share
directory share/netsurf
for file in "$RES"/*; do
    put "share/netsurf/$(basename "$file")" "$file"
done
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-fonts.sh" "$DISK" > /dev/null || fail "cannot put the fonts on the disk"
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
said '\[netsurf\] fonts: TrueType' "NetSurf did not start its TrueType fonts (ports/netsurf/taaj-font.c)"
said '\[netsurf\] fonts: TrueType.*, 4 sans-serif faces from /fonts/sans, 2 serif from /fonts/serif' "NetSurf did not find DejaVu Sans and DejaVu Serif in /fonts/sans and /fonts/serif"
said '\[netsurf\] font /fonts/sans/DejaVuSans\.ttf loaded' "DejaVu Sans was not read for the page's text (sans-serif, the default)"
said '\[netsurf\] font /fonts/sans/DejaVuSans-Bold\.ttf loaded' "DejaVu Sans Bold was not read for the heading"
said '\[netsurf\] font /fonts/sans/DejaVuSans-Oblique\.ttf loaded' "DejaVu Sans Oblique was not read for the italic"
said '\[netsurf\] font /fonts/serif/DejaVuSerif\.ttf loaded' "DejaVu Serif was not read for the serif"
said '\[netsurf\] font /fonts/NotoSansCJK-Regular\.ttf loaded' "the Chinese font was not read from /fonts for the Chinese"
grep -a '\[netsurf\] font .*left out' "$LOG" && fail "a font in /fonts was left out"
"$TFSTOOL" get "$DISK" out/screen.ppm > "$WORK/screen.ppm" 2> /dev/null \
    || fail "NetSurf wrote no screen to /out/screen.ppm"
python3 -I "$HERE/netsurf-check.py" "$WORK/screen.ppm" || fail "the page was not drawn as laid out (screen: $WORK/screen.ppm)"
