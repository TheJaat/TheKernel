//! `_start`, the kernel's first instructions on ARMv7-A (K175,
//! k175-armv7-1).
//!
//! QEMU's `virt` loads the ELF file at its physical addresses (from
//! 0x4020_0000, linker-armv7.ld) and starts the CPU at the entry in
//! supervisor mode with the MMU and caches off. A loader of Linux's kind
//! leaves the device tree's address in r2; for an ELF file QEMU puts the
//! tree at the start of the RAM (kernel64::armv7::QEMU_DEVICE_TREE) and
//! the registers may hold anything, so `kernel_main` checks r2 for the
//! tree's magic and looks at the RAM's start if it is not there.
//!
//! The image is linked at 0x8020_0000: until the MMU is on, every
//! address used is a link address less the image's offset (`- {offset}`,
//! kernel64::armv7::IMAGE_OFFSET: the direct map starts at the RAM's
//! base, k175-armv7-2).
//! The instructions:
//!   1. keep r2 and the CPSR, mask everything, zero .bss;
//!   2. write the boot tables (kernel64::armv7::early): one directory of
//!      2 MiB blocks over the RAM's first 256 MiB, in the root's entries
//!      1 (the RAM's own addresses, which this code runs at when the MMU
//!      comes on) and 2 (the direct map); the early device window's
//!      directory, empty, in entry 3;
//!   3. MAIR0, TTBCR (the long descriptors, TTBR0 over all 4 GiB for
//!      now), TTBR0 the root; the TLBs, instruction cache and branch
//!      predictor forgotten; then SCTLR's MMU, caches and branch
//!      prediction on;
//!   4. jump to the link address, take the boot stack, point VBAR at the
//!      vector table, and call `kernel_main(r2)`.

use core::arch::global_asm;
use core::sync::atomic::{AtomicU32, Ordering};

use kernel64::armv7::{early, regs, IMAGE_OFFSET};

const STACK_SIZE: usize = 64 * 1024;

/// The boot stack: 64 KiB in .bss, 8-byte aligned as the AAPCS asks at
/// a call (16 here, for good measure).
#[repr(C, align(16))]
struct Stack([u8; STACK_SIZE]);

#[link_section = ".bss.boot_stack"]
static mut BOOT_STACK: Stack = Stack([0; STACK_SIZE]);

/// The boot tables: the root (4 entries, a page for it alone, as every
/// root the kernel makes), the RAM's directory, and the last GiB's,
/// which holds the early device window's slots.
#[repr(C, align(4096))]
pub struct Table(pub [u64; 512]);

#[link_section = ".bss.boot_tables"]
static mut BOOT_ROOT: Table = Table([0; 512]);
#[link_section = ".bss.boot_tables"]
pub static mut BOOT_DIRECTORY: Table = Table([0; 512]);
#[link_section = ".bss.boot_tables"]
pub static mut BOOT_DEVICES: Table = Table([0; 512]);

/// What the loader left in r2, and the CPSR `_start` found: written by
/// `_start` through their physical addresses, before any Rust runs.
#[no_mangle]
static BOOT_R2: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
static BOOT_CPSR: AtomicU32 = AtomicU32::new(0);

pub fn boot_r2() -> u32 {
    BOOT_R2.load(Ordering::Relaxed)
}

/// The CPSR at the first instruction: the mode QEMU started the CPU in.
pub fn boot_cpsr() -> u32 {
    BOOT_CPSR.load(Ordering::Relaxed)
}

/// The boot root's physical address: the tables the kernel's own
/// replace (mm.rs).
pub fn boot_root() -> u64 {
    &raw const BOOT_ROOT as u64 - IMAGE_OFFSET
}

global_asm!(
    ".section .text.entry, \"ax\"",
    ".arm",
    ".global _start",
    "_start:",
    "    cpsid aif",
    "    mov r10, r2",
    "    mrs r11, cpsr",
    // 1. .bss zeroed, eight bytes at a time (both ends page-aligned).
    "    ldr r0, =__bss_start - {offset}",
    "    ldr r1, =__bss_end - {offset}",
    "    mov r2, #0",
    "    mov r3, #0",
    "1:  strd r2, r3, [r0], #8",
    "    cmp r0, r1",
    "    blo 1b",
    "    ldr r0, =BOOT_R2 - {offset}",
    "    str r10, [r0]",
    "    ldr r0, =BOOT_CPSR - {offset}",
    "    str r11, [r0]",
    // 2. The directory: entry i maps the RAM's block i (the high words
    //    stay 0, from the zeroing).
    "    ldr r0, ={directory} - {offset}",
    "    ldr r1, ={ram_start}",
    "    ldr r2, ={ram_block}",
    "    mov r4, #0",
    "2:  orr r5, r1, r2",
    "    str r5, [r0], #8",
    "    add r1, r1, #{block}",
    "    add r4, r4, #1",
    "    cmp r4, #{ram_blocks}",
    "    bne 2b",
    //    The root: the directory at the RAM's slot and the window's.
    "    ldr r1, ={directory} - {offset}",
    "    orr r1, r1, #{table}",
    "    ldr r0, ={root} - {offset}",
    "    str r1, [r0, #{identity_slot} * 8]",
    "    str r1, [r0, #{window_slot} * 8]",
    "    ldr r1, ={devices} - {offset}",
    "    orr r1, r1, #{table}",
    "    str r1, [r0, #{device_slot} * 8]",
    // 3. The MMU's registers, then the MMU.
    "    ldr r1, ={mair0}",
    "    mcr p15, 0, r1, c10, c2, 0",
    "    mov r1, #0",
    "    mcr p15, 0, r1, c10, c2, 1",
    "    ldr r1, ={ttbcr}",
    "    mcr p15, 0, r1, c2, c0, 2",
    "    mov r1, #0",
    "    mcrr p15, 0, r0, r1, c2",
    "    mcrr p15, 1, r1, r1, c2",
    "    isb",
    "    mcr p15, 0, r1, c8, c7, 0",
    "    mcr p15, 0, r1, c7, c5, 0",
    "    mcr p15, 0, r1, c7, c5, 6",
    "    dsb",
    "    isb",
    "    mrc p15, 0, r1, c1, c0, 0",
    "    ldr r2, ={sctlr_clear}",
    "    bic r1, r1, r2",
    "    ldr r2, ={sctlr_set}",
    "    orr r1, r1, r2",
    "    mcr p15, 0, r1, c1, c0, 0",
    "    isb",
    // 4. To the link address (the identity keeps the fetches working
    //    until the jump lands), the boot stack, the vectors, and Rust.
    //    A zero frame pointer and link register end any walk.
    "    ldr pc, =_start_high",
    "_start_high:",
    "    ldr sp, ={stack} + {size}",
    //    The boot CPU is CPU 0 (TPIDRPRW, `arch::cpu()`).
    "    mov r0, #0",
    "    mcr p15, 0, r0, c13, c0, 4",
    "    ldr r0, =vector_table",
    "    mcr p15, 0, r0, c12, c0, 0",
    "    isb",
    "    mov r11, #0",
    "    mov lr, #0",
    "    mov r0, r10",
    "    bl {main}",
    "3:  wfi",
    "    b 3b",
    "    .ltorg",
    offset = const IMAGE_OFFSET,
    devices = sym BOOT_DEVICES,
    device_slot = const early::DEVICE_ROOT_SLOT,
    directory = sym BOOT_DIRECTORY,
    root = sym BOOT_ROOT,
    ram_start = const kernel64::armv7::RAM_START,
    ram_block = const early::RAM_BLOCK,
    block = const early::BLOCK,
    ram_blocks = const early::RAM_BLOCKS,
    table = const early::TABLE,
    identity_slot = const early::ROOT_SLOTS[0],
    window_slot = const early::ROOT_SLOTS[1],
    mair0 = const regs::MAIR0,
    ttbcr = const regs::TTBCR_BOOT,
    sctlr_clear = const regs::SCTLR_CLEAR,
    sctlr_set = const regs::SCTLR_SET,
    stack = sym BOOT_STACK,
    size = const STACK_SIZE,
    main = sym crate::boot_armv7::kernel_main,
);

// Another CPU, started by PSCI's CPU_ON (smp.rs, k175-armv7-2): in
// supervisor mode, MMU and caches off, at this physical address, with
// r0 the physical address of what the boot CPU prepared
// (kernel64::armv7::smp::Start). The MMU comes on as on the boot CPU,
// but with the split already: TTBR0 the boot tables (their identity
// holds this code), TTBR1 the kernel's own root. Then the link address,
// the CPU's own stack, its number in TPIDRPRW, its vectors, and
// `secondary_main(index)`.
global_asm!(
    ".section .text, \"ax\"",
    ".arm",
    ".balign 4",
    ".global secondary_start",
    "secondary_start:",
    "    cpsid aif",
    "    ldr r4, [r0, #{boot_root}]",
    "    ldr r5, [r0, #{kernel_root}]",
    "    ldr r6, [r0, #{stack_top}]",
    "    ldr r7, [r0, #{index}]",
    "    ldr r1, ={mair0}",
    "    mcr p15, 0, r1, c10, c2, 0",
    "    mov r1, #0",
    "    mcr p15, 0, r1, c10, c2, 1",
    "    ldr r1, ={ttbcr}",
    "    mcr p15, 0, r1, c2, c0, 2",
    "    mov r1, #0",
    "    mcrr p15, 0, r4, r1, c2",
    "    mcrr p15, 1, r5, r1, c2",
    "    isb",
    "    mcr p15, 0, r1, c8, c7, 0",
    "    mcr p15, 0, r1, c7, c5, 0",
    "    mcr p15, 0, r1, c7, c5, 6",
    "    dsb",
    "    isb",
    "    mrc p15, 0, r1, c1, c0, 0",
    "    ldr r2, ={sctlr_clear}",
    "    bic r1, r1, r2",
    "    ldr r2, ={sctlr_set}",
    "    orr r1, r1, r2",
    "    mcr p15, 0, r1, c1, c0, 0",
    "    isb",
    "    ldr pc, =secondary_high",
    "secondary_high:",
    "    mov sp, r6",
    "    mcr p15, 0, r7, c13, c0, 4",
    "    ldr r0, =vector_table",
    "    mcr p15, 0, r0, c12, c0, 0",
    "    isb",
    "    mov r11, #0",
    "    mov lr, #0",
    "    mov r0, r7",
    "    bl {main}",
    "1:  wfi",
    "    b 1b",
    "    .ltorg",
    boot_root = const kernel64::armv7::smp::BOOT_ROOT,
    kernel_root = const kernel64::armv7::smp::KERNEL_ROOT,
    stack_top = const kernel64::armv7::smp::STACK_TOP,
    index = const kernel64::armv7::smp::INDEX,
    mair0 = const regs::MAIR0,
    ttbcr = const regs::TTBCR_SPLIT,
    sctlr_clear = const regs::SCTLR_CLEAR,
    sctlr_set = const regs::SCTLR_SET,
    main = sym super::smp::secondary_main,
);
