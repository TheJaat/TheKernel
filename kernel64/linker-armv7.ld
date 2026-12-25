/* linker-armv7.ld - where the kernel lives on ARMv7-A (K175, k175-armv7-1).
 *
 * The 2 GiB / 2 GiB split (k175-4, memory::windows::W32), as i686's:
 * the kernel's half starts at 0x80000000, which is also the direct map
 * of physical 0 up, so the image is linked at the window plus where it
 * is loaded:
 *
 *     virtual 0x80000000 + x  ->  physical x
 *
 * QEMU's `virt` has its RAM from 0x40000000; the image is loaded 2 MiB
 * into it, at 0x40200000, and linked at 0xC0200000. What is booted is
 * this ELF file itself (`qemu-system-arm -M virt -kernel`): each segment
 * goes to its physical address (p_paddr: `AT`) and the CPU starts at the
 * entry, in supervisor mode with the MMU off - so the entry is
 * `_start`'s physical address.
 *
 * The numbers are src/armv7.rs's (KERNEL_WINDOW, LOAD_ADDRESS); this
 * file cannot read them, and scripts/armv7-elf-check.py compares them.
 */

ENTRY(_start_physical)

KERNEL_WINDOW = 0x80000000;
LOAD_ADDRESS  = 0x40200000;
_start_physical = _start - KERNEL_WINDOW;

PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
}

/* KERNEL_PAGE is the kernel's page size (memory/addr.rs), 4K here: no
 * page holds two parts of the image, which the kernel's own tables map
 * each with its own permissions. */

SECTIONS
{
    . = KERNEL_WINDOW + LOAD_ADDRESS;
    __kernel_start = .;

    __text_start = .;
    .text : AT(ADDR(.text) - KERNEL_WINDOW)
    {
        KEEP(*(.text.entry))        /* _start, first */
        KEEP(*(.text.vectors))      /* the vector table: 32-byte aligned */
        *(.text .text.*)
    } :text

    . = ALIGN(KERNEL_PAGE);
    __text_end = .;
    __rodata_start = .;
    .rodata : AT(ADDR(.rodata) - KERNEL_WINDOW)
    {
        *(.rodata .rodata.*)
    } :rodata
    /* The unwinding tables the ARM EABI's compilers write: never read
     * (panic is abort), but referred to; kept with the constants. */
    .ARM.exidx : AT(ADDR(.ARM.exidx) - KERNEL_WINDOW)
    {
        *(.ARM.exidx .ARM.exidx.*)
    } :rodata
    .ARM.extab : AT(ADDR(.ARM.extab) - KERNEL_WINDOW)
    {
        *(.ARM.extab .ARM.extab.*)
    } :rodata

    . = ALIGN(KERNEL_PAGE);
    __rodata_end = .;
    __data_start = .;
    .data : AT(ADDR(.data) - KERNEL_WINDOW)
    {
        *(.data .data.*)
        *(.got .got.*)
    } :data

    /* Zeroed by the first instructions, eight bytes at a time; QEMU
     * zeroes it too (the segment's memory size beyond its file size),
     * but the entry does not count on it. The boot tables first. */
    . = ALIGN(KERNEL_PAGE);
    __bss_start = .;
    .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_WINDOW)
    {
        KEEP(*(.bss.boot_tables))
        /* The boot stack, with a page below it that the kernel's own
         * tables leave unmapped, as x86_64's linker.ld. */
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
