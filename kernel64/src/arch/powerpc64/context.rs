//! Switching the CPU from one thread to another, as on the other CPUs
//! (arch/x86_64/context.rs explains the idea): a switch is a function
//! call, so only what a function must hand back unchanged is saved. In
//! ELFv2 that is r14 to r31, r2 (the TOC: the same in all of the
//! kernel, kept anyway), CR's fields 2 to 4 (all of CR, here) and the
//! stack pointer r1 - and the link register: loading the new thread's
//! is what makes the final `blr` land in it.
//!
//!   room for 21 words on the old stack; store LR, CR, r2, r14-r31
//!   store r1 into the old thread's record
//!   load r1 from the new thread's record          <- on the new stack
//!   load its 21 words; blr                         <- to its LR
//!
//! r13 is not saved: in the kernel it is the CPU's area (traps.rs), the
//! same for every thread on the CPU; a program's is in its interrupt
//! frame.
//!
//! # A program's FP, VMX and VSX registers
//!
//! The kernel runs with the three units off (MSR[FP], [VEC], [VSX]: an
//! interrupt clears them), so its own code never touches a program's
//! registers. A program starts with them off too; its first use of any
//! (vector 0x800, 0xF20 or 0xF40) makes all 64 VSX registers - the 32
//! FP registers are their first halves, the 32 vector registers the
//! other 32 - and FPSCR and VSCR zero and the CPU's, the thread's
//! "live" (`Area::units_live`), and its MSR gets the three bits from
//! then on (traps.rs, `units_for_return`). A switch away from a live
//! thread saves them in its record, a switch to one that kept some
//! loads them: LoongArch's rule (kernel64::loongarch64::fp), as MIPS's.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::loongarch64::fp::{self, Kept};
use kernel64::ppc64::msr;

/// The frame: LR, CR, r2, r14-r31, and a word to keep it 16-aligned.
const FRAME: u64 = 22 * 8;

global_asm!(
    r#"
    .section .text
    .global switch_context
switch_context:                     // (save: *mut u64 = r3, load: u64 = r4)
    addi    1, 1, -{frame}
    mflr    0
    std     0, 0(1)
    mfcr    0
    std     0, 8(1)
    std     2, 16(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, (\n - 11) * 8(1)
    .endr
    std     1, 0(3)
    mr      1, 4
    ld      0, 0(1)
    mtlr    0
    ld      0, 8(1)
    mtcr    0
    ld      2, 16(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      \n, (\n - 11) * 8(1)
    .endr
    addi    1, 1, {frame}
    blr

    // A new thread's first instructions: a frame of its own with a zero
    // back chain, the kernel's TOC, no frame pointer; then thread_entry,
    // which never returns.
    .global thread_trampoline
thread_trampoline:
    li      0, 0
    stdu    0, -32(1)
    li      31, 0
    bl      {entry}
    nop
    trap

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, r14-r31 given known values, a
    // switch there and back.
    .global switch_round_trip
switch_round_trip:
    mflr    0
    std     0, 16(1)
    stdu    1, -(32 + 18 * 8 + 16)(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, 32 + (\n - 14) * 8(1)
    .endr
    // The other context's frame, at the top of its stack: its LR is 3f,
    // its r14 where the two slots are (this one's saved r1 at
    // 32 + 144(r1), the other's at 32 + 152(r1)).
    addi    5, 3, -{frame}
    std     5, 32 + 152(1)
    li      6, 0
    li      7, {frame_words}
    mtctr   7
    mr      7, 5
1:  std     6, 0(7)
    addi    7, 7, 8
    bdnz    1b
    bcl     20, 31, 2f
2:  mflr    6
    addi    6, 6, 3f - 2b
    std     6, 0(5)
    std     2, 16(5)
    addi    6, 1, 32 + 144
    std     6, (14 - 11) * 8(5)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      \n, 0xA00 + \n
    .endr
    addi    3, 1, 32 + 144
    ld      4, 32 + 152(1)
    bl      switch_context          // back when the other switches here
    li      3, 0
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    xori    4, \n, 0xA00 + \n
    addic   5, 4, -1                // carry set iff r4 != 0
    addze   3, 3
    .endr
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      \n, 32 + (\n - 14) * 8(1)
    .endr
    addi    1, 1, 32 + 18 * 8 + 16
    ld      0, 16(1)
    mtlr    0
    blr
3:  // The other context: r14 = the address of the first slot.
    mr      9, 14
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      \n, 0xB00 + \n
    .endr
    addi    3, 9, 8                 // its own slot
    ld      4, 0(9)                 // the first context's saved r1
    bl      switch_context
    trap                            // nothing ever switches back here

    // ---- a program's FP, VMX and VSX registers ------------------------

    .machine power9
    // The only FP and vector instructions in the kernel, each run with
    // the units on (the callers see to it).
    .global units_save
units_save:                         // (area: *mut [u64; 132] = r3)
    li      4, 0
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63
    stxvd2x \n, 3, 4
    addi    4, 4, 16
    .endr
    mffs    0
    stfd    0, 1024(3)
    mfvscr  0
    li      4, 1040
    stvx    0, 3, 4
    blr

    .global units_restore
units_restore:                      // (area: *const [u64; 132] = r3)
    lfd     0, 1024(3)
    mtfsf   0xff, 0, 1, 0
    li      4, 1040
    lvx     0, 3, 4
    mtvscr  0
    li      4, 0
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63
    lxvd2x  \n, 3, 4
    addi    4, 4, 16
    .endr
    blr

    .global units_zero
units_zero:
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63
    xxlxor  \n, \n, \n
    .endr
    mtfsf   0xff, 0, 1, 0
    mtvscr  0
    blr
"#,
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
    frame_words = const FRAME / 8,
);

extern "C" {
    fn switch_context(save: *mut u64, load: u64);
    fn switch_round_trip(other_stack_top: u64) -> u64;
    static thread_trampoline: u8;
    fn units_save(area: *mut [u64; UNIT_WORDS]);
    fn units_restore(area: *const [u64; UNIT_WORDS]);
    fn units_zero();
}

/// # Safety
/// Interrupts disabled; `other_stack_top` the 16-byte aligned end of a
/// mapped, writable stack that nothing else uses.
pub unsafe fn round_trip(other_stack_top: u64) -> u64 {
    // SAFETY: the caller's promises.
    unsafe { switch_round_trip(other_stack_top) }
}

/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`. `_skip`: as on
/// MIPS, the switch saves no FP state itself, so nothing to skip.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    // SAFETY: the caller's promises.
    unsafe { switch_context(save, load) };
}

/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - FRAME) as *mut u64;
    let toc: u64;
    // SAFETY: reads r2, the kernel's TOC.
    unsafe { asm!("mr {}, 2", out(reg) toc, options(nomem, nostack, preserves_flags)) };
    // SAFETY: the top FRAME bytes of the stack the caller vouches for.
    unsafe {
        core::ptr::write_bytes(frame, 0, FRAME as usize / 8);
        frame.write(&raw const thread_trampoline as u64); // LR
        frame.add(2).write(toc); // r2
    }
    top - FRAME
}

/// The thread pointer is a program's r13, in its interrupt frame:
/// nothing to save or load at a switch (traps.rs sets it for
/// THREAD_POINTER, `enter_user` for a new thread).
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// # Safety
/// None needed: it does nothing.
pub unsafe fn load_thread_pointer(_value: u64) {}

// ---- the FP, VMX and VSX registers ---------------------------------------

/// Words kept: 64 VSX registers of 16 bytes, FPSCR, a word of padding,
/// VSCR's 16 bytes (only its last word is VSCR).
const UNIT_WORDS: usize = 64 * 2 + 4;
const _: () = assert!(UNIT_WORDS * 8 == 1040 + 16);

/// A thread's FP, VMX and VSX registers while it is not running, and
/// whether they are kept at all. In the thread's record (threads.rs);
/// never read until written.
#[repr(C, align(16))]
pub struct FpArea {
    registers: [u64; UNIT_WORDS],
    kept: Kept,
}

impl Default for FpArea {
    fn default() -> FpArea {
        FpArea { registers: [0; UNIT_WORDS], kept: Kept::Nothing }
    }
}

fn live() -> bool {
    super::traps::area().units_live.load(Ordering::Relaxed) != 0
}

fn set_live(on: bool) {
    super::traps::area().units_live.store(u64::from(on), Ordering::Relaxed);
}

/// Runs `f` with the three units on in the kernel's MSR, and off again
/// after. Interrupts off meanwhile: an interrupt would turn them off.
fn with_units(f: impl FnOnce()) {
    let were_enabled = super::disable_interrupts();
    let now: u64;
    // SAFETY: only the units' bits change, and back.
    unsafe {
        asm!("mfmsr {}", out(reg) now, options(nomem, nostack, preserves_flags));
        asm!("mtmsrd {}", "isync", in(reg) now | msr::UNITS, options(nostack, preserves_flags));
    }
    f();
    // SAFETY: as above.
    unsafe { asm!("mtmsrd {}", "isync", in(reg) now & !msr::UNITS, options(nostack, preserves_flags)) };
    super::restore_interrupts(were_enabled);
}

/// The leaving thread's registers into its record if they are the
/// CPU's. Called by the switch.
pub fn fp_leave(area: &mut FpArea) {
    let (save, kept) = fp::leave(live(), area.kept);
    if save {
        // SAFETY: the units are on inside; the area is the leaving
        // thread's, which this CPU still owns, and 16-aligned.
        with_units(|| unsafe { units_save(&raw mut area.registers) });
    }
    area.kept = kept;
    set_live(false);
}

/// The arriving thread's registers back, if it kept any: then they are
/// the CPU's again (live). Otherwise not, so that its first use clears
/// what the last thread left.
pub fn fp_enter(area: &FpArea) {
    let (restore, on) = fp::arrive(area.kept);
    if restore {
        // SAFETY: the units are on inside; the area is the arriving
        // thread's, which this CPU now owns (threads.rs, rule 1).
        with_units(|| unsafe { units_restore(&raw const area.registers) });
    }
    set_live(on);
}

/// First uses taken (`fp_first_use`), for the boot to say.
static FIRST_USES: AtomicU64 = AtomicU64::new(0);

pub fn first_uses() -> u64 {
    FIRST_USES.load(Ordering::Relaxed)
}

/// A program's "unit unavailable": if its registers are not the CPU's,
/// its first use - all zeroed and made live, and true: run the
/// instruction again. False: not a use the kernel can answer.
pub fn fp_first_use() -> bool {
    if !fp::first_use(live()) {
        return false;
    }
    // SAFETY: the units are on inside; the registers zeroed are this
    // CPU's, which nothing else uses while this thread runs.
    with_units(|| unsafe { units_zero() });
    set_live(true);
    FIRST_USES.fetch_add(1, Ordering::Relaxed);
    true
}

/// A program's MSR on its way back: the three units on exactly when its
/// registers are the CPU's.
pub fn units_for_return(srr1: u64) -> u64 {
    if live() { srr1 | msr::UNITS } else { srr1 & !msr::UNITS }
}

/// A program starts with its registers not the CPU's (`enter_user`).
pub fn forget_units() {
    set_live(false);
}
