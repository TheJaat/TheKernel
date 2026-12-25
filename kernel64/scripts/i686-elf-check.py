#!/usr/bin/env python3
"""i686-elf-check.py KERNEL_ELF - checks the i686 kernel's file (K175,
k175-5) without booting it: what a multiboot-1 loader will do with it,
and what the first instructions count on.

A multiboot loader (QEMU's `-kernel`, GRUB) finds the header in the
file's first 8 KiB, loads each PT_LOAD segment at its physical address,
and jumps to the entry with paging off. So:

  - an ELF32 executable for the 386, little-endian;
  - the header: 4-byte aligned in the first 8 KiB, magic 0x1BADB002,
    the flags this kernel asks for (page-aligned modules, the memory
    information; not the a.out addresses), the three words summing to 0,
    and inside the text segment's bytes, at its very start;
  - every segment linked at its physical address plus the window
    (0x80000000, k175-4's W32), the first at 0x80100000 (physical 1 MiB),
    page-aligned, never writable and executable at once;
  - the entry `_start`'s physical address, in the text segment;
  - everything inside the boot tables' reach (the first GiB, mapped at 0
    and at the window by `_start`), the boot tables and stack where the
    first instructions need them: page-aligned tables, a 16-byte aligned
    stack with its guard page right below, .bss on page boundaries.

The numbers are src/i686.rs's (KERNEL_WINDOW, LOAD_ADDRESS, early::REACH,
multiboot::*), which its host tests pin to these same values. Reads the
file with Python alone (no LLVM needed). Exit status 0 if every check
passes; otherwise each failure is said, and the status is 1.
"""
import struct
import sys

KERNEL_WINDOW = 0x8000_0000
LOAD_ADDRESS = 0x10_0000
REACH = 1 << 30
PAGE = 4096
MAGIC = 0x1BAD_B002
FLAGS = 0b11
SEARCH = 8192

PT_LOAD = 1
PF_X, PF_W = 1, 2
SHT_SYMTAB = 2


def symbols(data, sections):
    """Name -> address, from .symtab."""
    found = {}
    for (_, kind, _, _, offset, size, link, _, _, entsize) in sections:
        if kind != SHT_SYMTAB:
            continue
        strings = sections[link]
        names = data[strings[4]:strings[4] + strings[5]]
        for at in range(offset, offset + size, entsize):
            name, value = struct.unpack_from("<II", data, at)
            end = names.index(b"\0", name)
            found[names[name:end].decode()] = value
    return found


def check(data):
    failures = []

    def expect(ok, what):
        if not ok:
            failures.append(what)
        return ok

    if not expect(data[:4] == b"\x7fELF", "not an ELF file"):
        return failures
    ident_class, ident_data = data[4], data[5]
    if not expect(ident_class == 1 and ident_data == 1, f"not ELF32 little-endian (class {ident_class}, data {ident_data})"):
        return failures
    (kind, machine, _, entry, phoff, shoff, _, _, phentsize, phnum, shentsize, shnum, _) = struct.unpack_from("<HHIIIIIHHHHHH", data, 16)
    expect(kind == 2, f"not an executable (type {kind})")
    expect(machine == 3, f"not for the 386 (machine {machine})")

    segments = [struct.unpack_from("<IIIIIIII", data, phoff + i * phentsize) for i in range(phnum)]
    loads = [s for s in segments if s[0] == PT_LOAD]
    sections = [struct.unpack_from("<IIIIIIIIII", data, shoff + i * shentsize) for i in range(shnum)]
    names = symbols(data, sections)

    if not expect(loads, "no PT_LOAD segment"):
        return failures
    for (_, offset, vaddr, paddr, filesz, memsz, flags, align) in loads:
        where = f"the segment at {vaddr:#x}"
        expect(vaddr - paddr == KERNEL_WINDOW, f"{where}: physical {paddr:#x}, not its address less {KERNEL_WINDOW:#x}")
        expect(paddr >= LOAD_ADDRESS, f"{where}: physical {paddr:#x} below 1 MiB")
        expect(vaddr % PAGE == 0 and offset % PAGE == 0, f"{where}: not on a page")
        expect(memsz >= filesz, f"{where}: memory size below file size")
        expect(not (flags & PF_W and flags & PF_X), f"{where}: writable and executable")
        expect(paddr + memsz <= REACH, f"{where}: ends at {paddr + memsz:#x}, past the boot tables' reach")
    first = min(loads, key=lambda s: s[3])
    expect(first[3] == LOAD_ADDRESS and first[2] == KERNEL_WINDOW + LOAD_ADDRESS,
           f"the first segment at {first[2]:#x} (physical {first[3]:#x}), not {KERNEL_WINDOW + LOAD_ADDRESS:#x} ({LOAD_ADDRESS:#x})")

    # The multiboot header: the first magic word on a 4-byte boundary.
    header = next((at for at in range(0, min(SEARCH, len(data)) - 11, 4)
                   if struct.unpack_from("<I", data, at)[0] == MAGIC), None)
    if expect(header is not None, "no multiboot header in the first 8 KiB"):
        magic, flags, checksum = struct.unpack_from("<III", data, header)
        expect(flags == FLAGS, f"multiboot flags {flags:#x}, not {FLAGS:#x}")
        expect((magic + flags + checksum) % (1 << 32) == 0, f"multiboot checksum {checksum:#x} does not add up")
        expect(not flags & (1 << 16), "multiboot asks for a.out addresses: the loader would not read the ELF headers")
        text = [s for s in loads if s[6] & PF_X]
        inside = [s for s in text if s[1] <= header < s[1] + s[4]]
        expect(inside, f"the multiboot header (file offset {header:#x}) is not in an executable segment")
        expect(header == first[1], f"the multiboot header at file offset {header:#x}, not the image's first bytes ({first[1]:#x})")

    # The entry: _start's physical address, in the text.
    start = names.get("_start")
    if expect(start is not None, "no _start symbol"):
        expect(entry == start - KERNEL_WINDOW, f"entry {entry:#x}, not _start's physical address {start - KERNEL_WINDOW:#x}")
    expect(any(s[6] & PF_X and s[3] <= entry < s[3] + s[4] for s in loads), f"entry {entry:#x} is not in an executable segment's bytes")
    expect("kernel_main" in names, "no kernel_main")

    # What the first instructions count on.
    for name in ("__bss_start", "__bss_end", "__boot_stack_guard"):
        if expect(name in names, f"no {name}"):
            expect(names[name] % PAGE == 0, f"{name} at {names[name]:#x}, not on a page")
    tables = {short: value for name, value in names.items() for short in ("BOOT_ROOT", "BOOT_DIRECTORY", "BOOT_STACK") if name.endswith(f"{len(short)}{short}") or name == short}
    for short in ("BOOT_ROOT", "BOOT_DIRECTORY", "BOOT_STACK"):
        expect(short in tables, f"no {short}")
    if len(tables) == 3:
        expect(tables["BOOT_ROOT"] % PAGE == 0 and tables["BOOT_DIRECTORY"] % PAGE == 0, "the boot tables are not page-aligned")
        expect(tables["BOOT_ROOT"] - KERNEL_WINDOW < 1 << 32, "the boot root is not below 4 GiB")
        expect(tables["BOOT_STACK"] % 16 == 0, "the boot stack is not 16-byte aligned")
        if "__boot_stack_guard" in names:
            expect(tables["BOOT_STACK"] == names["__boot_stack_guard"] + PAGE, "the guard page is not right below the boot stack")
        if "__bss_start" in names and "__bss_end" in names:
            for short, value in tables.items():
                expect(names["__bss_start"] <= value < names["__bss_end"], f"{short} is not in .bss, which _start zeroes")
    for name in ("BOOT_MAGIC", "BOOT_INFO", "BOOT_NX"):
        expect(name in names, f"no {name} (written by _start through its physical address)")
    return failures


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__.split("\n")[0])
    with open(sys.argv[1], "rb") as file:
        data = file.read()
    failures = check(data)
    for failure in failures:
        print(f"i686-elf-check: {failure}")
    if failures:
        sys.exit(1)
    print("i686-elf-check: ELF32 for the 386; multiboot header first, its checksum adding up; "
          "every segment at its physical address plus 0x80000000 from 1 MiB, within the first GiB; "
          "the entry _start's physical address; boot tables, stack and guard in place")


if __name__ == "__main__":
    main()
