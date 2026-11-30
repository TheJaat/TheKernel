#!/usr/bin/env python3
"""check-rows.py - finds rows of text, drawn on the host, on a picture
of TheTaaJ's screen, pixel for pixel (K117, the languages test).

    usage: check-rows.py SCREEN.ppm WHAT ROW.ppm ...

Each ROW.ppm is a line of text as the terminal or the editor draws it
(gui/examples/rows.rs: the same fonts, shaping and layout, run on the
host). It must be somewhere on the screen exactly - every pixel - which
holds only if the program on TheTaaJ found the fonts on its disk, shaped
each cluster, put it in the cells it takes, and drew right-to-left text
in the order it is read. WHAT names the program in the verdict.

Exits 0 if every row is found (and says where), 1 at the first that is
not, with how near the best place came.
"""
import sys


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        start = pos
        while not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(data[start:pos])
    if fields[0] != b"P6" or fields[3] != b"255":
        raise ValueError(path + ": not an 8-bit binary PPM")
    width, height = int(fields[1]), int(fields[2])
    pixels = data[pos + 1:pos + 1 + width * height * 3]
    return width, height, [pixels[y * width * 3:(y + 1) * width * 3] for y in range(height)]


def find(screen, row):
    """Where `row` is on `screen` (x, y), or None, and the most of its
    pixel rows that matched anywhere."""
    width, height, lines = screen
    rw, rh, rows = row
    # The row of the picture with the most colours: found first, then
    # the rest checked under and above it.
    anchor = max(range(rh), key=lambda r: len(set(rows[r][i:i + 3] for i in range(0, len(rows[r]), 3))))
    best = 0
    for y in range(anchor, height - (rh - anchor) + 1):
        at = lines[y].find(rows[anchor])
        while at >= 0:
            if at % 3 == 0:
                x = at // 3
                same = sum(lines[y - anchor + r][at:at + rw * 3] == rows[r] for r in range(rh))
                if same == rh:
                    return (x, y - anchor), rh
                best = max(best, same)
            at = lines[y].find(rows[anchor], at + 1)
    return None, best


def main():
    screen = read_ppm(sys.argv[1])
    what = sys.argv[2]
    for path in sys.argv[3:]:
        row = read_ppm(path)
        place, best = find(screen, row)
        if place is None:
            print(f"{what}: {path} ({row[0]}x{row[1]}) is not on the screen; at best {best} of its {row[1]} pixel rows matched")
            return 1
        print(f"{what}: {path.rsplit('/', 1)[-1]} at {place}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
