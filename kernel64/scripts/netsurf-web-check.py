#!/usr/bin/env python3
"""netsurf-web-check.py - NetSurf's page of pictures fetched from the
host, on the screen (netsurf-web-test.sh, K235 step 3, k235-web-1).

    usage: netsurf-web-check.py pictures SCREEN.ppm PHOTO.rgb
           netsurf-web-check.py refused SCREEN.ppm

SCREEN is the machine's whole screen (QEMU's screendump): the desktop,
and on it NetSurf's window. The test's page (netsurf-web-host.py) has a
PNG of 160 x 120 pixels of #e01a7a, which nothing else on the screen
is, and below it, a block of its own, the JPEG (37 x 29); PHOTO is the
JPEG's pixels as libjpeg decodes them (image/testdata/base444.rgb, RGB).

pictures: every #e01a7a pixel is in one solid 160 x 120 rectangle - the
          PNG, decoded by the image crate and drawn at its size - and
          just below it (within 24 pixels down and 4 across, wherever the
          block's line falls) the JPEG's 37 x 29 pixels, within a mean
          of 8 levels of libjpeg's (the crate's own test holds it to 2;
          this allows for the screen's colour depth) and none more than
          64 off; and the paragraph below them anti-aliased - at least
          GREYS_MIN grey levels in GREY_PIXELS_MIN pixels in the 70
          pixels below the JPEG (k235-fonts-2: TrueType, not the bitmap
          font); prints where each is.
refused:  no #e01a7a pixels at all (fewer than 16, for a cursor): the
          page was not shown - NetSurf's error page is.

Exits 0 with what it found, or 1 with the first thing wrong.
"""
import sys

PINK = (0xE0, 0x1A, 0x7A)
PNG = (160, 120)
PHOTO = (37, 29)
# Anti-aliased text (k235-fonts-2, as netsurf-check.py): TheTaaJ's
# TrueType glyphs blended onto the page leave grey levels between the
# text's black and the page's white; the built-in bitmap font draws
# each pixel all or nothing. A grey here is a pixel whose channels are
# within 12 of each other (the screen's depth may round them apart), by
# its mean, from 16 to 239 (black and white, rounded, are not greys).
GREYS_MIN = 8
GREY_PIXELS_MIN = 30
TEXT_BAND = 70


def fail(why):
    print(f"netsurf-web-check: {why}")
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


def pink_pixels(screen):
    width, height, pixels = screen
    want = bytes(PINK)
    found = []
    for y in range(height):
        row = pixels[y * width * 3:(y + 1) * width * 3]
        at = row.find(want)
        while at >= 0:
            if at % 3 == 0:
                found.append((at // 3, y))
            at = row.find(want, at + 1)
    return found


def png_block(screen):
    """The top-left of the one solid 160 x 120 pink rectangle."""
    found = pink_pixels(screen)
    if not found:
        fail("no #e01a7a pixels: the PNG was not drawn")
    xs = [x for x, _ in found]
    ys = [y for _, y in found]
    left, top, right, bottom = min(xs), min(ys), max(xs), max(ys)
    size = (right - left + 1, bottom - top + 1)
    if size != PNG:
        fail(f"the #e01a7a pixels span {size[0]} x {size[1]} at ({left}, {top}), not the PNG's {PNG[0]} x {PNG[1]}")
    if len(found) != PNG[0] * PNG[1]:
        fail(f"the PNG at ({left}, {top}) is not solid: {len(found)} of {PNG[0] * PNG[1]} pixels")
    return left, top


def photo_at(screen, reference, x0, y0):
    """The mean and the largest difference of the screen's 37 x 29 at
    (x0, y0) from the reference; None if it does not fit."""
    width, height, pixels = screen
    if x0 < 0 or y0 < 0 or x0 + PHOTO[0] > width or y0 + PHOTO[1] > height:
        return None
    total = most = 0
    for y in range(PHOTO[1]):
        got = pixels[((y0 + y) * width + x0) * 3:((y0 + y) * width + x0 + PHOTO[0]) * 3]
        want = reference[y * PHOTO[0] * 3:(y + 1) * PHOTO[0] * 3]
        for a, b in zip(got, want):
            d = abs(a - b)
            total += d
            most = max(most, d)
    return total / (PHOTO[0] * PHOTO[1] * 3), most


def greys(screen, xs, ys):
    """The grey levels in the band, and how many pixels have one."""
    width, height, pixels = screen
    levels = {}
    for y in ys:
        for x in xs:
            if 0 <= x < width and 0 <= y < height:
                at = (y * width + x) * 3
                p = pixels[at:at + 3]
                if max(p) - min(p) <= 12 and 16 <= sum(p) // 3 <= 239:
                    levels[sum(p) // 3] = levels.get(sum(p) // 3, 0) + 1
    return len(levels), sum(levels.values())


def pictures(screen, reference_path):
    with open(reference_path, "rb") as f:
        reference = f.read()
    if len(reference) != PHOTO[0] * PHOTO[1] * 3:
        fail(f"{reference_path} is not {PHOTO[0]} x {PHOTO[1]} RGB")
    x, y = png_block(screen)
    best = None
    for dy in range(PNG[1], PNG[1] + 25):
        for dx in range(-4, 5):
            found = photo_at(screen, reference, x + dx, y + dy)
            if found is not None and (best is None or found[0] < best[0][0]):
                best = (found, x + dx, y + dy)
    if best is None:
        fail(f"no room below the PNG at ({x}, {y}) for the JPEG")
    (mean, most), px, py = best
    if mean > 8 or most > 64:
        fail(f"the JPEG is not below the PNG at ({x}, {y}): the nearest match, at ({px}, {py}), is a mean of {mean:.1f} levels off, at most {most}")
    print(f"the PNG: solid {PNG[0]} x {PNG[1]} #e01a7a at ({x}, {y})")
    print(f"the JPEG: {PHOTO[0]} x {PHOTO[1]} at ({px}, {py}), a mean of {mean:.2f} levels from libjpeg's, at most {most}")
    below = py + PHOTO[1] + 1
    levels, grey_pixels = greys(screen, range(x, x + 400), range(below, below + TEXT_BAND))
    if levels < GREYS_MIN or grey_pixels < GREY_PIXELS_MIN:
        fail(f"the text below the JPEG is not anti-aliased: {levels} grey levels in {grey_pixels} pixels, "
             f"not {GREYS_MIN} in {GREY_PIXELS_MIN} (the bitmap font, not TrueType?)")
    print(f"the text below: {levels} grey levels in {grey_pixels} pixels")


def refused(screen):
    found = pink_pixels(screen)
    if len(found) >= 16:
        fail(f"{len(found)} #e01a7a pixels: the page's PNG is on the screen, so the page was shown")
    print("no PNG on the screen: the page was not shown")


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "pictures":
        pictures(read_ppm(sys.argv[2]), sys.argv[3])
    elif len(sys.argv) == 3 and sys.argv[1] == "refused":
        refused(read_ppm(sys.argv[2]))
    else:
        fail("usage: netsurf-web-check.py pictures SCREEN.ppm PHOTO.rgb | refused SCREEN.ppm")


main()
