//! Switching the CPU from one thread to another on SPARC64 (K173), as on
//! the other CPUs (arch/x86_64/context.rs explains the idea): a switch
//! is a function call. What SPARC adds is its register windows: the
//! callers' registers are not on the stack but in the CPU, so the switch
//!
//!   - opens a window of its own (`save`) and spills every other window
//!     the CPU holds to its stack (`flushw`) - the leaving thread's
//!     callers, all of them, are then in its memory;
//!   - writes its own window's locals and ins where a spill would (its
//!     frame's save area), and its %sp into the leaving thread's record;
//!   - takes the arriving thread's %sp, reads that window back from the
//!     save area, and returns (`ret; restore`): the `restore` finds no
//!     window to return to (`flushw` left none) and traps to fill, which
//!     reads the arriving thread's caller from its stack.
//!
//! A new thread's stack (`initial_stack`) holds two such frames: the
//! switch's own, whose %i7 sends the return to `thread_trampoline`, and
//! below it its caller's, all zeros - the trampoline's window.

use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::loongarch64::fp::{self, Kept};
use kernel64::sparc64::{MINIMUM_FRAME, STACK_BIAS};

global_asm!(
    r#"
    .section .text
    .global switch_context
switch_context:                         ! (save: *mut u64 = %o0, load: u64 = %o1)
    save    %sp, -{frame}, %sp
    flushw
    stx     %l0, [%sp + {bias} + 0]
    stx     %l1, [%sp + {bias} + 8]
    stx     %l2, [%sp + {bias} + 16]
    stx     %l3, [%sp + {bias} + 24]
    stx     %l4, [%sp + {bias} + 32]
    stx     %l5, [%sp + {bias} + 40]
    stx     %l6, [%sp + {bias} + 48]
    stx     %l7, [%sp + {bias} + 56]
    stx     %i0, [%sp + {bias} + 64]
    stx     %i1, [%sp + {bias} + 72]
    stx     %i2, [%sp + {bias} + 80]
    stx     %i3, [%sp + {bias} + 88]
    stx     %i4, [%sp + {bias} + 96]
    stx     %i5, [%sp + {bias} + 104]
    stx     %i6, [%sp + {bias} + 112]
    stx     %i7, [%sp + {bias} + 120]
    stx     %sp, [%i0]
    mov     %i1, %sp
    ldx     [%sp + {bias} + 0], %l0
    ldx     [%sp + {bias} + 8], %l1
    ldx     [%sp + {bias} + 16], %l2
    ldx     [%sp + {bias} + 24], %l3
    ldx     [%sp + {bias} + 32], %l4
    ldx     [%sp + {bias} + 40], %l5
    ldx     [%sp + {bias} + 48], %l6
    ldx     [%sp + {bias} + 56], %l7
    ldx     [%sp + {bias} + 64], %i0
    ldx     [%sp + {bias} + 72], %i1
    ldx     [%sp + {bias} + 80], %i2
    ldx     [%sp + {bias} + 88], %i3
    ldx     [%sp + {bias} + 96], %i4
    ldx     [%sp + {bias} + 104], %i5
    ldx     [%sp + {bias} + 112], %i6
    ldx     [%sp + {bias} + 120], %i7
    ret
    restore

    .global thread_trampoline
thread_trampoline:
    mov     0, %fp
    call    {entry}
    mov     0, %i7
    ta      2                               ! thread_entry never returns

    ! switch_round_trip(other_stack_top) -> registers changed: a second
    ! context made on the other stack, %l0-%l7 and %i0-%i5 given known
    ! values, a switch there and back.
    .global switch_round_trip
switch_round_trip:
    save    %sp, -({frame} + 32), %sp
    ! The other context: two frames at the top of its stack (as
    ! `initial_stack` makes), its return into 3f.
    sub     %i0, 2 * {frame}, %l0           ! the switch frame's address
    sub     %l0, {bias}, %l1                ! as a %sp
    add     %l0, {frame}, %l2
    sub     %l2, {bias}, %l2                ! its caller's frame, as a %sp
    stx     %l2, [%l0 + 112]                ! %i6
    sethi   %hh(3f - 8), %l4
    or      %l4, %hm(3f - 8), %l4
    sllx    %l4, 32, %l4
    sethi   %lm(3f - 8), %l3
    or      %l3, %lo(3f - 8), %l3
    or      %l3, %l4, %l3
    stx     %l3, [%l0 + 120]                ! %i7: `ret` goes to %i7 + 8
    add     %sp, {bias} + {frame}, %l4      ! two slots: [0] this one's sp,
    stx     %l1, [%l4 + 8]                  ! [1] the other's
    stx     %l4, [%l0 + 64]                 ! its %i0: where the slots are
    mov     0xA00, %l0
    mov     0xA01, %l1
    mov     0xA02, %l2
    mov     0xA03, %l3
    mov     0xA05, %l5
    mov     0xA06, %l6
    mov     0xA07, %l7
    mov     0xA10, %i1
    mov     0xA11, %i2
    mov     0xA12, %i3
    mov     0xA13, %i4
    mov     0xA14, %i5
    mov     %l4, %o0                        ! save into slot 0
    mov     0xA04, %l4
    call    switch_context
    ldx     [%o0 + 8], %o1
    ! Back: each register not as it was adds one.
    mov     0, %o2
    xor     %l0, 0xA00, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l1, 0xA01, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l2, 0xA02, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l3, 0xA03, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l4, 0xA04, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l5, 0xA05, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l6, 0xA06, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %l7, 0xA07, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %i1, 0xA10, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %i2, 0xA11, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %i3, 0xA12, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %i4, 0xA13, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    xor     %i5, 0xA14, %o3
    movrnz  %o3, 1, %o3
    add     %o2, %o3, %o2
    ret
    restore %o2, 0, %o0
3:  ! The other context, in the window `restore` gave it (filled from
    ! the caller's frame: zeros): its %o registers are the switch
    ! frame's ins, so %o0 is the slots' address written there.
    mov     %o0, %l0
    mov     0xB00, %l1
    mov     0xB01, %l2
    add     %l0, 8, %o0                     ! its own slot
    call    switch_context
    ldx     [%l0], %o1                      ! the first context's sp
    ta      2                               ! nothing switches back here
"#,
    entry = sym crate::threads::thread_entry,
    frame = const MINIMUM_FRAME,
    bias = const STACK_BIAS,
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
/// saved by this function or made by `initial_stack`. `_skip`: the FP
/// registers are saved by `fp_leave` and `fp_enter`, not by the switch.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    // SAFETY: the caller's promises.
    unsafe { switch_context(save, load) };
}

/// The two frames a new thread starts from (the module's comment): the
/// switch's, its %i6 the caller's frame and its %i7 the trampoline less
/// 8 (`ret` adds 8); the caller's, zeros.
///
/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let caller = top - MINIMUM_FRAME;
    let switch = caller - MINIMUM_FRAME;
    // SAFETY: the top two frames of the stack the caller vouches for.
    unsafe {
        core::ptr::write_bytes(switch as *mut u8, 0, 2 * MINIMUM_FRAME as usize);
        let words = switch as *mut u64;
        words.add(14).write(caller - STACK_BIAS); // %i6
        words.add(15).write(&raw const thread_trampoline as u64 - 8); // %i7
    }
    switch - STACK_BIAS
}

/// The thread pointer is %g7 (the SPARC ABI's), an ordinary register
/// of the program's, put in its first frame (`enter_user`) and saved in
/// every trap frame: nothing to save at a switch.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// # Safety
/// None needed: the program sets %g7 itself; the kernel puts the
/// record's in at the start only (threads::pointer, `enter_user`).
pub unsafe fn load_thread_pointer(_value: u64) {}

// ---- the floating-point registers (k173-5) --------------------------------

/// FP words kept: %f0-%f62 as 32 doubles, then %fsr.
const FP_WORDS: usize = 33;
const FSR_WORD: usize = 32;

/// A thread's FP registers while it is not running, and whether they
/// are kept at all (LoongArch's rules, kernel64::loongarch64::fp). In
/// the thread's record (threads.rs).
#[repr(C, align(64))]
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
    ! The only FP instructions in the kernel, run with PSTATE.PEF (the
    ! kernel's always) and FPRS.FEF on.
    .global sparc_fp_save
sparc_fp_save:                          ! (area: *mut [u64; 33] = %o0)
    wr      %g0, 4, %fprs
    .irp    n, 0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50,52,54,56,58,60,62
    std     %f\n, [%o0 + \n * 4]
    .endr
    retl
    stx     %fsr, [%o0 + {fsr}]

    .global sparc_fp_restore
sparc_fp_restore:                       ! (area: *const [u64; 33] = %o0)
    wr      %g0, 4, %fprs
    .irp    n, 0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50,52,54,56,58,60,62
    ldd     [%o0 + \n * 4], %f\n
    .endr
    retl
    ldx     [%o0 + {fsr}], %fsr

    .global sparc_fp_zero
sparc_fp_zero:                          ! (zeros: *const [u64; 33] = %o0)
    wr      %g0, 4, %fprs
    .irp    n, 0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30,32,34,36,38,40,42,44,46,48,50,52,54,56,58,60,62
    ldd     [%o0], %f\n
    .endr
    retl
    ldx     [%o0], %fsr

    .global sparc_fp_enable
sparc_fp_enable:
    retl
    wr      %g0, 4, %fprs
"#,
    fsr = const FSR_WORD * 8,
);

extern "C" {
    fn sparc_fp_save(area: *mut [u64; FP_WORDS]);
    fn sparc_fp_restore(area: *const [u64; FP_WORDS]);
    fn sparc_fp_zero(zeros: *const [u64; FP_WORDS]);
    fn sparc_fp_enable();
}

/// Whether the running program may use the FPU: the way back to it sets
/// its TSTATE's PEF from this (traps.rs). The CPU's own PSTATE.PEF and
/// FPRS.FEF stay on for the kernel; a program's first FP instruction
/// with PEF off is its first use (`fp_disabled`).
static FPU_ON: AtomicBool = AtomicBool::new(false);

pub fn fpu_on() -> bool {
    FPU_ON.load(Ordering::Relaxed)
}

/// The running thread's FPU on or off for when it is next in user mode.
pub fn set_fpu(on: bool) {
    FPU_ON.store(on, Ordering::Relaxed);
}

/// The leaving thread's FP registers into its record if it has the FPU
/// on, then off. Called by the switch.
pub fn fp_leave(area: &mut FpArea) {
    let (save, kept) = fp::leave(fpu_on(), area.kept);
    if save {
        // SAFETY: the FP registers are this CPU's, the leaving thread's;
        // the area is its record's.
        unsafe { sparc_fp_save(&raw mut area.registers) };
    }
    area.kept = kept;
    set_fpu(false);
}

/// The arriving thread's FP registers back if it kept any (the FPU on
/// for it), otherwise off: what the last thread left is not readable.
pub fn fp_enter(area: &FpArea) {
    let (restore, on) = fp::arrive(area.kept);
    if restore {
        // SAFETY: the area is the arriving thread's, which this CPU owns.
        unsafe { sparc_fp_restore(&raw const area.registers) };
    }
    set_fpu(on);
}

/// A program's "FPU disabled": with the FPU off for it, its first use -
/// the registers zeroed, %fsr too, the FPU on. With it on, the program
/// turned FPRS.FEF off itself: on again. True: run the instruction again.
pub fn fp_disabled() -> bool {
    if fp::first_use(fpu_on()) {
        static ZEROS: [u64; FP_WORDS] = [0; FP_WORDS];
        // SAFETY: the registers zeroed are this CPU's, the running
        // thread's from now on.
        unsafe { sparc_fp_zero(&ZEROS) };
        set_fpu(true);
        // Said once, so that a boot shows the lazy FPU at work.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            kprintln!("[cpu] a program's first FP instruction: the FPU on for its thread, registers zeroed (said once)");
        }
    } else {
        // SAFETY: FPRS.FEF on; nothing else changes.
        unsafe { sparc_fp_enable() };
    }
    true
}
