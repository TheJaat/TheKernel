//! The first instructions of the kernel on MIPS64 (K173), the exception
//! vectors, and the XTLB refill.
//!
//! QEMU's Malta (`-kernel`, hw/mips/malta.c) has loaded the ELF image at
//! its segments' physical addresses - 2 MiB on, linker-mips64el.ld - and
//! its boot code (`write_bootloader`, run from the flash at the reset
//! vector) has set up the GT-64120's windows and jumped to `_start`, a
//! ckseg0 address, with a0 = argc, a1 = argv, a2 = envp (YAMON's
//! convention, 32-bit pointers to strings it put at 0x2000) and a3 = the
//! memory below 256 MiB. Status is as reset left it: ERL and BEV set,
//! interrupts off. There is no stack.
//!
//! The image runs where it is linked: ckseg0 needs no TLB. So, unlike
//! the other CPUs, there is nothing to map before Rust runs:
//!
//!   1. points EBASE at the vectors below (while BEV is still set, as
//!      the architecture asks);
//!   2. sets Status: kernel mode, 64-bit addressing everywhere (UX, SX,
//!      KX - the x-segments, and their misses through the XTLB refill),
//!      FR (64-bit FP registers, which n64 needs), ERL, EXL, BEV and IE
//!      clear;
//!   3. zeroes `.bss`, sets a stack;
//!   4. calls `kernel_main(memory, envp)`.
//!
//! # The TLB, and who fills it
//!
//! MIPS's TLB is filled by software, as LoongArch's: a miss on a mapped
//! address with EXL clear jumps to the XTLB refill (EBASE + 0x080),
//! which loads EntryLo0 and EntryLo1 - an even and odd pair of 4 KiB
//! pages - for the address the CPU put in EntryHi, then `tlbwr`. The
//! refill below walks paging.rs's tables (`Format::Mips`): four levels,
//! a process's root for xuseg, the kernel's for xkseg (`TLB_ROOTS`, by
//! the address's top bit), the tables read through xkphys - physical
//! addresses, no TLB, so the walk itself never misses. An empty entry at
//! any level fills an invalid pair, and the access then raises TLBL or
//! TLBS through the general entry (traps.rs), which takes it as a page
//! fault. It uses k0 and k1 only, which no other code keeps anything in.

use core::arch::global_asm;
use core::sync::atomic::AtomicU64;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::mips64::{status, CACHED_PHYSICAL};
use kernel64::smp::MAX_CPUS;

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The roots the refill walks, per CPU: [a process's (xuseg), the
/// kernel's (xkseg)], each as its xkphys address (physical address |
/// CACHED_PHYSICAL), so that the refill needs no arithmetic for them.
/// Zero until the kernel's tables are in: no mapped address is used
/// before.
#[no_mangle]
pub static TLB_ROOTS: [[AtomicU64; 2]; MAX_CPUS] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; MAX_CPUS];

global_asm!(
    r#"
    .section .text.entry, "ax"
    .set push
    .set noreorder
    .set noat
    .global _start
_start:
    move    $16, $6                 // s0 = envp (Malta), the LEFI tables (loongson3-virt)
    move    $17, $7                 // s1 = the memory size (Malta)
    move    $18, $4                 // s2 = argc
    move    $19, $5                 // s3 = argv (loongson3-virt's command line)
    // This CPU's number for the kernel (k173-8): 0, in Context's
    // software bits.
    dmtc0   $zero, $4

    // 1. The vectors, while BEV is set; Cause clear (IV 0: interrupts
    // through the general entry too).
    lui     $8, %hi(exception_vectors)
    daddiu  $8, $8, %lo(exception_vectors)
    mtc0    $8, $15, 1
    mtc0    $zero, $13
    ehb
    // 2. Status.
    li      $8, {status_kernel}
    mtc0    $8, $12
    ehb

    // 3. .bss, eight bytes at a time (both ends are page-aligned).
    lui     $8, %hi(__bss_start)
    daddiu  $8, $8, %lo(__bss_start)
    lui     $9, %hi(__bss_end)
    daddiu  $9, $9, %lo(__bss_end)
1:  sltu    $10, $8, $9
    beqz    $10, 2f
    nop
    sd      $zero, 0($8)
    b       1b
    daddiu  $8, $8, 8
2:
    lui     $sp, %hi(boot_stack_top)
    daddiu  $sp, $sp, %lo(boot_stack_top)
    // No frame above this one: a backtrace stops here.
    move    $30, $zero
    move    $31, $zero
    move    $4, $17
    move    $6, $18
    move    $7, $19
    jal     kernel_main
    move    $5, $16
.Lhang:
    wait
    b       .Lhang
    nop

    // ---- another CPU (k173-8, loongson3-virt) ----------------------------
    // The boot ROM brings it here from its mailbox (arch/mips64/smp.rs):
    // sp its own stack's top (in xkseg: its TLB_ROOTS were filled
    // first), a1 the kernel's number for it. Status as the ROM left it -
    // ERL and BEV set - so EBASE first, as on the first CPU; then
    // Status, its number, and Rust.
    .global secondary_start
secondary_start:
    lui     $8, %hi(exception_vectors)
    daddiu  $8, $8, %lo(exception_vectors)
    mtc0    $8, $15, 1
    mtc0    $zero, $13
    ehb
    li      $8, {status_kernel}
    mtc0    $8, $12
    ehb
    dsll    $8, $5, {cpu_shift}
    dmtc0   $8, $4
    ehb
    move    $30, $zero
    move    $31, $zero
    jal     secondary_main
    move    $4, $5
    b       .Lhang
    nop

    // ---- the vectors ---------------------------------------------------
    // EBASE's block: 4 KiB aligned, each vector a jump to its code.
    .section .text.vectors, "ax"
    .balign 4096
    .global exception_vectors
exception_vectors:
    // +0x000: the 32-bit TLB refill - never, with UX and KX set.
    j       general_exception
    nop
    .space  0x80 - 8
    // +0x080: the XTLB refill.
    j       xtlb_refill
    nop
    .space  0x80 - 8
    // +0x100: a cache error (QEMU raises none): stop.
    j       .Lhang
    nop
    .space  0x80 - 8
    // +0x180: everything else (traps.rs).
    j       general_exception
    nop

    // ---- the XTLB refill -------------------------------------------------
xtlb_refill:
    dmfc0   $k1, $4                 // this CPU's roots, by its number
    dsrl    $k1, $k1, {cpu_shift}   // (Context's software bits)
    dsll    $k1, $k1, 4
    lui     $k0, %hi({roots})
    daddiu  $k0, $k0, %lo({roots})
    daddu   $k1, $k1, $k0
    dmfc0   $k0, $8                 // BadVAddr
    bgez    $k0, 3f                 // xuseg: the process's root
    ld      $k0, 0($k1)
    ld      $k0, 8($k1)             // xkseg (bit 63 set): the kernel's
3:  beqz    $k0, .Linvalid          // no tables yet
    move    $k1, $k0

    // Level 4 (bits 47-39), then 3 (38-30): tables only. An entry is
    // the next table's physical address with PRESENT (bit 0).
    dmfc0   $k0, $8
    dsrl32  $k0, $k0, 7
    andi    $k0, $k0, 0x1ff
    dsll    $k0, $k0, 3
    daddu   $k1, $k1, $k0
    ld      $k1, 0($k1)
    andi    $k0, $k1, 1
    beqz    $k0, .Linvalid
    lui     $k0, {xkphys_lui}
    dsll32  $k0, $k0, 0
    dsrl    $k1, $k1, 12
    dsll    $k1, $k1, 12
    or      $k1, $k1, $k0

    dmfc0   $k0, $8
    dsrl    $k0, $k0, 30
    andi    $k0, $k0, 0x1ff
    dsll    $k0, $k0, 3
    daddu   $k1, $k1, $k0
    ld      $k1, 0($k1)
    andi    $k0, $k1, 1
    beqz    $k0, .Linvalid
    lui     $k0, {xkphys_lui}
    dsll32  $k0, $k0, 0
    dsrl    $k1, $k1, 12
    dsll    $k1, $k1, 12
    or      $k1, $k1, $k0

    // Level 2 (29-21): a table, or a 2 MiB page (BIG, bit 1).
    dmfc0   $k0, $8
    dsrl    $k0, $k0, 21
    andi    $k0, $k0, 0x1ff
    dsll    $k0, $k0, 3
    daddu   $k1, $k1, $k0
    ld      $k1, 0($k1)
    andi    $k0, $k1, 1
    beqz    $k0, .Linvalid
    andi    $k0, $k1, 2
    bnez    $k0, .Lbig
    lui     $k0, {xkphys_lui}
    dsll32  $k0, $k0, 0
    dsrl    $k1, $k1, 12
    dsll    $k1, $k1, 12
    or      $k1, $k1, $k0

    // Level 1: the pair the address is in (bit 12 picks the half), each
    // leaf shifted into EntryLo (kernel64::mips64::leaf).
    dmfc0   $k0, $8
    dsrl    $k0, $k0, 13
    andi    $k0, $k0, 0xff
    dsll    $k0, $k0, 4
    daddu   $k1, $k1, $k0
    ld      $k0, 0($k1)
    dsrl    $k0, $k0, 6
    dmtc0   $k0, $2
    ld      $k0, 8($k1)
    dsrl    $k0, $k0, 6
    dmtc0   $k0, $3

.Lglobal:
    // xkseg's pairs are global, both halves (ports-64-jit-1, from
    // review): a pair's G is the AND of its halves', and an empty leaf
    // is 0 - a kernel page beside an unmapped one (a stack beside its
    // guard) was entered under the running ASID, where `flush`, probing
    // under another, never found it, and a later mapping there read the
    // freed frame. G on an invalid half changes nothing else.
    dmfc0   $k1, $8
    bgez    $k1, .Lfill             // xuseg: the process's own
    nop
    ehb
    dmfc0   $k0, $2
    ori     $k0, $k0, 1
    dmtc0   $k0, $2
    dmfc0   $k0, $3
    ori     $k0, $k0, 1
    b       .Lfill
    dmtc0   $k0, $3

.Lbig:
    // The pair inside the 2 MiB page (leaf::big_pair): its offset there
    // added to the leaf - whose bits 12-20 are clear, the page being
    // aligned - then the shift; the odd page 4 KiB on.
    dmfc0   $k0, $8
    dsrl    $k0, $k0, 13
    andi    $k0, $k0, 0xff
    dsll    $k0, $k0, 13
    daddu   $k0, $k0, $k1
    dsrl    $k0, $k0, 6
    dmtc0   $k0, $2
    daddiu  $k0, $k0, 0x1000 >> 6
    b       .Lfill
    dmtc0   $k0, $3

.Linvalid:
    // Nothing mapped: an invalid pair, so that the access raises TLBL or
    // TLBS through the general entry.
    dmtc0   $zero, $2
    b       .Lglobal
    dmtc0   $zero, $3
.Lfill:
    ehb
    tlbwr
    eret

    .set pop

    .section .bss.boot_stack, "aw", @nobits
    .balign {stack_slot}
    .global __boot_stack_guard
__boot_stack_guard:
    .skip {page_size}
    .skip {stack_size}
    .global boot_stack_top
boot_stack_top:
"#,
    status_kernel = const status::KERNEL,
    cpu_shift = const kernel64::mips64::CPU_NUMBER_SHIFT,
    roots = sym TLB_ROOTS,
    xkphys_lui = const CACHED_PHYSICAL >> 48,
    page_size = const PAGE_SIZE,
    stack_slot = const STACK_SLOT,
    stack_size = const BOOT_STACK_SIZE,
);
