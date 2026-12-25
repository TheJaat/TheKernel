//! Switching the CPU from one thread to another.
//!
//! A thread, to the CPU, is just its registers. Most of them need no
//! saving here: `switch_context` is an ordinary function call, and the
//! calling convention already lets it destroy the "caller-saved"
//! registers (RAX, RCX, RDX, RSI, RDI, R8-R11) - the caller saved
//! anything it needed in them. What a callee must preserve are the six
//! "callee-saved" registers and the stack pointer. So a switch is:
//!
//!   push the six onto the old thread's stack
//!   store RSP into the old thread's record
//!   load RSP from the new thread's record      <- now on the new stack
//!   pop the six the new thread pushed when it was switched out
//!   ret                                         <- into the new thread
//!
//! That `ret` returns to wherever the new thread called switch_context
//! from - the new thread's own earlier call. Every thread is "inside"
//! switch_context while it is not running.
//!
//! A brand-new thread was never inside it, so `initial_stack` fakes the
//! frame: six zeros and a return address of `thread_trampoline`.
//!
//! The floating-point and vector registers - the x87 FPU, the XMM
//! registers with MXCSR, and where the CPU has them the upper halves of
//! the YMM registers (AVX) and AVX-512's ZMM and mask registers - are
//! the exception to "the calling convention saves the rest". The kernel
//! never touches them (it is built for the soft-float target), so when a
//! thread enters the kernel its program's values are still in them, and
//! they would leak into the next thread run. So every switch also saves
//! them, below the six on the old stack, and loads the new thread's:
//!
//!   with XSAVEC (sched-15) `xsavec64` writes XCR0's parts in the
//!                         compacted form, and nothing for a part still
//!                         in its initial state (most threads' AVX and
//!                         AVX-512 registers) - `kernel64::xstate` says
//!                         why it and not XSAVEOPT
//!   with XSAVE (sched-6)  `xsave64` writes every part XCR0 turns on - a
//!                         block whose size CPUID gives, 64-byte aligned
//!   without it            `fxsave64`'s 512 bytes: x87 and SSE only, all
//!                         a CPU without XSAVE has
//!
//! `xrstor64` loads either XSAVE form (XCOMP_BV's bit 63 says which).
//!
//! The block's size is the CPU's, so it is found at boot, and the block
//! is placed at the next 64 bytes down: the stack pointer from before
//! it is kept in the word just above the block, and taken back from
//! there. A new thread's block is the state the CPU has after a reset:
//! nothing in the FPU, every exception masked, the vector registers 0.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// Offsets in the block, and the reset values: the x87 control word
/// (every exception masked, 64-bit precision, round to nearest) and
/// MXCSR (the same, for SSE). The first 512 bytes are the same in both
/// forms.
const FCW: usize = 0;
const FCW_DEFAULT: u16 = 0x037F;
const MXCSR: usize = 24;
const MXCSR_DEFAULT: u32 = 0x1F80;
/// XSAVE's header, after the 512: XSTATE_BV, which parts the block holds
/// (the others are loaded as at reset); everything else in it 0.
const XSTATE_BV: usize = 512;
/// ... and XCOMP_BV: 0 for the standard form; bit 63 and XCR0's parts
/// for the compacted one (sched-15).
const XCOMP_BV: usize = 520;
/// fxsave64's block.
const LEGACY_AREA: u64 = 512;

/// XCR0's parts (Intel SDM vol. 1, 13.1): x87 and SSE, which every
/// x86_64 CPU has; AVX's upper halves of the YMM registers; AVX-512's
/// mask registers, upper halves of ZMM0-15, and ZMM16-31 - the three
/// together or none (`kernel64::xstate::parts`). Not AMX's tiles (8 KiB
/// a thread) nor the parts that are the kernel's to manage (MPX, PKRU,
/// the supervisor states): nothing here uses them.
use kernel64::xstate::{How, AVX, AVX512, SSE, X87};

/// How switches save (CR4.OSXSAVE is on for the two XSAVE forms): 0
/// fxsave64, 1 xsave64, 2 xsavec64 - a byte, for switch_context's `cmp`.
/// And XCR0: set on the boot CPU, copied to each CPU started later
/// (`enable_fpu_here`).
/// (pub(super): the hibernation image's save and restore, power-4, read it
/// as switch_context does.)
pub(super) static XSAVE: AtomicU8 = AtomicU8::new(0);
const SAVE_XSAVE: u8 = 1;
const SAVE_XSAVEC: u8 = 2;
static XCR0: AtomicU64 = AtomicU64::new(X87 | SSE);
/// The block's size, a multiple of 64: CPUID's for XCR0's parts, or
/// fxsave64's 512. Read by switch_context.
pub(super) static AREA: AtomicU64 = AtomicU64::new(LEGACY_AREA);

const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_NE: u64 = 1 << 5;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_OSXSAVE: u64 = 1 << 18;
/// CPUID leaf 1, ECX: the CPU has XSAVE.
const CPUID_XSAVE: u32 = 1 << 26;

/// Lets programs use the FPU, SSE and - where the CPU has them - AVX
/// and AVX-512: CR0.EM off (the instructions run instead of faulting),
/// MP and NE on (FPU errors are reported as exceptions, the modern way),
/// TS off (no lazy switching: every switch saves and loads); CR4.OSFXSR
/// (the OS saves this state, so SSE may be used) and OSXMMEXCPT (SSE
/// errors come as their own exception, #XM). With XSAVE: CR4.OSXSAVE
/// (the OS saves with xsave - programs check it, through CPUID, before
/// they use AVX) and XCR0, the parts it saves. The other CPUs copy CR0
/// and CR4 from this one, and XCR0 with `enable_fpu_here`.
///
/// # Safety
/// Once, on the boot CPU, before any thread is created.
pub unsafe fn enable_fpu() {
    let leaf1 = core::arch::x86_64::__cpuid(1);
    let xsave = leaf1.ecx & CPUID_XSAVE != 0;
    // SAFETY: the bits above are the documented way to turn the FPU and
    // SSE on; the kernel itself never uses them.
    unsafe {
        let (mut cr0, mut cr4): (u64, u64);
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 = (cr0 & !(CR0_EM | CR0_TS)) | CR0_MP | CR0_NE;
        asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= CR4_OSFXSR | CR4_OSXMMEXCPT;
        if xsave {
            cr4 |= CR4_OSXSAVE;
        }
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        asm!("fninit", options(nomem, nostack));
    }
    if !xsave {
        return;
    }
    // The parts this CPU can save (leaf 13's EDX:EAX), of the ones
    // wanted; and whether it has XSAVEC (sub-leaf 1).
    let leaf13 = core::arch::x86_64::__cpuid_count(13, 0);
    let cpuid = kernel64::xstate::Cpuid {
        leaf1_ecx: leaf1.ecx,
        can: u64::from(leaf13.eax) | (u64::from(leaf13.edx) << 32),
        leaf13_1_eax: core::arch::x86_64::__cpuid_count(13, 1).eax,
    };
    let xcr0 = kernel64::xstate::parts(&cpuid);
    // SAFETY: CR4.OSXSAVE is on (above), and XCR0 holds only parts the
    // CPU says it can save, x87 among them - what XSETBV requires.
    unsafe { set_xcr0(xcr0) };
    // The block's size for the parts XCR0 has now: leaf 13's EBX for
    // the standard form, sub-leaf 1's EBX for the compacted (IA32_XSS
    // is 0: no supervisor parts).
    let how = kernel64::xstate::how(&cpuid);
    let size = kernel64::xstate::area(how, core::arch::x86_64::__cpuid_count(13, 0).ebx, core::arch::x86_64::__cpuid_count(13, 1).ebx);
    AREA.store(size, Ordering::Relaxed);
    XCR0.store(xcr0, Ordering::Relaxed);
    XSAVE.store(if how == How::Xsavec { SAVE_XSAVEC } else { SAVE_XSAVE }, Ordering::Release);
}

/// A CPU started after the boot CPU (its CR0 and CR4 already copied):
/// the same XCR0, so its threads' blocks are the same size and hold the
/// same parts.
///
/// # Safety
/// On the CPU being started, with CR4 copied from the boot CPU.
pub unsafe fn enable_fpu_here() {
    if XSAVE.load(Ordering::Acquire) != 0 {
        // SAFETY: CR4.OSXSAVE was copied from the boot CPU, where this
        // XCR0 was accepted; the CPUs of one machine have the same parts.
        unsafe { set_xcr0(XCR0.load(Ordering::Relaxed)) };
    }
    // SAFETY: resets this CPU's x87 state; nothing has used it yet.
    unsafe { asm!("fninit", options(nomem, nostack)) };
}

/// # Safety
/// CR4.OSXSAVE on, `value` parts this CPU supports, x87 included.
unsafe fn set_xcr0(value: u64) {
    // SAFETY: the caller's conditions are XSETBV's.
    unsafe {
        asm!("xsetbv", in("ecx") 0u32, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nomem, nostack));
    }
}

/// What the switches save, for the log: "XSAVEC x87 SSE AVX (832
/// bytes)", "XSAVE ...", or "FXSAVE x87 SSE (512 bytes)".
pub fn saved_state() -> (&'static str, &'static str, u64) {
    let xcr0 = XCR0.load(Ordering::Relaxed);
    let parts = if xcr0 & AVX512 != 0 {
        "x87 SSE AVX AVX-512"
    } else if xcr0 & AVX != 0 {
        "x87 SSE AVX"
    } else {
        "x87 SSE"
    };
    let how = match XSAVE.load(Ordering::Relaxed) {
        SAVE_XSAVEC => "XSAVEC",
        SAVE_XSAVE => "XSAVE",
        _ => "FXSAVE",
    };
    (how, parts, AREA.load(Ordering::Relaxed))
}

global_asm!(
    ".global switch_context",
    "switch_context:", // (save: *mut u64 = rdi, load: u64 = rsi, skip: u64 = rdx)
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    // The block: AREA bytes, 64-byte aligned, below; the stack pointer
    // from before it in the word above it. (RAX, RCX and RDX are the
    // caller's to lose: this is an ordinary call.)
    "    mov rax, rsp",
    "    mov rcx, [rip + {area}]",
    "    sub rsp, rcx",
    "    sub rsp, 64",
    "    and rsp, -64",
    "    mov [rsp + rcx], rax",
    // `skip` kept in r8 (the caller's to lose): xsave64 takes edx. A
    // kernel thread's vector registers are not saved (SKIP_SAVE): it
    // never runs code that uses them, so the CPU holds the last program
    // thread's, saved when it left. The block keeps its place either way.
    "    mov r8, rdx",
    "    test r8b, 1",
    "    jnz 2f",
    "    cmp byte ptr [rip + {xsave}], 0",
    "    je 1f",
    // The whole 64-byte header zeroed first: this block is stack, with
    // whatever an earlier call left in it, and xsave64 does not clear
    // it - it writes XSTATE_BV's bits only for the parts it saves,
    // keeping the others (SDM vol. 1, 13.7), and leaves XCOMP_BV and
    // the reserved bytes alone; xsavec64 writes XSTATE_BV and XCOMP_BV
    // but not the reserved bytes either (a host test of
    // kernel64::xstate died of the #GP without this). xrstor64 faults
    // (#GP) on a bit in XSTATE_BV that XCR0 lacks, or on anything but 0
    // in the reserved bytes.
    "    xor eax, eax",
    "    mov [rsp + 512], rax",
    "    mov [rsp + 520], rax",
    "    mov [rsp + 528], rax",
    "    mov [rsp + 536], rax",
    "    mov [rsp + 544], rax",
    "    mov [rsp + 552], rax",
    "    mov [rsp + 560], rax",
    "    mov [rsp + 568], rax",
    "    mov eax, -1", // every part XCR0 has
    "    mov edx, -1",
    "    cmp byte ptr [rip + {xsave}], 2",
    "    je 5f",
    "    xsave64 [rsp]",
    "    jmp 2f",
    "5:  xsavec64 [rsp]",
    "    jmp 2f",
    "1:  fxsave64 [rsp]",
    "2:  mov [rdi], rsp",
    "    mov rsp, rsi",
    // Nor loaded for a kernel thread arriving (SKIP_LOAD).
    "    test r8b, 2",
    "    jnz 4f",
    "    cmp byte ptr [rip + {xsave}], 0",
    "    je 3f",
    "    mov eax, -1",
    "    mov edx, -1",
    "    xrstor64 [rsp]",
    "    jmp 4f",
    "3:  fxrstor64 [rsp]",
    "4:  mov rcx, [rip + {area}]",
    "    mov rsp, [rsp + rcx]",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop rbx",
    "    pop rbp",
    "    ret",
    "",
    // Where a new thread's first `ret` lands. RBP = 0 ends the chain of
    // frames for anything walking the stack; the ABI wants RSP 16-byte
    // aligned at a call.
    ".global thread_trampoline",
    "thread_trampoline:",
    "    xor ebp, ebp",
    "    and rsp, -16",
    "    call {entry}",
    "    ud2", // thread_entry never returns
    entry = sym crate::threads::thread_entry,
    area = sym AREA,
    xsave = sym XSAVE,
);

extern "C" {
    fn switch_context(save: *mut u64, load: u64, skip: u64);
    static thread_trampoline: u8;
}

/// How many bytes `switch_context` reads from a stack pointer it loads:
/// the register block, the word above it and the six registers with the
/// return address - for `threads` to ask for them early (k252-wake-2).
pub fn switch_frame_bytes() -> usize {
    AREA.load(Ordering::Relaxed) as usize + 64 + 8 * 8
}

/// Saves the current thread's stack pointer to `*save` and resumes the
/// thread whose stack pointer is `load`. Returns when something switches
/// back to this thread. `skip` (`crate::arch::SKIP_SAVE`,
/// `crate::arch::SKIP_LOAD`) leaves out the vector registers of a
/// leaving or an arriving kernel thread.
///
/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`, for a thread that
/// is not running. SKIP_SAVE only for a thread that never runs in user
/// mode, SKIP_LOAD only for one arriving that never does.
pub unsafe fn switch(save: *mut u64, load: u64, skip: u64) {
    switch_context(save, load, skip);
}

/// Prepares a fresh stack ending at `top` so that switching to it starts
/// `thread_trampoline`. Returns the stack pointer to switch to.
///
/// From the top down: the return address (where a real call would have
/// left it, 8 below a multiple of 16), the six registers, and the block
/// at a multiple of 64 with the stack pointer above it - exactly what
/// switch_context leaves.
///
/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack of
/// more than a page; `enable_fpu` has run.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let stack = top as *mut u64;
    let area = AREA.load(Ordering::Relaxed);
    // Where switch_context's six pushes leave the stack pointer.
    let pushed = top - 8 * 7;
    let block = (pushed - area - 64) & !63;
    // SAFETY: everything written is within the top AREA + 192 bytes of
    // the stack the caller vouches for (at most a few KiB: the stack is
    // tens).
    unsafe {
        stack.sub(1).write(&raw const thread_trampoline as u64); // ret target
        for slot in 2..=7 {
            stack.sub(slot).write(0); // rbp, rbx, r12-r15
        }
        core::ptr::write_bytes(block as *mut u8, 0, area as usize);
        (block as *mut u8).add(FCW).cast::<u16>().write(FCW_DEFAULT);
        (block as *mut u8).add(MXCSR).cast::<u32>().write(MXCSR_DEFAULT);
        let how = match XSAVE.load(Ordering::Relaxed) {
            SAVE_XSAVEC => How::Xsavec,
            SAVE_XSAVE => How::Xsave,
            _ => How::Fxsave,
        };
        if how != How::Fxsave {
            // x87 and SSE as written above (registers 0, the control
            // words at reset); every other part as at reset; in the
            // compacted form, XCOMP_BV as xsavec64 writes it.
            let (xstate_bv, xcomp_bv) = kernel64::xstate::initial_header(how, XCR0.load(Ordering::Relaxed));
            (block as *mut u8).add(XSTATE_BV).cast::<u64>().write(xstate_bv);
            (block as *mut u8).add(XCOMP_BV).cast::<u64>().write(xcomp_bv);
        }
        ((block + area) as *mut u64).write(pushed);
    }
    block
}

/// The MSR that holds FS's base: the thread pointer of the program
/// running, through which it finds its thread-local variables (`fs:0`
/// is the start of its thread block, as the x86_64 ELF TLS layout has
/// it). The kernel itself never uses FS.
const FS_BASE: u32 = 0xC000_0100;

/// The thread pointer as the running program may have changed it: on
/// x86_64 it can't (FSGSBASE is not turned on, so `wrfsbase` faults),
/// so the thread's record is always right, and there is nothing to read.
pub fn save_thread_pointer() -> Option<u64> {
    None
}

/// Loads a thread's pointer into FS's base, for when it runs in user
/// mode.
///
/// # Safety
/// Only a program may rely on FS: nothing of the kernel's may.
pub unsafe fn load_thread_pointer(value: u64) {
    // A non-canonical value would make `wrmsr` fault in the kernel;
    // THREAD_POINTER and THREAD_CREATE check, this makes sure.
    let value = if value < abi::USER_END { value } else { 0 };
    super::mmu::write_msr(FS_BASE, value);
}

/// What a thread's record keeps of its FP registers: nothing on this
/// CPU, whose switch saves them itself (FXSAVE/XSAVE in the switch frame). RISC-V keeps them in
/// the record instead (arch/riscv64/context.rs).
#[derive(Default)]
pub struct FpArea;

/// Nothing to do here: see `FpArea`.
pub fn fp_leave(_area: &mut FpArea) {}

/// Nothing to do here: see `FpArea`.
pub fn fp_enter(_area: &FpArea) {}
