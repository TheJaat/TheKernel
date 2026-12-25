//! The first instructions of the kernel on RV32 (K175, k175-rv32-1).
//!
//! OpenSBI (fw_dynamic, in machine mode) has put the image at
//! 0x8040_0000 and jumped to its first byte in supervisor mode, with
//! this hart's number in a0 and the device tree's physical address in
//! a1. The MMU is off. There is no stack, and `.bss` holds whatever was
//! there.
//!
//! Unlike RV64's (entry.rs), nothing has to move: the image is linked
//! where it is loaded (`kernel64::riscv32::KERNEL_LINK`, the direct map
//! being the RAM at its own address), so this file
//!
//!   1. checks it was loaded where it is linked - else it stops here;
//!   2. zeroes `.bss`;
//!   3. writes the boot table: low memory's 4 MiB megapages over
//!      themselves (`kernel64::riscv32::early`);
//!   4. turns the MMU on (`satp`, Sv32) - the next instruction is at the
//!      same address either way - sets a stack, and calls
//!      `kernel_main(device_tree, hart, loaded_at)`: three u64s, each in
//!      a pair of registers (ILP32), low half first.
//!
//! The other harts (k175-rv32-2) start at `secondary_start`, by the
//! SBI's HSM (smp.rs): MMU off, their id in a0. As the image is where
//! it is linked, and the kernel's own tables map it there too, such a
//! hart needs no boot table: it reads `START` at its own address, turns
//! the kernel's tables on - the next instruction is at the same address
//! either way - and takes its stack and number from `START`.

use core::arch::global_asm;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::riscv32::{early, pte, satp, KERNEL_LINK};

/// The boot stack: the slot less its guard page, as on RV64.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The stack a trap is handled on when its own has run out (traps.rs).
const OVERFLOW_STACK_SIZE: u64 = 12 * 1024;
const _: () = assert!(super::traps::OVERFLOW_MARGIN + OVERFLOW_STACK_SIZE <= STACK_SLOT);

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    // Nothing may interrupt until there is somewhere to go.
    csrw    sie, zero
    csrci   sstatus, 2
    // s1 = hart, s2 = the device tree, s3 = where the image is.
    mv      s1, a0
    mv      s2, a1
    lla     s3, _start

    // 1. Loaded where it is linked, or nothing below can work.
    li      t0, {link}
    bne     s3, t0, .Lhang

    // 2. .bss, four bytes at a time (both ends are page-aligned).
    lla     t0, __bss_start
    lla     t1, __bss_end
1:  bgeu    t0, t1, 2f
    sw      zero, 0(t0)
    addi    t0, t0, 4
    j       1b
2:

    // 3. boot_root[slot] = megapage `slot` over itself, for low memory:
    // its page number is slot << 10, so the entry is slot << 20 | leaf.
    lla     t0, boot_root
    li      t1, {first}
    li      t2, {end}
    slli    t3, t1, 2
    add     t0, t0, t3
    li      t4, {leaf}
3:  slli    t3, t1, 20
    or      t3, t3, t4
    sw      t3, 0(t0)
    addi    t0, t0, 4
    addi    t1, t1, 1
    bltu    t1, t2, 3b

    // 4. The MMU on: Sv32, the root's page number.
    lla     t0, boot_root
    srli    t0, t0, 12
    li      t1, {sv32}
    or      t0, t0, t1
    sfence.vma
    csrw    satp, t0
    sfence.vma

    lla     sp, boot_stack_top
    // tp holds this CPU's number, sscratch is free for the trap entry
    // (traps.rs), as on RV64.
    li      tp, 0
    csrw    sscratch, zero
    li      s0, 0
    li      ra, 0
    mv      a0, s2
    li      a1, 0
    mv      a2, s1
    li      a3, 0
    mv      a4, s3
    li      a5, 0
    call    kernel_main
.Lhang:
    wfi
    j       .Lhang

    // ---- another hart (smp.rs) ---------------------------------------
    // Started by the firmware (the SBI's HSM) at this address, MMU off,
    // its id in a0, smp.rs's number (unused) in a1.
    .global secondary_start
secondary_start:
    csrw    sie, zero
    csrci   sstatus, 2
    lla     t2, {start}
    lw      t0, {start_tables}(t2)
    sfence.vma
    csrw    satp, t0
    sfence.vma
    lw      sp, {start_stack}(t2)
    lw      tp, {start_index}(t2)
    csrw    sscratch, zero
    li      s0, 0
    li      ra, 0
    mv      a0, tp
    call    secondary_main
1:  wfi
    j       1b

    // The table: one page, zeroed with the rest of .bss.
    .section .bss.boot_tables, "aw", @nobits
    .balign {page_size}
    .global boot_root
boot_root:          .skip {page_size}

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
    link = const KERNEL_LINK,
    first = const early::RAM_SLOTS.start,
    end = const early::RAM_SLOTS.end,
    leaf = const pte::KERNEL_LEAF,
    sv32 = const satp::MODE_SV32,
    page_size = const PAGE_SIZE,
    stack_slot = const STACK_SLOT,
    stack_size = const BOOT_STACK_SIZE,
    overflow_margin = const super::traps::OVERFLOW_MARGIN,
    overflow_size = const OVERFLOW_STACK_SIZE,
    start = sym super::smp::START,
    start_tables = const super::smp::START_TABLES,
    start_stack = const super::smp::START_STACK,
    start_index = const super::smp::START_INDEX,
);

// What the loop writes is what the library's host-tested `early::tables`
// says: megapage `slot` over itself.
const _: () = assert!(early::ram_entry(600) == (600 << 20) | pte::KERNEL_LEAF);
