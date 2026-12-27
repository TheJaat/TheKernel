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
//! the leaving thread's (`fp_leave`) and loads the arriving one's
//! (`fp_enter`), each in the thread's own block (`FpArea`, in its
//! record):
//!
//!   with XSAVES           `xsaves64`: XSAVEOPT's two optimizations in
//!   (small-kernel-1)      the compacted form, and the supervisor parts
//!                         (IA32_XSS: none on yet); loaded by `xrstors64`
//!   with XSAVEOPT         `xsaveopt64` writes only the parts changed
//!   (k254-fpu-1)          since the block was loaded, and none still in
//!                         its initial state - `kernel64::xstate` says
//!                         why that is right only for a block at one
//!                         address for the thread's whole life
//!   with XSAVEC (sched-15) `xsavec64`: the compacted form, nothing for a
//!                         part in its initial state
//!   with XSAVE (sched-6)  `xsave64` writes every part XCR0 turns on - a
//!                         block whose size CPUID gives, 64-byte aligned
//!   without it            `fxsave64`'s 512 bytes: x87 and SSE only, all
//!                         a CPU without XSAVE has
//!
//! `xrstor64` loads either XSAVE form (XCOMP_BV's bit 63 says which);
//! `xrstors64` the XSAVES block (its tracking is XRSTORS's).
//!
//! Until k254-fpu-1 the block was in the switch frame, on the leaving
//! thread's stack; now it is the thread's own, made once
//! (`FpArea::new`) with the state the CPU has after a reset: nothing in
//! the FPU, every exception masked, the vector registers 0. A kernel
//! thread has none (`FpArea::new(false)`): it never runs code that uses
//! these registers, so neither its leaving nor its arriving saves or
//! loads anything, and the CPU keeps the last program thread's, already
//! saved (sched-16's rule, the same threads).
//!
//! **Every reader and writer of a thread's block** (the modified
//! optimization trusts the block to hold what was last loaded from it,
//! so this list is the proof; the journal, k254-fpu-1, has it at length):
//!   - `FpArea::new` writes it once, before the thread can run.
//!   - `fp_enter` reads it (xrstors64/xrstor64/fxrstor64) on the CPU the
//!     thread arrives on - the load XSAVES's or XSAVEOPT's tracking
//!     starts from.
//!   - `fp_leave` writes it (the save) on the same CPU, when the thread
//!     leaves it; nothing touches the block in between: the kernel has
//!     no FP code, signals keep the FP registers in user memory (libc's
//!     trampoline saves them), the debugger stub reads none, the
//!     hibernation and S3 paths save the CPU's registers on their own
//!     stacks (a load from another address only stops the optimization
//!     for the next save).
//!   - `Drop` frees it, after the thread's last switch (threads.rs,
//!     rule 4: the record goes with it).

use core::alloc::Layout;
use core::arch::{asm, global_asm};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// fxsave64's block.
const LEGACY_AREA: u64 = 512;

/// XCR0's parts (Intel SDM vol. 1, 13.1): x87 and SSE, which every
/// x86_64 CPU has; AVX's upper halves of the YMM registers; AVX-512's
/// mask registers, upper halves of ZMM0-15, and ZMM16-31 - the three
/// together or none (`kernel64::xstate::parts`). Not AMX's tiles (8 KiB
/// a thread) nor the parts that are the kernel's to manage (MPX, PKRU,
/// the supervisor states): nothing here uses them.
use kernel64::xstate::{How, AVX, AVX512, SSE, X87};

/// How switches save (CR4.OSXSAVE is on for the XSAVE forms): 0
/// fxsave64, 1 xsave64, 2 xsavec64, 3 xsaveopt64 (k254-fpu-1), 4
/// xsaves64 (small-kernel-1) - a byte,
/// for the `cmp` of hibernate_save, which saves in the same form.
/// And XCR0: set on the boot CPU, copied to each CPU started later
/// (`enable_fpu_here`).
/// (pub(super): the hibernation image's save and restore, power-4, read it
/// as switch_context does.)
pub(super) static XSAVE: AtomicU8 = AtomicU8::new(0);
const SAVE_XSAVE: u8 = 1;
const SAVE_XSAVEC: u8 = 2;
const SAVE_XSAVEOPT: u8 = 3;
const SAVE_XSAVES: u8 = 4;
/// IA32_XSS: the supervisor parts XSAVES saves (`xstate::SUPERVISOR`).
const IA32_XSS: u32 = 0xDA0;
static XCR0: AtomicU64 = AtomicU64::new(X87 | SSE);
/// The block's size, a multiple of 64: CPUID's for XCR0's parts, or
/// fxsave64's 512. The size of each thread's block, and of
/// hibernate_save's.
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
    // wanted; and whether it has XSAVEOPT or XSAVEC (sub-leaf 1).
    let leaf13 = core::arch::x86_64::__cpuid_count(13, 0);
    let cpuid = kernel64::xstate::Cpuid {
        leaf1_ecx: leaf1.ecx,
        can: u64::from(leaf13.eax) | (u64::from(leaf13.edx) << 32),
        leaf13_1_eax: core::arch::x86_64::__cpuid_count(13, 1).eax,
        // AMD's erratum 1386 (`xstate::xsaves_erratum`): the vendor and
        // the family, as the energy counters read them.
        amd: super::energy::cpuid().amd,
        hygon: {
            let leaf0 = core::arch::x86_64::__cpuid(0);
            let word = |s: &[u8; 4]| u32::from_le_bytes(*s);
            (leaf0.ebx, leaf0.edx, leaf0.ecx) == (word(b"Hygo"), word(b"nGen"), word(b"uine"))
        },
        family: kernel64::energy::Cpuid::from_leaf1(leaf1.eax).0,
    };
    let xcr0 = kernel64::xstate::parts(&cpuid);
    // SAFETY: CR4.OSXSAVE is on (above), and XCR0 holds only parts the
    // CPU says it can save, x87 among them - what XSETBV requires.
    unsafe { set_xcr0(xcr0) };
    let mut how = kernel64::xstate::how(&cpuid);
    let sub = |i| {
        let sub = core::arch::x86_64::__cpuid_count(13, i);
        (sub.eax, sub.ebx, sub.ecx)
    };
    // XSAVES (small-kernel-1): the supervisor parts it is to save are
    // written first - sub-leaf 1's EBX counts XCR0's and IA32_XSS's
    // parts, so it is read after. A word that does not add up to the
    // parts refuses XSAVES (`xsaves_area`), first of all.
    if how == How::Xsaves {
        // SAFETY: CPUID 0xD,1:EAX bit 3 says IA32_XSS is there; SUPERVISOR
        // holds only parts the kernel manages (none, so far).
        unsafe { super::mmu::write_msr(IA32_XSS, kernel64::xstate::SUPERVISOR) };
        let reported = core::arch::x86_64::__cpuid_count(13, 1).ebx;
        let computed = kernel64::xstate::compacted_size(xcr0 | kernel64::xstate::SUPERVISOR, |i| {
            let (size, _, ecx) = sub(i);
            (size, ecx)
        });
        if kernel64::xstate::xsaves_area(reported, computed).is_none() {
            // Not trusted with a block XSAVES might write past.
            how = kernel64::xstate::how_without_xsaves(&cpuid);
            kprintln!("[cpu] XSAVES not used: CPUID gives its block {reported} bytes, its parts add up to {computed}");
        }
    }
    // The block's size for the form now chosen (after any fallback) and
    // the parts it saves - XCR0's, and IA32_XSS's for XSAVES: leaf 13's
    // EBX for the standard form, sub-leaf 1's EBX (read again, after
    // IA32_XSS) for the compacted - but never less than the parts' own
    // sizes, from each part's sub-leaf (followups-1 for XSAVEC,
    // bugfix-3-1 for every form): a CPUID whose EBX is short would have
    // the save write past the block. So a fallback from XSAVES to XSAVEC
    // gets XCR0's sum, not the word just refused.
    let saved = if how == How::Xsaves { xcr0 | kernel64::xstate::SUPERVISOR } else { xcr0 };
    let mut plan = kernel64::xstate::plan_block(how, saved, core::arch::x86_64::__cpuid_count(13, 0).ebx, core::arch::x86_64::__cpuid_count(13, 1).ebx, sub);
    let name = match how {
        How::Xsaves => "XSAVES",
        How::Xsaveopt => "XSAVEOPT",
        How::Xsavec => "XSAVEC",
        How::Xsave => "XSAVE",
        How::Fxsave => "FXSAVE",
    };
    if plan.block.short() {
        kprintln!("[cpu] {name}: CPUID gives its block {} bytes, its parts add up to {}: the block made {}", plan.block.reported, plan.block.computed, plan.block.size);
    }
    // A block past BLOCK_MAX (the review of bugfix-3-1): not believed;
    // XCR0 back to x87 and SSE, whose 576 bytes need no CPUID - and not
    // XSAVES, whose supervisor parts would not fit them.
    if let Some(claimed) = plan.too_big {
        kprintln!("[cpu] {name}: CPUID gives its block {} bytes, its parts {}: past {} - only x87 and SSE kept ({} bytes)", claimed.reported, claimed.computed, kernel64::xstate::BLOCK_MAX, plan.block.size);
        if how == How::Xsaves {
            how = kernel64::xstate::how_without_xsaves(&cpuid);
        }
        plan.parts &= xcr0;
        // SAFETY: as above; x87 and SSE are parts every XSAVE CPU has.
        unsafe { set_xcr0(plan.parts) };
    }
    let xcr0 = plan.parts & xcr0;
    let size = plan.block.size;
    AREA.store(size, Ordering::Relaxed);
    XCR0.store(xcr0, Ordering::Relaxed);
    let byte = match how {
        How::Xsaves => SAVE_XSAVES,
        How::Xsaveopt => SAVE_XSAVEOPT,
        How::Xsavec => SAVE_XSAVEC,
        _ => SAVE_XSAVE,
    };
    XSAVE.store(byte, Ordering::Release);
}

/// A CPU started after the boot CPU (its CR0 and CR4 already copied):
/// the same XCR0, so its threads' blocks are the same size and hold the
/// same parts.
///
/// # Safety
/// On the CPU being started, with CR4 copied from the boot CPU.
pub unsafe fn enable_fpu_here() {
    let xsave = XSAVE.load(Ordering::Acquire);
    if xsave != 0 {
        // SAFETY: CR4.OSXSAVE was copied from the boot CPU, where this
        // XCR0 was accepted; the CPUs of one machine have the same parts.
        unsafe { set_xcr0(XCR0.load(Ordering::Relaxed)) };
    }
    if xsave == SAVE_XSAVES {
        // SAFETY: as the boot CPU's (`enable_fpu`): it has XSAVES, so this
        // one has, and the same supervisor parts.
        unsafe { super::mmu::write_msr(IA32_XSS, kernel64::xstate::SUPERVISOR) };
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

/// Whether the switch saves with XSAVES: the S3 wake then writes
/// IA32_XSS back before anything is loaded (suspend.rs, `S3_XSS`).
pub(super) fn uses_xsaves() -> bool {
    XSAVE.load(Ordering::Relaxed) == SAVE_XSAVES
}

/// What the switches save, for the log: "XSAVEOPT x87 SSE AVX (832
/// bytes)", "XSAVEC ...", "XSAVE ...", or "FXSAVE x87 SSE (512 bytes)".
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
        SAVE_XSAVES => "XSAVES",
        SAVE_XSAVEOPT => "XSAVEOPT",
        SAVE_XSAVEC => "XSAVEC",
        SAVE_XSAVE => "XSAVE",
        _ => "FXSAVE",
    };
    (how, parts, AREA.load(Ordering::Relaxed))
}

global_asm!(
    ".global switch_context",
    "switch_context:", // (save: *mut u64 = rdi, load: u64 = rsi)
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    // The vector registers are not in this frame (k254-fpu-1): the
    // scheduler saved the leaving thread's into its own block
    // (`fp_leave`) and loaded the arriving one's (`fp_enter`) just
    // before. `skip` (rdx) is AArch64's, which still saves them here.
    "    mov [rdi], rsp",
    "    mov rsp, rsi",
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
);

extern "C" {
    fn switch_context(save: *mut u64, load: u64);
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
/// back to this thread. `skip` is not used here: the vector registers
/// are `fp_leave`'s and `fp_enter`'s, and a kernel thread has no block
/// (`FpArea::new`) - the same rule as AArch64's SKIP_SAVE and SKIP_LOAD.
///
/// # Safety
/// Interrupts disabled; `save` valid for writing; `load` a stack pointer
/// saved by this function or made by `initial_stack`, for a thread that
/// is not running; `fp_leave` and `fp_enter` called for the two threads
/// just before.
pub unsafe fn switch(save: *mut u64, load: u64, _skip: u64) {
    switch_context(save, load);
}

/// Prepares a fresh stack ending at `top` so that switching to it starts
/// `thread_trampoline`. Returns the stack pointer to switch to.
///
/// From the top down: the return address (where a real call would have
/// left it, 8 below a multiple of 16) and the six registers - exactly
/// what switch_context leaves. (The thread's vector registers are in its
/// record since k254-fpu-1: `FpArea::new`.)
///
/// # Safety
/// `top` must be the 16-byte aligned end of a mapped, writable stack of
/// more than a page.
pub unsafe fn initial_stack(top: u64) -> u64 {
    let stack = top as *mut u64;
    // SAFETY: the top 56 bytes of the stack the caller vouches for.
    unsafe {
        stack.sub(1).write(&raw const thread_trampoline as u64); // ret target
        for slot in 2..=7 {
            stack.sub(slot).write(0); // rbp, rbx, r12-r15
        }
    }
    top - 8 * 7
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

/// A thread's floating-point and vector registers while it is not
/// running (k254-fpu-1): its own block, AREA bytes, 64-byte aligned (as
/// XSAVE wants; FXSAVE 16), at one address for the thread's whole life -
/// what XSAVEOPT's modified optimization needs (see the module's list of
/// every reader and writer). None for a kernel thread, which never uses
/// these registers: nothing saved or loaded at its switches.
pub struct FpArea {
    block: Option<NonNull<u8>>,
}

// SAFETY: the block is the thread's alone; it is read and written only
// by the CPU that switches the thread out or in (threads.rs: rule 1
// orders a save on one CPU before the load on the next), like the
// record's other fields.
unsafe impl Send for FpArea {}
// SAFETY: as above; `&FpArea` gives no access to the block but through
// `fp_enter`, on the thread's one CPU.
unsafe impl Sync for FpArea {}

/// The block's layout: AREA's size, fixed at boot before any thread is
/// made (enable_fpu), so the same for every block, at its making and its
/// freeing.
fn layout() -> Layout {
    // 64 is a power of two, and AREA is at most a few KiB.
    Layout::from_size_align(AREA.load(Ordering::Relaxed) as usize, 64).expect("the FP block's layout")
}

/// The form the switch saves in, as `kernel64::xstate` names it.
fn how() -> How {
    match XSAVE.load(Ordering::Relaxed) {
        SAVE_XSAVES => How::Xsaves,
        SAVE_XSAVEOPT => How::Xsaveopt,
        SAVE_XSAVEC => How::Xsavec,
        SAVE_XSAVE => How::Xsave,
        _ => How::Fxsave,
    }
}

impl FpArea {
    /// A thread's: with a block holding the reset state if it `uses`
    /// the registers (a program's thread, or `spawn_fp`'s), else none.
    /// `enable_fpu` has run (AREA, XSAVE and XCR0 are final).
    pub fn new(uses: bool) -> FpArea {
        if !uses {
            return FpArea { block: None };
        }
        let layout = layout();
        // SAFETY: the layout's size is at least 512.
        let raw = unsafe { alloc::alloc::alloc(layout) };
        let Some(block) = NonNull::new(raw) else { alloc::alloc::handle_alloc_error(layout) };
        // SAFETY: just allocated, `layout.size()` bytes, nobody else's.
        let bytes = unsafe { core::slice::from_raw_parts_mut(block.as_ptr(), layout.size()) };
        kernel64::xstate::init_block(bytes, how(), XCR0.load(Ordering::Relaxed));
        FpArea { block: Some(block) }
    }
}

impl Drop for FpArea {
    fn drop(&mut self) {
        if let Some(block) = self.block {
            // SAFETY: allocated in `new` with the same layout (AREA never
            // changes after boot); the thread has made its last switch
            // (its record is dropped only then).
            unsafe { alloc::alloc::dealloc(block.as_ptr(), layout()) };
        }
    }
}

/// The leaving thread's registers into its block, if it has one. Called
/// by the scheduler with interrupts off, on the CPU the thread ran on,
/// before switch_context and before `fp_enter` of the next.
///
/// With XSAVEOPT the parts not changed since `fp_enter` loaded this
/// block on this CPU are not written: the block still holds them,
/// because nothing else writes it (the module's list). If anything did
/// load from another address meanwhile (hibernate_save's restore, the S3
/// wake), or the CPU left and re-entered VMX operation, the CPU's
/// tracking no longer matches and it writes every part in use.
pub fn fp_leave(area: &mut FpArea) {
    let Some(block) = area.block else { return };
    let block = block.as_ptr();
    // SAFETY: the block is this thread's, AREA bytes, 64-byte aligned;
    // CR4.OSXSAVE is on for the XSAVE forms; EDX:EAX asks for every part
    // XCR0 has. No other CPU touches it until this thread's flag clears.
    unsafe {
        match XSAVE.load(Ordering::Relaxed) {
            SAVE_XSAVES => asm!("xsaves64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags)),
            SAVE_XSAVEOPT => asm!("xsaveopt64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags)),
            SAVE_XSAVEC => asm!("xsavec64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags)),
            SAVE_XSAVE => asm!("xsave64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags)),
            _ => asm!("fxsave64 [{}]", in(reg) block, options(nostack, preserves_flags)),
        }
    }
}

/// The arriving thread's registers from its block, if it has one: every
/// part, those in their initial state included (xrstor64 sets them as
/// at reset), so nothing of the last thread's is left. Without a block
/// (a kernel thread) the CPU keeps the last program thread's, which that
/// thread's `fp_leave` saved already. Called on the CPU it arrives on,
/// once its last CPU is done with it (rule 1), interrupts off.
pub fn fp_enter(area: &FpArea) {
    let Some(block) = area.block else { return };
    let block = block.as_ptr();
    // SAFETY: the block is this thread's, made by `new` or written by
    // `fp_leave` in the same form; its header's reserved bytes are 0
    // (init_block), and XSTATE_BV holds only XCR0's parts.
    unsafe {
        let xsave = XSAVE.load(Ordering::Relaxed);
        if xsave == SAVE_XSAVES {
            // XRSTORS: the XSAVES block (XCOMP_BV's bit 63 set, its parts
            // XCR0's and IA32_XSS's), and the load its tracking needs.
            asm!("xrstors64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags, readonly));
        } else if xsave != 0 {
            asm!("xrstor64 [{}]", in(reg) block, in("eax") -1i32, in("edx") -1i32, options(nostack, preserves_flags, readonly));
        } else {
            asm!("fxrstor64 [{}]", in(reg) block, options(nostack, preserves_flags, readonly));
        }
    }
}
