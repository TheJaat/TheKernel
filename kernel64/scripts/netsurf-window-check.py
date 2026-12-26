#!/usr/bin/env python3
"""netsurf-window-check.py - NetSurf's page in its window, on the screen
(netsurf-window-test.sh, K235 step 2, k235-window-1).

    usage: netsurf-window-check.py first SCREEN.ppm
           netsurf-window-check.py scrolled SCREEN.ppm X Y
           netsurf-window-check.py resized SCREEN.ppm

SCREEN is the machine's whole screen (QEMU's screendump): the desktop,
and on it NetSurf's window with the test's page. The page has one
orange block, #ff8000, 200 x 100 CSS pixels, on white, with a heading
above it and a paragraph below; nothing else on the screen is that
orange. Every pixel of exactly that colour is the block's, so:

first:    the orange pixels are one solid 200 x 100 rectangle, the page
          beside it (100 pixels to its right, on its rows) is white, and
          there is dark text above it within the window's width, and
          that text is anti-aliased - at least GREYS_MIN grey levels in
          GREY_PIXELS_MIN pixels (k235-fonts-2: TrueType, not the bitmap
          font); prints
          the block's top-left, "X Y", last;
scrolled: the same solid block, at (X, Y - 100): the page moved up by
          the 100 pixels one Down key scrolls (the front end's
          widget_scroll_y), and nothing else of it changed;
resized:  the same solid block, anywhere: the window was given new
          pixels at its new size and NetSurf drew the page again in
          them.

Exits 0 with what it found, or 1 with the first thing wrong.
"""
import sys

ORANGE = (0xFF, 0x80, 0x00)
BLOCK = (200, 100)
SCROLL = 100


# Anti-aliased text (k235-fonts-2, as netsurf-check.py): TheTaaJ's
# TrueType glyphs blended onto the page leave grey levels between the
# text's black and the page's white; the built-in bitmap font draws
# each pixel all or nothing. A grey here is a pixel whose channels are
# within 12 of each other (the screen's depth may round them apart), by
# its mean, from 16 to 239 (black and white, rounded, are not greys).
GREYS_MIN = 8
GREY_PIXELS_MIN = 30


def greys(screen, xs, ys):
    """The grey levels in the band, and how many pixels have one."""
    levels = {}
    for y in ys:
        for x in xs:
            p = pixel(screen, x, y)
            if max(p) - min(p) <= 12 and 16 <= sum(p) // 3 <= 239:
                levels[sum(p) // 3] = levels.get(sum(p) // 3, 0) + 1
    return len(levels), sum(levels.values())


def fail(why):
    print(f"netsurf-window-check: {why}")
    sys.exit(1)


def read_ppm(path):
    """Width, height and the RGB bytes of a binary PPM."""
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError as error:
        fail(f"cannot read {path}: {error}")
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while data[pos:pos + 1] not in (b"\n", b""):
                pos += 1
            continue
        start = pos
        while pos < len(data) and not data[pos:pos + 1].isspace():
            pos += 1
        if start == pos:
            fail(f"{path}: the PPM's header is cut short")
        fields.append(data[start:pos])
    if fields[0] != b"P6" or fields[3] != b"255":
        fail(f"{path} is not a binary PPM with 255 levels")
    width, height = int(fields[1]), int(fields[2])
    pixels = data[pos + 1:]
    if len(pixels) < width * height * 3:
        fail(f"{path} is cut short")
    return width, height, pixels


def pixel(screen, x, y):
    width, _, pixels = screen
    at = (y * width + x) * 3
    return tuple(pixels[at:at + 3])


def block(screen):
    """The top-left of the one solid 200 x 100 orange block."""
    width, height, pixels = screen
    want = bytes(ORANGE)
    found = []
    for y in range(height):
        row = pixels[y * width * 3:(y + 1) * width * 3]
        at = row.find(want)
        while at != -1:
            if at % 3 == 0:
                found.append((at // 3, y))
            at = row.find(want, at + 1)
    if not found:
        fail("no orange on the screen: the page's block was not drawn")
    left = min(x for x, _ in found)
    top = min(y for _, y in found)
    size = (max(x for x, _ in found) - left + 1, max(y for _, y in found) - top + 1)
    if size != BLOCK:
        fail(f"the orange is {size[0]} x {size[1]} at ({left}, {top}), not one block of {BLOCK[0]} x {BLOCK[1]}")
    if len(found) != BLOCK[0] * BLOCK[1]:
        fail(f"the block at ({left}, {top}) is not solid: {len(found)} orange pixels of {BLOCK[0] * BLOCK[1]}")
    return left, top


def main():
    args = sys.argv[1:]
    if not (args[:1] in (["first"], ["resized"]) and len(args) == 2 or args[:1] == ["scrolled"] and len(args) == 4):
        sys.exit(__doc__)
    screen = read_ppm(args[1])
    width, height, _ = screen
    left, top = block(screen)
    if args[0] == "first":
        right = left + BLOCK[0]
        beside = [(x, y) for y in range(top, top + BLOCK[1]) for x in range(right + 20, min(width, right + 120))]
        if not beside:
            fail(f"the block at ({left}, {top}) is at the screen's right edge")
        whites = sum(pixel(screen, x, y) == (255, 255, 255) for x, y in beside)
        if whites < len(beside) * 0.95:
            fail(f"the page beside the block is not white: {whites} white pixels of {len(beside)}")
        # The heading: dark pixels above the block, from 170 to 60
        # pixels above it, over the block's width and as far again to
        # its right. The page puts the block 120 pixels below the
        # heading (its margin), so that band has the heading and neither
        # the front end's toolbar (the window's top 30 pixels, about 200
        # above the block) nor the window's title.
        dark = sum(sum(pixel(screen, x, y)) < 3 * 96
                   for y in range(max(0, top - 170), max(0, top - 60)) for x in range(left, min(width, left + 400)))
        if dark < 50:
            fail(f"no text above the block at ({left}, {top}): the heading was not drawn ({dark} dark pixels)")
        levels, grey_pixels = greys(screen, range(left, min(width, left + 400)), range(max(0, top - 170), max(0, top - 60)))
        if levels < GREYS_MIN or grey_pixels < GREY_PIXELS_MIN:
            fail(f"the heading above the block at ({left}, {top}) is not anti-aliased: {levels} grey levels in {grey_pixels} pixels, "
                 f"not {GREYS_MIN} in {GREY_PIXELS_MIN} (the bitmap font, not TrueType?)")
        print(f"netsurf-window-check: the block 200 x 100 at ({left}, {top}), white beside it, "
              f"{dark} dark pixels of text above, {levels} grey levels in {grey_pixels} pixels")
        print(f"{left} {top}")
    elif args[0] == "scrolled":
        was = (int(args[2]), int(args[3]))
        if (left, top) != (was[0], was[1] - SCROLL):
            fail(f"the block is at ({left}, {top}), not at ({was[0]}, {was[1] - SCROLL}): "
                 f"the page did not scroll by {SCROLL} pixels")
        print(f"netsurf-window-check: the block moved from {was} to ({left}, {top}), {SCROLL} pixels up")
    else:
        print(f"netsurf-window-check: the block 200 x 100 at ({left}, {top}) after the resize")


main()
