//! The first instructions of the kernel on RISC-V 64 (K169).
//!
//! The firmware (OpenSBI, in machine mode) has put the image somewhere
//! in memory - at 0x8020_0000 on QEMU's `virt` - and jumped to its first
//! byte in supervisor mode, with this hart's number in a0 and the
//! physical address of the device tree in a1. The MMU is off: every
//! address is physical. There is no stack, and `.bss` holds whatever
//! was there.
//!
//! The Rust code is linked to run at the top of the address space
//! (`KERNEL_WINDOW`), so this file, as AArch64's does:
//!
//!   1. zeroes `.bss`;
//!   2. builds page tables that put the image where it was linked to
//!      be, wherever it was loaded;
//!   3. turns the MMU on (`satp`) - Sv48 if the hart has it, else Sv39
//!      (k169-sv39-1, below) - jumps to the high addresses, sets a
//!      stack;
//!   4. calls `kernel_main(device_tree, hart, loaded_at)`.
//!
//! The other harts start at `secondary_start` (smp.rs says how): the
//! same boot tables turn their MMU on, then the kernel's own tables
//! replace them before any Rust runs.
//!
//! Until step 3 every address must be found relative to the
//! instruction using it: `lla` is `auipc` + `addi`, "this far from me".
//!
//! # The tables
//!
//! RISC-V has one root register, `satp`, for both halves of the address
//! space (as x86 has CR3; AArch64 has two). With Sv48, four levels of
//! 512 entries:
//!
//! ```text
//!   satp  boot_root[0]   -> boot_gib_low: 1 GiB pages mapped to
//!                           themselves, for the GiB the image is in and
//!                           the one the device tree is in
//!         boot_root[511] -> boot_gib_high
//!           boot_gib_high[510] -> boot_mib_kernel: 2 MiB pages, the
//!                                  image (from entry 1: TEXT_OFFSET)
//!           boot_gib_high[511] -> boot_mib_device: empty; see mmu.rs
//!
//!   Sv39 (a hart without Sv48): three levels, one table fewer
//!   satp  boot_gib_low        the same 1 GiB pages, and
//!           boot_gib_low[510] -> boot_mib_kernel  (copied in)
//!           boot_gib_low[511] -> boot_mib_device  (copied in)
//! ```
//!
//! The low mapping is there for the instruction after `satp` is written,
//! which still runs at a physical address, and so that the kernel can
//! read the device tree and write its first real tables where they are.
//! The kernel's own tables (mm.rs) have no low half: once they are in
//! place, address 0 faults.
//!
//! # Sv48 or Sv39 (k169-sv39-1)
//!
//! Not every hart has Sv48: SiFive's U74 and T-Head's C906 and C910
//! have Sv39 only, three levels. A `satp` write with a mode the hart
//! lacks changes nothing (the privileged manual), and before this the
//! MMU then stayed off and the jump to the high addresses faulted with
//! no word said. So the mode is probed, as Linux does: `satp` is written
//! with Sv48 and read back; if it did not stick, with Sv39; if that did
//! not either, the hart has no MMU the kernel can use, and it says so
//! through the firmware's console and stops.
//!
//! The same tables serve Sv39, one level up. Sv39's root entries are
//! 1 GiB each - `boot_gib_low`'s shape - and the kernel's window and the
//! device window are its entries 510 and 511, which in Sv48 are
//! `boot_gib_high`'s. So the Sv39 root is `boot_gib_low` with those two
//! entries copied in (only then: under Sv48 they would map the low
//! GiBs 510 and 511 to the kernel). The image's GiB and the tree's must
//! then be below 256 GiB physical - Sv39's lower half, the only GiBs
//! whose own addresses are canonical there (k169-sv39-2); every board's
//! memory is far lower.
//!
//! The value that stuck is kept in `boot_satp`, for the other harts,
//! and mmu.rs reads the mode from `satp` (`take_boot_mode`). The layout
//! is the same in both modes (kernel64::riscv64::half, abi::user_space).
//!
//! No break-before-make here, as AArch64 needs: RISC-V lets a mapping
//! change straight to another, and `sfence.vma` makes the CPU forget the
//! old one.

use core::arch::global_asm;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::riscv64::{pte, satp, sbi, BLOCK_SIZE, KERNEL_REACH, KERNEL_WINDOW, SV39_SELF_MAPPED_GIBS, TEXT_OFFSET};

/// The boot stack: the slot less its guard page, which mm.rs leaves out
/// of the kernel's tables (`__boot_stack_guard`), as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The stack a trap is handled on when the stack it arrived on has run
/// out (traps.rs): 12 KiB, `OVERFLOW_MARGIN` past the boot stack slot.
const OVERFLOW_STACK_SIZE: u64 = 12 * 1024;
const _: () = assert!(super::traps::OVERFLOW_MARGIN + OVERFLOW_STACK_SIZE <= STACK_SLOT);

/// The 2 MiB pages of the image the boot tables map.
const KERNEL_PAGES: u64 = KERNEL_REACH / BLOCK_SIZE;

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    // Nothing may interrupt until there is somewhere to go.
    csrw    sie, zero
    csrci   sstatus, 2
    // Keep the arguments: s1 = hart, s2 = the device tree, s3 = where
    // the image is (its first byte is this instruction's _start).
    mv      s1, a0
    mv      s2, a1
    lla     s3, _start

    // 1. .bss, eight bytes at a time (both ends are page-aligned).
    lla     t0, __bss_start
    lla     t1, __bss_end
1:  bgeu    t0, t1, 2f
    sd      zero, 0(t0)
    addi    t0, t0, 8
    j       1b
2:

    // 2. The tables. The image must start on a 2 MiB boundary (the
    // firmware's rule too) and fit in what the tables map, and the GiBs
    // mapped low must be the first 512 (one entry of the root).
    li      t0, {block_size} - 1
    and     t0, s3, t0
    bnez    t0, .Lhang
    lla     t0, __kernel_end
    sub     t0, t0, s3
    li      t1, {kernel_reach}
    bgeu    t0, t1, .Lhang
    srli    t0, s3, 39
    bnez    t0, .Lhang

    // boot_root[0] -> boot_gib_low; boot_root[511] -> boot_gib_high.
    lla     t0, boot_root
    lla     t1, boot_gib_low
    srli    t1, t1, 12
    slli    t1, t1, 10
    ori     t1, t1, {valid}
    sd      t1, 0(t0)
    lla     t1, boot_gib_high
    srli    t1, t1, 12
    slli    t1, t1, 10
    ori     t1, t1, {valid}
    li      t2, 511 * 8             // past what an offset can say
    add     t2, t0, t2
    sd      t1, 0(t2)

    // boot_gib_low[n] = the GiB n, for the image's GiB and the tree's.
    lla     t0, boot_gib_low
    srli    t1, s3, 30
    slli    t2, t1, 30 - 12 + 10
    ori     t2, t2, {leaf}
    slli    t1, t1, 3
    add     t1, t0, t1
    sd      t2, 0(t1)
    srli    t1, s2, 30
    srli    t3, t1, 9               // a tree above 512 GiB: not mapped
    bnez    t3, 3f
    slli    t2, t1, 30 - 12 + 10
    ori     t2, t2, {leaf}
    slli    t1, t1, 3
    add     t1, t0, t1
    sd      t2, 0(t1)
3:

    // boot_gib_high[510] -> boot_mib_kernel; [511] -> boot_mib_device.
    lla     t0, boot_gib_high
    lla     t1, boot_mib_kernel
    srli    t1, t1, 12
    slli    t1, t1, 10
    ori     t1, t1, {valid}
    li      t2, 510 * 8
    add     t2, t0, t2
    sd      t1, 0(t2)
    lla     t1, boot_mib_device
    srli    t1, t1, 12
    slli    t1, t1, 10
    ori     t1, t1, {valid}
    sd      t1, 8(t2)

    // boot_mib_kernel[1 + n] = the image's nth 2 MiB.
    lla     t0, boot_mib_kernel
    addi    t0, t0, ({text_offset} / {block_size}) * 8
    mv      t1, s3
    li      t3, {kernel_pages}
    li      t4, {block_size}
4:  srli    t2, t1, 12
    slli    t2, t2, 10
    ori     t2, t2, {leaf}
    sd      t2, 0(t0)
    addi    t0, t0, 8
    add     t1, t1, t4
    addi    t3, t3, -1
    bnez    t3, 4b

    // 3. The MMU on, in Sv48 if the hart has it. The next instruction
    // is fetched through the new tables already: the low mapping has it
    // where it is. A hart without Sv48 ignores the write (the manual:
    // satp is WARL, and a mode it lacks leaves it unchanged - 0 here),
    // and reads back something else.
    lla     t0, boot_root
    srli    t0, t0, 12
    li      t1, {sv48}
    or      t0, t0, t1
    sfence.vma
    csrw    satp, t0
    csrr    t1, satp
    beq     t1, t0, 5f

    // No Sv48: Sv39, rooted at boot_gib_low. The image's GiB and the
    // tree's must be in Sv39's lower half, below 256 GiB: a GiB n past
    // it is still entry n, but the address n GiB is not canonical in
    // Sv39, so the next fetch (or the tree's first read) would fault.
    // (k169-sv39-1 checked against 510, the windows' entries, and let
    // GiBs 256-509 through: k169-sv39-2, riscv64.rs's
    // SV39_SELF_MAPPED_GIBS.)
    li      t2, {sv39_low_gibs}
    srli    t1, s3, 30
    bgeu    t1, t2, .Lno_room
    srli    t1, s2, 30
    li      t3, 512
    bgeu    t1, t3, 6f              // not mapped at all (as above)
    bgeu    t1, t2, .Lno_room
6:
    // boot_gib_low[510], [511] = boot_gib_high[510], [511].
    lla     t0, boot_gib_low
    lla     t1, boot_gib_high
    li      t2, 510 * 8
    add     t0, t0, t2
    add     t1, t1, t2
    ld      t3, 0(t1)
    sd      t3, 0(t0)
    ld      t3, 8(t1)
    sd      t3, 8(t0)
    lla     t0, boot_gib_low
    srli    t0, t0, 12
    li      t1, {sv39}
    or      t0, t0, t1
    sfence.vma
    csrw    satp, t0
    csrr    t1, satp
    bne     t1, t0, .Lno_mmu
5:
    sfence.vma
    // For the other harts (secondary_start): the mode and root that
    // stuck. Written through the low mapping, read by them with their
    // MMU still off: the same bytes.
    lla     t1, boot_satp
    sd      t0, 0(t1)

    // To the high addresses: the link address of `.Lhigh`, as data,
    // read relative to here.
    ld      t0, .Lhigh_address
    jr      t0

    .balign 8
.Lhigh_address:
    .quad   .Lhigh

.Lhigh:
    // Now `lla` gives high addresses: this code runs where it was linked.
    lla     sp, boot_stack_top
    // The kernel's convention (traps.rs): tp holds this CPU's number,
    // sscratch is free for the trap entry.
    li      tp, 0
    csrw    sscratch, zero
    // No frame above this one: a backtrace stops here.
    li      s0, 0
    li      ra, 0
    mv      a0, s2
    mv      a1, s1
    mv      a2, s3
    call    kernel_main
.Lhang:
    wfi
    j       .Lhang

    // ---- no MMU the kernel can use: said, then stop ---------------------
.Lno_mmu:
    lla     a0, .Lno_mmu_text
    j       .Lsay
.Lno_room:
    lla     a0, .Lno_room_text
    // Through the firmware - there is no console yet. The SBI's debug
    // console (DBCN, SBI 2.0: one call, the MMU off so the address is
    // physical) if it has one, else the legacy console a byte at a time.
.Lsay:
    mv      s4, a0
    mv      t0, a0
7:  lbu     t1, 0(t0)
    beqz    t1, 8f
    addi    t0, t0, 1
    j       7b
8:  sub     a0, t0, s4
    mv      a1, s4
    li      a2, 0
    li      a6, {dbcn_write}
    li      a7, {dbcn}
    ecall
    beqz    a0, .Lhang
9:  lbu     a0, 0(s4)
    beqz    a0, .Lhang
    li      a7, {legacy_putchar}
    ecall
    addi    s4, s4, 1
    j       9b

.Lno_mmu_text:
    .asciz  "\r\nTheTaaJ: this hart has neither Sv48 nor Sv39 paging (satp kept neither): no MMU the kernel can use - stopped\r\n"
.Lno_room_text:
    .asciz  "\r\nTheTaaJ: Sv39 only, and the kernel or its device tree is at 256 GiB or above, which Sv39's boot tables cannot map to itself - stopped\r\n"
    .balign 4

    // ---- another hart (smp.rs) ---------------------------------------
    // Started by the firmware (the SBI's HSM) at this physical address,
    // MMU off, its id in a0, the number smp.rs passed (unused) in a1.
    // The boot tables still map the image where it is and where it was
    // linked: they turn the MMU on, as for the boot hart, then the
    // kernel's own tables replace them, from `START`.
    .global secondary_start
secondary_start:
    csrw    sie, zero
    csrci   sstatus, 2
    // The boot hart's satp - Sv48 or Sv39, whichever stuck on it: the
    // harts of one machine have the same MMU.
    lla     t0, boot_satp
    ld      t0, 0(t0)
    sfence.vma
    csrw    satp, t0
    sfence.vma
    ld      t0, .Lsecondary_high_address
    jr      t0

    .balign 8
.Lsecondary_high_address:
    .quad   .Lsecondary_high

.Lsecondary_high:
    // High now: `START` is read where it was linked.
    lla     t2, {start}
    ld      t0, {start_tables}(t2)
    csrw    satp, t0
    sfence.vma
    ld      sp, {start_stack}(t2)
    ld      tp, {start_index}(t2)
    csrw    sscratch, zero
    li      s0, 0
    li      ra, 0
    mv      a0, tp
    call    secondary_main
1:  wfi
    j       1b

    // The tables: one page each, zeroed with the rest of .bss.
    .section .bss.boot_tables, "aw", @nobits
    .balign {page_size}
    .global boot_mib_device
boot_root:          .skip {page_size}
boot_gib_low:       .skip {page_size}
boot_gib_high:      .skip {page_size}
boot_mib_kernel:    .skip {page_size}
boot_mib_device:    .skip {page_size}
    .balign 8
boot_satp:          .skip 8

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
    valid = const pte::VALID,
    leaf = const pte::KERNEL_LEAF,
    sv48 = const satp::MODE_SV48,
    sv39 = const satp::MODE_SV39,
    sv39_low_gibs = const SV39_SELF_MAPPED_GIBS,
    dbcn = const sbi::DEBUG_CONSOLE,
    dbcn_write = const sbi::DEBUG_CONSOLE_WRITE,
    legacy_putchar = const sbi::LEGACY_PUTCHAR,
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

// The link address is the window plus TEXT_OFFSET (linker-riscv64.ld).
const _: () = assert!(KERNEL_WINDOW % (1 << 30) == 0);
