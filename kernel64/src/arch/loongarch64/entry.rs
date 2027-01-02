//! The first instructions of the kernel on LoongArch64 (K170), and the
//! TLB refill.
//!
//! QEMU's `-kernel` (hw/loongarch/boot.c) has loaded the ELF image at
//! its segments' physical addresses - 2 MiB on, linker-loongarch64.ld -
//! and started the first CPU at `_start_physical` with the MMU off:
//! CRMD.DA set, every address physical (`loongarch_cpu_reset_hold` in
//! target/loongarch/cpu.c). Its registers (`reset_load_elf`): a0 = 1 (a
//! UEFI-like boot), a1 = the command line, a2 = the physical address of
//! a UEFI system table it made, whose configuration tables name the
//! device tree (`init_systab`). Interrupts are off; there is no stack;
//! `.bss` holds what QEMU's loader left (zeroes, but not promised).
//!
//! The Rust code is linked to run at the top of the address space
//! (`KERNEL_WINDOW`), so this file, as RISC-V's does:
//!
//!   1. zeroes `.bss`;
//!   2. builds page tables that put the image where it was linked to
//!      be, wherever it was loaded;
//!   3. turns paging on, the low addresses kept through a direct-map
//!      window (DMW0, segment 0: an address is its physical address),
//!      jumps to the high addresses, sets a stack;
//!   4. calls `kernel_main(system_table, cpu, loaded_at, command_line)`.
//!
//! Until step 3 every address is physical and found relative to the
//! instruction using it (`la.pcrel`: `pcalau12i` and `addi.d`).
//!
//! # The tables, and who walks them
//!
//! LoongArch's TLB is filled by software: a miss jumps to the TLB
//! refill entry (`TLBRENTRY`, a physical address - the refill runs with
//! direct addresses), which finds the entry and puts it in with
//! `tlbfill`. The CPU's own helpers for that (`lddir`, `ldpte`) read a
//! table entry of 0 as a table at address 0, so Linux points every
//! empty entry at a table of empty entries. This kernel's tables are
//! paging.rs's, with 0 for empty, so the refill below walks them itself,
//! with loads: an empty entry at any level fills the TLB with an invalid
//! pair, and the access then raises "page invalid" (PIL, PIS, PIF),
//! which the ordinary exception entry takes as a page fault (traps.rs).
//!
//! Two roots: PGDL for the low half (a program's), PGDH for the high
//! half (the kernel's), chosen by the address's bit 47 - as AArch64's
//! TTBR0 and TTBR1. The boot tables, in PGDH:
//!
//! ```text
//!   boot_root[511] -> boot_gib_high
//!     boot_gib_high[510] -> boot_mib_kernel: 2 MiB pages, the image
//!                           (from entry 1: TEXT_OFFSET)
//!     boot_gib_high[511] -> boot_mib_device: empty; see mmu.rs
//! ```
//!
//! PGDL points at an empty table, and DMW0 maps every low address to
//! itself: the instruction after paging goes on runs at its physical
//! address, and the kernel can read the device tree and write its first
//! tables where they are. The kernel's own tables turn DMW0 off.

use core::arch::global_asm;

use crate::mm::STACK_SLOT;
use kernel64::loongarch64::{csr, crmd, BLOCK_SIZE, BOOT_WINDOW, KERNEL_REACH, KERNEL_WINDOW, PAGE_SHIFT, TEXT_OFFSET, TLB_BITS};
use kernel64::memory::addr::PAGE_SIZE;

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The stack a trap is handled on when the stack it arrived on has run
/// out (traps.rs): 12 KiB, `OVERFLOW_MARGIN` past the boot stack slot.
const OVERFLOW_STACK_SIZE: u64 = 12 * 1024;
const _: () = assert!(super::traps::OVERFLOW_MARGIN + OVERFLOW_STACK_SIZE <= STACK_SLOT);

/// The 2 MiB pages of the image the boot tables map.
const KERNEL_PAGES: u64 = KERNEL_REACH / BLOCK_SIZE;

/// A 2 MiB page of the image in the boot tables: valid, writable,
/// cached, global, BIG (paging.rs's `la`).
const KERNEL_BIG: u64 = 1 | 1 << 1 | 1 << 4 | 1 << 6 | 1 << 7;

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    // Keep what QEMU gave: s0 = the system table, s1 = where the image
    // is (its first byte is this instruction), s2 = the command line
    // (k170-loong-1: QEMU 10.2's tree has no `bootargs`).
    move        $s0, $a2
    la.pcrel    $s1, _start
    move        $s2, $a1
    // Interrupts off, whatever was left (CRMD.IE).
    li.d        $t0, {ie}
    csrxchg     $zero, $t0, {crmd}

    // 1. .bss, eight bytes at a time (both ends are page-aligned).
    la.pcrel    $t0, __bss_start
    la.pcrel    $t1, __bss_end
1:  bgeu        $t0, $t1, 2f
    st.d        $zero, $t0, 0
    addi.d      $t0, $t0, 8
    b           1b
2:

    // 2. The tables. The image must start on a 2 MiB boundary and fit
    // in what they map.
    li.d        $t0, {block_size} - 1
    and         $t0, $s1, $t0
    bnez        $t0, .Lhang
    la.pcrel    $t0, __kernel_end
    sub.d       $t0, $t0, $s1
    li.d        $t1, {kernel_reach}
    bgeu        $t0, $t1, .Lhang

    // boot_root[511] -> boot_gib_high; [510], [511] there -> the
    // kernel's and the devices' 2 MiB tables. A table entry is its
    // address with bit 0 (paging.rs).
    la.pcrel    $t0, boot_root
    la.pcrel    $t1, boot_gib_high
    ori         $t1, $t1, 1
    li.d        $t2, 511 * 8
    stx.d       $t1, $t0, $t2
    la.pcrel    $t0, boot_gib_high
    la.pcrel    $t1, boot_mib_kernel
    ori         $t1, $t1, 1
    li.d        $t2, 510 * 8
    stx.d       $t1, $t0, $t2
    la.pcrel    $t1, boot_mib_device
    ori         $t1, $t1, 1
    li.d        $t2, 511 * 8
    stx.d       $t1, $t0, $t2

    // boot_mib_kernel[1 + n] = the image's nth 2 MiB.
    la.pcrel    $t0, boot_mib_kernel
    addi.d      $t0, $t0, ({text_offset} / {block_size}) * 8
    move        $t1, $s1
    li.d        $t3, {kernel_pages}
    li.d        $t4, {block_size}
    li.d        $t5, {kernel_big}
3:  or          $t2, $t1, $t5
    st.d        $t2, $t0, 0
    addi.d      $t0, $t0, 8
    add.d       $t1, $t1, $t4
    addi.d      $t3, $t3, -1
    bnez        $t3, 3b

    // 3. Paging on. Where a miss goes, and how big the TLB's pages are;
    // the roots; the low window; nothing remembered from before.
    la.pcrel    $t0, tlb_refill
    csrwr       $t0, {tlbrentry}
    la.pcrel    $t0, early_exception
    csrwr       $t0, {eentry}
    li.d        $t0, {page_shift}
    csrwr       $t0, {stlbps}
    li.d        $t0, {page_shift}
    csrwr       $t0, {tlbrehi}
    la.pcrel    $t0, boot_root
    csrwr       $t0, {pgdh}
    la.pcrel    $t0, boot_empty
    csrwr       $t0, {pgdl}
    csrwr       $zero, {asid}
    li.d        $t0, {boot_window}
    csrwr       $t0, {dmw0}
    csrwr       $zero, {dmw1}
    invtlb      0, $zero, $zero
    // PG on, DA off, privilege 0, interrupts off. The next instruction
    // is fetched through DMW0: the same physical address.
    li.d        $t0, {paged}
    csrwr       $t0, {crmd}

    // To the high addresses: the link address of `.Lhigh`, as data.
    la.pcrel    $t0, .Lhigh_address
    ld.d        $t0, $t0, 0
    jr          $t0

    .balign 8
.Lhigh_address:
    .dword      .Lhigh

.Lhigh:
    // Now `la.pcrel` gives high addresses: this code runs where it was
    // linked. The exceptions' entry, as early as can be (traps.rs sets
    // its own): a fault from here on stops rather than run off.
    la.pcrel    $t0, early_exception_high
    csrwr       $t0, {eentry}
    la.pcrel    $sp, boot_stack_top
    // The kernel's convention (traps.rs): tp holds this CPU's number.
    move        $tp, $zero
    // No frame above this one: a backtrace stops here.
    move        $fp, $zero
    move        $ra, $zero
    move        $a0, $s0
    csrrd       $a1, {cpuid}
    move        $a2, $s1
    move        $a3, $s2
    bl          kernel_main
.Lhang:
    idle        0
    b           .Lhang

    // An exception before traps.rs has its entry in: stop. (EENTRY
    // must be aligned: its low bits are the vectors' spacing.)
    .balign {entry_align}
early_exception:
    idle        0
    b           early_exception
    .balign {entry_align}
early_exception_high:
    idle        0
    b           early_exception_high

    // ---- the TLB refill ------------------------------------------------
    // Entered with direct addresses (the CPU switches to DA for it), so
    // the tables are read at their physical addresses. Three registers:
    // t0 in TLBRSAVE, t1 and t2 in SAVE7 and SAVE8 - which nothing else
    // uses, since a refill can come in the middle of the ordinary
    // exception entry, which uses SAVE0 and SAVE1. PGD is the root for
    // the address that missed (PGDL or PGDH, by its bit 47).
    .balign {entry_align}
    .global tlb_refill
tlb_refill:
    csrwr       $t0, {tlbrsave}
    csrwr       $t1, {save7}
    csrwr       $t2, {save8}
    csrrd       $t0, {pgd}
    csrrd       $t1, {tlbrbadv}
    // Levels 4 and 3: tables only.
    bstrpick.d  $t2, $t1, 47, 39
    alsl.d      $t2, $t2, $t0, 3
    ld.d        $t0, $t2, 0
    andi        $t2, $t0, 1
    beqz        $t2, .Linvalid
    bstrpick.d  $t0, $t0, 47, 12
    slli.d      $t0, $t0, 12
    bstrpick.d  $t2, $t1, 38, 30
    alsl.d      $t2, $t2, $t0, 3
    ld.d        $t0, $t2, 0
    andi        $t2, $t0, 1
    beqz        $t2, .Linvalid
    bstrpick.d  $t0, $t0, 47, 12
    slli.d      $t0, $t0, 12
    // Level 2: a table, or a 2 MiB page (BIG, bit 7).
    bstrpick.d  $t2, $t1, 29, 21
    alsl.d      $t2, $t2, $t0, 3
    ld.d        $t0, $t2, 0
    andi        $t2, $t0, 1
    beqz        $t2, .Linvalid
    andi        $t2, $t0, 0x80
    bnez        $t2, .Lbig
    bstrpick.d  $t0, $t0, 47, 12
    slli.d      $t0, $t0, 12
    // Level 1: the pair the address is in (bit 12 picks which half), its
    // entries with the kernel's own bits cleared.
    bstrpick.d  $t2, $t1, 20, 13
    slli.d      $t2, $t2, 4
    add.d       $t0, $t0, $t2
    li.d        $t2, {tlb_bits}
    ld.d        $t1, $t0, 0
    and         $t1, $t1, $t2
    csrwr       $t1, {tlbrelo0}
    ld.d        $t1, $t0, 8
    and         $t1, $t1, $t2
    csrwr       $t1, {tlbrelo1}
    b           .Lfill
.Lbig:
    // The two 4 KiB pages of the pair, inside the 2 MiB page
    // (kernel64::loongarch64::big_pair): its address, the pair's offset
    // in it, its flags (bits 0-6 and 61-63).
    bstrpick.d  $t2, $t1, 20, 13
    slli.d      $t2, $t2, 13
    bstrpick.d  $t1, $t0, 47, 21
    slli.d      $t1, $t1, 21
    add.d       $t2, $t2, $t1
    andi        $t1, $t0, 0x7F
    or          $t2, $t2, $t1
    bstrpick.d  $t1, $t0, 63, 61
    slli.d      $t1, $t1, 61
    or          $t2, $t2, $t1
    move        $t0, $t2
    csrwr       $t0, {tlbrelo0}
    lu12i.w     $t1, 1
    add.d       $t2, $t2, $t1
    csrwr       $t2, {tlbrelo1}
    b           .Lfill
.Linvalid:
    // Nothing mapped: an invalid pair, so that the access raises "page
    // invalid" through the ordinary entry.
    csrwr       $zero, {tlbrelo0}
    csrwr       $zero, {tlbrelo1}
.Lfill:
    // 4 KiB pages (TLBREHI.PS), the address the CPU put there.
    csrrd       $t0, {tlbrehi}
    srli.d      $t0, $t0, 6
    slli.d      $t0, $t0, 6
    ori         $t0, $t0, {page_shift}
    csrwr       $t0, {tlbrehi}
    tlbfill
    csrrd       $t0, {tlbrsave}
    csrrd       $t1, {save7}
    csrrd       $t2, {save8}
    ertn

    // The tables: one page each, zeroed with the rest of .bss.
    .section .bss.boot_tables, "aw", @nobits
    .balign {page_size}
    .global boot_mib_device
    .global boot_empty
boot_root:          .skip {page_size}
boot_gib_high:      .skip {page_size}
boot_mib_kernel:    .skip {page_size}
boot_mib_device:    .skip {page_size}
boot_empty:         .skip {page_size}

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
    block_size = const BLOCK_SIZE,
    kernel_reach = const KERNEL_REACH,
    text_offset = const TEXT_OFFSET,
    kernel_pages = const KERNEL_PAGES,
    kernel_big = const KERNEL_BIG,
    tlb_bits = const TLB_BITS,
    page_shift = const PAGE_SHIFT,
    entry_align = const kernel64::loongarch64::ENTRY_ALIGN,
    boot_window = const BOOT_WINDOW,
    paged = const crmd::PAGED,
    ie = const crmd::IE,
    crmd = const csr::CRMD,
    eentry = const csr::EENTRY,
    tlbrentry = const csr::TLBRENTRY,
    tlbrbadv = const csr::TLBRBADV,
    tlbrsave = const csr::TLBRSAVE,
    tlbrelo0 = const csr::TLBRELO0,
    tlbrelo1 = const csr::TLBRELO1,
    tlbrehi = const csr::TLBREHI,
    save7 = const csr::SAVE7,
    save8 = const csr::SAVE8,
    stlbps = const csr::STLBPS,
    pgd = const csr::PGD,
    pgdh = const csr::PGDH,
    pgdl = const csr::PGDL,
    asid = const csr::ASID,
    dmw0 = const csr::DMW0,
    dmw1 = const csr::DMW1,
    cpuid = const csr::CPUID,
    page_size = const PAGE_SIZE,
    stack_slot = const STACK_SLOT,
    stack_size = const BOOT_STACK_SIZE,
    overflow_margin = const super::traps::OVERFLOW_MARGIN,
    overflow_size = const OVERFLOW_STACK_SIZE,
);

// The link address is the window plus TEXT_OFFSET (linker-loongarch64.ld).
const _: () = assert!(KERNEL_WINDOW % (1 << 30) == 0);
const _: () = assert!(TEXT_OFFSET % BLOCK_SIZE == 0);
