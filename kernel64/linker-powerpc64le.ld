/* linker-powerpc64le.ld - where the kernel lives on PowerPC64 (K171).
 *
 * Linked in radix's quadrant 3, inside the direct map at the image's
 * physical address (src/ppc64.rs):
 *
 *     virtual 0xC000000000000000 + x  ->  physical x
 *
 * What is booted is this ELF file itself: QEMU's pseries loads `-kernel`
 * at physical 4 MiB (each segment at p_paddr's low 28 bits + 4 MiB,
 * hw/ppc/spapr.c) and SLOF jumps to its first byte with translation off.
 * So every section is given its physical address less those 4 MiB
 * (`AT`), and `_start` is the first byte of .text. In real mode the CPU
 * ignores an address's top four bits, so the linked addresses work there
 * too, before the kernel's tables are on.
 */

ENTRY(_start)

KERNEL_BASE  = 0xC000000000000000;
LOAD_ADDRESS = 0x400000;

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
    . = KERNEL_BASE + LOAD_ADDRESS;
    __kernel_start = .;

    __text_start = .;
    .text : AT(ADDR(.text) - KERNEL_BASE - LOAD_ADDRESS)
    {
        KEEP(*(.text.entry))    /* _start must be the first byte */
        *(.text .text.*)
    } :text

    . = ALIGN(KERNEL_PAGE);
    __text_end = .;
    __rodata_start = .;
    /* With static relocation nothing in .data.rel.ro is written at run
     * time: read-only, with the constants (LLVM's PowerPC back end puts
     * some plain constants there too). */
    .rodata : AT(ADDR(.rodata) - KERNEL_BASE - LOAD_ADDRESS)
    {
        *(.rodata .rodata.*)
        *(.data.rel.ro .data.rel.ro.*)
    } :rodata

    . = ALIGN(KERNEL_PAGE);
    __rodata_end = .;
    __data_start = .;
    /* The TOC (.got, which lld makes the TOC: r2 = .TOC. = .got +
     * 0x8000) is data: ELFv2's medium code model reaches every global
     * through it. */
    .data : AT(ADDR(.data) - KERNEL_BASE - LOAD_ADDRESS)
    {
        *(.data .data.*)
        *(.got .got.*)
        *(.toc)
        *(.sdata .sdata.*)
    } :data

    /* Zeroed by the kernel's first instructions, a doubleword at a
     * time, which is why both ends are page-aligned. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_BASE - LOAD_ADDRESS)
    {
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
