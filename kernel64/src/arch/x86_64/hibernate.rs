//! Hibernation's two jumps on x86-64 (K245): saving the CPU where a
//! snapshot is made, and coming back to it from another boot.
//!
//! The snapshot side (`save`): the callee-saved registers and the
//! FPU's state are pushed exactly as `switch_context` pushes them, the
//! stack pointer and the CPU's tables (CR3, GDTR, IDTR, TR, the MSRs
//! the kernel sets) are kept in `CONTEXT`, and only then is the copy of
//! memory made - so the copy holds all of it, `CONTEXT` included. The
//! copy returns its count through `save`, as any call would.
//!
//! The resume side, in the next boot of the same kernel: ipc.rs's
//! `hibernate_restore` puts the image's pages, a list of where each
//! goes, `TRAMPOLINE`'s code and page tables of its own in frames none
//! of the image's pages go to, and jumps to the trampoline. With
//! nothing of the running kernel needed any more - no stack, no data -
//! it copies every page to its frame, then jumps to `hibernate_resume`
//! *in the copied kernel* (the old kernel's address of it, mapped in
//! the trampoline's own tables to the old kernel's frame). That loads
//! the old CR3 and tables and returns from `save` a second time, with
//! RESUMED: the old kernel goes on from where the snapshot was made.
//! With more than one CPU (k245-smp-1) the others were parked for the
//! snapshot, each in a context of its own (`save_into`, suspend.rs), and
//! the restoring boot put its own in INIT's wait before the copy: the
//! image's kernel starts them again by INIT-SIPI, as after S3.
//! Linux does the same (arch/x86/power/hibernate_asm_64.S): the boot
//! kernel copies, the image kernel resumes itself.

use core::arch::global_asm;

use super::mmu::read_msr;

/// What `save` returns the second time: abi's RESUMED.
pub const RESUMED: u64 = abi::hibernate::RESUMED;

/// The MSRs the kernel sets at boot whose values differ from one boot
/// to the next (per-CPU blocks and the entry point move with the
/// layout): FS_BASE, GS_BASE, KERNEL_GS_BASE, LSTAR, STAR, FMASK.
/// EFER, PAT, SPEC_CTRL and the APIC's are the same in every boot of
/// one kernel on one machine, and set by the boot that restores.
const MSRS: [u32; 6] = [0xC000_0100, 0xC000_0101, 0xC000_0102, 0xC000_0082, 0xC000_0081, 0xC000_0084];

/// The CPU at the snapshot. Offsets are the assembly's.
#[repr(C, align(64))]
pub struct Context {
    /// 0: the stack pointer `save` left (the FPU block's address).
    rsp: u64,
    /// 8: CR3.
    cr3: u64,
    /// 16: GDTR (limit, then base at 18).
    gdtr: [u8; 16],
    /// 32: IDTR.
    idtr: [u8; 16],
    /// 48: the task register's selector.
    tr: u64,
    /// 56: how many of `msrs`.
    msr_count: u64,
    /// 64: (number, value) pairs.
    msrs: [[u64; 2]; 8],
    /// 192: CR4 (K252): its FSGSBASE and PCIDE bits are put back at the
    /// resume (`CR4_KEPT`) - the kernel's flags for both (`fsgsbase_on`,
    /// `mmu::tags_on`) are in the image, and the boot that restores it
    /// may have been told otherwise (`fsgsbase=off`). Its other bits that
    /// boot sets the same way.
    cr4: u64,
}

/// The CR4 bits a resume takes from the image: FSGSBASE (16), PCIDE (17).
const CR4_KEPT: u64 = 1 << 16 | 1 << 17;
const _: () = assert!(core::mem::offset_of!(Context, cr4) == 192);

#[no_mangle]
static mut HIBERNATE_CONTEXT: Context = Context::new();

global_asm!(
    // save(copy: extern "C" fn(*mut u8) -> u64 = rdi, argument = rsi,
    // context = rdx) -> u64. The context in r8 at once: xsave takes EDX.
    ".global hibernate_save",
    "hibernate_save:",
    "    mov r8, rdx",
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    // The FPU block below, AREA bytes at the next 64 down, the stack
    // pointer from before it in the word above (as switch_context made
    // its block until k254-fpu-1).
    "    mov rax, rsp",
    "    mov rcx, [rip + {area}]",
    "    sub rsp, rcx",
    "    sub rsp, 64",
    "    and rsp, -64",
    "    mov [rsp + rcx], rax",
    "    cmp byte ptr [rip + {xsave}], 0",
    "    je 1f",
    "    xor eax, eax",
    "    mov [rsp + 512], rax",
    "    mov [rsp + 520], rax",
    "    mov [rsp + 528], rax",
    "    mov [rsp + 536], rax",
    "    mov [rsp + 544], rax",
    "    mov [rsp + 552], rax",
    "    mov [rsp + 560], rax",
    "    mov [rsp + 568], rax",
    "    mov eax, -1",
    "    mov edx, -1",
    // XSAVE is 0, 1 or 2 since sched-15 (night-b12's merge): with
    // XSAVEC (2) the block is AREA's compacted size, which xsave64's
    // standard form could overrun - so the same form the switch
    // uses. xrstor64 below loads either. With XSAVEOPT (3, k254-fpu-1)
    // AREA is the standard size and xsave64 is right: not xsaveopt64,
    // whose modified optimization trusts a block at a fixed address, and
    // this one is stack. Its xrstor64 at the wake is a load from another
    // address than any thread's block, so the hibernating thread's next
    // xsaveopt64 (context::fp_leave) writes every part in use.
    // XSAVES (4, small-kernel-1): AREA is the compacted size too, so the
    // compacted form here as well - xsavec64, the user parts only (no
    // supervisor part is on), which xrstor64 loads.
    "    cmp byte ptr [rip + {xsave}], 2",
    "    je 12f",
    "    cmp byte ptr [rip + {xsave}], 4",
    "    je 12f",
    "    xsave64 [rsp]",
    "    jmp 2f",
    "12: xsavec64 [rsp]",
    "    jmp 2f",
    "1:  fxsave64 [rsp]",
    "2:  mov [r8], rsp",
    "    mov rax, cr3",
    "    mov [r8 + 8], rax",
    "    mov rax, cr4",
    "    mov [r8 + 192], rax",
    "    sgdt [r8 + 16]",
    "    sidt [r8 + 32]",
    "    xor eax, eax",
    "    str ax",
    "    mov [r8 + 48], rax",
    // The copy, on this stack below the block (64-byte aligned, so 16
    // at the call as the ABI wants).
    "    mov rax, rdi",
    "    mov rdi, rsi",
    "    call rax",
    // Back from the copy: its count in RAX; the block left as it was.
    "    mov rcx, [rip + {area}]",
    "    mov rsp, [rsp + rcx]",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop rbx",
    "    pop rbp",
    "    ret",
    "",
    // The copied kernel's way back in (old CR3 = rdi), jumped to by the
    // trampoline under its own page tables, which map this page too.
    ".global hibernate_resume",
    "hibernate_resume:",
    "    lea rsi, [rip + HIBERNATE_CONTEXT]",
    // The same, for any context (suspend-2: each CPU's own, = rsi).
    ".global context_resume",
    "context_resume:",
    // The image's FSGSBASE and PCIDE (K252). The context is the image's
    // (HIBERNATE_CONTEXT, in its kernel's data): not mapped by the
    // trampoline's tables, so read only under the image's - first with
    // PCID 0, which setting PCIDE wants; the image's CR3 may carry a
    // PCID of its own, loaded after.
    "    mov rax, rdi",
    "    and rax, -4096",
    "    mov cr3, rax",
    "    mov rax, [rsi + 192]",
    "    test rax, rax",
    "    jz 13f",
    "    and rax, {cr4_kept}",
    "    mov rcx, cr4",
    "    and rcx, {cr4_rest}",
    "    or rcx, rax",
    "    mov cr4, rcx",
    "13: mov cr3, rdi",
    // Every TLB entry dropped, global ones too (the boot that restored
    // had its own kernel at these addresses): CR4.PGE off and on.
    "    mov rax, cr4",
    "    mov rcx, rax",
    "    xor rcx, 0x80",
    "    mov cr4, rcx",
    "    mov cr4, rax",
    "    mov r8, rsi",
    "    lgdt [r8 + 16]",
    "    lidt [r8 + 32]",
    // The TSS's descriptor is marked busy in the copied GDT (it was
    // loaded when copied): ltr faults on a busy one, so clear it.
    "    mov rax, [r8 + 48]",
    "    mov rdx, [r8 + 18]",
    "    and byte ptr [rdx + rax + 5], 0xFD",
    "    ltr ax",
    // The kernel's code and data selectors, loaded again from the GDT
    // just put back. After a hibernation's restore they are already
    // the kernel's, but after an S3 wake (suspend-1, -2) this runs
    // straight from the wake trampoline, whose GDT is not the kernel's:
    // CS is its 64-bit code, 0x18 - in the kernel's GDT, user data
    // (DPL 3). The CPU keeps the cached descriptor and runs on, until
    // the first interrupt taken in the kernel pushes CS 0x18 and its
    // iretq loads it: a general protection fault with error code 0x18
    // (TheJat-WSL's mailbox 27, suspend64-test). A far return reloads
    // CS; SS, DS and ES are moved. FS and GS are left: their bases are
    // the MSRs written below, which a selector load would zero.
    //
    // The far return pushes two words, so the stack is the saved one
    // first (hib-fix-1). RSP was still the stack of whoever jumped here,
    // and CR3 is already the image's: on a hibernation's restore that
    // is the restoring boot's thread's kernel stack, an address that in
    // the image is some other thread's stack slot. The push wrote CS
    // and label 7's address into the middle of a sleeping thread's
    // frames, and that thread faulted when it woke (hibernate64-test,
    // ~3 runs in 4 once pkg-rollback-1's pkgboot moved which thread had
    // that slot: GP in Waitable::ready, reading label 7's bytes
    // `b8 10 00 00 00 8e d0 8e`). Below the saved stack pointer is the
    // saved thread's own free stack (the kernel has no red zone).
    "    mov rsp, [r8]",
    "    push {kernel_code}",
    "    lea rax, [rip + 7f]",
    "    push rax",
    "    retfq",
    "7:  mov eax, {kernel_data}",
    "    mov ss, eax",
    "    mov ds, eax",
    "    mov es, eax",
    "    mov r9, [r8 + 56]",
    "    lea r10, [r8 + 64]",
    "3:  test r9, r9",
    "    jz 4f",
    "    mov ecx, [r10]",
    "    mov eax, [r10 + 8]",
    "    mov edx, [r10 + 12]",
    "    wrmsr",
    "    add r10, 16",
    "    dec r9",
    "    jmp 3b",
    "4:  mov rsp, [r8]",
    "    cmp byte ptr [rip + {xsave}], 0",
    "    je 5f",
    "    mov eax, -1",
    "    mov edx, -1",
    "    xrstor64 [rsp]",
    "    jmp 6f",
    "5:  fxrstor64 [rsp]",
    "6:  mov rcx, [rip + {area}]",
    "    mov rsp, [rsp + rcx]",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop rbx",
    "    pop rbp",
    "    mov rax, {resumed}",
    "    ret",
    ".global hibernate_resume_end",
    "hibernate_resume_end:",
    "",
    // The trampoline: copied into a free page and run from there.
    // (list = rdi: the first list page, by the direct map; offset =
    // rsi: the direct map's; old CR3 = rdx; hibernate_resume's old
    // address = rcx; its own tables = r8). Uses no stack and no data
    // but its arguments: everything else is overwritten as it runs.
    // A list page: [count, next page (physical, 0 at the end), then
    // count (destination, source) pairs, physical].
    ".global hibernate_trampoline",
    "hibernate_trampoline:",
    "    mov cr3, r8",
    "    cld",
    "    mov r12, rdi",
    "    mov r13, rsi",
    "    mov r14, rdx",
    "    mov r15, rcx",
    "7:  mov rbx, [r12]",
    "    lea rbp, [r12 + 16]",
    "8:  test rbx, rbx",
    "    jz 9f",
    "    mov rdi, [rbp]",
    "    add rdi, r13",
    "    mov rsi, [rbp + 8]",
    "    add rsi, r13",
    "    mov ecx, 512",
    "    rep movsq",
    "    add rbp, 16",
    "    dec rbx",
    "    jmp 8b",
    "9:  mov r12, [r12 + 8]",
    "    test r12, r12",
    "    jz 10f",
    "    add r12, r13",
    "    jmp 7b",
    // Global TLB entries of the boot that restored may map the old
    // kernel's addresses to its own frames: dropped before the jump.
    "10: mov rax, cr4",
    "    mov rcx, rax",
    "    xor rcx, 0x80",
    "    mov cr4, rcx",
    "    mov cr4, rax",
    "    mov rdi, r14",
    "    jmp r15",
    ".global hibernate_trampoline_end",
    "hibernate_trampoline_end:",
    area = sym super::context::AREA,
    xsave = sym super::context::XSAVE,
    kernel_code = const super::gdt::KERNEL_CODE as u64,
    kernel_data = const super::gdt::KERNEL_DATA as u64,
    resumed = const RESUMED,
    cr4_kept = const CR4_KEPT,
    cr4_rest = const !(CR4_KEPT as i64),
);

// The way into the trampoline. This kernel's direct map is not
// executable (NX), so the trampoline - in a frame reached through it -
// cannot be called there: this stub, in the kernel's text, switches to
// the trampoline's own tables (which map that frame executable, and
// this page as it is) and jumps. A page of its own, so that mapping it
// never collides with the image kernel's `hibernate_resume`, mapped at
// the same address to the frame the image kernel had it in. (The first
// boot of power-4's test: "kernel instruction fetch at 0xffff8000...:
// protection violation".)
global_asm!(
    ".pushsection .text.hibernate_enter, \"ax\"",
    ".balign 4096",
    ".global hibernate_enter",
    "hibernate_enter:", // (the trampoline's five arguments, its address = r9)
    "    mov cr3, r8",
    "    jmp r9",
    ".balign 4096",
    ".popsection",
);

extern "C" {
    static hibernate_enter: u8;
    fn hibernate_save(copy: extern "C" fn(*mut u8) -> u64, argument: *mut u8, context: *mut Context) -> u64;
    static hibernate_resume: u8;
    static hibernate_resume_end: u8;
    static hibernate_trampoline: u8;
    static hibernate_trampoline_end: u8;
}

/// Saves the CPU and calls `copy(argument)`: its result - or RESUMED
/// when the copy it made is resumed in a later boot.
///
/// # Safety
/// Interrupts off, on the boot CPU, every other CPU parked
/// (`suspend::park_for_snapshot`, k245-smp-1) or none running;
/// `copy` must not switch threads.
pub unsafe fn save(copy: extern "C" fn(*mut u8) -> u64, argument: *mut u8) -> u64 {
    // SAFETY: interrupts off, the others parked (the caller's word):
    // nothing else touches the context.
    unsafe {
        let context = &mut *(&raw mut HIBERNATE_CONTEXT);
        for (slot, msr) in context.msrs.iter_mut().zip(MSRS) {
            *slot = [u64::from(msr), read_msr(msr)];
        }
        context.msr_count = MSRS.len() as u64;
        hibernate_save(copy, argument, context)
    }
}

impl Context {
    pub const fn new() -> Context {
        Context { rsp: 0, cr3: 0, gdtr: [0; 16], idtr: [0; 16], tr: 0, msr_count: 0, msrs: [[0; 2]; 8], cr4: 0 }
    }
}

/// `save` into `context`, with `extra` MSRs kept too (suspend-2: each
/// parked CPU's own, PAT among them - S3 resets them, where a
/// hibernation's restoring boot has set them already). Returned to by
/// `context_resume` with RESUMED.
///
/// # Safety
/// Interrupts off on this CPU; `context` this CPU's alone until
/// resumed; `copy` must not switch threads; at most 2 extra MSRs.
pub unsafe fn save_into(context: *mut Context, extra: &[u32], copy: extern "C" fn(*mut u8) -> u64, argument: *mut u8) -> u64 {
    // SAFETY: the caller's word.
    unsafe {
        let c = &mut *context;
        for (slot, msr) in c.msrs.iter_mut().zip(MSRS.iter().chain(extra)) {
            *slot = [u64::from(*msr), read_msr(*msr)];
        }
        c.msr_count = (MSRS.len() + extra.len()).min(8) as u64;
        hibernate_save(copy, argument, context)
    }
}

/// What of the CPU this kernel turned on and a resume puts back in CR4
/// (`kernel64::hibernate::cpu`, K252): the image says so in its header.
pub fn cpu_uses() -> u64 {
    use kernel64::hibernate::cpu;
    (if super::context::fsgsbase_on() { cpu::FSGSBASE } else { 0 }) | if super::mmu::tags_on() { cpu::PCID } else { 0 }
}

/// What of it this CPU has (CPUID), whatever this boot turned on: an
/// image that needs more is not restored here (ipc.rs, `restore`).
pub fn cpu_offers() -> u64 {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    use kernel64::hibernate::cpu;
    let pcid = __cpuid(1).ecx & (1 << 17) != 0;
    let fsgsbase = __cpuid(0).eax >= 7 && __cpuid_count(7, 0).ebx & 1 != 0;
    (if fsgsbase { cpu::FSGSBASE } else { 0 }) | if pcid { cpu::PCID } else { 0 }
}

/// The CR3 `save` kept: the copied kernel's tables.
pub fn saved_cr3() -> u64 {
    // SAFETY: a plain read; written only by `save`, on this CPU.
    unsafe { (*(&raw const HIBERNATE_CONTEXT)).cr3 }
}

/// `hibernate_resume`'s address, and its code (to check the image's
/// kernel is this one, byte for byte, where it will be jumped to).
pub fn resume_entry() -> (u64, &'static [u8]) {
    // SAFETY: two labels of this module's assembly, the first before
    // the second, in the kernel's text.
    unsafe {
        let start = &raw const hibernate_resume;
        let end = &raw const hibernate_resume_end;
        (start as u64, core::slice::from_raw_parts(start, end as usize - start as usize))
    }
}

/// The stub that enters the trampoline: its (page-aligned) address.
pub fn enter() -> u64 {
    &raw const hibernate_enter as u64
}

/// The trampoline's code, to copy into a page of its own.
pub fn trampoline() -> &'static [u8] {
    // SAFETY: as for `resume_entry`.
    unsafe {
        let start = &raw const hibernate_trampoline;
        let end = &raw const hibernate_trampoline_end;
        core::slice::from_raw_parts(start, end as usize - start as usize)
    }
}

/// The kernel's code, from the linker script's marks: hashed into an
/// image, to restore only an image of this kernel.
pub fn text() -> &'static [u8] {
    extern "C" {
        static __text_start: u8;
        static __text_end: u8;
    }
    // SAFETY: the linker script's two marks around .text, mapped for
    // as long as the kernel runs, read only.
    unsafe {
        let start = &raw const __text_start;
        core::slice::from_raw_parts(start, &raw const __text_end as usize - start as usize)
    }
}
