/* linker-sparc64.ld - where the kernel lives on SPARC64 (K173).
 *
 * Linked in the image's window - at 2 GiB, in the kernel's own context,
 * below 4 GiB for 32-bit symbols (src/sparc64.rs says why) - at the
 * offset of the physical address QEMU's sun4u loads a raw image at
 * (0x404000):
 *
 *     virtual KERNEL_WINDOW + x  ->  physical x
 *
 * which the kernel's first instructions make true with locked 4 MiB
 * TTEs, and its TLB miss handler for anything beyond them
 * (arch/sparc64/entry.rs). What is booted is this file made flat
 * (`llvm-objcopy -O binary`, the Makefile's kernel-sparc64): OpenBIOS
 * jumps to its first byte. Both numbers are repeated in src/sparc64.rs.
 */

ENTRY(_start)

KERNEL_WINDOW = 0x80000000;
LOAD_ADDRESS  = 0x404000;
PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
}

/* KERNEL_PAGE is the kernel's page size, memory/addr.rs's PAGE_SIZE as a
 * symbol: 8K on SPARC64. mm.rs maps each part of the image page by page
 * with its own permissions, so no page may hold two parts. */

SECTIONS
{
    . = KERNEL_WINDOW + LOAD_ADDRESS;
    __kernel_start = .;

    __text_start = .;
    /* _start must be the first byte: a section of its own, since the
     * next is aligned to 32 KiB and would move it. */
    .entry : AT(ADDR(.entry) - KERNEL_WINDOW)
    {
        KEEP(*(.text.entry))
    } :text
    /* The trap table (32 KiB aligned) and the miss handler: in the
     * first locked TTE, near the entry. */
    .text : AT(ADDR(.text) - KERNEL_WINDOW)
    {
        KEEP(*(.text.traps))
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

    /* Zeroed by the kernel's first instructions, eight bytes at a time:
     * a flat image has no .bss. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_WINDOW)
    {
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
