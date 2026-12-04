//! The first instructions of the kernel on AArch64.
//!
//! A loader has put the kernel's image somewhere in memory and jumped
//! to its first byte, with the address of the device tree in register
//! x0. Nothing else is promised: the MMU is off, so every address is a
//! physical one; there is no stack; the memory the kernel's zeroed
//! variables will live in holds whatever was there.
//!
//! The Rust code is linked to run at the top of the address space
//! (`KERNEL_WINDOW`), which does not exist yet. So this file has to:
//!
//!   1. come down to exception level 1, if the loader entered at 2;
//!   2. zero the `.bss` section (a flat image carries no bytes for it);
//!   3. build translation tables that put the image where it was
//!      linked to be - wherever it was loaded;
//!   4. turn the MMU on, jump to the high addresses, set a stack;
//!   5. call `kernel_main`.
//!
//! Until step 4 the CPU runs at addresses the code was not linked for.
//! That works as long as every instruction says where things are
//! *relative to itself* - "the table 8,000 bytes after me" - and that
//! is what `adr` and `adrp` do. It is why this is assembly: Rust makes
//! no such promise.
//!
//! # The image header
//!
//! The image begins with 64 bytes in the form the Linux kernel made
//! standard for AArch64, which is what QEMU, U-Boot and the Raspberry
//! Pi's firmware all look for. The first four bytes are an instruction
//! - the loader jumps to the very start - so they jump over the rest.
//!
//! # The tables
//!
//! AArch64 has two table roots: `TTBR0_EL1` for addresses that begin
//! with zeroes (programs, later) and `TTBR1_EL1` for those that begin
//! with ones (the kernel).
//!
//! With 4 KiB pages:
//!
//! ```text
//!   TTBR1  boot_root_high[511] -> boot_l1_high
//!            boot_l1_high[510] -> boot_l2_kernel   2 MiB steps: the image
//!            boot_l1_high[511] -> boot_l2_device   empty; see mmu.rs
//!   TTBR0  boot_root_low[0]    -> boot_l1_low
//!            boot_l1_low[n]   = 1 GiB, mapped to itself, for the GiB
//!                               the image is in and the one the device
//!                               tree is in
//! ```
//!
//! With 16 or 64 KiB pages (`pages-16k`, `pages-64k`: K205) a table
//! resolves 11 or 13 bits, not 9, and the shapes change:
//!
//! - 48-bit addresses take four levels with 16 KiB pages (the top
//!   table has two entries) and three with 64 KiB (the top is level 1,
//!   64 entries).
//! - Neither may map 1 GiB in one entry. The biggest block is at
//!   level 2: 32 MiB or 512 MiB (`BLOCK_SIZE`). So the low mapping is
//!   a level 2 table whose blocks cover the same two GiBs.
//! - The image is mapped page by page (level 3), not by blocks: a
//!   loader puts it 2 MiB-aligned (plus `TEXT_OFFSET`), as for any
//!   page size - Linux's rule too - which is not 32 or 512 MiB.
//! - The kernel window and the device window are both in the one
//!   level 2 table of the high half (`boot_l2_high`), the device window
//!   being its last GiB of blocks.
//!
//! ```text
//!   TTBR1  boot_root_high[top] (-> boot_l1_high[last], 16 KiB)
//!            -> boot_l2_high: [kernel ...] -> boot_l3_kernel, pages
//!                             [device ...] empty; see mmu.rs
//!   TTBR0  boot_root_low[0]  (-> boot_l1_low[0], 16 KiB)
//!            -> boot_l2_low:  blocks mapped to themselves, for the two
//!                             GiBs as above (each below 64 GiB with
//!                             16 KiB pages, 4 TiB with 64 KiB)
//! ```
//!
//! The low mapping is there for the instruction after the MMU comes
//! on, which is still at a physical address; so that the kernel can
//! read the device tree and write its first real page tables, at
//! their physical addresses; and for the few instructions that put
//! those tables in place of these (mmu.rs). Then it is turned off.

use core::arch::global_asm;

use kernel64::aarch64::{
    descriptor, translation_control, BLOCK_SHIFT, BLOCK_SIZE, CONTROL_MMU_OFF, CONTROL_MMU_ON, DEVICE_WINDOW,
    HEADER_FLAGS, INDEX_BITS, KERNEL_WINDOW, MEMORY_KINDS, PAGE_SHIFT, TEXT_OFFSET,
};
use kernel64::memory::addr::PAGE_SIZE;

use crate::mm::STACK_SLOT;

// ---- the shapes of the boot tables for 16 and 64 KiB pages (K205) ----

/// How many levels 48-bit addresses take: four, or three with 64 KiB.
const LEVELS: u32 = (48 - PAGE_SHIFT).div_ceil(INDEX_BITS);
/// The lowest address bit the top table resolves: 47 (16 KiB pages,
/// a top table of two entries) or 42 (64 KiB, 64 entries).
const TOP_SHIFT: u32 = PAGE_SHIFT + INDEX_BITS * (LEVELS - 1);
/// The entry of the top table that holds the kernel's addresses.
const HIGH_TOP_INDEX: u64 = (KERNEL_WINDOW >> TOP_SHIFT) & ((1 << (48 - TOP_SHIFT)) - 1);
/// With 16 KiB pages, the entry of the high level 1 table for them.
const HIGH_L1_INDEX: u64 = (KERNEL_WINDOW >> (BLOCK_SHIFT + INDEX_BITS)) & ((1 << INDEX_BITS) - 1);
/// How much one level 2 table covers: 64 GiB or 4 TiB. The low
/// mapping is one such table, so what it maps must lie below this.
const LOW_SPAN_SHIFT: u32 = BLOCK_SHIFT + INDEX_BITS;
/// Blocks in a GiB: 32 or 2.
const BLOCKS_PER_GIB: u64 = 1 << (30 - BLOCK_SHIFT);
/// Where the kernel window and the device window begin in the high
/// level 2 table.
const KERNEL_L2_INDEX: u64 = (KERNEL_WINDOW >> BLOCK_SHIFT) & ((1 << INDEX_BITS) - 1);
const DEVICE_L2_INDEX: u64 = (DEVICE_WINDOW >> BLOCK_SHIFT) & ((1 << INDEX_BITS) - 1);
/// The level 3 tables for the image: 64 MiB of it with 16 KiB pages,
/// 512 MiB with 64 KiB. The image is some 6 MiB, `.bss` included; one
/// that outgrows this stops at once (`.Lhang`) rather than run unmapped.
const KERNEL_TABLES: u64 = if PAGE_SHIFT == 12 { 0 } else { (64u64 << 20).div_ceil(BLOCK_SIZE) };
const KERNEL_REACH: u64 = KERNEL_TABLES * BLOCK_SIZE;
const _: () = assert!(PAGE_SHIFT == 12 || (LEVELS == 4 && TOP_SHIFT == 47) || (LEVELS == 3 && TOP_SHIFT == 42));
const _: () = assert!(PAGE_SHIFT == 12 || KERNEL_L2_INDEX + KERNEL_TABLES <= DEVICE_L2_INDEX);

/// The boot stack: 60 KiB, with a page below it (`__boot_stack_guard`)
/// that is there to be missing. (With bigger pages: the slot less one
/// page - 48 KiB with 16 KiB pages, 64 KiB with 64 KiB pages, whose
/// slot is 128 KiB: mm.rs, `STACK_SLOT`.) The boot tables map 2 MiB at a time,
/// so at first the guard is mapped like everything else; the kernel's
/// own tables (mm.rs) leave it out, and from then on running off the
/// end of the stack is a fault instead of a quiet overwrite of
/// whatever lies below.
///
/// Guard and stack together are a stack slot (64 KiB, or 128 KiB with
/// 64 KiB pages), starting at a multiple of it - the shape of every
/// kernel thread's stack
/// (mm.rs). The exception vectors rely on that shape to tell, from the
/// stack pointer alone, that a stack has run out (vectors.rs).
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The stack an exception is handled on when the stack it arrived on
/// has run out: 12 KiB, starting `OVERFLOW_MARGIN` past the boot stack
/// slot's end - a multiple of the slot - so that its own addresses
/// never look like a stack that has run out (vectors.rs).
const OVERFLOW_STACK_SIZE: u64 = 12 * 1024;
const _: () = assert!(super::vectors::OVERFLOW_MARGIN + OVERFLOW_STACK_SIZE <= STACK_SLOT);

global_asm!(
    r#"
    .section .text.entry, "ax"
    // From EL2 down to EL1, at the instruction after this one.
    //
    // EL2 is where a hypervisor lives. This kernel is not one, so it
    // sets EL2 to stay out of the way and "returns" to EL1 - an
    // exception return to a level that was never left. Every CPU that
    // is entered at EL2 does this for itself: the registers written
    // here are each CPU's own.
    .macro leave_el2
    mov     x1, #(1 << 31)
    msr     hcr_el2, x1             // EL1 is 64-bit; nothing it does traps to EL2
    mov     x1, #3
    msr     cnthctl_el2, x1         // EL1 may use the timer and its counter
    msr     cntvoff_el2, xzr        // ...which reads the same as EL2's
    mov     x1, #0x33ff
    msr     cptr_el2, x1            // floating point does not trap to EL2
    msr     hstr_el2, xzr
    // If the interrupt controller is one the CPU talks to through its
    // own registers (GIC version 3), EL2 decides whether EL1 may use
    // them. It may.
    mrs     x1, id_aa64pfr0_el1
    ubfx    x1, x1, #24, #4
    cbz     x1, 8f
    mrs     x1, s3_4_c12_c9_5       // ICC_SRE_EL2
    orr     x1, x1, #0xf            // registers on, at EL2 and for EL1
    msr     s3_4_c12_c9_5, x1
    isb
8:
    ldr     x1, ={control_off}
    msr     sctlr_el1, x1           // EL1 starts with its MMU off
    mov     x1, #0x3c5              // "came from": EL1, its own stack pointer, interrupts off
    msr     spsr_el2, x1
    adr     x1, 9f
    msr     elr_el2, x1             // "return" to the next instruction
    eret
9:
    .endm

    .global _start
_start:
    b       .Lbegin                 // "code0": over the header
    .long   0                       // "code1"
    .quad   {text_offset}           // how far into a 2 MiB step to load this
    .quad   __image_size            // how much memory it needs, .bss included
    .quad   {header_flags}          // little-endian, the page size, anywhere in memory
    .quad   0
    .quad   0
    .quad   0
    .ascii  "ARM\x64"               // the magic number loaders look for
    .long   0

.Lbegin:
    msr     daifset, #0xf           // no interrupts of any kind
    mov     x19, x0                 // the device tree; x19 to x22 survive to kernel_main
    mrs     x20, CurrentEL
    lsr     x20, x20, #2            // the level the loader entered at: 1 or 2
    cmp     x20, #1
    b.ne    .Lnot_el1
    // A loader is to enter with its MMU off. Nothing below depends on
    // it - every address used is relative - but a loader that forgot
    // is a loader with a bug, and the kernel can at least say so
    // (bit 0 of the control register of the level it came in at).
    mrs     x22, sctlr_el1
    and     x22, x22, #1
    b       .Lat_el1
.Lnot_el1:
    cmp     x20, #2
    b.ne    .Lhang                  // EL3 is firmware's; nothing here knows how to leave it
    mrs     x22, sctlr_el2
    and     x22, x22, #1

    // ---- 1. from EL2 down to EL1 ------------------------------------
    leave_el2

.Lat_el1:
    // Where was the image loaded? `adr` answers relative to this
    // instruction, so the answer is the truth, not what the linker
    // assumed.
    adr     x21, _start
    and     x1, x21, #0x1fffff
    cmp     x1, #{text_offset}      // the tables below map 2 MiB steps, so only
    b.ne    .Lhang                  // this position inside a step can work

    // Can this CPU use the kernel's page size? A cortex-a72 has no
    // 16 KiB pages, for one. Without it the MMU would not come on, or
    // would translate nonsense; stopping here at least stops cleanly.
    // (TGran4 and TGran64: 0xF is "no"; TGran16: 0 is "no".)
    mrs     x1, id_aa64mmfr0_el1
    .if {page_shift} == 14
    ubfx    x1, x1, #20, #4
    cbz     x1, .Lhang
    .elseif {page_shift} == 16
    ubfx    x1, x1, #24, #4
    cmp     x1, #0xf
    b.eq    .Lhang
    .else
    ubfx    x1, x1, #28, #4
    cmp     x1, #0xf
    b.eq    .Lhang
    .endif

    // ---- 2. zero .bss -----------------------------------------------
    adrp    x1, __bss_start
    add     x1, x1, :lo12:__bss_start
    adrp    x2, __bss_end
    add     x2, x2, :lo12:__bss_end
.Lzero:
    cmp     x1, x2
    b.hs    .Lzeroed
    str     xzr, [x1], #8
    b       .Lzero
.Lzeroed:

    // ---- 3. the tables ----------------------------------------------
    // They are in .bss, so they are all zeroes: every entry "not
    // mapped". An entry that points at a table is the table's address
    // with the two low bits set.
    ldr     x4, ={normal_block}

    .if {page_shift} == 12

    // Low half: the GiB the image is in, and the one the device tree
    // is in, each mapped to itself.
    adrp    x1, boot_root_low
    adrp    x2, boot_l1_low
    orr     x3, x2, #3
    str     x3, [x1]
    lsr     x5, x21, #30
    lsl     x6, x5, #30
    orr     x6, x6, x4
    str     x6, [x2, x5, lsl #3]
    lsr     x5, x19, #30
    cmp     x5, #512                // a tree above 512 GiB (or no tree, and
    b.hs    .Lno_tree               // rubbish in x0) is not mapped
    lsl     x6, x5, #30
    orr     x6, x6, x4
    str     x6, [x2, x5, lsl #3]
.Lno_tree:

    // High half: the image, in 2 MiB steps, from the step it starts in
    // to the one its last byte is in.
    adrp    x1, boot_root_high
    adrp    x2, boot_l1_high
    orr     x3, x2, #3
    str     x3, [x1, #(511 * 8)]
    adrp    x5, boot_l2_kernel
    orr     x3, x5, #3
    str     x3, [x2, #(510 * 8)]
    adrp    x6, boot_l2_device
    orr     x3, x6, #3
    str     x3, [x2, #(511 * 8)]
    bic     x7, x21, #0x1fffff      // physical address of the first step
    adrp    x8, __kernel_end        // physical address of the end
    add     x8, x8, :lo12:__kernel_end
.Lmap:
    orr     x9, x7, x4
    str     x9, [x5], #8
    add     x7, x7, #0x200000
    cmp     x7, x8
    b.lo    .Lmap

    .else
    // 16 or 64 KiB pages: the shapes in the comment at the top.

    // Low half: a level 2 table of blocks, mapped to themselves, for
    // the GiB the image is in and the one the device tree is in.
    adrp    x1, boot_root_low
    adrp    x2, boot_l2_low
    orr     x3, x2, #3
    .if {page_shift} == 14
    adrp    x5, boot_l1_low
    orr     x6, x5, #3
    str     x6, [x1]                // root[0] -> l1
    str     x3, [x5]                // l1[0] -> l2
    .else
    str     x3, [x1]                // root (level 1)[0] -> l2
    .endif
    lsr     x5, x21, #{low_span_shift}
    cbnz    x5, .Lhang              // the image beyond what one table covers
    lsr     x6, x21, #30
    lsl     x6, x6, #30             // its GiB
    lsr     x7, x6, #{block_shift}  // the GiB's first block: its index
    add     x8, x7, #{blocks_per_gib}
.Lmap_low_image:
    lsl     x9, x7, #{block_shift}
    orr     x9, x9, x4
    str     x9, [x2, x7, lsl #3]
    add     x7, x7, #1
    cmp     x7, x8
    b.lo    .Lmap_low_image
    lsr     x5, x19, #{low_span_shift}
    cbnz    x5, .Lno_tree_big       // as above: such a tree is not mapped
    lsr     x6, x19, #30
    lsl     x6, x6, #30
    lsr     x7, x6, #{block_shift}
    add     x8, x7, #{blocks_per_gib}
.Lmap_low_tree:
    lsl     x9, x7, #{block_shift}
    orr     x9, x9, x4
    str     x9, [x2, x7, lsl #3]
    add     x7, x7, #1
    cmp     x7, x8
    b.lo    .Lmap_low_tree
.Lno_tree_big:

    // High half: root -> (l1 ->) l2; the kernel window's entries of l2
    // point at the level 3 tables, whose entries map the image page by
    // page, from the 2 MiB step it starts in to its last byte.
    adrp    x1, boot_root_high
    adrp    x2, boot_l2_high
    orr     x3, x2, #3
    .if {page_shift} == 14
    adrp    x5, boot_l1_high
    orr     x6, x5, #3
    str     x6, [x1, #({high_top_index} * 8)]
    str     x3, [x5, #({high_l1_index} * 8)]
    .else
    str     x3, [x1, #({high_top_index} * 8)]
    .endif
    sub     x7, x21, #{text_offset} // physical address of KERNEL_WINDOW
    adrp    x8, __kernel_end
    add     x8, x8, :lo12:__kernel_end
    sub     x9, x8, x7
    ldr     x10, ={kernel_reach}
    cmp     x9, x10
    b.hi    .Lhang                  // an image bigger than the tables
    adrp    x3, boot_l3_kernel
    mov     x9, #({kernel_l2_index} * 8)
    add     x5, x2, x9              // &l2[the kernel window's first entry]
    mov     x10, #{kernel_tables}
    mov     x11, x3
.Lmap_tables:
    orr     x12, x11, #3
    str     x12, [x5], #8
    add     x11, x11, #{page_size}
    subs    x10, x10, #1
    b.ne    .Lmap_tables
    ldr     x4, ={normal_page}
    mov     x5, x3
.Lmap_pages:
    orr     x9, x7, x4
    str     x9, [x5], #8
    add     x7, x7, #{page_size}
    cmp     x7, x8
    b.lo    .Lmap_pages
    .endif

    // ---- 4. the MMU -------------------------------------------------
    ldr     x1, ={memory_kinds}
    msr     mair_el1, x1
    mrs     x1, id_aa64mmfr0_el1    // how many bits of physical address this CPU has
    and     x1, x1, #0xf
    mov     x2, #5
    cmp     x1, x2
    csel    x1, x1, x2, ls          // ...but no more than the tables can express
    ldr     x2, ={translation}
    orr     x2, x2, x1, lsl #32
    msr     tcr_el1, x2
    adrp    x1, boot_root_low
    msr     ttbr0_el1, x1
    adrp    x1, boot_root_high
    msr     ttbr1_el1, x1
    isb                             // "the registers above are set: use them from here"
    tlbi    vmalle1                 // forget any translation remembered from before
    dsb     nsh
    isb
    ldr     x1, ={control_on}
    msr     sctlr_el1, x1
    isb
    // The MMU is on. This instruction was fetched through the low
    // mapping. The next loads an address as the linker wrote it - a
    // high one - and goes there.
    ldr     x1, =.Lhigh
    br      x1
.Lhigh:
    ldr     x1, =boot_stack_top
    mov     sp, x1

    // ---- 5. Rust ----------------------------------------------------
    mov     x0, x19                 // the device tree
    mov     x1, x20                 // the level entered at
    mov     x2, x21                 // where the image was loaded
    mov     x3, x22                 // whether the loader's MMU was on
    msr     tpidr_el1, xzr          // "which CPU am I": the first (mod.rs, `cpu`)
    mov     x29, xzr                // no caller: a backtrace ends here
    mov     x30, xzr
    bl      kernel_main

.Lhang:
    wfe
    b       .Lhang

    // ---- every CPU after the first -----------------------------------
    // The firmware starts a CPU here when the boot CPU asks it to
    // (smp.rs), as it started the first at `_start`: MMU off, at this
    // code's physical address, possibly at EL2. x0 is the number the
    // boot CPU passed along: the physical address of what it prepared
    // (`Start` in smp.rs, whose fields are read below by their place).
    //
    // There is less to do than at `_start`. The image is where it is,
    // `.bss` is in use, and the kernel's page tables exist: this CPU
    // only has to adopt them. For the one instruction between "MMU on"
    // and "running at a high address" it borrows the low mapping the
    // boot CPU made for itself, long ago, and never took apart.
    .global secondary_start
secondary_start:
    msr     daifset, #0xf
    mov     x19, x0
    mrs     x20, CurrentEL
    lsr     x20, x20, #2
    cmp     x20, #1
    b.eq    2f
    cmp     x20, #2
    b.ne    .Lhang
    leave_el2
2:
    // The same settings as the boot CPU has now, read from it.
    ldr     x1, [x19, #24]
    msr     mair_el1, x1
    ldr     x1, [x19, #8]
    msr     tcr_el1, x1
    ldr     x1, [x19, #32]
    msr     cpacr_el1, x1
    ldr     x1, [x19, #40]
    msr     cntkctl_el1, x1
    adrp    x1, boot_root_low
    msr     ttbr0_el1, x1
    ldr     x1, [x19, #0]
    msr     ttbr1_el1, x1           // the kernel's tables, not the boot ones
    // Everything else it was given, into registers: once the MMU is
    // on and the low half is given up, x19 is an address of nothing.
    ldr     x2, [x19, #16]
    ldr     x21, [x19, #48]         // its stack
    ldr     x22, [x19, #56]         // its number
    isb
    tlbi    vmalle1
    dsb     nsh
    isb
    msr     sctlr_el1, x2
    isb
    ldr     x1, =.Lsecondary_high
    br      x1
.Lsecondary_high:
    mov     sp, x21
    msr     tpidr_el1, x22
    mov     x0, x22
    mov     x29, xzr
    mov     x30, xzr
    bl      secondary_main
    b       .Lhang

    .ltorg                          // the constants the `ldr x, =` lines above load

    // The tables: one page each, page-aligned, so `adrp` alone finds
    // them. `boot_device_slots` is the device window's first entry, for
    // mmu.rs: a table of its own with 4 KiB pages, the end of the high
    // level 2 table with bigger ones.
    .section .bss.boot_tables, "aw", %nobits
    .balign {page_size}
    .global boot_device_slots
    .if {page_shift} == 12
boot_root_low:  .skip 4096          // level 0
boot_l1_low:    .skip 4096
boot_root_high: .skip 4096          // level 0
boot_l1_high:   .skip 4096
boot_l2_kernel: .skip 4096
boot_l2_device: .skip 4096
    .set    boot_device_slots, boot_l2_device
    .else
boot_root_low:  .skip {page_size}
boot_root_high: .skip {page_size}
    .if {page_shift} == 14
boot_l1_low:    .skip {page_size}
boot_l1_high:   .skip {page_size}
    .endif
boot_l2_low:    .skip {page_size}
boot_l2_high:   .skip {page_size}
boot_l3_kernel: .skip ({kernel_tables} * {page_size})
    .set    boot_device_slots, boot_l2_high + {device_l2_index} * 8
    .endif

    .section .bss.boot_stack, "aw", %nobits
    .balign {stack_slot}
    .global __boot_stack_guard
__boot_stack_guard:
    .skip {page_size}
    .skip {stack_size}
boot_stack_top:
    .skip {overflow_margin}         // where a stack has run out (vectors.rs): unused
    .skip {overflow_size}
    .global overflow_stack_top
overflow_stack_top:
"#,
    text_offset = const TEXT_OFFSET,
    control_off = const CONTROL_MMU_OFF,
    control_on = const CONTROL_MMU_ON,
    normal_block = const descriptor::NORMAL_BLOCK,
    normal_page = const descriptor::NORMAL_PAGE,
    header_flags = const HEADER_FLAGS,
    page_shift = const PAGE_SHIFT,
    page_size = const PAGE_SIZE,
    block_shift = const BLOCK_SHIFT,
    low_span_shift = const LOW_SPAN_SHIFT,
    blocks_per_gib = const BLOCKS_PER_GIB,
    high_top_index = const HIGH_TOP_INDEX,
    high_l1_index = const HIGH_L1_INDEX,
    kernel_l2_index = const KERNEL_L2_INDEX,
    device_l2_index = const DEVICE_L2_INDEX,
    kernel_tables = const KERNEL_TABLES,
    kernel_reach = const KERNEL_REACH,
    stack_slot = const STACK_SLOT,
    overflow_margin = const super::vectors::OVERFLOW_MARGIN,
    memory_kinds = const MEMORY_KINDS,
    translation = const translation_control(0),
    stack_size = const BOOT_STACK_SIZE,
    overflow_size = const OVERFLOW_STACK_SIZE,
);
