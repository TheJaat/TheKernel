#!/usr/bin/env python3
"""dtb-without.py IN OUT NODE PROPERTY [NODE PROPERTY ...] - copies a
device tree blob, leaving out one property of one node (or one of each
pair given).

For the boot tests: a tree with something missing is how the kernel's
"the tree does not say" paths are reached. Nothing is moved: the
property's bytes are overwritten with NOP tokens, which a reader skips.

NODE is the node's own name as written in the tree ("chosen",
"pl011@9000000"), not a path; "/" is the root (whose name is empty).
Each pair must name exactly one property in the tree.

Several pairs (dt-coherent-1): a device's "dma-coherent" is inherited
from the buses above it, and QEMU's virt writes it on the root as well
as on each device - so a tree whose device is not coherent leaves out
both: `... pcie@10000000 dma-coherent / dma-coherent`.
"""
import struct
import sys

BEGIN, END, PROP, NOP, FINISH = 1, 2, 3, 4, 9


def main():
    if len(sys.argv) < 5 or len(sys.argv) % 2 != 1:
        sys.exit("usage: dtb-without.py IN OUT NODE PROPERTY [NODE PROPERTY ...]")
    source, target = sys.argv[1:3]
    pairs = [("" if node == "/" else node, prop) for node, prop in zip(sys.argv[3::2], sys.argv[4::2])]
    blob = bytearray(open(source, "rb").read())
    structure, strings = struct.unpack(">II", blob[8:16])
    at = structure
    names = []          # the nodes the walk is inside, outermost first
    removed = {pair: 0 for pair in pairs}
    while True:
        (token,) = struct.unpack(">I", blob[at:at + 4])
        start = at
        at += 4
        if token == BEGIN:
            end = blob.index(0, at)
            names.append(blob[at:end].decode())
            at = (end + 4) & ~3
        elif token == END:
            names.pop()
        elif token == PROP:
            length, name_offset = struct.unpack(">II", blob[at:at + 8])
            at = (at + 8 + length + 3) & ~3
            name_end = blob.index(0, strings + name_offset)
            name = blob[strings + name_offset:name_end].decode()
            if names and (names[-1], name) in removed:
                for offset in range(start, at, 4):
                    blob[offset:offset + 4] = struct.pack(">I", NOP)
                removed[(names[-1], name)] += 1
        elif token == FINISH:
            break
        elif token != NOP:
            sys.exit(f"dtb-without: not a device tree token at {start:#x}: {token:#x}")
    for (node, prop), count in removed.items():
        if count != 1:
            sys.exit(f"dtb-without: found {count} properties '{prop}' in a node '{node or '/'}', not 1")
    open(target, "wb").write(blob)


main()
