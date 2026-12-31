#!/usr/bin/env python3
"""look-check.py PICTURE.ppm - a window without the focus, on the dark
theme, looks as look-1 draws it (docs/design/look.md section 2):

- its shadow is the unfocused one: right of its edge, the wallpaper
  mixed towards black by 64 of 255 (gui::compose::SHADOW_UNFOCUSED), not
  the focused window's 96 - checked on 20 rows or more;
- its top corners are rounded and anti-aliased: the very corner pixel is
  what is behind, and in the corner's 8x8 square some pixels are mixes,
  neither the edge, the title bar nor what is behind (the old corners
  were all one or the other).

The window is found by its edge's colour (the dark theme's `border`,
08 0C 18): the longest column of it is its left edge. gui-test.sh's
counter, beside the focused terminal. Prints what it found; exits 1
with the reason if the picture does not show it.
"""
import sys

BORDER = (0x08, 0x0C, 0x18)
UNFOCUSED, FOCUSED = 64, 96
RADIUS = 8


def fail(why):
    print("look-check: " + why)
    sys.exit(1)


def read(path):
    data = open(path, "rb").read()
    magic, size, depth, pixels = data.split(b"\n", 3)
    if magic != b"P6":
        fail(path + " is not a binary PPM")
    width, height = map(int, size.split())
    return width, height, pixels


def main():
    width, height, pixels = read(sys.argv[1])

    def at(x, y):
        i = (y * width + x) * 3
        return tuple(pixels[i:i + 3])

    # The longest run down a column of the edge's colour: the left edge.
    best = (0, 0, 0)
    for x in range(width):
        run = 0
        for y in range(height):
            run = run + 1 if at(x, y) == BORDER else 0
            if run > best[0]:
                best = (run, x, y)
    run, left, bottom = best
    if run < 40:
        fail(f"no window's edge in the picture (the longest is {run} pixels)")
    top_of_run = bottom - run + 1
    # The right edge: the next pixel of the edge's colour along a row in
    # the middle of that run, past the content.
    middle = (top_of_run + bottom) // 2
    right = next((x for x in range(left + 20, width) if at(x, middle) == BORDER), None)
    if right is None or right + 12 >= width:
        fail(f"no right edge for the window whose left edge is column {left}")
    print(f"look-check: a window from column {left} to {right}, its edges from row {top_of_run} to {bottom}")

    # The shadow beside the right edge: as the unfocused window's.
    def mixed(channel, alpha):
        return (channel * (255 - alpha) + 127) // 255

    rows = [y for y in range(top_of_run + 30, bottom - 30)]
    unfocused = focused = 0
    for y in rows:
        near, far = at(right + 1, y), at(right + 10, y)
        if all(abs(n - mixed(f, UNFOCUSED)) <= 3 for n, f in zip(near, far)):
            unfocused += 1
        if all(abs(n - mixed(f, FOCUSED)) <= 3 for n, f in zip(near, far)):
            focused += 1
    print(f"look-check: its shadow is the unfocused one on {unfocused} of {len(rows)} rows (the focused one's on {focused})")
    if unfocused < 20 or focused > unfocused // 4:
        fail("the window without the focus does not have the lighter shadow")

    # The frame's top row: up the column a little in from the edge, the
    # first pixel of the edge's colour above the title bar.
    column = left + 2 * RADIUS
    top = next((y for y in range(top_of_run, max(top_of_run - 60, 0), -1) if at(column, y) == BORDER), None)
    if top is None:
        fail(f"no top edge above column {column}")
    behind = at(left - 4, top)
    if any(abs(a - b) > 3 for a, b in zip(at(left, top), behind)):
        fail(f"the corner pixel ({left}, {top}) is {at(left, top)}, not what is behind ({behind})")
    bar = at(left + RADIUS + 4, top + RADIUS)
    mixes = 0
    for j in range(RADIUS):
        for i in range(RADIUS):
            p = at(left + i, top + j)
            row_bar = at(left + RADIUS + 4, top + j)
            if p != BORDER and p != row_bar and any(abs(a - b) > 3 for a, b in zip(p, behind)):
                mixes += 1
    print(f"look-check: its top-left corner at ({left}, {top}): {mixes} pixels mixed with what is behind (the bar {bar})")
    if mixes < 4:
        fail("the corner is not anti-aliased")


if __name__ == "__main__":
    main()
