#!/usr/bin/env python3
"""dtb-add.py IN OUT NODE PROPERTY - copies a device tree blob, giving
one node one more property, empty (as "dma-noncoherent" is).

For the boot tests (k225-rest-2): a tree that says something QEMU's own
never says is how the kernel's handling of it is reached. dtb-without.py
takes a property away and dtb-set.py changes one; this adds one.

NODE is the node's own name as written in the tree, not a path; "/" is
the root (whose name is empty), whose properties every node below it
inherits where the binding says so. Exactly one node may have the name.

The structure block grows by the property's 12 bytes, and the name goes
at the end of the strings block: the blob is laid out again as QEMU
writes it - header, reserved memory, structure, strings - and the
header's sizes and offsets follow.
"""
import struct
import sys

BEGIN, END, PROP, NOP, FINISH = 1, 2, 3, 4, 9


def main():
    if len(sys.argv) != 5:
        sys.exit("usage: dtb-add.py IN OUT NODE PROPERTY")
    source, target, node, prop = sys.argv[1:]
    wanted = "" if node == "/" else node
    blob = open(source, "rb").read()
    (magic, _total, off_struct, off_strings, off_reserved, _version, _compatible, _cpu, size_strings, size_struct) = struct.unpack(">10I", blob[:40])
    if magic != 0xD00DFEED:
        sys.exit("dtb-add: not a device tree blob")
    if not off_reserved <= off_struct < off_struct + size_struct <= off_strings:
        sys.exit("dtb-add: not laid out header, reserved memory, structure, strings")
    structure = bytearray(blob[off_struct:off_struct + size_struct])
    strings = bytearray(blob[off_strings:off_strings + size_strings])

    # Where the node's properties start: right after its name.
    at = 0
    found = []
    while True:
        (token,) = struct.unpack(">I", structure[at:at + 4])
        at += 4
        if token == BEGIN:
            end = structure.index(0, at)
            name = structure[at:end].decode()
            at = (end + 4) & ~3
            if name == wanted:
                found.append(at)
        elif token == PROP:
            length, _ = struct.unpack(">II", structure[at:at + 8])
            at = (at + 8 + length + 3) & ~3
        elif token == FINISH:
            break
        elif token not in (END, NOP):
            sys.exit(f"dtb-add: not a device tree token at {at - 4:#x}: {token:#x}")
    if len(found) != 1:
        sys.exit(f"dtb-add: found {len(found)} nodes '{node}', not 1")

    # The name: reused if the strings have it, else added at their end.
    key = prop.encode() + b"\0"
    offset = 0
    while offset < len(strings):
        end = strings.index(0, offset)
        if strings[offset:end + 1] == key:
            break
        offset = end + 1
    else:
        offset = len(strings)
        strings += key

    structure[found[0]:found[0]] = struct.pack(">III", PROP, 0, offset)
    out = bytearray(blob[:off_struct]) + structure + strings
    header = list(struct.unpack(">10I", out[:40]))
    header[1] = len(out)
    header[3] = off_struct + len(structure)
    header[8] = len(strings)
    header[9] = len(structure)
    out[:40] = struct.pack(">10I", *header)
    open(target, "wb").write(out)


main()
