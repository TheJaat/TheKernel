/* linker-riscv64.ld - where the kernel lives on RISC-V 64 (K169).
 *
 * As on AArch64 (linker-aarch64.ld): linked in the top 2 GiB, at no
 * fixed physical address - the kernel finds out where it was loaded
 * (entry.rs) and maps
 *
 *     virtual KERNEL_WINDOW + TEXT_OFFSET + x  ->  physical (loaded at) + x
 *
 * TEXT_OFFSET is 2 MiB: the firmware (OpenSBI) keeps the first 2 MiB
 * of memory and puts the kernel after it. Both numbers are repeated in
 * src/riscv64.rs.
 *
 * What is booted is a flat image made from this ELF file (`objcopy -O
 * binary`): QEMU puts it right after the firmware, which jumps to its
 * first byte. No header is needed, as AArch64's loaders need one.
 */

ENTRY(_start)

KERNEL_WINDOW = 0xFFFFFFFF80000000;
TEXT_OFFSET   = 0x200000;

PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
}

/* KERNEL_PAGE is the kernel's page size, memory/addr.rs's PAGE_SIZE as a
 * symbol: 4K, or 16K or 64K with `pages-16k`/`pages-64k` (K205). mm.rs maps each part
 * of the image page by page with its own permissions, so no page may
 * hold two parts. */

SECTIONS
{
    . = KERNEL_WINDOW + TEXT_OFFSET;
    __kernel_start = .;

    __text_start = .;
    .text :
    {
        KEEP(*(.text.entry))    /* _start must be the first byte */
        *(.text .text.*)
    } :text

    . = ALIGN(KERNEL_PAGE);
    __text_end = .;
    __rodata_start = .;
    .rodata :
    {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)          /* RISC-V's "small" data, near gp: unused, but named */
    } :rodata

    . = ALIGN(KERNEL_PAGE);
    __rodata_end = .;
    __data_start = .;
    .data :
    {
        *(.data .data.*)
        *(.sdata .sdata.*)
        *(.got .got.*)
    } :data

    /* Not in the flat image at all: the image ends with .data, and the
     * kernel's first instructions zero this range themselves - eight
     * bytes at a time, which is why both ends are aligned. The header
     * tells the loader how much memory to leave for it. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) :
    {
        KEEP(*(.bss.boot_tables))
        KEEP(*(.bss.boot_stack))
        *(.bss .bss.*)
        *(.sbss .sbss.*)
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
