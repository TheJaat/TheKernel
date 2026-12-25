/* linker-mips64el.ld - where the kernel lives on MIPS64 (K173).
 *
 * Linked in ckseg0, the top 2 GiB, where MIPS64 shows the first
 * 512 MiB of physical memory cached and with no TLB:
 *
 *     virtual KERNEL_WINDOW + x  ->  physical x
 *
 * so the image needs no page tables to run, ever. What is booted is
 * this ELF file itself: QEMU's Malta (`-kernel`, hw/mips/malta.c) loads
 * each segment at its physical address (p_paddr through
 * `cpu_mips_kseg0_to_phys`, the low 29 bits) and its boot code jumps to
 * the entry as it is, a ckseg0 address. Both numbers are repeated in
 * src/mips64.rs.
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
    .text : AT(ADDR(.text) - KERNEL_WINDOW)
    {
        KEEP(*(.text.entry))    /* _start must be the first byte */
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
        *(.sdata .sdata.*)
        *(.got .got.*)
    } :data

    /* Zeroed by the kernel's first instructions themselves, eight bytes
     * at a time, which is why both ends are aligned: QEMU's ELF loader
     * zeroes it too, but another loader need not. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_WINDOW)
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
        *(.MIPS.abiflags .MIPS.options .reginfo .pdr)
    }
}
