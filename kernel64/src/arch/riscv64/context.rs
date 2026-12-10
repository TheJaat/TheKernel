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
//! No floating-point registers: the kernel is built without them
//! (riscv64imac), and no program runs yet (K169 has not reached
//! programs). When programs come, their f0-f31 and fcsr are saved here,
//! or on first use (sstatus.FS).

use core::arch::global_asm;

/// The frame: thirteen registers, and a word to keep it 16-aligned.
const FRAME: u64 = 14 * 8;

global_asm!(
    r#"
    .section .text
    .global switch_context
switch_context:                     // (save: *mut u64 = a0, load: u64 = a1)
    addi    sp, sp, -{frame}
    sd      ra, 0(sp)
    sd      s0, 8(sp)
    sd      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    sd      s\n, (\n + 1) * 8(sp)
    .endr
    sd      sp, 0(a0)
    mv      sp, a1
    ld      ra, 0(sp)
    ld      s0, 8(sp)
    ld      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    ld      s\n, (\n + 1) * 8(sp)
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
    // known values, a switch there and back.
    .global switch_round_trip
switch_round_trip:
    addi    sp, sp, -128
    sd      ra, 0(sp)
    sd      s0, 8(sp)
    sd      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    sd      s\n, (\n + 1) * 8(sp)
    .endr
    // The other context's frame, at the top of its stack: its ra is 3f,
    // its s1 where to find the two slots (this one's saved sp, at
    // 104(sp), and the other's, at 112(sp)).
    addi    t0, a0, -{frame}
    sd      t0, 112(sp)
    lla     t1, 3f
    sd      t1, 0(t0)
    addi    t1, sp, 104
    sd      t1, 16(t0)
    .irp    n, 0,2,3,4,5,6,7,8,9,10,11
    sd      zero, (\n + 1) * 8(t0)
    .endr
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      s\n, 0xA00 + \n
    .endr
    addi    a0, sp, 104
    ld      a1, 112(sp)
    call    switch_context          // back when the other switches here
    li      a0, 0
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      t0, 0xA00 + \n
    beq     s\n, t0, 4f
    addi    a0, a0, 1
4:
    .endr
    ld      ra, 0(sp)
    ld      s0, 8(sp)
    ld      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    ld      s\n, (\n + 1) * 8(sp)
    .endr
    addi    sp, sp, 128
    ret
3:  // The other context: s1 = the address of the first slot.
    mv      t1, s1
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    li      s\n, 0xB00 + \n
    .endr
    addi    a0, t1, 8               // its own slot
    ld      a1, 0(t1)               // the first context's saved sp
    call    switch_context
    ebreak                          // nothing ever switches back here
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
/// saved by this function or made by `initial_stack`.
pub unsafe fn switch(save: *mut u64, load: u64) {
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
