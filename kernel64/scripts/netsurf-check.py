#!/usr/bin/env python3
"""netsurf-check.py - the pixels of NetSurf's page (netsurf-test.sh, K235).

   usage: netsurf-check.py PPM

PPM is the binary PPM (P6) the "taaj" surface wrote at its end: the
whole screen, NetSurf's toolbar at the top and the page below it. The
page (netsurf-test.sh writes it) has an orange block, #ff8000, 200 x 100
CSS pixels, and black text on white above and below it. Checked:

- the size is the one asked for (800 x 600);
- the orange pixels are one solid rectangle, 200 x 100, below the
  toolbar - CSS's box drawn where the layout put it, at its size;
- there are dark pixels (text) both above the block and below it, and
  the page around them is white - the heading and the paragraph drawn
  on the page's background;
- the heading is anti-aliased (k235-fonts-1): among its pixels, at
  least GREYS_MIN grey levels between black and white, GREY_PIXELS_MIN
  pixels of them - TheTaaJ's TrueType glyphs blended onto the page. The
  front end's built-in bitmap font draws each pixel all or nothing:
  black and white only.

Prints what it found; exits 1 with the reason on the first thing wrong.
"""
import sys

ORANGE = (0xFF, 0x80, 0x00)
WIDTH, HEIGHT = 800, 600
BLOCK_W, BLOCK_H = 200, 100
GREYS_MIN = 8
GREY_PIXELS_MIN = 30


def fail(why):
    print(f"netsurf-check: {why}")
    sys.exit(1)


def read_ppm(path):
    data = open(path, "rb").read()
    # Header: P6, width, height, 255 - each separated by whitespace,
    # then one whitespace byte before the pixels (no comments: the
    # surface writes none).
    fields = []
    i = 0
    while len(fields) < 4:
        while i < len(data) and data[i : i + 1].isspace():
            i += 1
        j = i
        while j < len(data) and not data[j : j + 1].isspace():
            j += 1
        if j == i:
            fail("the PPM's header is cut short")
        fields.append(data[i:j])
        i = j
    i += 1
    if fields[0] != b"P6" or fields[3] != b"255":
        fail(f"not a P6 PPM of 8-bit samples: {fields[0]!r} {fields[3]!r}")
    width, height = int(fields[1]), int(fields[2])
    pixels = data[i:]
    if len(pixels) != width * height * 3:
        fail(f"{len(pixels)} bytes of pixels, not {width} x {height} x 3")
    return width, height, pixels


def main():
    if len(sys.argv) != 2:
        fail("usage: netsurf-check.py PPM")
    width, height, pixels = read_ppm(sys.argv[1])
    if (width, height) != (WIDTH, HEIGHT):
        fail(f"the screen is {width} x {height}, not {WIDTH} x {HEIGHT}")

    def at(x, y):
        k = (y * width + x) * 3
        return tuple(pixels[k : k + 3])

    orange = [(x, y) for y in range(height) for x in range(width) if at(x, y) == ORANGE]
    if not orange:
        fail("no orange pixels: the block was not drawn")
    left = min(x for x, _ in orange)
    right = max(x for x, _ in orange)
    top = min(y for _, y in orange)
    bottom = max(y for _, y in orange)
    w, h = right - left + 1, bottom - top + 1
    print(f"netsurf-check: the orange block: {w} x {h} at ({left}, {top}), {len(orange)} pixels")
    if (w, h) != (BLOCK_W, BLOCK_H):
        fail(f"the block is {w} x {h}, not {BLOCK_W} x {BLOCK_H}")
    if len(orange) != w * h:
        fail(f"the block is not solid: {len(orange)} orange pixels in {w} x {h}")
    # The toolbar is the front end's, 30 pixels (options.h's default):
    # the page starts below it.
    if top < 30:
        fail(f"the block starts at y {top}, inside the toolbar")

    def dark(x, y):
        return sum(at(x, y)) < 3 * 96

    def white(x, y):
        return at(x, y) == (0xFF, 0xFF, 0xFF)

    # The page only: below the toolbar, above the status bar and left of
    # the scroll bar (the front end's, about 20 pixels each) - the status
    # bar's own text ("Done") would otherwise count as the paragraph.
    page_right, page_bottom = width - 20, height - 20
    above = sum(dark(x, y) for y in range(30, top) for x in range(page_right))
    below = sum(dark(x, y) for y in range(bottom + 1, page_bottom) for x in range(page_right))
    print(f"netsurf-check: dark (text) pixels above the block {above}, below it {below}")
    if above < 50:
        fail("no text above the block: the heading was not drawn")
    if below < 50:
        fail("no text below the block: the paragraph was not drawn")
    # The heading's edges: greys, black text blended onto white.
    greys = {}
    for y in range(30, top):
        for x in range(page_right):
            r, g, b = at(x, y)
            if r == g == b and 0 < r < 255:
                greys[r] = greys.get(r, 0) + 1
    grey_pixels = sum(greys.values())
    print(f"netsurf-check: the heading's grey levels {len(greys)}, {grey_pixels} pixels")
    if len(greys) < GREYS_MIN or grey_pixels < GREY_PIXELS_MIN:
        fail(f"the heading is not anti-aliased: {len(greys)} grey levels in {grey_pixels} pixels, not {GREYS_MIN} in {GREY_PIXELS_MIN} (the bitmap font, not TrueType?)")
    # Beside the block, on its rows: the page's white.
    beside = [(x, y) for y in range(top, bottom + 1) for x in range(right + 20, min(width, right + 120))]
    whites = sum(white(x, y) for x, y in beside)
    print(f"netsurf-check: white beside the block {whites} of {len(beside)}")
    if whites < len(beside) * 0.95:
        fail("the page beside the block is not white")
    print("netsurf-check: the page was drawn as laid out")


main()
