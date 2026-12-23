#!/bin/sh
# netsurf-window-test.sh - NetSurf in a window on the desktop (K235 step
# 2, k235-window-1): libnsfb's "taaj" surface drawing in a TheTaaJ
# window (libc's taaj/window.h), its keys and resizes as libnsfb's
# events, and its close box.
#
#   usage: netsurf-window-test.sh IMAGE DISK LOG NETSURF RES
#
#   IMAGE    the ISO (x86_64; NetSurf is built for it only so far)
#   DISK     the disk to make and boot with
#   NETSURF  tools/build-netsurf.sh's program, RES its resources
#
# The disk: /bin/netsurf, its resources in /share/netsurf, the fonts in
# /fonts (k235-fonts-2: NetSurf draws in DejaVu Sans from /fonts/sans,
# and says so), and the page
# /www/w.html - a heading, an orange block of 200 x 100 by CSS 120
# pixels below it, a paragraph with a link, and 2000 pixels more so that
# the page can scroll. In the terminal, `netsurf -w 640 -h 480
# file:///www/w.html`: run by name, it has its manifest's names
# (user/manifests/netsurf.manifest: the windows, the files to read), and
# with neither NSFB_TAAJ_DUMP nor NSFB_TAAJ_HEADLESS set the surface
# opens a window; with no -f the front end takes "taaj".
#
# The steps, and what each checks (netsurf-window-check.py on QEMU's
# screen; two or three screens a step, the first that passes, since a
# frame may follow the line or key it waits on):
#   1. once NetSurf says "a page loaded": the block solid at its size,
#      white beside it, the heading above it, anti-aliased (TrueType:
#      grey levels, which the built-in bitmap font has not);
#   2. Down (a key down and up, Linux's 108 to NSFB_KEY_DOWN): the block
#      exactly 100 pixels higher - the page scrolled;
#   3. Alt+F8, Left, Enter (the window manager's resize by keys, as in
#      cwindow-test.sh): the display asks for a narrower window, NetSurf
#      answers with new pixels of the size the front end takes - the
#      display must take that size - and the block is drawn again;
#   4. Alt+F4 (the display's close, as the close box): NetSurf quits,
#      its window closed, its exit code 0, and the shell takes the next
#      line.
set -u
IMAGE=$1
DISK=$2
LOG=$3
NETSURF=$4
RES=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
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
# The first of a step's screens that passes: check NAME STEP ARGS...
# If none does, the first screen's reason is said.
check() {
    name=$1
    step=$2
    shift 2
    : > "$LOG.$step.check"
    for screen in "$LOG.$step.ppm" "$LOG.${step}b.ppm" "$LOG.${step}c.ppm"; do
        python3 -I "$HERE/netsurf-window-check.py" "$name" "$screen" "$@" > "$LOG.$step.this" && {
            cat "$LOG.$step.this"
            return 0
        }
        [ -s "$LOG.$step.check" ] || cp "$LOG.$step.this" "$LOG.$step.check"
    done
    fail "the $name screen: $(head -1 "$LOG.$step.check")"
}
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"
cat > "$WORK/w.html" <<'EOF'
<!DOCTYPE html>
<html>
<head>
<title>NetSurf in a window</title>
<style>
body { background: #ffffff; color: #000000; margin: 8px; }
h1 { font-size: 24px; }
#block { margin-top: 120px; width: 200px; height: 100px; background: #ff8000; }
#tall { height: 2000px; }
</style>
</head>
<body>
<h1>NetSurf in a window</h1>
<div id="block"></div>
<p>A paragraph below the block, and <a href="w.html">a link</a>.</p>
<div id="tall"></div>
</body>
</html>
EOF
put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
rm -f "$DISK" "$LOG".[123]*.ppm "$LOG".[123].check "$LOG".[123].this
# 24 MiB: NetSurf (4 MB), its resources, and /fonts (8.1 MB: put by
# tools/put-fonts.sh, as on every disk with a desktop - k235-fonts-2, so
# that the text is TrueType, DejaVu Sans, as a user's is).
"$TFSTOOL" mkfs "$DISK" 6144 > /dev/null && truncate -s 24M "$DISK" || fail "cannot make the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-fonts.sh" "$DISK" > /dev/null || fail "cannot put the fonts on the disk"
directory bin
put bin/netsurf "$NETSURF"
directory share
directory share/netsurf
for file in "$RES"/*; do
    put "share/netsurf/$(basename "$file")" "$file"
done
directory www
put www/w.html "$WORK/w.html"

# A pause between screens: a monitor command waits 0.2 s after itself.
pause='!info,status !info,status'
steps="see:[shell],ready $(keys 'netsurf -w 640 -h 480 file:///www/w.html') ret"
steps="$steps see~~:[netsurf],a,page,loaded !screendump,$LOG.1.ppm $pause !screendump,$LOG.1b.ppm $pause !screendump,$LOG.1c.ppm"
steps="$steps down $pause !screendump,$LOG.2.ppm $pause !screendump,$LOG.2b.ppm $pause !screendump,$LOG.2c.ppm"
steps="$steps alt-f8 left kp_enter next:[netsurf],resized,to $pause !screendump,$LOG.3.ppm $pause !screendump,$LOG.3b.ppm $pause !screendump,$LOG.3c.ppm"
steps="$steps alt-f4 next:[netsurf],the,window,closed $(keys 'echo done') ret ~"

echo "Booting to show a page in NetSurf's window (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120

said '\[shell\] line: "netsurf -w 640 -h 480' "the keys did not reach the shell"
grep -aq 'nsfb taaj: no window' "$LOG" && fail "$(grep -a 'nsfb taaj: no window' "$LOG" | head -1)"
said '\[netsurf\] a window of 640x480' "NetSurf did not open its window"
said '\[display\] window [0-9]+ "NetSurf" opened, 640x480' "the display did not open NetSurf's window at 640x480"
said '\[netsurf\] a page loaded' "NetSurf did not say the page loaded"
said '\[netsurf\] fonts: TrueType.*, 4 sans-serif faces from /fonts/sans, 2 serif from /fonts/serif' "NetSurf did not start its TrueType fonts with DejaVu Sans and Serif from /fonts (k235-fonts-2)"
grep -a '\[netsurf\] font .*left out' "$LOG" && fail "a font in /fonts was left out"
said '\[netsurf\] font /fonts/sans/DejaVuSans-Bold\.ttf loaded' "DejaVu Sans Bold was not read for the heading"
FIRST=$(check first 1) || { echo "$FIRST"; exit 1; }
echo "$FIRST" | sed '$d'
AT=$(echo "$FIRST" | tail -n 1)
# shellcheck disable=SC2086
check scrolled 2 $AT
SIZE=$(grep -aoE '\[netsurf\] resized to [0-9]+x[0-9]+' "$LOG" | tail -n 1 | sed 's/.* //')
[ -n "$SIZE" ] || fail "NetSurf did not answer the display's resize (Alt+F8)"
said "\\[display\\] window [0-9]+ resized to $SIZE" "the display did not take NetSurf's new pixels ($SIZE)"
check resized 3
said '\[netsurf\] the window closed' "NetSurf did not close its window at Alt+F4"
grep -aE 'netsurf.*(exited with code [1-9]|ended by signal)' "$LOG" && fail "NetSurf did not end well"
said '\[shell\] line: "echo done"' "the shell did not get its keys back after NetSurf"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
echo "netsurf-window-test: a page in a 640x480 window, scrolled by Down, redrawn at $SIZE, closed by Alt+F4"
