//! The first instructions of the kernel on s390x (K172).
//!
//! QEMU's `-kernel` (hw/s390x/ipl.c) has loaded the ELF image at its
//! segments' physical addresses - 1 MiB on, linker-s390x.ld - and IPLed
//! the first CPU at the entry with a PSW of only the 64-bit addressing
//! bits: translation off, every interruption masked, the prefix 0 (the
//! lowcore is real 0-8 KiB). No register holds anything for the kernel;
//! there is no stack. `.bss` holds what QEMU's loader left.
//!
//! The Rust code is linked to run at the top of the address space
//! (`KERNEL_WINDOW`), so this file:
//!
//!   1. points the program new PSW at a disabled wait, so that a fault
//!      before the kernel's entries stops the CPU where QEMU's log shows
//!      it, rather than running whatever is at 0;
//!   2. zeroes `.bss`;
//!   3. builds boot tables that map the first `BOOT_REACH` (128 MiB) at
//!      0 and again at `KERNEL_WINDOW`, in pages of 4 KiB;
//!   4. puts them in control registers 1, 7 and 13, turns on the
//!      additional FP registers in control register 0, and loads the
//!      kernel's PSW (translation on, the home space) at the high
//!      address;
//!   5. sets a stack and calls `kernel_main(loaded_at)`.
//!
//! Until step 4 every address is physical, found relative to the
//! instruction using it (`larl`).
//!
//! # The boot tables
//!
//! Five levels, as paging.rs's `Format::S390x`, each table of the top
//! four 2048 entries (16 KiB):
//!
//! ```text
//!   boot_r1[0], [2047]  -> boot_r2
//!   boot_r2[0], [2047]  -> boot_r3
//!   boot_r3[0], [2047]  -> boot_seg[0..128] -> boot_pages: 128 page
//!                          tables of 256 pages, 0 to 128 MiB
//! ```
//!
//! So virtual `x` and `KERNEL_WINDOW + x` are both physical `x` for any
//! `x` below 128 MiB (and a few aliases higher up, which nothing uses).
//! Not 1 MiB pages: those need EDAT-1, which QEMU's TCG has not got; the
//! kernel turns it on later where the machine has it (mod.rs).
//! The low map keeps the lowcore at virtual 0, where the interruption
//! entries reach it, until the kernel's own tables, which map it there
//! too (mmu.rs).

use core::arch::global_asm;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::s390x::{cr0, lowcore, psw, BOOT_REACH, KERNEL_WINDOW, TEXT_OFFSET};

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The stack a trap is handled on when the stack it arrived on has run
/// out (traps.rs): 12 KiB, `OVERFLOW_MARGIN` past the boot stack slot.
const OVERFLOW_STACK_SIZE: u64 = 12 * 1024;
const _: () = assert!(super::traps::OVERFLOW_MARGIN + OVERFLOW_STACK_SIZE <= STACK_SLOT);

/// A table of the top four levels: 2048 entries.
const TABLE: u64 = 2048 * 8;

/// An empty entry of a region-first, -second and -third table: the
/// invalid bit and the table's type (paging.rs's `s390`).
const EMPTY_R1: u64 = 0x20 | 0x0C;
const EMPTY_R2: u64 = 0x20 | 0x08;
const EMPTY_R3: u64 = 0x20 | 0x04;
/// An entry pointing at the next table, all of it (table length 3).
const LINK_R1: u64 = 0x0C | 3;
const LINK_R2: u64 = 0x08 | 3;
const LINK_R3: u64 = 0x04 | 3;
/// An empty segment-table entry: the invalid bit.
const EMPTY_SEGMENT: u64 = 0x20;
/// A page table: 256 entries of 8 bytes.
const PAGE_TABLE: u64 = 256 * 8;
/// How many page tables, and pages, the boot tables have.
const SEGMENTS: u64 = BOOT_REACH >> 20;
const PAGES: u64 = BOOT_REACH / PAGE_SIZE;

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    // r13 = where the image is: its first byte is this instruction.
    larl    %r13, _start

    // 1. A program check before the kernel's entries: a disabled wait.
    larl    %r1, .Learly_psw
    mvc     {program_new}(16), 0(%r1)

    // 2. .bss, 256 bytes at a time (both ends are page-aligned).
    larl    %r2, __bss_start
    larl    %r3, __bss_end
1:  clgr    %r2, %r3
    jhe     2f
    xc      0(256,%r2), 0(%r2)
    la      %r2, 256(%r2)
    j       1b
2:

    // 3. The tables: every region and segment entry empty, then the
    // three links at 0 and 2047, the first segments' page tables, and
    // the pages in them (an entry of a page that is writable and
    // executable is its address alone).
    larl    %r2, boot_r1
    lghi    %r3, {empty_r1}
    brasl   %r14, .Lfill
    larl    %r2, boot_r2
    lghi    %r3, {empty_r2}
    brasl   %r14, .Lfill
    larl    %r2, boot_r3
    lghi    %r3, {empty_r3}
    brasl   %r14, .Lfill

    larl    %r2, boot_seg
    lghi    %r3, {empty_segment}
    brasl   %r14, .Lfill

    larl    %r2, boot_seg
    larl    %r3, boot_pages
    lghi    %r4, {segments}
3:  stg     %r3, 0(%r2)
    la      %r2, 8(%r2)
    aghi    %r3, {page_table}
    brctg   %r4, 3b

    larl    %r2, boot_pages
    lghi    %r3, 0
    lgfi    %r4, {pages}
5:  stg     %r3, 0(%r2)
    la      %r2, 8(%r2)
    aghi    %r3, {page_size}
    brctg   %r4, 5b

    larl    %r2, boot_r1
    larl    %r3, boot_r2
    oill    %r3, {link_r1}
    stg     %r3, 0(%r2)
    stg     %r3, 2047 * 8(%r2)
    larl    %r2, boot_r2
    larl    %r3, boot_r3
    oill    %r3, {link_r2}
    stg     %r3, 0(%r2)
    stg     %r3, 2047 * 8(%r2)
    larl    %r2, boot_r3
    larl    %r3, boot_seg
    oill    %r3, {link_r3}
    stg     %r3, 0(%r2)
    stg     %r3, 2047 * 8(%r2)

    // 4. The ASCE (a region-first table, its whole length) in the
    // primary, secondary and home spaces' registers; the additional FP
    // registers on; then the kernel's PSW, high.
    larl    %r1, boot_scratch
    larl    %r2, boot_r1
    oill    %r2, 0x0F
    stg     %r2, 0(%r1)
    lctlg   %c1, %c1, 0(%r1)
    lctlg   %c7, %c7, 0(%r1)
    lctlg   %c13, %c13, 0(%r1)
    stctg   %c0, %c0, 0(%r1)
    lg      %r2, 0(%r1)
    oilh    %r2, {cr0_on} >> 16
    stg     %r2, 0(%r1)
    lctlg   %c0, %c0, 0(%r1)
    larl    %r1, .Lto_high
    lpswe   0(%r1)

    // r2: a table of 2048 entries; r3: what to put in each.
.Lfill:
    lghi    %r4, 2048
4:  stg     %r3, 0(%r2)
    la      %r2, 8(%r2)
    brctg   %r4, 4b
    br      %r14

    .balign 8
.Learly_psw:
    .quad   {wait_psw}
    .quad   0xBAD0
.Lto_high:
    .quad   {kernel_psw}
    .quad   .Lhigh

    // 5. At the high address, translation on.
.Lhigh:
    larl    %r15, boot_stack_top
    aghi    %r15, -160
    xc      0(8,%r15), 0(%r15)
    lgr     %r2, %r13
    brasl   %r14, kernel_main
    // kernel_main never returns; if it did, a disabled wait.
    larl    %r1, .Learly_psw
    lpswe   0(%r1)

    .section .bss.boot_tables, "aw", @nobits
    .balign {table}
    .global boot_r1
boot_r1:            .skip {table}
boot_r2:            .skip {table}
boot_r3:            .skip {table}
boot_seg:           .skip {table}
boot_pages:         .skip {pages} * 8
boot_scratch:       .skip 16

    .section .bss.boot_stack, "aw", @nobits
    .balign {stack_slot}
    .global __boot_stack_guard
__boot_stack_guard:
    .skip {page_size}
    .skip {stack_size}
    .global boot_stack_top
boot_stack_top:
    .skip {overflow_margin}         // where a stack has run out (traps.rs): unused
    .skip {overflow_size}
    .global overflow_stack_top
overflow_stack_top:
"#,
    program_new = const lowcore::PROGRAM_NEW,
    empty_r1 = const EMPTY_R1,
    empty_r2 = const EMPTY_R2,
    empty_r3 = const EMPTY_R3,
    link_r1 = const LINK_R1,
    link_r2 = const LINK_R2,
    link_r3 = const LINK_R3,
    empty_segment = const EMPTY_SEGMENT,
    segments = const SEGMENTS,
    page_table = const PAGE_TABLE,
    pages = const PAGES,
    cr0_on = const cr0::AFP,
    wait_psw = const psw::WAIT | psw::ADDRESSING_64,
    kernel_psw = const psw::KERNEL,
    table = const TABLE,
    page_size = const PAGE_SIZE,
    stack_slot = const STACK_SLOT,
    stack_size = const BOOT_STACK_SIZE,
    overflow_margin = const super::traps::OVERFLOW_MARGIN,
    overflow_size = const OVERFLOW_STACK_SIZE,
);

// The link address is the window plus TEXT_OFFSET (linker-s390x.ld),
// inside what the boot tables map; AFP is in the halfword `oilh` sets;
// the counts fit the instructions that load them.
const _: () = assert!(KERNEL_WINDOW % BOOT_REACH == 0);
const _: () = assert!(TEXT_OFFSET % (1 << 20) == 0);
const _: () = assert!(cr0::AFP >> 16 << 16 == cr0::AFP && cr0::AFP >> 32 == 0);
const _: () = assert!(SEGMENTS <= 2048 && PAGES < 1 << 31 && PAGE_SIZE < 1 << 15);
