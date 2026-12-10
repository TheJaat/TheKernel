#!/usr/bin/env python3
"""volume-id.py IMAGE - the TaajFS volume id on a disk image, as the
loaders read it (TheBootloader's bootdisk.h, usb-volid-1): the volume
found (sector 0, an MBR's 0x7F entry, or a GPT's TaajFS entry), its two
superblock slots' first sectors, a slot trusted only when its CRC-32 at
byte 88 (zlib's, over bytes 0-87) holds, the higher generation's id.
Prints it as 8-4-4-4-12 hex digits, or nothing if there is none."""

import struct
import sys
import zlib

MAGIC, VERSION, BLOCK, FEATURE = 0x5346414A, 20, 4096, 0x10
GPT_TYPE = bytes([0x6b, 0x9d, 0x26, 0x63, 0x35, 0xdb, 0x54, 0x48, 0x9c, 0xd8, 0x78, 0x7a, 0xf8, 0x48, 0xb8, 0x7b])


def sector(f, n):
    f.seek(n * 512)
    return f.read(512).ljust(512, b"\0")


def find(f):
    s0, s1 = sector(f, 0), sector(f, 1)
    if struct.unpack_from("<I", s0)[0] == MAGIC:
        return 0
    if s0[510:512] != b"\x55\xaa":
        return None
    entries = [s0[446 + 16 * n:462 + 16 * n] for n in range(4)]
    if not any(e[4] == 0xEE for e in entries):
        for e in entries:
            first, count = struct.unpack_from("<II", e, 8)
            if e[4] == 0x7F and first > 0 and count > BLOCK // 512:
                return first
        return None
    if s1[:8] != b"EFI PART":
        return None
    at, count, size = struct.unpack_from("<QII", s1, 72)
    if at < 2 or size not in (128, 256, 512):
        return None
    for n in range(min(count, 128)):
        e = sector(f, at + n * size // 512)[(n % (512 // size)) * size:][:size]
        first, last = struct.unpack_from("<QQ", e, 32)
        if e[:16] == GPT_TYPE and first > 0 and last > first + BLOCK // 512:
            return first
    return None


def slot(s):
    magic, version, block, _, generation = struct.unpack_from("<5I", s)
    features = struct.unpack_from("<I", s, 28)[0]
    if magic != MAGIC or version < VERSION or block != BLOCK or not features & FEATURE:
        return None
    if zlib.crc32(s[:88]) != struct.unpack_from("<I", s, 88)[0] or s[72:88] == bytes(16):
        return None
    return generation, s[72:88]


with open(sys.argv[1], "rb") as f:
    first = find(f)
    if first is not None:
        slots = [x for x in (slot(sector(f, first)), slot(sector(f, first + BLOCK // 512))) if x]
        if slots:
            h = max(slots, key=lambda x: x[0])[1].hex()
            print(f"{h[:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:]}")
