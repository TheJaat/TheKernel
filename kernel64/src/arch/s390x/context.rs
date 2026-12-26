//! Switching the CPU from one thread to another, as on the other CPUs
//! (arch/x86_64/context.rs explains the idea): a switch is a function
//! call, so only what a function must hand back unchanged is saved. In
//! the s390x ELF ABI that is r6 to r13 and the stack pointer r15 - and
//! r14, the return address: loading the new thread's is what makes the
//! final `br %r14` land in it.
//!
//!   room for nine registers (r6-r14) on the old stack; store them
//!   store r15 into the old thread's record
//!   load r15 from the new thread's record        <- on the new stack
//!   load its nine; br %r14                        <- to its r14
//!
//! The callee-saved FP registers (f8-f15) are not in the frame: the
//! kernel is built soft-float, so only a program's FP registers matter -
//! all sixteen and the FPC, kept in the thread's record at every switch
//! (`fp_leave`, `fp_enter`). Where the machine has the vector facility
//! (k172-6), v0-v31 instead: f0-f15 are v0-v15's left halves, so the
//! 32 vectors and the FPC are the whole state (kernel64::s390x::fp_area).
//! The thread pointer is access registers a0
//! (its high half) and a1 (its low half), which only programs use: kept
//! at the switch, as AArch64's TPIDR_EL0.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::s390x::fp_area;

/// The frame: nine registers, and a word to keep it a multiple of 16.
const FRAME: u64 = 10 * 8;

global_asm!(
    r#"
    .section .text
    .global switch_context
switch_context:                     // (save: *mut u64 = r2, load: u64 = r3)
    aghi    %r15, -{frame}
    stmg    %r6, %r14, 0(%r15)
    stg     %r15, 0(%r2)
    lgr     %r15, %r3
    lmg     %r6, %r14, 0(%r15)
    aghi    %r15, {frame}
    br      %r14

    .global thread_trampoline
thread_trampoline:
    aghi    %r15, -160
    xc      0(8,%r15), 0(%r15)
    lghi    %r11, 0
    brasl   %r14, {entry}
    .short  0                           // thread_entry never returns

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, r6-r13 given known values, a
    // switch there and back.
    .global switch_round_trip
switch_round_trip:
    stmg    %r6, %r15, 48(%r15)
    aghi    %r15, -(160 + 16)
    // The other context's frame, at the top of its stack: its r14 is
    // 3f, its r6 where the two slots are (this one's saved r15 at
    // 160(%r15), the other's at 168(%r15)).
    lgr     %r1, %r2
    aghi    %r1, -{frame}
    stg     %r1, 168(%r15)
    xc      0({frame},%r1), 0(%r1)
    larl    %r0, 3f
    stg     %r0, 64(%r1)
    la      %r0, 160(%r15)
    stg     %r0, 0(%r1)
    .irp    n, 6,7,8,9,10,11,12,13
    lghi    %r\n, 0xA00 + \n
    .endr
    la      %r2, 160(%r15)
    lg      %r3, 168(%r15)
    brasl   %r14, switch_context        // back when the other switches here
    lghi    %r2, 0
    .irp    n, 6,7,8,9,10,11,12,13
    lghi    %r1, 0xA00 + \n
    xgr     %r1, %r\n
    lcgr    %r0, %r1
    ogr     %r0, %r1
    srlg    %r0, %r0, 63
    agr     %r2, %r0
    .endr
    aghi    %r15, 160 + 16
    lmg     %r6, %r15, 48(%r15)
    br      %r14
3:  // The other context: r6 = the address of the first slot.
    lgr     %r1, %r6
    .irp    n, 6,7,8,9,10,11,12,13
    lghi    %r\n, 0xB00 + \n
    .endr
    la      %r2, 8(%r1)                 // its own slot
    lg      %r3, 0(%r1)                 // the first context's saved r15
    brasl   %r14, switch_context
    .short  0                           // nothing ever switches back here

    // The only FP and vector instructions in the kernel: a program's
    // registers. The area's layout is fp_area's: f_n at 16 * n (v_n's
    // left half), v16-v31 from 256, the FPC at 512.
    .global fp_save
fp_save:                            // (area: *mut [u64; 65] = r2)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    std     %f\n, \n * 16(%r2)
    .endr
    stfpc   {fpc}(%r2)
    br      %r14

    .global fp_restore
fp_restore:                         // (area: *const [u64; 65] = r2)
    lfpc    {fpc}(%r2)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    ld      %f\n, \n * 16(%r2)
    .endr
    br      %r14

    // The vector facility's (z13): the kernel's target has none, so its
    // instructions are asked for by name here only.
    .machine push
    .machine z13
    .global vector_save
vector_save:                        // (area: *mut [u64; 65] = r2)
    vstm    %v0, %v15, 0(%r2)
    vstm    %v16, %v31, {high}(%r2)
    stfpc   {fpc}(%r2)
    br      %r14

    .global vector_restore
vector_restore:                     // (area: *const [u64; 65] = r2)
    lfpc    {fpc}(%r2)
    vlm     %v0, %v15, 0(%r2)
    vlm     %v16, %v31, {high}(%r2)
    br      %r14
    .machine pop
"#,
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
    fpc = const fp_area::FPC,
    high = const fp_area::HIGH_VECTORS,
);

extern "C" {
    fn switch_context(save: *mut u64, load: u64);
    fn switch_round_trip(other_stack_top: u64) -> u64;
    static thread_trampoline: u8;
    fn fp_save(area: *mut [u64; FP_WORDS]);
    fn fp_restore(area: *const [u64; FP_WORDS]);
    fn vector_save(area: *mut [u64; FP_WORDS]);
    fn vector_restore(area: *const [u64; FP_WORDS]);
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
/// saved by this function or made by `initial_stack`. `_skip`: nothing
/// to skip, as on LoongArch - the switch saves no FP state.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    // SAFETY: the caller's promises.
    unsafe { switch_context(save, load) };
}

/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - FRAME) as *mut u64;
    // SAFETY: the top FRAME bytes of the stack the caller vouches for.
    unsafe {
        core::ptr::write_bytes(frame, 0, FRAME as usize / 8);
        frame.add(8).write(&raw const thread_trampoline as u64); // r14
    }
    top - FRAME
}

/// The running thread's pointer: a0 (high 32 bits) and a1 (low).
pub fn save_thread_pointer() -> Option<u64> {
    let (high, low): (u64, u64);
    // SAFETY: reading registers that hold only the program's value.
    unsafe { asm!("ear {high}, %a0", "ear {low}, %a1", high = out(reg) high, low = out(reg) low, options(nomem, nostack, preserves_flags)) };
    Some((high & 0xFFFF_FFFF) << 32 | (low & 0xFFFF_FFFF))
}

/// Loads a thread's pointer into a0 and a1, for when it runs.
///
/// # Safety
/// Only a program may rely on a0 and a1: nothing of the kernel's does
/// (it has no thread-locals).
pub unsafe fn load_thread_pointer(value: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!("sar %a0, {high}", "sar %a1, {low}", high = in(reg) value >> 32, low = in(reg) value, options(nomem, nostack, preserves_flags)) };
}

// ---- the floating-point and vector registers ----------------------------

/// v0-v31 (or f0-f15 in their left halves), then the FPC: fp_area.
const FP_WORDS: usize = fp_area::WORDS;

/// Whether the vectors are on (control register 0's bit, on every CPU:
/// the others copy the boot CPU's register as they start, smp.rs), and
/// so kept at every switch.
static VECTORS: AtomicBool = AtomicBool::new(false);

/// Turns the vector registers on, where the machine has the facility:
/// once, on the boot CPU, before the other CPUs start (they take its
/// control register 0) and before any program runs.
pub fn vectors_init(facility: bool) {
    if facility {
        super::control_set(0, kernel64::s390x::cr0::VECTOR);
        VECTORS.store(true, Ordering::Relaxed);
    }
}

/// Whether programs may use v0-v31 (AT_HWCAP's VXRS, hwcap.rs).
pub fn vectors_on() -> bool {
    VECTORS.load(Ordering::Relaxed)
}

/// A thread's FP (and vector) registers while it is not running, in its
/// record (threads.rs).
#[repr(C)]
pub struct FpArea {
    registers: [u64; FP_WORDS],
}

impl Default for FpArea {
    fn default() -> FpArea {
        FpArea { registers: [0; FP_WORDS] }
    }
}

/// The leaving thread's registers into its record. Always, not at a
/// first use: the FPU cannot be turned off on s390x without the AFP
/// bit's cost to every program's first use, and the vectors' bit could,
/// but a switch would then load control register 0 twice (off for the
/// next thread, on at its first vector instruction), which costs more
/// than the 32 stores here (k172-6's journal: measured at boot,
/// `measure`).
pub fn fp_leave(area: &mut FpArea) {
    // SAFETY: the area is the leaving thread's, which this CPU still
    // owns; AFP is on (entry.rs), so f0-f15 all exist, and the vectors
    // are used only where they were turned on (`vectors_init`).
    unsafe {
        if VECTORS.load(Ordering::Relaxed) {
            vector_save(&raw mut area.registers)
        } else {
            fp_save(&raw mut area.registers)
        }
    };
}

/// The arriving thread's registers back: its own, or zeros for a thread
/// that never ran, so it cannot read what the last thread left.
pub fn fp_enter(area: &FpArea) {
    // SAFETY: the area is the arriving thread's, which this CPU now owns
    // (threads.rs, rule 1); a zero FPC is a valid one.
    unsafe {
        if VECTORS.load(Ordering::Relaxed) {
            vector_restore(&raw const area.registers)
        } else {
            fp_restore(&raw const area.registers)
        }
    };
}

/// Never asked: the FP registers are always on (no "disabled" trap).
pub fn fp_first_use() -> bool {
    false
}

/// What a switch's save and load cost, in TOD clock units for `rounds`
/// of each (k172-6, to choose between keeping the vectors always and at
/// a first use): f0-f15 and the FPC; v0-v31 and the FPC; and control
/// register 0 stored and loaded twice, which a first-use scheme pays at
/// each switch to a thread that has used them (off, then on again).
/// Interrupts masked; the calling thread's registers are put back.
pub fn measure(rounds: u32) -> [u64; 3] {
    let mut mine = FpArea::default();
    let mut scratch = FpArea::default();
    fp_leave(&mut mine);
    let clock = super::clock;
    let time = |step: &mut dyn FnMut()| {
        let start = clock();
        for _ in 0..rounds {
            step();
        }
        clock() - start
    };
    // SAFETY: the areas are this function's own; the registers end as
    // they were (`fp_enter` of `mine` below).
    let fp = time(&mut || unsafe {
        fp_save(&raw mut scratch.registers);
        fp_restore(&raw const scratch.registers);
    });
    let vector = if vectors_on() {
        // SAFETY: as above; the vectors are on.
        time(&mut || unsafe {
            vector_save(&raw mut scratch.registers);
            vector_restore(&raw const scratch.registers);
        })
    } else {
        0
    };
    let control = time(&mut || {
        let value = super::control0();
        super::control0_put(value);
        super::control0_put(value);
    });
    fp_enter(&mine);
    [fp, vector, control]
}
