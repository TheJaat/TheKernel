//! Switching the CPU from one thread to another, as on the other CPUs
//! (arch/x86_64/context.rs explains the idea): a switch is a function
//! call, so only what a function must hand back unchanged is saved. On
//! RISC-V that is s0 to s11 and the stack pointer - and ra, the return
//! address, which is a register here as on AArch64: loading the new
//! thread's is what makes the final `ret` land in it.
//!
//!   room for thirteen registers (ra, s0-s11) on the old stack; store
//!   store sp into the old thread's record
//!   load sp from the new thread's record          <- on the new stack
//!   load its thirteen; ret                         <- to its ra
//!
//! The floating-point registers (f0-f31, fcsr) are not in the switch
//! frame: the kernel never uses them (it is built riscv64imac), and a
//! thread that does keeps them in its record (`FpArea`), saved only
//! when the hart says they changed (sstatus.FS). Which state calls for
//! what is `kernel64::riscv64::fp`, tested on the host; this file moves
//! the registers.

use core::arch::{asm, global_asm};

use kernel64::riscv64::fp::{self, fs, Kept};

use super::traps::{lx, sx, Reg};

/// A register's bytes: 8, or RV32's 4 (K175).
const RB: u64 = core::mem::size_of::<Reg>() as u64;

/// The frame: thirteen registers, and room to keep it 16-aligned (one
/// word on RV64; three on RV32).
const FRAME: u64 = (13 * RB).next_multiple_of(16);

global_asm!(
    concat!(
        r#"
    .section .text
    .global switch_context
switch_context:                     // (save: *mut u64 = a0, load: usize = a1)
    addi    sp, sp, -{frame}
    "#, sx!(), r#"      ra, 0(sp)
    "#, sx!(), r#"      s0, 1 * {rb}(sp)
    "#, sx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, sx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    "#, sx!(), r#"      sp, 0(a0)
    mv      sp, a1
    "#, lx!(), r#"      ra, 0(sp)
    "#, lx!(), r#"      s0, 1 * {rb}(sp)
    "#, lx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, lx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    addi    sp, sp, {frame}
    ret

    .global thread_trampoline
thread_trampoline:
    li      s0, 0
    li      ra, 0
    call    {entry}
    ebreak                          // thread_entry never returns

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, the twelve s registers given
    // known values, a switch there and back. Two slots after the
    // thirteen registers: this one's saved sp (13 * rb), and the
    // other's (14 * rb).
    .global switch_round_trip
switch_round_trip:
    addi    sp, sp, -128
    "#, sx!(), r#"      ra, 0(sp)
    "#, sx!(), r#"      s0, 1 * {rb}(sp)
    "#, sx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, sx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    // The other context's frame, at the top of its stack: its ra is 3f,
    // its s1 where to find the two slots.
    addi    t0, a0, -{frame}
    "#, sx!(), r#"      t0, 14 * {rb}(sp)
    lla     t1, 3f
    "#, sx!(), r#"      t1, 0(t0)
    addi    t1, sp, 13 * {rb}
    "#, sx!(), r#"      t1, 2 * {rb}(t0)
    .irp    n, 0,2,3,4,5,6,7,8,9,10,11
    "#, sx!(), r#"      zero, (\n + 1) * {rb}(t0)
    .endr
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      s\n, 0xA00 + \n
    .endr
    addi    a0, sp, 13 * {rb}
    "#, lx!(), r#"      a1, 14 * {rb}(sp)
    call    switch_context          // back when the other switches here
    li      a0, 0
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      t0, 0xA00 + \n
    beq     s\n, t0, 4f
    addi    a0, a0, 1
4:
    .endr
    "#, lx!(), r#"      ra, 0(sp)
    "#, lx!(), r#"      s0, 1 * {rb}(sp)
    "#, lx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, lx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    addi    sp, sp, 128
    ret
3:  // The other context: s1 = the address of the first slot.
    mv      t1, s1
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      s\n, 0xB00 + \n
    .endr
    addi    a0, t1, {rb}            // its own slot
    "#, lx!(), r#"      a1, 0(t1)               // the first context's saved sp
    call    switch_context
    ebreak                          // nothing ever switches back here
"#
    ),
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
    rb = const RB,
);

extern "C" {
    // `save` a u64 in the thread's record: RV32 writes its low half
    // (the high one stays 0, from the record's start).
    fn switch_context(save: *mut u64, load: Reg);
    fn switch_round_trip(other_stack_top: Reg) -> Reg;
    static thread_trampoline: u8;
}

/// # Safety
/// Interrupts disabled; `other_stack_top` the 16-byte aligned end of a
/// mapped, writable stack that nothing else uses.
pub unsafe fn round_trip(other_stack_top: u64) -> u64 {
    // SAFETY: the caller's promises.
    unsafe { switch_round_trip(other_stack_top as Reg) as u64 }
}

/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`. `_skip`: which
/// vector states the PC and AArch64 may leave unsaved or unloaded for
/// a kernel thread (K254, sched-16); here the switch saves no FP state
/// at all (traps keep it), so there is nothing to skip.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    // SAFETY: the caller's promises.
    unsafe { switch_context(save, load as Reg) };
}

/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - FRAME) as *mut Reg;
    // SAFETY: the top FRAME bytes of the stack the caller vouches for.
    unsafe {
        core::ptr::write_bytes(frame, 0, (FRAME / RB) as usize);
        frame.write(&raw const thread_trampoline as Reg); // ra
    }
    top - FRAME
}

/// A program's thread pointer is its `tp`, an ordinary register: it is
/// saved and restored with the others in the program's trap frame, so
/// a switch has nothing to keep. (The kernel's own `tp` is the CPU's
/// number, mod.rs, `cpu`.)
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// Nothing at a switch: the next thread's `tp` is in its trap frame
/// already, and writing it there from the thread's record would undo
/// any change the program made itself. A program's THREAD_POINTER call
/// writes its frame instead (traps.rs), and a new thread's first frame
/// has its record's value (`syscall::enter_user`).
///
/// # Safety
/// None needed: it does nothing.
pub unsafe fn load_thread_pointer(_value: u64) {}

// ---- the floating-point registers ----------------------------------------

/// A thread's FP registers while it is not running: f0-f31 and fcsr,
/// and whether they are kept at all (`Kept`). In the thread's record
/// (threads.rs); zero for a new thread, and never read until written.
#[repr(C)]
pub struct FpArea {
    registers: [u64; 33],
    kept: Kept,
}

impl Default for FpArea {
    fn default() -> FpArea {
        FpArea { registers: [0; 33], kept: Kept::Nothing }
    }
}

impl FpArea {
    /// A thread's (threads.rs): the same for every thread here - what it
    /// keeps follows sstatus.FS, not the kind of thread.
    pub fn new(_uses: bool) -> FpArea {
        FpArea::default()
    }
}

/// fcsr's word in the area, and zeroing an FP register: RV64's `sd`,
/// `ld` and `fmv.d.x`; RV32 (K175) has no `fmv.d.x` (a GPR is half a
/// double), so `fcvt.d.w` of zero - the same +0.0 - and fcsr's low
/// word.
#[cfg(target_arch = "riscv64")]
macro_rules! fp_words {
    (store) => { "sd" };
    (load) => { "ld" };
    (zero) => { r"fmv.d.x f\n, zero" };
}
#[cfg(target_arch = "riscv32")]
macro_rules! fp_words {
    (store) => { "sw" };
    (load) => { "lw" };
    (zero) => { r"fcvt.d.w f\n, zero" };
}

global_asm!(concat!(
    r#"
    .section .text
    // The only FP instructions in the kernel: allowed here alone. Each
    // runs with FS not Off (the callers see to it), or it would trap.
    .option push
    .option arch, +d
    .global fp_save
fp_save:                            // (area: *mut [u64; 33] = a0)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fsd     f\n, \n * 8(a0)
    .endr
    frcsr   t0
    "#, fp_words!(store), r#"      t0, 256(a0)
    ret

    .global fp_restore
fp_restore:                         // (area: *const [u64; 33] = a0)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fld     f\n, \n * 8(a0)
    .endr
    "#, fp_words!(load), r#"      t0, 256(a0)
    fscsr   t0
    ret

    .global fp_zero
fp_zero:
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, fp_words!(zero), r#"
    .endr
    fscsr   zero
    ret
    .option pop
"#
));

extern "C" {
    fn fp_save(area: *mut [u64; 33]);
    fn fp_restore(area: *const [u64; 33]);
    fn fp_zero();
}

/// This hart's FS now.
fn current_fs() -> u64 {
    let sstatus: usize;
    // SAFETY: reading a register changes nothing.
    unsafe { asm!("csrr {}, sstatus", out(reg) sstatus, options(nomem, nostack, preserves_flags)) };
    fs::of(sstatus as u64)
}

/// Sets this hart's FS. Off makes every FP instruction trap; the kernel
/// itself has none outside this file.
pub fn set_fs(value: u64) {
    // SAFETY: only FS changes, which the kernel's code does not depend
    // on (it has no FP instructions but the ones above).
    unsafe {
        asm!(
            "csrc sstatus, {mask}",
            "csrs sstatus, {value}",
            mask = in(reg) fs::MASK as usize,
            value = in(reg) ((value << fs::SHIFT) & fs::MASK) as usize,
            options(nomem, nostack),
        )
    };
}

/// The leaving thread's FP registers into its record, if they changed
/// (Dirty); its record says what it keeps. Called by the switch.
pub fn fp_leave(area: &mut FpArea) {
    let (save, kept) = fp::leave(current_fs(), area.kept);
    if save {
        // SAFETY: FS is Dirty, so the FP instructions run; the area is
        // the leaving thread's, which this hart still owns.
        unsafe { fp_save(&raw mut area.registers) };
    }
    area.kept = kept;
}

/// The arriving thread's FP registers back, if it kept any (FS Clean);
/// otherwise FS Off, so that it cannot read what the last thread left.
pub fn fp_enter(area: &FpArea) {
    let (restore, fs_after) = fp::arrive(area.kept);
    if restore {
        // FS must not be Off for the loads.
        set_fs(fs::DIRTY);
        // SAFETY: FS is on; the area is the arriving thread's, which
        // this hart now owns (threads.rs, rule 1).
        unsafe { fp_restore(&raw const area.registers) };
    }
    set_fs(fs_after);
}

/// A program's illegal instruction: if FS is Off, its first use of the
/// FP registers - all zeroed, fcsr too, FS Initial, and true: run the
/// instruction again. False: really illegal.
pub fn fp_first_use() -> bool {
    if !fp::first_use(current_fs()) {
        return false;
    }
    set_fs(fs::DIRTY);
    // SAFETY: FS is on; the registers zeroed are this hart's, which
    // nothing else uses while this thread runs.
    unsafe { fp_zero() };
    set_fs(fs::INITIAL);
    true
}
