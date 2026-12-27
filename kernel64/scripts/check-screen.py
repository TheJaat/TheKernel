"""check-screen.py - checks a QEMU screendump (binary PPM) shows what the
display service paints: a navy panel across the top, the wallpaper
below it (a navy gradient with a warm and a cool glow), and the
console's text.

    usage: check-screen.py SCREEN.ppm [MAX_INK]

With MAX_INK, also checks there is no more text than that on the screen
(in sampled pixels). The boot test ends by printing 300 lines, clearing
the screen and printing one word: the display draws only cells that
changed, so a cell it wrongly believed unchanged would be left over
from the 300 lines - far more ink than one word.

Exits 0 if it matches, 1 (with the reason) if not. The display service
runs in ring 3, so a correct screen proves the whole path: the kernel
made the framebuffer a memory object, init passed it on, the service
mapped it and wrote the pixels.
"""
import sys


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    # Header: "P6" width height maxval, separated by whitespace, then one
    # whitespace byte, then width * height RGB triples.
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        start = pos
        while not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(data[start:pos])
    if fields[0] != b"P6" or fields[3] != b"255":
        raise ValueError("not an 8-bit binary PPM")
    width, height = int(fields[1]), int(fields[2])
    return width, height, data[pos + 1:]


def main():
    width, height, pixels = read_ppm(sys.argv[1])

    def at(x, y):
        o = 3 * (y * width + x)
        return tuple(pixels[o:o + 3])

    # The panel: a twelfth of the screen, 40 rows at most (ui-polish-1),
    # its middle clear of the start button, the task buttons and the
    # clock; the wallpaper below it, gui::look's - its colours at the
    # same places of every screen's size, so one set of values.
    band = min(height // 12, 40)
    checks = [
        ("the panel's navy", at(width // 2, band // 2), (0x0E, 0x15, 0x28)),
        ("the wallpaper just below the panel", at(width // 2, band + 2), (0x0E, 0x26, 0x43)),
        ("the wallpaper's bottom, lit by its warm glow", at(width // 2, height - 1), (0x1B, 0x35, 0x4F)),
    ]
    for what, got, want in checks:
        if any(abs(g - w) > 8 for g, w in zip(got, want)):
            print(f"screen: {what} is {got}, expected about {want}")
            return 1
    # Text: the console's light grey-blue, below the band. Some hundreds
    # of pixels of it at least - the welcome lines and the typed line.
    text = (0xE0, 0xE8, 0xF0)
    top = band
    ink = sum(
        1
        for y in range(top, height, 2)
        for x in range(0, width, 2)
        if all(abs(g - w) <= 8 for g, w in zip(at(x, y), text))
    )
    if ink < 200:
        print(f"screen: only {ink} sampled pixels of text below the band - no console?")
        return 1
    if len(sys.argv) > 2 and ink > int(sys.argv[2]):
        print(f"screen: {ink} sampled pixels of text, more than the {sys.argv[2]} a cleared screen should have - stale cells?")
        return 1
    print(f"screen: {width}x{height}, painted as expected, with text ({ink} sampled pixels)")
    return 0


sys.exit(main())
