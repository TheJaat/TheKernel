#!/bin/sh
# paint-test.sh - the drawing program (paint-1, K236): `paint pic.png`
# on a new canvas (640x400, white), two strokes dragged with the PS/2
# mouse - the first black, the second red - Ctrl+Z taking the red one
# back, Ctrl+S saving; then `paint pic.png` again, reading what it saved.
#
# The file is then taken off the disk and read here, with Python's zlib
# and the PNG filters (not TheTaaJ's decoder, which wrote it): 640x400,
# RGB (all of it opaque), a row with a black run 120 pixels long or more
# (the first stroke, 130 across), no red anywhere (undone), the rest
# white; and no pic.png.saving left beside it (saved by writing beside
# it, then renaming over it in one step).
#
# Then a save through a symbolic link (chooser-1, fileserver::save): the
# host puts art/old.png (a 64x48 white PNG written here) on the disk with
# a string attribute `tag` = `red`; in TheTaaJ, `ln -s art/old.png
# lnk.png` and `paint lnk.png`, Ctrl+S, Escape. Afterwards lnk.png must
# still be the link, art/old.png the saved 64x48 PNG with its attribute
# kept, and no .saving file beside either. (The mode is kept too; with
# no chmod in TheTaaJ that is checked by fileserver's host tests.)
#
# The strokes are dragged from (450, 380) to (580, 380), and from (450,
# 420) to (580, 420), on a 1024x768 screen: inside a 640x400 canvas
# wherever the display puts its window on the screen, so the test does
# not hang on the window's place. The display's log says where the
# button went down, to the pixel (`display accel 0`, as edit-test.sh).
#
#   usage: paint-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `paint` on it (make-test-disk's third
# argument: an application).

set -u
IMAGE=$1
DISK=$2
LOG=$3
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

# The pointer, as in edit-test.sh: PS/2 moves are relative, from the
# middle of the screen, at most 120 at a time.
X=512
Y=384
go() {
    MOVES=""
    dx=$(($1 - X))
    dy=$(($2 - Y))
    while [ $dx -ne 0 ] || [ $dy -ne 0 ]; do
        sx=$dx; [ $sx -gt 120 ] && sx=120; [ $sx -lt -120 ] && sx=-120
        sy=$dy; [ $sy -gt 120 ] && sy=120; [ $sy -lt -120 ] && sy=-120
        MOVES="$MOVES !mouse_move,$sx,$sy"
        dx=$((dx - sx))
        dy=$((dy - sy))
    done
    X=$1
    Y=$2
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
"$TFSTOOL" rm "$DISK" pic.png > /dev/null 2>&1
rm -f "$LOG.png"
# The file the link will name: a 64x48 white PNG, with an attribute.
python3 -I - "$LOG.old.png" <<'PY' || fail "could not write the test PNG"
import struct, sys, zlib
def chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
w, h = 64, 48
raw = b"".join(b"\0" + b"\xff" * (w * 3) for _ in range(h))
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")
open(sys.argv[1], "wb").write(png)
PY
"$TFSTOOL" rm "$DISK" lnk.png > /dev/null 2>&1
"$TFSTOOL" mkdir "$DISK" art > /dev/null 2>&1
"$TFSTOOL" put "$DISK" art/old.png "$LOG.old.png" > /dev/null || fail "could not put art/old.png"
"$TFSTOOL" setattr "$DISK" art/old.png tag red > /dev/null || fail "could not give art/old.png its attribute"

steps="$(keys 'display accel 0') ret ~ $(keys 'paint pic.png &') ret see:640x400,(new)"
# The first stroke, black (the first colour): pressed, dragged, let go.
go 450 380; steps="$steps $MOVES !mouse_button,1"
go 580 380; steps="$steps $MOVES !mouse_button,0"
# The second, red (3), then taken back.
steps="$steps 3"
go 450 420; steps="$steps $MOVES !mouse_button,1"
go 580 420; steps="$steps $MOVES !mouse_button,0"
steps="$steps ctrl-z see:[paint],undone ctrl-s see:[paint],saved,pic.png esc see:[paint],closed:,1,strokes"
# Read again: what it saved, opened.
steps="$steps $(keys 'paint pic.png &') ret see:640x400,(opened) esc see:[paint],closed:,0,strokes"
# Through a link: the target saved, the link and the attribute kept.
steps="$steps $(keys 'ln -s art/old.png lnk.png') ret ~ $(keys 'paint lnk.png') ret see:lnk.png:,64x48,(opened) ctrl-s esc ~"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 to paint and save a picture (log: $LOG)..."
KEYS="$steps" DISK="$DISK" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[paint\] pic\.png: 640x400 \(new\)' "paint did not start a new 640x400 canvas"
logged '\[display\] left button at \(450, 380\)' "the first stroke's press was not at (450, 380)"
logged '\[display\] left button at \(450, 420\)' "the second stroke's press was not at (450, 420)"
logged '\[paint\] undone' "Ctrl+Z did not take the second stroke back"
logged '\[paint\] saved pic\.png: [0-9]+ bytes' "Ctrl+S did not save"
logged '\[paint\] pic\.png: 640x400 \(opened\)' "paint did not open the picture it saved"
logged '\[paint\] closed: 1 strokes kept for undo' "paint did not close after saving, with the first stroke left to undo"
logged '\[paint\] closed: 0 strokes kept for undo' "paint did not close the second time"

"$TFSTOOL" get "$DISK" pic.png > "$LOG.png" 2>/dev/null || fail "pic.png is not on the disk"
"$TFSTOOL" get "$DISK" pic.png.saving > /dev/null 2>&1 && fail "pic.png.saving was left on the disk"
python3 -I - "$LOG.png" <<'PY' || fail "pic.png is not the painted picture (see $LOG.png)"
import struct, sys, zlib
b = open(sys.argv[1], "rb").read()
assert b[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
at, data, head = 8, b"", None
while at < len(b):
    n, kind = struct.unpack(">I4s", b[at:at + 8])
    body = b[at + 8:at + 8 + n]
    assert zlib.crc32(b[at + 4:at + 8 + n]) == struct.unpack(">I", b[at + 8 + n:at + 12 + n])[0], "a CRC"
    if kind == b"IHDR":
        head = struct.unpack(">IIBBBBB", body)
    elif kind == b"IDAT":
        data += body
    at += 12 + n
w, h, depth, colour, _, _, interlace = head
assert (w, h, depth, colour, interlace) == (640, 400, 8, 2, 0), f"header {head}"
raw = zlib.decompress(data)
stride, rows, prev = w * 3, [], bytearray(w * 3)
for y in range(h):
    f, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
    for i in range(stride):
        a = line[i - 3] if i >= 3 else 0
        c = prev[i - 3] if i >= 3 else 0
        p = a + prev[i] - c
        pa, pb, pc = abs(p - a), abs(p - prev[i]), abs(p - c)
        pred = [0, a, prev[i], (a + prev[i]) // 2, a if pa <= pb and pa <= pc else prev[i] if pb <= pc else c][f]
        line[i] = (line[i] + pred) & 255
    rows.append(line)
    prev = line
pixels = [[tuple(r[3 * x:3 * x + 3]) for x in range(w)] for r in rows]
colours = {p for row in pixels for p in row}
assert colours <= {(0, 0, 0), (255, 255, 255)}, f"other colours: {sorted(colours - {(0, 0, 0), (255, 255, 255)})[:4]}"
def longest(row):
    best = run = 0
    for p in row:
        run = run + 1 if p == (0, 0, 0) else 0
        best = max(best, run)
    return best
assert max(longest(row) for row in pixels) >= 120, "no black run of 120"
PY
logged '\[paint\] lnk\.png: 64x48 \(opened\)' "paint did not open the picture through the link"
logged '\[paint\] saved lnk\.png: [0-9]+ bytes' "paint did not save through the link"
"$TFSTOOL" ls "$DISK" > "$LOG.ls" 2>&1
grep -Eq '^  lnk\.png +link -> art/old\.png$' "$LOG.ls" || fail "lnk.png is no longer the link to art/old.png (see $LOG.ls)"
"$TFSTOOL" ls "$DISK" art > "$LOG.ls" 2>&1
grep -q 'saving' "$LOG.ls" && fail "a .saving file was left in art/ (see $LOG.ls)"
"$TFSTOOL" get "$DISK" lnk.png.saving > /dev/null 2>&1 && fail "lnk.png.saving was left on the disk"
"$TFSTOOL" attrs "$DISK" art/old.png 2>&1 | grep -Eq '^tag .* red$' || fail "art/old.png lost its attribute when saved"
"$TFSTOOL" get "$DISK" art/old.png > "$LOG.old.png" 2>/dev/null || fail "art/old.png is not on the disk"
python3 -I - "$LOG.old.png" <<'PY' || fail "art/old.png is not the 64x48 picture paint saved"
import struct, sys
b = open(sys.argv[1], "rb").read()
assert b[:8] == b"\x89PNG\r\n\x1a\n" and b[12:16] == b"IHDR", "not a PNG"
assert struct.unpack(">II", b[16:24]) == (64, 48)
PY
echo "paint: the stroke saved, the undone one not; read back; a save through a link kept the link and the attribute"
