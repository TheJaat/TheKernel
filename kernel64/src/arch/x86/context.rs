//! Threads' registers on i686 (K175): the context switch, the thread
//! pointer through GS and the x87/SSE state are k175-5b's. Until then
//! each entry point says so: nothing in k175-5a's boot makes a thread.

use super::k175_5b;

/// # Safety
/// As on the other CPUs.
pub unsafe fn round_trip(_other_stack_top: u64) -> u64 {
    k175_5b!("the context switch's round trip")
}

/// # Safety
/// As on the other CPUs: interrupts disabled; `save` valid for writing;
/// `load` a stack pointer saved by this function or made by
/// `initial_stack`.
pub unsafe fn switch(_save: *mut u64, _load: u64, _skip: u64) {
    k175_5b!("the context switch")
}

/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(_top: u64) -> u64 {
    k175_5b!("a new thread's first frame")
}

/// The leaving program thread's thread pointer: its GS segment's base
/// (k175-5b). None: no program runs yet.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// # Safety
/// As on the other CPUs.
pub unsafe fn load_thread_pointer(_value: u64) {
    k175_5b!("the thread pointer through GS")
}

/// A thread's x87 and SSE registers while it is not running (k175-5b:
/// FXSAVE's 512 bytes, as x86_64's without the upper halves).
#[derive(Default)]
pub struct FpArea;

pub fn set_fpu(_on: bool) {}

pub fn fp_leave(_area: &mut FpArea) {}

pub fn fp_enter(_area: &FpArea) {}

/// A program's first FP instruction (#NM): not answered yet.
pub fn fp_first_use() -> bool {
    false
}
