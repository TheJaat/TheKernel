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
//! the frame: the kernel is built soft-float, and no program runs here
//! yet (the port contract's step 6) - so no thread has FP registers to
//! keep, and `FpArea` holds nothing.

use core::arch::global_asm;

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

/// A thread's FP registers while it is not running: none yet (see
/// above).
#[derive(Default)]
pub struct FpArea;

impl FpArea {
    /// A thread's (threads.rs): nothing to make here.
    pub fn new(_uses: bool) -> FpArea {
        FpArea
    }
}

/// Nothing to keep: no thread here uses the FP registers.
pub fn fp_leave(_area: &mut FpArea) {}

pub fn fp_enter(_area: &FpArea) {}

/// Never a first use to answer: the FPU is never turned on (EUEN.FPE
/// stays 0), and a program's FP instruction is not run yet.
pub fn fp_first_use() -> bool {
    false
}
