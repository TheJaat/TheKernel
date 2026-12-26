//! Switching the CPU from one thread to another, as on the other CPUs
//! (arch/x86_64/context.rs explains the idea): a switch is a function
//! call, so only what a function must hand back unchanged is saved. On
//! MIPS64 (n64) that is s0 to s7, gp, fp and the stack pointer - and ra,
//! the return address: loading the new thread's is what makes the final
//! `jr $ra` land in it.
//!
//!   room for eleven registers (ra, gp, fp, s0-s7) on the old stack; store
//!   store sp into the old thread's record
//!   load sp from the new thread's record          <- on the new stack
//!   load its eleven; jr ra                         <- to its ra
//!
//! k0 and k1 are not saved: they are the refill's and the trap entry's.
//! The floating-point registers are not in the frame: the kernel is
//! built soft-float, so only a program's are kept - in the thread's
//! record, by `fp_leave` and `fp_enter`, by LoongArch's rule
//! (kernel64::loongarch64::fp: saved when the thread leaves with the FPU
//! on, which its first FP instruction turned on - Status.CU1).

use core::arch::{asm, global_asm};

use kernel64::loongarch64::fp::{self, Kept};
use kernel64::mips64::status;

/// The frame: eleven registers, and a word to keep it 16-aligned.
const FRAME: u64 = 12 * 8;

global_asm!(
    r#"
    .section .text
    .set push
    .set noreorder
    .set noat
    .global switch_context
switch_context:                     // (save: *mut u64 = a0, load: u64 = a1)
    daddiu  $sp, $sp, -{frame}
    sd      $31, 0($sp)
    sd      $28, 8($sp)
    sd      $30, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    sd      $\n, (\n - 13) * 8($sp)
    .endr
    sd      $sp, 0($4)
    move    $sp, $5
    ld      $31, 0($sp)
    ld      $28, 8($sp)
    ld      $30, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    ld      $\n, (\n - 13) * 8($sp)
    .endr
    jr      $31
    daddiu  $sp, $sp, {frame}

    .global thread_trampoline
thread_trampoline:
    move    $30, $zero
    jal     {entry}
    nop
    break                           // thread_entry never returns

    // switch_round_trip(other_stack_top) -> registers changed: a second
    // context made on the other stack, gp, fp and the eight s registers
    // given known values, a switch there and back.
    .global switch_round_trip
switch_round_trip:
    daddiu  $sp, $sp, -128
    sd      $31, 0($sp)
    sd      $28, 8($sp)
    sd      $30, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    sd      $\n, (\n - 13) * 8($sp)
    .endr
    // The other context's frame, at the top of its stack: its ra is 3f,
    // its s1 where to find the two slots (this one's saved sp, at
    // 104($sp), and the other's, at 112($sp)).
    daddiu  $8, $4, -{frame}
    sd      $8, 112($sp)
    lui     $9, %hi(3f)
    daddiu  $9, $9, %lo(3f)
    sd      $9, 0($8)
    daddiu  $9, $sp, 104
    sd      $9, (17 - 13) * 8($8)   // its s1
    sd      $zero, 8($8)
    sd      $zero, 16($8)
    .irp    n, 16,18,19,20,21,22,23
    sd      $zero, (\n - 13) * 8($8)
    .endr
    addiu   $28, $zero, 0xA00
    addiu   $30, $zero, 0xA01
    .irp    n, 16,17,18,19,20,21,22,23
    addiu   $\n, $zero, 0xA02 + \n - 16
    .endr
    daddiu  $4, $sp, 104
    jal     switch_context          // back when the other switches here
    ld      $5, 112($sp)
    // Each register not as it was adds one: (value ^ expected) != 0.
    xori    $8, $28, 0xA00
    sltu    $2, $zero, $8
    xori    $8, $30, 0xA01
    sltu    $8, $zero, $8
    daddu   $2, $2, $8
    .irp    n, 16,17,18,19,20,21,22,23
    xori    $8, $\n, 0xA02 + \n - 16
    sltu    $8, $zero, $8
    daddu   $2, $2, $8
    .endr
    ld      $31, 0($sp)
    ld      $28, 8($sp)
    ld      $30, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    ld      $\n, (\n - 13) * 8($sp)
    .endr
    jr      $31
    daddiu  $sp, $sp, 128
3:  // The other context: s1 = the address of the first slot.
    move    $9, $17
    addiu   $28, $zero, 0xB00
    addiu   $30, $zero, 0xB01
    .irp    n, 16,17,18,19,20,21,22,23
    addiu   $\n, $zero, 0xB02 + \n - 16
    .endr
    daddiu  $4, $9, 8               // its own slot
    jal     switch_context
    ld      $5, 0($9)               // the first context's saved sp
    break                           // nothing ever switches back here
    .set pop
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
/// saved by this function or made by `initial_stack`. `_skip`: as on
/// LoongArch, the switch saves no FP state at all, so nothing to skip.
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

/// Whether this core has the UserLocal register (Config3.ULRI): then a
/// program's `rdhwr $29` reads it, and a switch loads it; without, the
/// kernel answers the instruction from the thread's record (traps.rs).
pub fn has_user_local() -> bool {
    let config3: u64;
    // SAFETY: reading a configuration register.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $16, 3", ".set pop", out(reg) config3, options(nomem, nostack, preserves_flags)) };
    config3 & (1 << 13) != 0
}

/// The thread pointer lives in the thread's record (threads.rs), which
/// is where `rdhwr`'s answer comes from: nothing to save at a switch.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// The arriving thread's pointer into UserLocal, where there is one.
///
/// # Safety
/// None needed beyond the kernel's own use: the kernel never reads
/// UserLocal.
pub unsafe fn load_thread_pointer(value: u64) {
    if has_user_local() {
        // SAFETY: only programs read UserLocal.
        unsafe { asm!(".set push", ".set noat", "dmtc0 {}, $4, 2", ".set pop", in(reg) value, options(nomem, nostack, preserves_flags)) };
    }
}

// ---- the floating-point registers ----------------------------------------

/// FP words kept: f0-f31 (64 bits each, Status.FR set) and FCSR.
const FP_WORDS: usize = 33;
const FCSR_WORD: usize = 32;

/// A thread's FP registers while it is not running, and whether they
/// are kept at all. In the thread's record (threads.rs); never read
/// until written.
#[repr(C)]
pub struct FpArea {
    registers: [u64; FP_WORDS],
    kept: Kept,
}

impl Default for FpArea {
    fn default() -> FpArea {
        FpArea { registers: [0; FP_WORDS], kept: Kept::Nothing }
    }
}

global_asm!(
    r#"
    .section .text
    .set push
    .set noreorder
    .set hardfloat
    // The only FP instructions in the kernel. Each runs with CU1 on
    // (the callers see to it), or it would trap.
    .global fp_save
fp_save:                            // (area: *mut [u64; 33] = a0)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sdc1    $f\n, \n * 8($4)
    .endr
    cfc1    $8, $31
    jr      $31
    sd      $8, {fcsr}($4)

    .global fp_restore
fp_restore:                         // (area: *const [u64; 33] = a0)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ldc1    $f\n, \n * 8($4)
    .endr
    ld      $8, {fcsr}($4)
    ctc1    $8, $31
    jr      $31
    nop

    .global fp_zero
fp_zero:
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    dmtc1   $zero, $f\n
    .endr
    ctc1    $zero, $31
    jr      $31
    nop
    .set pop
"#,
    fcsr = const FCSR_WORD * 8,
);

extern "C" {
    fn fp_save(area: *mut [u64; FP_WORDS]);
    fn fp_restore(area: *const [u64; FP_WORDS]);
    fn fp_zero();
}

/// Whether this CPU's FPU is on now (Status.CU1).
fn fpu_on() -> bool {
    super::traps::status() & status::CU1 != 0
}

/// Turns this CPU's FPU on or off. Off makes every FP instruction trap
/// (coprocessor unusable); the kernel itself has none outside this file.
pub fn set_fpu(on: bool) {
    let were_enabled = super::disable_interrupts();
    let now = super::traps::status();
    let value = if on { now | status::CU1 } else { now & !status::CU1 };
    // SAFETY: only CU1 changes, which the kernel's code does not depend
    // on (it has no FP instructions but the ones above).
    unsafe { asm!(".set push", ".set noat", "mtc0 {}, $12", "ehb", ".set pop", in(reg) value, options(nomem, nostack, preserves_flags)) };
    super::restore_interrupts(were_enabled);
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

/// A program's "coprocessor 1 unusable": if the FPU is off, its first
/// use of the FP registers - all zeroed, FCSR too, the FPU on, and true:
/// run the instruction again. False: not a use the kernel can answer.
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
