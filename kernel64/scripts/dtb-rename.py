#!/usr/bin/env python3
"""dtb-rename.py IN OUT NODE OLD NEW - copies a device tree blob, giving
one property of one node a new name; its value is kept.

For the boot tests (k206-1): RISC-V's devices see the caches unless the
tree says "dma-noncoherent", and QEMU's `virt` never says it - but it
says "dma-coherent" on its PCI bridge, an empty property like the one
wanted. Renaming that one gives a board whose bridge does not see the
caches: `... pci@30000000 dma-coherent dma-noncoherent`.

Nothing in the structure moves: the property's name is an offset into
the strings block, and NEW is added at that block's end if it is not
there already. So the strings block must be the blob's last part (as
QEMU and dtc write it), and the blob grows by NEW's length and a NUL.

NODE is the node's own name as written in the tree ("pci@30000000"),
not a path; "/" is the root. It must name exactly one property OLD.
"""
import struct
import sys

BEGIN, END, PROP, NOP, FINISH = 1, 2, 3, 4, 9


def main():
    if len(sys.argv) != 6:
        sys.exit("usage: dtb-rename.py IN OUT NODE OLD NEW")
    source, target, wanted_node, old, new = sys.argv[1:6]
    wanted_node = "" if wanted_node == "/" else wanted_node
    blob = bytearray(open(source, "rb").read())
    (magic, total, structure, strings, _reserve, _version, _last, _boot, strings_size, _structure_size) = struct.unpack(">10I", blob[:40])
    if magic != 0xD00DFEED:
        sys.exit("dtb-rename: not a device tree blob")
    if strings + strings_size != total or total != len(blob):
        sys.exit("dtb-rename: the strings block is not the blob's last part")
    table = bytes(blob[strings:strings + strings_size])
    # The new name's offset: an existing string that is exactly it, or
    # one added at the end.
    offset = 0
    while offset < len(table):
        end = table.index(b"\0", offset)
        if table[offset:end].decode() == new:
            break
        offset = end + 1
    else:
        offset = len(table)
        blob += new.encode() + b"\0"
        strings_size += len(new) + 1
        struct.pack_into(">I", blob, 32, strings_size)
        struct.pack_into(">I", blob, 4, len(blob))
    at = structure
    names = []
    renamed = 0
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
            name_end = table.index(b"\0", name_offset)
            name = table[name_offset:name_end].decode()
            if names and names[-1] == wanted_node and name == old:
                struct.pack_into(">I", blob, at + 4, offset)
                renamed += 1
            at = (at + 8 + length + 3) & ~3
        elif token == FINISH:
            break
        elif token != NOP:
            sys.exit(f"dtb-rename: not a device tree token at {start:#x}: {token:#x}")
    if renamed != 1:
        sys.exit(f"dtb-rename: found {renamed} properties '{old}' in a node '{wanted_node or '/'}', not 1")
    open(target, "wb").write(blob)


main()
