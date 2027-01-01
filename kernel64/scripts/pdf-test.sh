#!/bin/sh
# pdf-test.sh - the PDF viewer (pdf-1, K298): pdfview, and its renderer
# pdfrender run with nothing (no names, no files, no log).
#
# The PDFs are made on the host by tools/make-test-pdf.py (none is
# committed) and put on the test disk. In TheTaaJ:
#
#   1. `pdfview --grid test.pdf`: three pages; page 1 drawn, its 16 x 16
#      map of colours logged and checked here - red over the top half,
#      blue at the bottom left; End shows page 3 (its picture: red and
#      green on top, blue and black below), Home page 1 again, Ctrl+G 2
#      page 2 (the green band); + zooms to 100%, f fits the page, w the
#      width; Ctrl+F "quasar" finds it on page 2; Ctrl+Shift+C copies
#      the page's text; q ends it.
#   2. `pdfview xref.pdf`: a cross-reference stream and an object stream.
#   3. The hostile ones - `pdfview broken.pdf` says the file is damaged;
#      `bomb.pdf` (256 MiB of zeros, inflated) and `deep.pdf` (arrays
#      nested 100000 deep) are drawn, bounded, without harm.
#   4. Containment, through pdfview's own start path: `--probe` has the
#      renderer try every way out it knows (names, output, the log,
#      starting a program, writing the PDF or mapping it writable,
#      raising its memory limit, every handle's rights, sending on any
#      handle but its answer channel, raising its group's weight) - 0
#      escapes; `--test-renderer crash` (a fault), `lie` (an answer with
#      a handle, one cut short), `loop` (spins: stopped at the deadline)
#      and `hog` (memory until its own 256 MiB limit stops it): each
#      renderer is stopped, three times, then given up on, pdfview still
#      answering - q ends it.
#   5. The system is fine after: `pdfview --grid test.pdf` draws page 1
#      again, the same, and the shell runs a command.
#
#   usage: pdf-test.sh IMAGE DISK LOG
#
# DISK is a test disk with pdfview and pdfrender on it (make-test-disk's
# third argument).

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
rm -rf "$LOG.pdfs"
python3 -I "$ROOT/tools/make-test-pdf.py" "$LOG.pdfs" || fail "could not make the test PDFs"
for f in test xref broken bomb deep; do
    "$TFSTOOL" rm "$DISK" "$f.pdf" > /dev/null 2>&1
    "$TFSTOOL" put "$DISK" "$f.pdf" "$LOG.pdfs/$f.pdf" > /dev/null || fail "could not put $f.pdf"
done
rm -rf "$LOG.pdfs"

# 1. The pages, moved through, zoomed, searched.
steps="$(keys 'pdfview --grid test.pdf &') ret see:[pdfview],test.pdf:,3,pages see:[pdfview],page,1,of,3,at"
steps="$steps end next:page,3,of,3,at home next:page,1,of,3,at"
steps="$steps ctrl-g 2 ret next:page,2,of,3,at"
steps="$steps shift-equal next:zoom:,100,percent f next:zoom:,fit,page w next:zoom:,fit,width"
steps="$steps ctrl-f $(keys 'quasar') ret next:found,1,on,page,2"
steps="$steps ctrl-shift-c next:copied q next:[pdfview],closed"
# 2. Another kind of cross-reference.
steps="$steps $(keys 'pdfview xref.pdf &') ret see:[pdfview],xref.pdf:,1,pages see:page,1,of,1,at q next:[pdfview],closed"
# 3. Hostile files.
steps="$steps $(keys 'pdfview broken.pdf &') ret see:broken.pdf:,the,file,is,damaged q next:[pdfview],closed"
steps="$steps $(keys 'pdfview bomb.pdf &') ret see~~:[pdfview],bomb.pdf:,1,pages see~~:page,1,of,1,at q next~~:[pdfview],closed"
steps="$steps $(keys 'pdfview deep.pdf &') ret see~~:[pdfview],deep.pdf:,1,pages see~~:page,1,of,1,at q next~~:[pdfview],closed"
# 4. Containment.
steps="$steps $(keys 'pdfview --probe test.pdf &') ret see:[pdfview],probe: q next:[pdfview],closed"
for mode in crash lie hog loop; do
    steps="$steps $(keys "pdfview --test-renderer $mode test.pdf &") ret next~~:renderer,given,up,on q next~~:[pdfview],closed"
done
# 5. Still fine.
steps="$steps $(keys 'pdfview --grid test.pdf &') ret next~~:[pdfview],page,1,of,3,at q next:[pdfview],closed"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 to show PDFs, a renderer misbehaving among them (log: $LOG)..."
# 1 GiB: the hog takes its 256 MiB before its limit stops it, beside
# everything else (the default 512 MiB would leave the rest short).
KEYS="$steps" DISK="$DISK" SMP=2 MEMORY=1G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[pdfview\] test\.pdf: 3 pages' "test.pdf was not opened with its three pages"
logged '\[pdfview\] page 3 of 3 at' "End did not show page 3"
logged '\[pdfview\] page 2 of 3 at' "Ctrl+G 2 did not show page 2"
logged '\[pdfview\] zoom: 100 percent' "+ did not zoom to 100%"
logged '\[pdfview\] zoom: fit page' "f did not fit the page"
logged '\[pdfview\] found 1 on page 2' "the search did not find 'quasar' on page 2"
logged '\[pdfview\] copied [0-9]+ characters of page 2' "Ctrl+Shift+C did not copy the page's text"
logged '\[pdfview\] xref\.pdf: 1 pages' "the cross-reference stream was not read"
logged '\[pdfview\] broken\.pdf: the file is damaged or not a PDF' "the broken file was not said to be damaged"
logged '\[pdfview\] probe: 0 escapes in [0-9]+ tries' "the renderer found a way out, or did not answer the probe"
# Each misbehaving renderer was stopped, and given up on after three.
[ "$(grep -ac 'the renderer given up on for test.pdf' "$LOG.text")" -ge 4 ] || fail "a misbehaving renderer was not given up on (crash, lie, hog, loop)"
logged '\[pdfview\] the renderer: it has ended' "a crashed renderer was not seen to end"
logged '\[pdfview\] the renderer: an answer of the wrong shape' "a lying renderer was not stopped"
logged '\[pdfview\] the renderer: it took too long' "a looping renderer was not stopped at its deadline"
[ "$(grep -ac '\[pdfview\] closed' "$LOG.text")" -ge 10 ] || fail "pdfview did not end every time"

# The pixels: page 1's map, the first time it was drawn and the last.
python3 -I - "$LOG.text" <<'PY' || fail "a page's colours are not what it draws (see the grid lines in $LOG)"
import re, sys
lines = open(sys.argv[1], encoding="utf-8", errors="replace").read().split("\n")
grids, current = [], None
for line in lines:
    m = re.search(r"\[pdfview\] grid (\d\d): ([wkrgbo]{16})$", line)
    if m:
        if m.group(1) == "00":
            current = []
            grids.append(current)
        if current is not None:
            current.append(m.group(2))
grids = [g for g in grids if len(g) == 16]
assert grids, "no grid logged"
def page1(g):
    # Red over the top half, blue at the bottom left (the rows along
    # the edges may mix two colours).
    return all(r == "r" * 16 for r in g[1:7]) and all(r[:7] == "b" * 7 for r in g[9:15])
def page2(g):
    # The green band, 200 of 792 points across the middle.
    return any(r == "g" * 16 for r in g[6:10]) and g[0] == "w" * 16
def page3(g):
    return g[2][:7] == "r" * 7 and g[2][9:] == "g" * 7 and g[13][:7] == "b" * 7 and g[13][9:] == "k" * 7
assert page1(grids[0]), f"page 1: {grids[0]}"
assert page1(grids[-1]), f"page 1, at the end: {grids[-1]}"
assert any(page3(g) for g in grids), "page 3 (the picture) not drawn right"
assert any(page2(g) for g in grids), "page 2 (the green band) not drawn right"
PY
echo "pdf-test: pages drawn and checked, the search found its word, the hostile files and renderers were contained"
