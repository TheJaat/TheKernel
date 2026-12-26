/* linker-riscv32.ld - where the kernel lives on RV32 (K175, k175-rv32-1).
 *
 * The 2 GiB / 2 GiB split (memory::windows::WRV32): the kernel's half
 * starts at 0x80000000, and on QEMU's `virt` so does the RAM - the
 * direct map is the RAM at its own address, so the image is linked
 * where it is loaded:
 *
 *     virtual x  ->  physical x
 *
 * OpenSBI (fw_dynamic, which QEMU runs by default) keeps the RAM's
 * first 4 MiB on RV32 and jumps to the next stage at 0x80400000 in
 * supervisor mode, MMU off. What is booted is this ELF file itself
 * (`qemu-system-riscv32 -M virt -kernel`): QEMU puts each segment at
 * its address and tells the firmware the entry.
 *
 * The numbers are src/riscv32.rs's (LOAD_ADDRESS, KERNEL_LINK), which
 * entry32.rs checks against `_start`'s own address at boot.
 */

ENTRY(_start)

KERNEL_LINK = 0x80400000;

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
    . = KERNEL_LINK;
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
        *(.srodata .srodata.*)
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

    /* Zeroed by the first instructions, four bytes at a time, which is
     * why both ends are aligned. The boot table first. */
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
