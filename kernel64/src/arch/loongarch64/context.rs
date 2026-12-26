//! Switching the CPU from one thread to another, as on the other CPUs
//! (arch/x86_64/context.rs explains the idea): a switch is a function
//! call, so only what a function must hand back unchanged is saved. On
//! LoongArch that is s0 to s8, fp and the stack pointer - and ra, the
//! return address: loading the new thread's is what makes the final
//! `jr $ra` land in it.
//!
//!   room for eleven registers (ra, fp, s0-s8) on the old stack; store
//!   store sp into the old thread's record
//!   load sp from the new thread's record          <- on the new stack
//!   load its eleven; jr ra                         <- to its ra
//!
//! r21 is not saved: the LoongArch ABI reserves it, and nothing the
//! kernel is built with uses it. The floating-point registers are not in
//! the frame: the kernel is built soft-float, so only a program's are
//! kept - in the thread's record, by `fp_leave` and `fp_enter`, as
//! kernel64::loongarch64::fp decides (K170).

use core::arch::{asm, global_asm};

use kernel64::loongarch64::csr;
use kernel64::loongarch64::fp::{self, euen, Kept};

/// The frame: eleven registers, and a word to keep it 16-aligned.
const FRAME: u64 = 12 * 8;

global_asm!(
    r#"
    .section .text
    .global switch_context
switch_context:                     // (save: *mut u64 = a0, load: u64 = a1)
    addi.d      $sp, $sp, -{frame}
    st.d        $ra, $sp, 0
    st.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    st.d        $s\n, $sp, (\n + 2) * 8
    .endr
    st.d        $sp, $a0, 0
    move        $sp, $a1
    ld.d        $ra, $sp, 0
    ld.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    ld.d        $s\n, $sp, (\n + 2) * 8
    .endr
    addi.d      $sp, $sp, {frame}
    jr          $ra

    .global thread_trampoline
thread_trampoline:
    move        $fp, $zero
    move        $ra, $zero
    bl          {entry}
    break       0                       // thread_entry never returns

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, the ten s and fp registers given
    // known values, a switch there and back.
    .global switch_round_trip
switch_round_trip:
    addi.d      $sp, $sp, -128
    st.d        $ra, $sp, 0
    st.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    st.d        $s\n, $sp, (\n + 2) * 8
    .endr
    // The other context's frame, at the top of its stack: its ra is 3f,
    // its s1 where to find the two slots (this one's saved sp, at
    // 104($sp), and the other's, at 112($sp)).
    addi.d      $t0, $a0, -{frame}
    st.d        $t0, $sp, 112
    la.pcrel    $t1, 3f
    st.d        $t1, $t0, 0
    addi.d      $t1, $sp, 104
    st.d        $t1, $t0, 24            // its s1
    st.d        $zero, $t0, 8
    st.d        $zero, $t0, 16
    .irp        n, 2,3,4,5,6,7,8
    st.d        $zero, $t0, (\n + 2) * 8
    .endr
    li.d        $fp, 0xA00
    .irp        n, 0,1,2,3,4,5,6,7,8
    li.d        $s\n, 0xA01 + \n
    .endr
    addi.d      $a0, $sp, 104
    ld.d        $a1, $sp, 112
    bl          switch_context          // back when the other switches here
    move        $a0, $zero
    li.d        $t0, 0xA00
    beq         $fp, $t0, 5f
    addi.d      $a0, $a0, 1
5:
    .irp        n, 0,1,2,3,4,5,6,7,8
    li.d        $t0, 0xA01 + \n
    beq         $s\n, $t0, 4f
    addi.d      $a0, $a0, 1
4:
    .endr
    ld.d        $ra, $sp, 0
    ld.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    ld.d        $s\n, $sp, (\n + 2) * 8
    .endr
    addi.d      $sp, $sp, 128
    jr          $ra
3:  // The other context: s1 = the address of the first slot.
    move        $t1, $s1
    li.d        $fp, 0xB00
    .irp        n, 0,1,2,3,4,5,6,7,8
    li.d        $s\n, 0xB01 + \n
    .endr
    addi.d      $a0, $t1, 8             // its own slot
    ld.d        $a1, $t1, 0             // the first context's saved sp
    bl          switch_context
    break       0                       // nothing ever switches back here
"#,
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
);

extern "C" {
    fn switch_context(save: *mut u64, load: u64);
    fn switch_round_trip(other_stack_top: u64) -> u64;
    static thread_trampoline: u8;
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
/// saved by this function or made by `initial_stack`. `_skip`: which
/// vector states the PC and AArch64 may leave unsaved or unloaded for
/// a kernel thread (K254, sched-16); here the switch saves no FP state
/// at all (traps keep it), so there is nothing to skip.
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
        frame.write(&raw const thread_trampoline as u64); // ra
    }
    top - FRAME
}

/// A program's thread pointer is its `tp`, an ordinary register, as on
/// RISC-V: kept in its trap frame, so a switch has nothing to keep.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// Nothing at a switch, as on RISC-V (context.rs there).
///
/// # Safety
/// None needed: it does nothing.
pub unsafe fn load_thread_pointer(_value: u64) {}

// ---- the floating-point registers ----------------------------------------

/// A thread's FP registers while it is not running: f0-f31, the
/// condition flags (one word) and fcsr0 (`fp::WORDS`), and whether they
/// are kept at all. In the thread's record (threads.rs); never read
/// until written.
#[repr(C)]
pub struct FpArea {
    registers: [u64; fp::WORDS],
    kept: Kept,
}

impl Default for FpArea {
    fn default() -> FpArea {
        FpArea { registers: [0; fp::WORDS], kept: Kept::Nothing }
    }
}

impl FpArea {
    /// A thread's (threads.rs; k254-fpu-1's constructor): the same for
    /// every thread here - what it keeps follows its first FP use (the
    /// FPD trap), not the kind of thread.
    pub fn new(_uses: bool) -> FpArea {
        FpArea::default()
    }
}

global_asm!(
    r#"
    .section .text
    // The only FP instructions in the kernel. Each runs with EUEN.FPE
    // on (the callers see to it), or it would trap.
    .global fp_save
fp_save:                            // (area: *mut [u64; 34] = a0)
    .irp        n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fst.d       $f\n, $a0, \n * 8
    .endr
    move        $t1, $zero
    .irp        n, 7,6,5,4,3,2,1,0
    slli.d      $t1, $t1, 8
    movcf2gr    $t0, $fcc\n
    or          $t1, $t1, $t0
    .endr
    st.d        $t1, $a0, {fcc}
    movfcsr2gr  $t0, $fcsr0
    st.d        $t0, $a0, {fcsr}
    jr          $ra

    .global fp_restore
fp_restore:                         // (area: *const [u64; 34] = a0)
    .irp        n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fld.d       $f\n, $a0, \n * 8
    .endr
    ld.d        $t1, $a0, {fcc}
    .irp        n, 0,1,2,3,4,5,6,7
    movgr2cf    $fcc\n, $t1
    srli.d      $t1, $t1, 8
    .endr
    ld.d        $t0, $a0, {fcsr}
    movgr2fcsr  $fcsr0, $t0
    jr          $ra

    .global fp_zero
fp_zero:
    .irp        n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    movgr2fr.d  $f\n, $zero
    .endr
    .irp        n, 0,1,2,3,4,5,6,7
    movgr2cf    $fcc\n, $zero
    .endr
    movgr2fcsr  $fcsr0, $zero
    jr          $ra
"#,
    fcc = const fp::FCC_WORD * 8,
    fcsr = const fp::FCSR_WORD * 8,
);

extern "C" {
    fn fp_save(area: *mut [u64; fp::WORDS]);
    fn fp_restore(area: *const [u64; fp::WORDS]);
    fn fp_zero();
}

/// Whether this CPU's FPU is on now (EUEN.FPE).
fn fpu_on() -> bool {
    let value: u64;
    // SAFETY: reading a CSR changes nothing.
    unsafe { asm!("csrrd {}, {euen}", out(reg) value, euen = const csr::EUEN, options(nomem, nostack, preserves_flags)) };
    euen::fpu_on(value)
}

/// Turns this CPU's FPU on or off; the vector units stay off. Off makes
/// every FP instruction trap; the kernel itself has none outside this
/// file.
pub fn set_fpu(on: bool) {
    let value = if on { euen::FPE } else { 0 };
    // SAFETY: only EUEN changes, which the kernel's code does not depend
    // on (it has no FP instructions but the ones above).
    unsafe { asm!("csrwr {}, {euen}", inout(reg) value => _, euen = const csr::EUEN, options(nomem, nostack)) };
}

/// The leaving thread's FP registers into its record if its FPU is on,
/// then the FPU off. Called by the switch.
pub fn fp_leave(area: &mut FpArea) {
    let (save, kept) = fp::leave(fpu_on(), area.kept);
    if save {
        // SAFETY: the FPU is on, so the FP instructions run; the area
        // is the leaving thread's, which this CPU still owns.
        unsafe { fp_save(&raw mut area.registers) };
    }
    area.kept = kept;
    set_fpu(false);
}

/// The arriving thread's FP registers back, with the FPU on, if it kept
/// any; otherwise the FPU off, so that it cannot read what the last
/// thread left.
pub fn fp_enter(area: &FpArea) {
    let (restore, on) = fp::arrive(area.kept);
    if restore {
        set_fpu(true);
        // SAFETY: the FPU is on; the area is the arriving thread's,
        // which this CPU now owns (threads.rs, rule 1).
        unsafe { fp_restore(&raw const area.registers) };
    }
    set_fpu(on);
}

/// A program's FPD trap ("floating point disabled"): if the FPU is off,
/// its first use of the FP registers - all zeroed, the flags and fcsr0
/// too, the FPU on, and true: run the instruction again. False: not a
/// use the kernel can answer.
pub fn fp_first_use() -> bool {
    if !fp::first_use(fpu_on()) {
        return false;
    }
    set_fpu(true);
    // SAFETY: the FPU is on; the registers zeroed are this CPU's, which
    // nothing else uses while this thread runs.
    unsafe { fp_zero() };
    true
}
