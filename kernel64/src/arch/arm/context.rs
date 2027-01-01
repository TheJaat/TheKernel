//! Switching the CPU from one thread to another on ARMv7-A (K175,
//! k175-armv7-1), as on the other CPUs: a switch is a function call, so
//! only what a function must hand back is saved - r4 to r11 and lr
//! (r12 with them, to keep the stack 8-aligned), and sp in the record.
//!
//! The VFP registers (d0-d31 where the CPU has 32, else d0-d15, and
//! FPSCR) are a program's: the kernel is soft-float and never touches
//! them. They go in the switch's frame, below the core registers, as
//! the PC's FXSAVE block does (arch/x86/context.rs): saved unless
//! `arch::SKIP_SAVE` (the leaving thread is the kernel's), loaded unless
//! `arch::SKIP_LOAD`. The VFP is on for good (CPACR cp10/cp11, FPEXC.EN):
//! there is no lazy first-use trap.
//!
//! ```text
//!   high   r4-r12, lr        40 bytes (push)
//!          FPSCR, pad         8 bytes
//!          d16-d31          128 bytes (with 32 registers)
//!   low    d0-d15           128 bytes   <- the saved sp
//! ```
//!
//! A program's thread pointer is TPIDRURO (k166-1's contract: libc reads
//! it with `mrc p15, 0, r, c13, c0, 3`), which user mode cannot write:
//! loaded at each switch to a program's thread, never saved.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU32, Ordering};

/// The frame: 40 bytes of core registers, 8 of FPSCR and padding, 256 of
/// d registers.
const CORE: u32 = 40;
const VFP: u32 = 8 + 256;
pub const FRAME: u32 = CORE + VFP;
const _: () = assert!(FRAME % 8 == 0);

/// Whether the CPU has d16-d31 (MVFR0's register field says 32): read
/// by `enable_fpu`, then only by the switch.
#[no_mangle]
static VFP_D32: AtomicU32 = AtomicU32::new(0);

global_asm!(
    r#"
    .section .text
    .arm
    .fpu    vfpv3
    .global switch_context
switch_context:                     // (save: *mut u32 = r0, load: u32 = r1, skip: u32 = r2)
    push    {{r4-r12, lr}}
    sub     sp, sp, #{vfp}
    tst     r2, #{skip_save}
    bne     1f
    ldr     r3, =VFP_D32
    ldr     r3, [r3]
    vstmia  sp, {{d0-d15}}
    add     r12, sp, #128
    cmp     r3, #0
    vstmiane r12, {{d16-d31}}
    vmrs    r3, fpscr
    str     r3, [sp, #256]
1:  str     sp, [r0]
    mov     sp, r1
    tst     r2, #{skip_load}
    bne     2f
    ldr     r3, =VFP_D32
    ldr     r3, [r3]
    vldmia  sp, {{d0-d15}}
    add     r12, sp, #128
    cmp     r3, #0
    vldmiane r12, {{d16-d31}}
    ldr     r3, [sp, #256]
    vmsr    fpscr, r3
2:  add     sp, sp, #{vfp}
    pop     {{r4-r12, pc}}

    .global thread_trampoline
thread_trampoline:
    mov     r11, #0
    mov     lr, #0
    bl      {entry}
    udf     #0                      // thread_entry never returns

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, r4-r11 given known values, a
    // switch there and back.
    .global switch_round_trip
switch_round_trip:
    push    {{r4-r11, lr}}
    sub     sp, sp, #12             // [sp] this side's saved sp, [sp+4] the other's
    // The other context's frame at the top of its stack: its lr 3f, its
    // r4 where the two slots are, the rest zero.
    sub     r1, r0, #{frame}
    str     r1, [sp, #4]
    mov     r2, #0
    mov     r3, r1
4:  str     r2, [r3], #4
    cmp     r3, r0
    bne     4b
    add     r3, r1, #{vfp}
    str     sp, [r3]                // its r4: the slots
    adr     r2, 3f
    str     r2, [r3, #36]           // its lr
    .irp    n, 4,5,6,7,8,9,10,11
    movw    r\n, #0xA00 + \n
    .endr
    mov     r0, sp
    ldr     r1, [sp, #4]
    mov     r2, #{skip_both}
    bl      switch_context          // back when the other switches here
    mov     r0, #0
    .irp    n, 4,5,6,7,8,9,10,11
    movw    r1, #0xA00 + \n
    cmp     r\n, r1
    addne   r0, r0, #1
    .endr
    add     sp, sp, #12
    pop     {{r4-r11, pc}}
3:  // The other context: r4 = the slots.
    mov     r1, r4
    .irp    n, 4,5,6,7,8,9,10,11
    movw    r\n, #0xB00 + \n
    .endr
    add     r0, r1, #4              // its own slot
    ldr     r1, [r1]                // the first context's saved sp
    mov     r2, #{skip_both}
    bl      switch_context
    udf     #0                      // nothing ever switches back here
    .ltorg
"#,
    entry = sym crate::threads::thread_entry,
    vfp = const VFP,
    frame = const FRAME,
    skip_save = const crate::arch::SKIP_SAVE,
    skip_load = const crate::arch::SKIP_LOAD,
    skip_both = const crate::arch::SKIP_SAVE | crate::arch::SKIP_LOAD,
);

extern "C" {
    fn switch_context(save: *mut u32, load: u32, skip: u32);
    fn switch_round_trip(other_stack_top: u32) -> u32;
    static thread_trampoline: u8;
}

/// # Safety
/// Interrupts disabled; `other_stack_top` the 8-byte aligned end of a
/// mapped, writable stack that nothing else uses.
pub unsafe fn round_trip(other_stack_top: u64) -> u64 {
    // SAFETY: the caller's promises.
    u64::from(unsafe { switch_round_trip(other_stack_top as u32) })
}

/// # Safety
/// Interrupts disabled; `save` valid for writing a u64; `load` a stack
/// pointer saved by this function or made by `initial_stack`.
pub unsafe fn switch(save: *mut u64, load: u64, skip: u64) {
    // The record is a u64: its high half 0, the low half the switch's.
    // SAFETY: the caller's promises.
    unsafe {
        (save as *mut u32).add(1).write(0);
        switch_context(save as *mut u32, load as u32, skip as u32);
    }
}

/// A new thread's first frame: lr the trampoline, every other register
/// 0, the VFP block the reset state (all zero, FPSCR 0: round to
/// nearest, no traps).
///
/// # Safety
/// `top` must be the 8-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - u64::from(FRAME)) as *mut u32;
    // SAFETY: the top FRAME bytes of the stack the caller vouches for.
    unsafe {
        core::ptr::write_bytes(frame, 0, FRAME as usize / 4);
        frame.add((VFP + 36) as usize / 4).write(&raw const thread_trampoline as u32);
    }
    top - u64::from(FRAME)
}

/// Turns the VFP on for good: CPACR's cp10 and cp11 full access, then
/// FPEXC.EN; and notes whether the CPU has 32 d registers.
///
/// # Safety
/// Once per CPU, before any program runs.
pub unsafe fn enable_fpu() {
    // SAFETY: CPACR, then FPEXC (which needs the access CPACR gives).
    unsafe {
        let mut cpacr: u32;
        asm!("mrc p15, 0, {}, c1, c0, 2", out(reg) cpacr, options(nomem, nostack, preserves_flags));
        cpacr |= 0xF << 20;
        asm!("mcr p15, 0, {}, c1, c0, 2", "isb", in(reg) cpacr, options(nostack, preserves_flags));
        asm!(".fpu vfpv3", "vmsr fpexc, {}", "isb", in(reg) 1u32 << 30, options(nostack, preserves_flags));
        let mvfr0: u32;
        asm!(".fpu vfpv3", "vmrs {}, mvfr0", out(reg) mvfr0, options(nomem, nostack, preserves_flags));
        VFP_D32.store(u32::from(mvfr0 & 0xF == 2), Ordering::Relaxed);
        asm!(".fpu vfpv3", "vmsr fpscr, {}", in(reg) 0u32, options(nostack, preserves_flags));
    }
}

/// Whether the switch keeps d16-d31 (the CPU has them).
pub fn d32() -> bool {
    VFP_D32.load(Ordering::Relaxed) != 0
}

/// How the switch saves programs' vector state, for the boot's line.
pub fn saved_state() -> (&'static str, &'static str, u64) {
    let d32 = VFP_D32.load(Ordering::Relaxed) != 0;
    ("VSTM/VLDM", if d32 { "d0-d31, FPSCR" } else { "d0-d15, FPSCR" }, if d32 { 260 } else { 132 })
}

/// TPIDRURO is not writable from user mode: what the record has is what
/// the program has.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// TPIDRURO, for the next program thread (k166-1's thread pointer).
///
/// # Safety
/// None beyond the kernel's: the kernel never uses TPIDRURO.
pub unsafe fn load_thread_pointer(value: u64) {
    // SAFETY: writes TPIDRURO only.
    unsafe { asm!("mcr p15, 0, {}, c13, c0, 3", in(reg) value as u32, options(nomem, nostack, preserves_flags)) };
}

/// The FP registers are in the switch's frame, not in the record.
#[derive(Default)]
pub struct FpArea;

impl FpArea {
    /// A thread's (k254-fpu-1's call, from threads.rs, which gave
    /// x86_64 a block of its own per thread): nothing to make here.
    pub fn new(_uses: bool) -> FpArea {
        FpArea
    }
}

pub fn set_fpu(_on: bool) {}

pub fn fp_leave(_area: &mut FpArea) {}

pub fn fp_enter(_area: &FpArea) {}

/// No first-use trap: the VFP is always on.
pub fn fp_first_use() -> bool {
    false
}
