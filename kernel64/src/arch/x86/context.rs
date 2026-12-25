//! Threads' registers on i686 (K175, k175-5b-1): the context switch for
//! kernel threads, as on the other CPUs (arch/x86_64/context.rs explains
//! the idea). A switch is an ordinary function call, so only what i686's
//! calling convention makes a function hand back unchanged is saved: ebx,
//! esi, edi, ebp - and esp, which is the thread:
//!
//!   push the four on the old stack; store esp in the old thread's record
//!   load esp from the new thread's record       <- now on the new stack
//!   pop the four the new thread pushed; ret     <- into the new thread
//!
//! The x87 and SSE registers are not in the frame: the kernel is built
//! soft-float and never touches them, and no program runs yet. FXSAVE in
//! the frame (for programs), the thread pointer through GS and the user
//! context are k175-5b-2's; until then the entry points that need them
//! say so.

use core::arch::global_asm;

use super::k175_5b;

/// The frame `switch_context` leaves on a stack: four registers and the
/// return address.
const FRAME: u64 = 5 * 4;

global_asm!(
    ".section .text",
    ".global switch_context",
    "switch_context:", // (save: *mut u32 at [esp + 4], load: u32 at [esp + 8]), cdecl
    "    mov eax, [esp + 4]",
    "    mov edx, [esp + 8]",
    "    push ebp",
    "    push ebx",
    "    push esi",
    "    push edi",
    "    mov [eax], esp",
    "    mov esp, edx",
    "    pop edi",
    "    pop esi",
    "    pop ebx",
    "    pop ebp",
    "    ret",
    "",
    // A new thread's first `ret` lands here. ebp = 0 ends the chain of
    // frames for a backtrace; the ABI wants esp 16-byte aligned at a call.
    ".global thread_trampoline",
    "thread_trampoline:",
    "    xor ebp, ebp",
    "    and esp, -16",
    "    call {entry}",
    "    ud2", // thread_entry never returns
    "",
    // switch_round_trip(other_stack_top) -> eax, the registers changed:
    // a second context made on the other stack, the four registers given
    // known values, a switch there and back. Two slots under the four
    // pushed: [esp] this context's saved esp, [esp + 4] the other's.
    ".global switch_round_trip",
    "switch_round_trip:",
    "    push ebp",
    "    push ebx",
    "    push esi",
    "    push edi",
    "    sub esp, 8",
    "    mov eax, [esp + 28]",         // other_stack_top
    "    lea ecx, [eax - {frame}]",    // the other's frame
    "    mov dword ptr [ecx], 0",      // its edi
    "    mov [ecx + 4], esp",          // its esi: where the two slots are
    "    mov dword ptr [ecx + 8], 0",  // its ebx
    "    mov dword ptr [ecx + 12], 0", // its ebp
    "    lea edx, [switch_round_trip_other]",
    "    mov [ecx + 16], edx",         // its return address
    "    mov [esp + 4], ecx",
    "    mov eax, esp",
    "    mov edx, [esp + 4]",
    "    mov ebp, 0xA00",
    "    mov ebx, 0xA01",
    "    mov esi, 0xA02",
    "    mov edi, 0xA03",
    "    push edx",
    "    push eax",
    "    call switch_context",         // back when the other switches here
    "    add esp, 8",
    "    xor eax, eax",
    "    cmp ebp, 0xA00",
    "    setne cl",
    "    movzx ecx, cl",
    "    add eax, ecx",
    "    cmp ebx, 0xA01",
    "    setne cl",
    "    movzx ecx, cl",
    "    add eax, ecx",
    "    cmp esi, 0xA02",
    "    setne cl",
    "    movzx ecx, cl",
    "    add eax, ecx",
    "    cmp edi, 0xA03",
    "    setne cl",
    "    movzx ecx, cl",
    "    add eax, ecx",
    "    add esp, 8",
    "    pop edi",
    "    pop esi",
    "    pop ebx",
    "    pop ebp",
    "    ret",
    // The other context: esi = the address of the first slot.
    "switch_round_trip_other:",
    "    mov ecx, esi",
    "    mov ebp, 0xB00",
    "    mov ebx, 0xB01",
    "    mov esi, 0xB02",
    "    mov edi, 0xB03",
    "    lea eax, [ecx + 4]", // its own slot
    "    mov edx, [ecx]",     // the first context's saved esp
    "    push edx",
    "    push eax",
    "    call switch_context",
    "    ud2", // nothing ever switches back here
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
);

extern "C" {
    fn switch_context(save: *mut u32, load: u32);
    fn switch_round_trip(other_stack_top: u32) -> u32;
    static thread_trampoline: u8;
}

/// A switch to a context made on the stack ending at `other_stack_top`
/// and back, with known values in the four registers a switch keeps:
/// how many of them came back changed.
///
/// # Safety
/// Interrupts disabled; `other_stack_top` the 16-byte aligned end of a
/// mapped, writable stack that nothing else uses.
pub unsafe fn round_trip(other_stack_top: u64) -> u64 {
    // SAFETY: the caller's promises.
    u64::from(unsafe { switch_round_trip(other_stack_top as u32) })
}

/// Saves the current thread's stack pointer to `*save` and resumes the
/// thread whose stack pointer is `load`. `_skip`: no vector state is in
/// the frame here (see the module), so nothing to leave out.
///
/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    // SAFETY: the caller's promises. The record is a u64: its high half
    // 0, the low half written by the switch (little-endian).
    unsafe {
        save.cast::<u32>().add(1).write(0);
        switch_context(save.cast::<u32>(), load as u32);
    }
}

/// Prepares a fresh stack ending at `top` so that switching to it starts
/// `thread_trampoline`: the four registers (0) and the return address,
/// as `switch_context` leaves them. Returns the stack pointer to switch to.
///
/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - FRAME) as *mut u32;
    // SAFETY: the top FRAME bytes of the stack the caller vouches for.
    unsafe {
        for slot in 0..4 {
            frame.add(slot).write(0); // edi, esi, ebx, ebp
        }
        frame.add(4).write(&raw const thread_trampoline as u32);
    }
    top - FRAME
}

/// The leaving program thread's thread pointer: its GS segment's base
/// (k175-5b-2). None: no program runs yet.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// # Safety
/// As on the other CPUs.
pub unsafe fn load_thread_pointer(_value: u64) {
    k175_5b!("the thread pointer through GS")
}

/// A thread's x87 and SSE registers while it is not running (k175-5b-2:
/// FXSAVE's 512 bytes in the switch's frame, as x86_64's without the
/// upper halves). Kernel threads have none to keep.
#[derive(Default)]
pub struct FpArea;

pub fn set_fpu(_on: bool) {}

pub fn fp_leave(_area: &mut FpArea) {}

pub fn fp_enter(_area: &FpArea) {}

/// A program's first FP instruction (#NM): not answered yet.
pub fn fp_first_use() -> bool {
    false
}
