#!/bin/sh
# chooser-view-test.sh - `view` with no FILE (chooser-view-1, K279): it
# has no files of its own, and asks the file chooser for a picture.
#
#   1. `view`: the chooser's window opens at once (choice 1); typing
#      "pic.png" selects it (the host put a 64x48 PNG there), Enter opens
#      it - view is given that one file and shows it, 64x48.
#   2. `o` asks again (choice 2); Escape in the chooser cancels - the
#      picture stays; `q` closes view.
#   3. `view` again (choice 3), Escape at once: nothing was shown, so
#      view ends by itself.
#
#   usage: chooser-view-test.sh IMAGE DISK LOG
#
# DISK is a test disk (view is one of DISK_PROGRAMS). `view FILE` itself
# is unchanged, and still checked by edit-test.sh.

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

[ -f "$DISK" ] || fail "no test disk at $DISK"
# The picture: a 64x48 PNG, red, written here.
python3 -I - "$LOG.pic.png" <<'PY' || fail "could not write the test PNG"
import struct, sys, zlib
def chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
w, h = 64, 48
raw = b"".join(b"\0" + b"\xdc\x28\x28" * w for _ in range(h))
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")
open(sys.argv[1], "wb").write(png)
PY
"$TFSTOOL" rm "$DISK" pic.png > /dev/null 2>&1
"$TFSTOOL" put "$DISK" pic.png "$LOG.pic.png" > /dev/null || fail "could not put pic.png"

# 1. Opened through the chooser.
steps="$(keys 'view &') ret see:[chooser],choice,1,for,window $(keys 'pic.png') ret see:[view],chose,pic.png:"
# 2. Another asked for, then cancelled: the picture stays.
steps="$steps o see:[chooser],choice,2,for,window esc see:[chooser],choice,2:,cancelled q see:[view],closed"
# 3. Cancelled before anything was shown: view ends.
steps="$steps $(keys 'view &') ret see:[chooser],choice,3,for,window esc see:[chooser],choice,3:,cancelled"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 to open a picture in view through the chooser (log: $LOG)..."
KEYS="$steps" DISK="$DISK" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[chooser\] choice 1 for window [0-9]+: open "Open a picture"' "view did not ask the chooser for a picture"
logged '\[chooser\] choice 1: picked /pic\.png' "the chooser did not give pic.png"
logged '\[view\] chose pic\.png: 64x48, shown at 64x48' "view did not show the picture it was given"
logged '\[chooser\] choice 2: cancelled' "Escape did not cancel the second request"
logged '\[view\] the chooser: cancelled' "view was not told the second request was cancelled"
[ "$(grep -acE '\[view\] closed' "$LOG.text")" -eq 2 ] || fail "view did not close twice (q, then a cancel with nothing shown)"
logged '\[chooser\] choice 3: cancelled' "the third request was not cancelled"
echo "view: a picture opened through the chooser; a cancel kept it; a cancel with nothing shown ended view"
