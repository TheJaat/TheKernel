/* linker-i686.ld - where the kernel lives on i686 (K175, k175-5).
 *
 * The 2 GiB / 2 GiB split (k175-4, memory::windows::W32): the kernel's
 * half starts at 0x80000000, which is also the direct map, so the image
 * is linked at the window plus where it is loaded - Linux's PAGE_OFFSET:
 *
 *     virtual 0x80000000 + x  ->  physical x
 *
 * What is booted is this ELF file itself, by a multiboot-1 loader
 * (QEMU's `-kernel`, GRUB's `multiboot`): each segment goes to its
 * physical address (p_paddr: `AT`, from 1 MiB on, where the old C++
 * kernel's kernel.ld put it too), and the CPU starts at the entry in
 * 32-bit protected mode with paging off - so the entry is `_start`'s
 * physical address. The multiboot header must be in the file's first
 * 8 KiB, which putting it first in .text makes sure of (scripts/
 * i686-elf-check.py checks it, and every number below).
 *
 * The numbers are src/i686.rs's (KERNEL_WINDOW, LOAD_ADDRESS); this
 * file cannot read them, and the check compares them.
 */

ENTRY(_start_physical)

KERNEL_WINDOW = 0x80000000;
LOAD_ADDRESS  = 0x100000;
_start_physical = _start - KERNEL_WINDOW;

PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
}

/* KERNEL_PAGE is the kernel's page size (memory/addr.rs), 4K here: no
 * page may hold two parts of the image, which the kernel's own tables
 * (k175-5b) will map each with its own permissions. */

SECTIONS
{
    . = KERNEL_WINDOW + LOAD_ADDRESS;
    __kernel_start = .;

    __text_start = .;
    .text : AT(ADDR(.text) - KERNEL_WINDOW)
    {
        KEEP(*(.text.multiboot))    /* the header: first, 4-byte aligned */
        KEEP(*(.text.entry))
        *(.text .text.*)
    } :text

    . = ALIGN(KERNEL_PAGE);
    __text_end = .;
    __rodata_start = .;
    .rodata : AT(ADDR(.rodata) - KERNEL_WINDOW)
    {
        *(.rodata .rodata.*)
    } :rodata

    . = ALIGN(KERNEL_PAGE);
    __rodata_end = .;
    __data_start = .;
    .data : AT(ADDR(.data) - KERNEL_WINDOW)
    {
        *(.data .data.*)
        *(.got .got.*)
    } :data

    /* Zeroed by the first instructions, four bytes at a time, which is
     * why both ends are aligned: a multiboot loader zeroes it too (the
     * segment's memory size beyond its file size), but the entry does
     * not count on it. The boot tables first: page-aligned. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_WINDOW)
    {
        KEEP(*(.bss.boot_tables))
        /* The boot stack, with a page below it that the kernel's own
         * tables (k175-5b) leave unmapped, as x86_64's linker.ld: an
         * overflow faults instead of writing over what is below. The
         * boot tables map it, so until then it is only kept free. */
        . = ALIGN(4K);
        __boot_stack_guard = .;
        . += 4K;
        KEEP(*(.bss.boot_stack))
        *(.bss .bss.*)
        *(COMMON)
    } :data

    . = ALIGN(KERNEL_PAGE);
    __bss_end = .;
    __data_end = .;
    __kernel_end = .;

    __image_size = __kernel_end - __kernel_start;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
