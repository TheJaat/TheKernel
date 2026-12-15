/* linker.ld - where the 64-bit kernel lives.
 *
 * Linked high, loaded low. Every address the code uses is in the top
 * 2 GiB of the address space (the "higher half"), which leaves the whole
 * lower half free for user programs. The bytes themselves are loaded at
 * physical 1 MiB. The bootloader's kernel window maps one onto the other:
 *
 *     virtual 0xFFFFFFFF80000000 + x  ->  physical x
 *
 * AT(...) sets each section's physical (load) address, which becomes
 * p_paddr in the ELF program headers; the bootloader copies each segment
 * to p_paddr and checks p_vaddr == p_paddr + KERNEL_WINDOW.
 */

ENTRY(_start)

KERNEL_WINDOW   = 0xFFFFFFFF80000000;
KERNEL_PHYSICAL = 0x100000;             /* 1 MiB: above the bootloader */

/* Three segments with the permissions each kind of content needs. The
 * bootloader's page tables ignore them for now; the kernel's own will
 * enforce them (no writable code, no executable data). Declaring them
 * explicitly also keeps the ELF headers out of any loaded segment. */
PHDRS
{
    text   PT_LOAD FLAGS(5);    /* R-X */
    rodata PT_LOAD FLAGS(4);    /* R-- */
    data   PT_LOAD FLAGS(6);    /* RW- */
    /* The kernel is linked position-independent (K135): the loader
     * finds its relocations through this header, and adds how far it
     * moved the kernel's virtual addresses to each. */
    dynamic PT_DYNAMIC;
}

SECTIONS
{
    . = KERNEL_WINDOW + KERNEL_PHYSICAL;
    __kernel_start = .;

    /* The __*_start/__*_end markers are page-aligned: the kernel maps
     * each range with its own permissions, and permissions are per page. */
    __text_start = .;
    .text : AT(ADDR(.text) - KERNEL_WINDOW)
    {
        *(.text.entry)          /* _start first, for easy disassembly */
        /* The ways in and out of user mode, on pages of their own: with
         * separate tables for programs (K94), a program's tables map
         * these pages of the kernel's code and no others. */
        . = ALIGN(4K);
        __user_entry_start = .;
        *(.text.user_entry)
        . = ALIGN(4K);
        __user_entry_end = .;
        *(.text .text.*)
    } :text

    . = ALIGN(4K);
    __text_end = .;
    __rodata_start = .;
    .rodata : AT(ADDR(.rodata) - KERNEL_WINDOW)
    {
        *(.rodata .rodata.*)
    } :rodata
    /* Every address the kernel holds as data (K135): R_X86_64_RELATIVE,
     * one each - what the loader adds its virtual move to. */
    .rela.dyn : AT(ADDR(.rela.dyn) - KERNEL_WINDOW)
    {
        *(.rela.dyn .rela.*)
    } :rodata

    . = ALIGN(4K);
    __rodata_end = .;
    __data_start = .;
    .data : AT(ADDR(.data) - KERNEL_WINDOW)
    {
        *(.data .data.*)
        /* The global offset table, if the compiler emits one. Named here
         * so the linker cannot place it after .bss: anything with file
         * contents after .bss would force all of .bss into the file. */
        *(.got .got.*)
    } :data
    /* Where the relocations are (DT_RELA, DT_RELASZ), read by the loader
     * through PT_DYNAMIC (K135). In the data segment, before .bss, for
     * the reason .got is. */
    .dynamic : AT(ADDR(.dynamic) - KERNEL_WINDOW)
    {
        *(.dynamic)
    } :data :dynamic

    /* Part of the data segment, but takes no space in the file: the
     * bootloader zero-fills the difference between p_filesz and p_memsz. */
    .bss : AT(ADDR(.bss) - KERNEL_WINDOW)
    {
        /* The boot stack, with one page below it that the kernel leaves
         * unmapped. Stacks grow down, so overflowing it hits the guard
         * page and faults - instead of silently overwriting whatever
         * would have been below. Listed before *(.bss.*) because the
         * first pattern that matches a section is the one that places it. */
        . = ALIGN(4K);
        __boot_stack_guard = .;
        . += 4K;
        KEEP(*(.bss.boot_stack))
        *(.bss .bss.*)
        *(COMMON)
    } :data

    . = ALIGN(4K);
    __data_end = .;
    __kernel_end = .;

    /* What the BIOS bootloader can load: since K130 it reads each segment
     * from the file straight to its place, anywhere in usable memory from
     * 1 MiB up to 1 GiB - the kernel window's size, which longmode.c maps.
     * Past that the loader refuses the kernel, with a message on the
     * screen and nothing on the serial port, which in a headless test is a
     * boot that just never starts; so the limit is checked here, where it
     * is a build error with a reason. (It was 3 MiB until K130, where the
     * loader staged the whole file; 2 MiB before that.) */
    KERNEL_LOAD_LIMIT = 0x40000000;
    ASSERT(__kernel_end - KERNEL_WINDOW <= KERNEL_LOAD_LIMIT,
        "the kernel image ends above 1 GiB, the kernel window's end, where the bootloader refuses to load it - see linker.ld")

    /* Unwind tables are for panic=unwind, which this kernel never uses. */
    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
