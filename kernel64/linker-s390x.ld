/* linker-s390x.ld - where the kernel lives on s390x (K172).
 *
 * As on LoongArch (linker-loongarch64.ld): linked in the top 2 GiB,
 * mapped by the boot tables (arch/s390x/entry.rs) as
 *
 *     virtual KERNEL_WINDOW + x  ->  physical x   (x below 2 GiB)
 *
 * What is booted is this ELF file itself: QEMU's `-kernel` loads each
 * segment at its physical address (p_paddr) and IPLs the CPU at the
 * entry with translation off (hw/s390x/ipl.c). So every section is given
 * its physical address (`AT`: 1 MiB on, past the lowcore), and the entry
 * is `_start`'s physical address. Both numbers are repeated in
 * src/s390x.rs.
 */

ENTRY(_start_physical)

KERNEL_WINDOW = 0xFFFFFFFF80000000;
TEXT_OFFSET   = 0x100000;
_start_physical = _start - KERNEL_WINDOW;

PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
}

/* KERNEL_PAGE is the kernel's page size, memory/addr.rs's PAGE_SIZE as a
 * symbol. mm.rs maps each part of the image page by page with its own
 * permissions, so no page may hold two parts. */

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
        *(.got .got.*)
    } :data

    /* Zeroed by the kernel's first instructions, 256 bytes at a time,
     * which is why both ends are page-aligned. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_WINDOW)
    {
        KEEP(*(.bss.boot_tables))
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
