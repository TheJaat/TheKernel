#!/usr/bin/env python3
"""cwindow-check.py - what cwindow (c-window-1) drew is on the screen.

    usage: cwindow-check.py first SCREEN.ppm
           cwindow-check.py second SCREEN.ppm WIDTHxHEIGHT
           cwindow-check.py popups SCREEN.ppm

first:  a magenta 200x100 block, a green one of the same size 210
        pixels to its right on the same rows, and white between them -
        the 440x240 window's drawing (libc/programs/cwindow.c);
second: a blue WIDTHxHEIGHT block - the same window resized (to what
        the display asked for) and drawn again - and no magenta left;
popups: k233-popup-1's three popups over the blue window - a cyan
        120x80 menu 20 right of and 30 below the window's corner, an
        orange 100x60 submenu right of it, 20 lower, and a yellow 80x24
        tool tip 280 right of the menu, on its row - each whole, no frame
        (their colours are exact: a frame or the window over them would
        cut a block short).

A block is every pixel of its exact colour on the screen: their bounds
must be the size asked for, and every pixel within them that colour. So
a block drawn smaller, larger, in pieces or not at all fails, and so do
stray pixels of the colour elsewhere. The window's whole content is a
block, so its bottom-right 12x12 is left out: the display draws its
resize grip there (gui/src/desktop.rs's GRIP). Exits 0 with what it found, or 1
with the first thing wrong.
"""
import sys


def read_ppm(path):
    """Width, height and the RGB bytes of a binary PPM."""
    with open(path, "rb") as f:
        data = f.read()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while data[pos:pos + 1] not in (b"\n", b""):
                pos += 1
            continue
        start = pos
        while not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(data[start:pos])
    if fields[0] != b"P6" or fields[3] != b"255":
        sys.exit(f"cwindow-check: {path} is not a binary PPM with 255 levels")
    width, height = int(fields[1]), int(fields[2])
    pixels = data[pos + 1:]
    if len(pixels) < width * height * 3:
        sys.exit(f"cwindow-check: {path} is cut short")
    return width, height, pixels


def where(screen, rgb):
    """Every (x, y) of exactly `rgb`."""
    width, height, pixels = screen
    want = bytes(rgb)
    found = []
    for y in range(height):
        row = pixels[y * width * 3:(y + 1) * width * 3]
        at = row.find(want)
        while at != -1:
            if at % 3 == 0:
                found.append((at // 3, y))
            at = row.find(want, at + 1)
    return found


GRIP = 12


def block(screen, rgb, name, size, grip=False):
    """The top-left of the one solid block of `rgb`, which must be
    `size` (width, height) - all of it, but its bottom-right GRIP x
    GRIP if `grip`."""
    found = where(screen, rgb)
    xs, ys, count = [x for x, _ in found], [y for _, y in found], len(found)
    if count == 0:
        fail(f"no {name} on the screen")
    left, top = min(xs), min(ys)
    found = (max(xs) - left + 1, max(ys) - top + 1)
    if found != size:
        fail(f"the {name} block is {found[0]}x{found[1]} at ({left}, {top}), not {size[0]}x{size[1]}")
    if not grip:
        if count != size[0] * size[1]:
            fail(f"the {name} block at ({left}, {top}) has {size[0] * size[1] - count} pixels of another colour")
        return left, top
    grip_left, grip_top = left + size[0] - GRIP, top + size[1] - GRIP
    for y in range(top, top + size[1]):
        for x in range(left, left + size[0]):
            if (x < grip_left or y < grip_top) and pixel(screen, x, y) != tuple(rgb):
                fail(f"({x}, {y}) in the {name} block at ({left}, {top}) is {pixel(screen, x, y)}, outside the grip")
    return left, top


def pixel(screen, x, y):
    width, _, pixels = screen
    at = (y * width + x) * 3
    return tuple(pixels[at:at + 3])


def fail(why):
    print(f"cwindow-check: {why}")
    sys.exit(1)


def main():
    if not (sys.argv[1:2] in (["first"], ["popups"]) and len(sys.argv) == 3 or sys.argv[1:2] == ["second"] and len(sys.argv) == 4):
        sys.exit(__doc__)
    screen = read_ppm(sys.argv[2])
    if sys.argv[1] == "first":
        left, top = block(screen, (255, 0, 255), "magenta", (200, 100))
        green = block(screen, (0, 255, 0), "green", (200, 100))
        if green != (left + 210, top):
            fail(f"the green block is at {green}, not 210 pixels right of magenta's ({left}, {top})")
        for y in (top, top + 50, top + 99):
            for x in range(left + 200, left + 210):
                if pixel(screen, x, y) != (255, 255, 255):
                    fail(f"({x}, {y}) between the blocks is {pixel(screen, x, y)}, not white")
        print(f"cwindow-check: magenta and green 200x100 at ({left}, {top}) and {green}, white between")
    elif sys.argv[1] == "popups":
        blue = where(screen, (0, 0, 255))
        if not blue:
            fail("no blue window on the screen")
        corner = (min(x for x, _ in blue), min(y for _, y in blue))
        menu = block(screen, (0, 255, 255), "cyan menu", (120, 80))
        if menu != (corner[0] + 20, corner[1] + 30):
            fail(f"the menu is at {menu}, not (20, 30) from the window's corner {corner}")
        sub = block(screen, (255, 128, 0), "orange submenu", (100, 60))
        if sub != (menu[0] + 120, menu[1] + 20):
            fail(f"the submenu is at {sub}, not right of the menu's item at {menu}")
        tip = block(screen, (255, 255, 0), "yellow tool tip", (80, 24))
        if tip != (menu[0] + 280, menu[1]):
            fail(f"the tool tip is at {tip}, not 280 right of the menu at {menu}")
        print(f"cwindow-check: menu at {menu}, submenu at {sub}, tool tip at {tip}, over the window at {corner}")
    else:
        size = tuple(int(n) for n in sys.argv[3].split("x"))
        left, top = block(screen, (0, 0, 255), "blue", size, grip=True)
        left_over = where(screen, (255, 0, 255))
        if left_over:
            fail(f"{len(left_over)} magenta pixels are still on the screen after the resize, first at {left_over[0]}")
        print(f"cwindow-check: blue {size[0]}x{size[1]} at ({left}, {top}), no magenta left")


main()
