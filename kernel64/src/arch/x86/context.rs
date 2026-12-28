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
//! The x87 and SSE registers (k175-5b-2): the kernel is built soft-float
//! and never touches them, so a program's are still in the CPU when its
//! thread enters the kernel, and every switch saves them below the four
//! with FXSAVE (512 bytes, 16-byte aligned; the stack pointer from
//! before the block in the word above it) and loads the next thread's
//! with FXRSTOR - x86_64's FXSAVE form, without the 64-bit halves. Not
//! lazily: CR0.TS stays clear, so no #NM. A kernel thread's are neither
//! saved nor loaded (`arch::SKIP_SAVE`, `SKIP_LOAD`); the block keeps its
//! place either way. A new thread's block is the state after a reset.
//! Programs are built for SSE2 (pentium4), so the CPU must have FXSR,
//! SSE and SSE2 (`enable_fpu` checks).

use core::arch::{asm, global_asm};

/// The frame `switch_context` pushes on a stack: four registers and the
/// return address.
const FRAME: u64 = 5 * 4;
/// FXSAVE's block.
const AREA: u64 = 512;
/// The x87 control word and MXCSR after a reset (every exception
/// masked), at their places in the block - x86_64's values.
const FCW: usize = 0;
const FCW_DEFAULT: u16 = 0x037F;
const MXCSR: usize = 24;
const MXCSR_DEFAULT: u32 = 0x1F80;

/// The block's place below a stack pointer `pushed`: AREA bytes,
/// 16-aligned, with room for the word above it - as switch_context
/// finds it.
pub const fn block_below(pushed: u64) -> u64 {
    (pushed - AREA - 16) & !15
}

global_asm!(
    ".section .text",
    ".global switch_context",
    // (save: *mut u32 at [esp + 4], load: u32 at [esp + 8], skip: u32 at
    // [esp + 12]), cdecl.
    "switch_context:",
    "    mov eax, [esp + 4]",
    "    mov edx, [esp + 8]",
    "    mov ecx, [esp + 12]",
    "    push ebp",
    "    push ebx",
    "    push esi",
    "    push edi",
    // The block below, the stack pointer from before it above it.
    "    mov ebx, esp",
    "    sub esp, {area} + 16",
    "    and esp, -16",
    "    mov [esp + {area}], ebx",
    "    test cl, 1",
    "    jnz 2f",
    "    fxsave [esp]",
    "2:  mov [eax], esp",
    "    mov esp, edx",
    "    test cl, 2",
    "    jnz 4f",
    "    fxrstor [esp]",
    "4:  mov esp, [esp + {area}]",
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
    // known values, a switch there and back - with the vector registers
    // saved and loaded both ways (skip 0): the other's block is a
    // reset state, made by `initial_block`. Two slots under the four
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
    "    push ecx",
    "    call {initial_block}",        // its block under the frame: eax
    "    add esp, 4",
    "    mov [esp + 4], eax",
    "    mov eax, esp",
    "    mov edx, [esp + 4]",
    "    mov ebp, 0xA00",
    "    mov ebx, 0xA01",
    "    mov esi, 0xA02",
    "    mov edi, 0xA03",
    "    push 0",                      // skip nothing
    "    push edx",
    "    push eax",
    "    call switch_context",         // back when the other switches here
    "    add esp, 12",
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
    "    push 0",
    "    push edx",
    "    push eax",
    "    call switch_context",
    "    ud2", // nothing ever switches back here
    entry = sym crate::threads::thread_entry,
    frame = const FRAME,
    area = const AREA,
    initial_block = sym initial_block,
);

extern "C" {
    fn switch_context(save: *mut u32, load: u32, skip: u32);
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
/// thread whose stack pointer is `load`. `skip` (`arch::SKIP_SAVE`,
/// `SKIP_LOAD`) leaves out a kernel thread's vector registers.
///
/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`.
pub unsafe fn switch(save: *mut u64, load: u64, skip: u64) {
    // SAFETY: the caller's promises. The record is a u64: its high half
    // 0, the low half written by the switch (little-endian).
    unsafe {
        save.cast::<u32>().add(1).write(0);
        switch_context(save.cast::<u32>(), load as u32, skip as u32);
    }
}

/// A reset-state block below the frame at `pushed` (the four registers
/// and a return address), the frame's address in the word above it, as
/// `switch_context` would leave them: returns the block's address, the
/// stack pointer to switch to.
///
/// # Safety
/// `pushed` the frame's address on a mapped, writable stack, with
/// AREA + 16 bytes free below it.
unsafe extern "C" fn initial_block(pushed: u32) -> u32 {
    let block = block_below(u64::from(pushed)) as u32;
    // SAFETY: the caller's promise: the bytes below the frame are free.
    unsafe {
        core::ptr::write_bytes(block as *mut u8, 0, AREA as usize);
        (block as *mut u8).add(FCW).cast::<u16>().write(FCW_DEFAULT);
        (block as *mut u8).add(MXCSR).cast::<u32>().write(MXCSR_DEFAULT);
        ((block + AREA as u32) as *mut u32).write(pushed);
    }
    block
}

/// Prepares a fresh stack ending at `top` so that switching to it starts
/// `thread_trampoline`: the four registers (0) and the return address,
/// and the vector registers' reset state below them, as `switch_context`
/// leaves them. Returns the stack pointer to switch to.
///
/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let frame = (top - FRAME) as *mut u32;
    // SAFETY: the top FRAME bytes of the stack the caller vouches for,
    // and the block below them (a stack is far larger).
    unsafe {
        for slot in 0..4 {
            frame.add(slot).write(0); // edi, esi, ebx, ebp
        }
        frame.add(4).write(&raw const thread_trampoline as u32);
        u64::from(initial_block(frame as u32))
    }
}

/// CR0's and CR4's bits for the FPU, and CPUID leaf 1's EDX for what
/// programs need (x86_64's names).
const CR0_MP: u32 = 1 << 1;
const CR0_EM: u32 = 1 << 2;
const CR0_TS: u32 = 1 << 3;
const CR0_NE: u32 = 1 << 5;
const CR4_OSFXSR: u32 = 1 << 9;
const CR4_OSXMMEXCPT: u32 = 1 << 10;
const CPUID_FXSR: u32 = 1 << 24;
const CPUID_SSE: u32 = 1 << 25;
const CPUID_SSE2: u32 = 1 << 26;

/// Lets programs use the x87 and SSE: CR0.EM off, MP and NE on, TS off
/// (no lazy switching); CR4.OSFXSR and OSXMMEXCPT - as x86_64's
/// `enable_fpu` without XSAVE. Programs are built for SSE2, so a CPU
/// without FXSR, SSE and SSE2 cannot run them: said, and the kernel
/// stops.
///
/// # Safety
/// Once, on the boot CPU, before any thread is created.
pub unsafe fn enable_fpu() {
    // CPUID leaf 1 exists on every CPU that has PAE.
    let edx = core::arch::x86::__cpuid(1).edx;
    let wanted = CPUID_FXSR | CPUID_SSE | CPUID_SSE2;
    assert!(edx & wanted == wanted, "this CPU lacks FXSR, SSE or SSE2 (CPUID 1 EDX {edx:#x}): programs are built for SSE2");
    // SAFETY: the documented way to turn the FPU and SSE on; the kernel
    // itself never uses them.
    unsafe {
        let (mut cr0, mut cr4): (u32, u32);
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 = (cr0 & !(CR0_EM | CR0_TS)) | CR0_MP | CR0_NE;
        asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= CR4_OSFXSR | CR4_OSXMMEXCPT;
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        asm!("fninit", options(nomem, nostack));
    }
}

/// What the switches save, for the log (as x86_64's `saved_state`).
pub fn saved_state() -> (&'static str, &'static str, u64) {
    ("FXSAVE", "x87 SSE", AREA)
}

/// The thread pointer as the program may have changed it: it cannot
/// (GS's base comes from the kernel's own descriptor, and a program can
/// only load GS from the table, not write a base), so the thread's
/// record is always right.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// Loads a thread's pointer as GS's base (k175-6b's contract, gdt.rs):
/// the descriptor rewritten, GS loaded from it.
///
/// # Safety
/// Interrupts off; only a program may rely on GS.
pub unsafe fn load_thread_pointer(value: u64) {
    // THREAD_POINTER and THREAD_CREATE checked it; a value past programs'
    // half becomes 0, as on x86_64.
    let value = if value < abi::USER_END { value as u32 } else { 0 };
    // SAFETY: the caller's promise.
    unsafe { super::gdt::set_thread_pointer(value) };
}

/// What a thread's record keeps of its FP registers: nothing on this
/// CPU, whose switch saves them itself (FXSAVE in the switch's frame),
/// as x86_64's did before k254-fpu-1.
#[derive(Default)]
pub struct FpArea;

impl FpArea {
    /// A thread's (k254-fpu-1's call, from threads.rs, which gave
    /// x86_64 a block of its own per thread): nothing to make on i686,
    /// whose switch still saves the registers in its frame (above).
    pub fn new(_uses: bool) -> FpArea {
        FpArea
    }
}

pub fn set_fpu(_on: bool) {}

pub fn fp_leave(_area: &mut FpArea) {}

pub fn fp_enter(_area: &FpArea) {}

/// A program's first FP instruction: nothing to do, the registers are
/// always on (no #NM).
pub fn fp_first_use() -> bool {
    false
}
