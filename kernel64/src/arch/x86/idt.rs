//! The IDT on i686 (K175): every vector has an entry. Exceptions from
//! the kernel say what happened and stop (the breakpoint returns);
//! exceptions from a program are the program's (k175-5b-2): a page
//! filled, a signal, or the program ended - as on x86_64.
//!
//! The path an exception takes, as on x86_64 with 32-bit words:
//!
//!   CPU          pushes EFLAGS, CS, EIP (and SS, ESP before them when it
//!                came from ring 3, switching to the thread's kernel
//!                stack, the TSS's ESP0; an error code after them for
//!                some vectors), then jumps to the IDT entry
//!   stub         pushes a 0 if the CPU pushed no error code - so every
//!                frame has the same shape - then the vector number
//!   common       `pushad` (the eight general registers), DS, ES and FS;
//!                the kernel's data segment into DS and ES, the CPU's
//!                block's selector into FS (k175-7); calls Rust
//!   Rust         reads and changes the saved state
//!   common       FS, ES and DS back, `popad`, drops the two words,
//!                `iretd`
//!
//! DS and ES are saved and loaded because a program may load them with
//! any selector it can - the thread pointer's, whose base is not 0, or
//! a null one - and the kernel's accesses go through DS and ES. FS is
//! the kernel's per-CPU block (percpu.rs): in ring 3 it is the
//! program's, or null, so every way in loads the kernel's and every way
//! out puts back what was there. GS is never used by the kernel: it
//! keeps the thread pointer (k175-6b's contract, gdt.rs) through every
//! entry and exit.
//!
//! Interrupts arrive at vectors 32-255, whose stubs are the same, and go
//! to platform.rs (x86_64's, by path) - which may switch to another
//! thread before the `iretd`: the switch is a call, and ebx keeps the
//! frame across it. `int 0x80` is the system call (vector 0x80, a gate
//! ring 3 may use, interrupts off on entry as `syscall`'s mask has them
//! on x86_64): the number in eax, in ebx the address of the six u64
//! arguments (abi::Arguments), the answer in edx:eax. A double fault is
//! a task gate (gdt.rs): it runs on a stack of its own.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};

use super::gdt::{DOUBLE_FAULT_TSS, KERNEL_CODE, KERNEL_DATA, KERNEL_PERCPU, USER_CODE, USER_DATA};

/// Everything saved on an exception, in memory order (lowest address,
/// last pushed, first): this struct is the stack the stubs build.
#[repr(C)]
#[derive(Debug)]
pub struct InterruptFrame {
    // The common path's.
    pub fs: u32,
    pub es: u32,
    pub ds: u32,
    // `pushad`'s, in memory order.
    pub edi: u32,
    pub esi: u32,
    pub ebp: u32,
    /// ESP as `pushad` found it: the stub's, not the interrupted code's.
    pub esp_pushed: u32,
    pub ebx: u32,
    pub edx: u32,
    pub ecx: u32,
    pub eax: u32,
    // The stub's.
    pub vector: u32,
    pub error_code: u32,
    // The CPU's.
    pub eip: u32,
    pub cs: u32,
    pub eflags: u32,
}

const _: () = assert!(size_of::<InterruptFrame>() == 16 * 4);

/// A frame from ring 3: the CPU pushed the program's stack too. Only
/// made from a frame whose CS says ring 3 (from ring 0 the two words
/// above are the interrupted code's stack, not the frame's).
#[repr(C)]
#[derive(Debug)]
pub struct UserTrapFrame {
    pub frame: InterruptFrame,
    pub esp: u32,
    pub ss: u32,
}

/// What a frame from ring 3 takes of a thread's kernel stack: every
/// trap from a program finds that stack empty, so its frame is always
/// this far below the top (`enter_user` builds one there).
pub const USER_FRAME: u32 = size_of::<UserTrapFrame>() as u32;
const _: () = assert!(USER_FRAME == 18 * 4);

/// The system call's vector.
pub const SYSCALL_VECTOR: u32 = 0x80;

global_asm!(
    ".macro ISR_NO_ERROR vector",
    "isr32_stub_\\vector:",
    "    push 0",
    "    push \\vector",
    "    jmp isr32_common",
    ".endm",
    ".macro ISR_ERROR vector",
    "isr32_stub_\\vector:",
    "    push \\vector",
    "    jmp isr32_common",
    ".endm",
    "",
    ".section .text",
    "ISR_NO_ERROR 0",  // #DE divide error
    "ISR_NO_ERROR 1",  // #DB debug
    "ISR_NO_ERROR 2",  //     non-maskable interrupt
    "ISR_NO_ERROR 3",  // #BP breakpoint
    "ISR_NO_ERROR 4",  // #OF overflow
    "ISR_NO_ERROR 5",  // #BR bound range exceeded
    "ISR_NO_ERROR 6",  // #UD invalid opcode
    "ISR_NO_ERROR 7",  // #NM device not available
    "ISR_ERROR    8",  // #DF double fault (error code always 0)
    "ISR_NO_ERROR 9",  //     coprocessor segment overrun (legacy)
    "ISR_ERROR    10", // #TS invalid TSS
    "ISR_ERROR    11", // #NP segment not present
    "ISR_ERROR    12", // #SS stack-segment fault
    "ISR_ERROR    13", // #GP general protection
    "ISR_ERROR    14", // #PF page fault
    "ISR_NO_ERROR 15", //     reserved
    "ISR_NO_ERROR 16", // #MF x87 floating point
    "ISR_ERROR    17", // #AC alignment check
    "ISR_NO_ERROR 18", // #MC machine check
    "ISR_NO_ERROR 19", // #XM SIMD floating point
    "ISR_NO_ERROR 20", // #VE virtualization
    "ISR_ERROR    21", // #CP control protection
    "ISR_NO_ERROR 22",
    "ISR_NO_ERROR 23",
    "ISR_NO_ERROR 24",
    "ISR_NO_ERROR 25",
    "ISR_NO_ERROR 26",
    "ISR_NO_ERROR 27",
    "ISR_NO_ERROR 28",
    "ISR_ERROR    29",
    "ISR_ERROR    30",
    "ISR_NO_ERROR 31",
    "",
    // Vectors 32-255: none pushes an error code. Each stub padded to
    // 16 bytes: stub n at isr32_irq_stubs + 16 * (n - 32).
    ".balign 16",
    "isr32_irq_stubs:",
    ".set isr32_vector, 32",
    ".rept 224",
    "    .balign 16",
    "    push 0",
    "    push isr32_vector",
    "    jmp isr32_common",
    "    .set isr32_vector, isr32_vector + 1",
    ".endr",
    "",
    // The common path. Rust's i686 code wants the stack 16-byte aligned
    // at a call: ebx (kept by the callee) holds the frame across it.
    "isr32_common:",
    // DS and ES as whole words, through eax (pushad has it): `push ds`
    // would be assembled as a 16-bit push.
    "    pushad",
    "    mov eax, ds",
    "    push eax",
    "    mov eax, es",
    "    push eax",
    "    mov eax, fs",
    "    push eax",
    "    mov eax, {kernel_data}",
    "    mov ds, eax",
    "    mov es, eax",
    "    mov eax, {kernel_percpu}",
    "    mov fs, eax",
    "    cld",
    "    mov ebx, esp",
    "    and esp, -16",
    "    sub esp, 12",
    "    push ebx",
    "    call {handler}",
    "    mov esp, ebx",
    // Back where the frame says: to the kernel, or to a program (a trap
    // from one, or `enter_user`'s first frame).
    ".global isr32_return",
    "isr32_return:",
    "    pop eax",
    "    mov fs, eax",
    "    pop eax",
    "    mov es, eax",
    "    pop eax",
    "    mov ds, eax",
    "    popad",
    "    add esp, 8",
    "    iretd",
    "",
    // The double fault's task (gdt.rs): the CPU switched to it, with its
    // own stack, the error code pushed there. It never returns.
    ".global isr32_double_fault_task",
    "isr32_double_fault_task:",
    "    and esp, -16",
    "    call {double_fault}",
    "    ud2",
    "",
    // The 32 exception stubs' addresses, for `init`.
    ".section .rodata",
    ".balign 4",
    "isr32_exception_stubs:",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "    .long isr32_stub_\\n",
    ".endr",
    handler = sym exception,
    double_fault = sym double_fault,
    kernel_data = const KERNEL_DATA as u32,
    kernel_percpu = const KERNEL_PERCPU as u32,
);

extern "C" {
    static isr32_exception_stubs: [u32; 32];
    static isr32_irq_stubs: u8;
    fn isr32_double_fault_task();
}

/// The double fault task's first instruction (gdt.rs puts it in the
/// task's EIP).
pub fn double_fault_task() -> usize {
    isr32_double_fault_task as *const () as usize
}

const NAMES: [&str; 32] = [
    "divide error (#DE)",
    "debug (#DB)",
    "non-maskable interrupt",
    "breakpoint (#BP)",
    "overflow (#OF)",
    "bound range exceeded (#BR)",
    "invalid opcode (#UD)",
    "device not available (#NM)",
    "double fault (#DF)",
    "coprocessor segment overrun",
    "invalid TSS (#TS)",
    "segment not present (#NP)",
    "stack-segment fault (#SS)",
    "general protection (#GP)",
    "page fault (#PF)",
    "reserved (15)",
    "x87 floating point (#MF)",
    "alignment check (#AC)",
    "machine check (#MC)",
    "SIMD floating point (#XM)",
    "virtualization (#VE)",
    "control protection (#CP)",
    "reserved (22)",
    "reserved (23)",
    "reserved (24)",
    "reserved (25)",
    "reserved (26)",
    "reserved (27)",
    "hypervisor injection (28)",
    "VMM communication (29)",
    "security (30)",
    "reserved (31)",
];

const NMI: u32 = 2;
const BREAKPOINT: u32 = 3;
const PAGE_FAULT: u32 = 14;

static BREAKPOINTS: AtomicU32 = AtomicU32::new(0);

/// How many breakpoints have been taken.
pub fn breakpoints() -> u32 {
    BREAKPOINTS.load(Ordering::Relaxed)
}

/// Every exception and interrupt lands here.
extern "C" fn exception(frame: &mut InterruptFrame) {
    // `push imm` takes 0x80 and above as 32-bit values; the low byte is
    // the vector either way.
    let vector = frame.vector & 0xFF;
    let from_user = frame.cs & 3 == 3;
    if from_user {
        // SAFETY: from ring 3, the CPU pushed the program's ESP and SS
        // above the frame: the whole of a `UserTrapFrame`.
        let user = unsafe { &mut *(frame as *mut InterruptFrame).cast::<UserTrapFrame>() };
        return from_program(user, vector);
    }
    if vector >= 32 {
        super::platform::handle_interrupt(vector as u8);
        return;
    }
    // Another CPU is stopping the machine (`stop_other_cpus`, k175-7):
    // its NMI stops this one here, quietly.
    if vector == NMI && super::smp::stopping() {
        super::halt_forever();
    }
    if vector == BREAKPOINT {
        BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        // eip is past the int3: the instruction after it, where the
        // `iretd` resumes.
        kprintln!("[cpu] breakpoint at {:#010x}", frame.eip.wrapping_sub(1));
        return;
    }
    fatal(frame, vector)
}

/// A trap from a program: an interrupt, a system call, or an exception -
/// a page to fill, or a rule broken, which ends the program (or runs its
/// handler), never the kernel.
fn from_program(user: &mut UserTrapFrame, vector: u32) {
    if vector == SYSCALL_VECTOR {
        system_call(user);
        crate::arch::disable_interrupts();
        return;
    }
    if vector >= 32 {
        // The profiler's sample (K140), where the timer found the program.
        if vector == u32::from(super::platform::TIMER_VECTOR) {
            crate::tracing::point(abi::trace::kind::SAMPLE, u64::from(user.frame.eip));
        }
        super::platform::handle_interrupt(vector as u8);
        // About to return to the program, perhaps long after: if it was
        // asked to end meanwhile, this is where it does.
        crate::signals::on_return(user);
        return;
    }
    // A program's breakpoint, under a debugger (K142): it stops at the
    // `int3`'s address (the CPU reports the one after it).
    if vector == BREAKPOINT && crate::debug::breakpoint(u64::from(user.frame.eip.wrapping_sub(1))) {
        crate::signals::on_return(user);
        return;
    }
    // Nothing at the address (error bit 0 clear) for a read or a write,
    // not an instruction fetch (bit 4); or a write to a page that is
    // there but read-only, still shared with its file: filled, or
    // copied, and the instruction runs again - as on x86_64.
    let code = user.frame.error_code;
    if vector == PAGE_FAULT && code & 16 == 0 && (code & 1 == 0 || code & 2 != 0) {
        match crate::process::fault_in(u64::from(read_cr2()), code & 2 != 0) {
            crate::process::Fault::Filled => {
                crate::signals::on_return(user);
                return;
            }
            crate::process::Fault::NotOurs => {}
            fault => {
                kprintln!("[process] page fault at {:#x} in user mode, for {:#x}", user.frame.eip, read_cr2());
                crate::process::out_of_memory(fault);
            }
        }
    }
    // The program broke a rule. If it catches the signal the fault
    // means, its handler runs; if not, it ends.
    if let Some(signal) = kernel64::i686::fault_signal(vector) {
        if let Some(entry) = crate::process::fault_signal(signal) {
            crate::signals::deliver(user, signal, entry);
            return;
        }
    }
    let name = NAMES.get(vector as usize).copied().unwrap_or("an unknown exception");
    let f = &user.frame;
    kprintln!("[process] {name} at {:#x} in user mode", f.eip);
    let what = if vector == PAGE_FAULT {
        let access = if code & 16 != 0 { "running" } else if code & 2 != 0 { "writing" } else { "reading" };
        let cause = if code & 1 != 0 { "not allowed" } else { "nothing there" };
        kprintln!("    address {:#x}: {cause}, {access}", read_cr2());
        alloc::format!("{name} at {:#x}, {access} {:#x}: {cause}", f.eip, read_cr2())
    } else {
        alloc::format!("{name} at {:#x}", f.eip)
    };
    let registers = [
        ("eip", u64::from(f.eip)),
        ("esp", u64::from(user.esp)),
        ("ebp", u64::from(f.ebp)),
        ("eflags", u64::from(f.eflags)),
        ("eax", u64::from(f.eax)),
        ("ebx", u64::from(f.ebx)),
        ("ecx", u64::from(f.ecx)),
        ("edx", u64::from(f.edx)),
        ("esi", u64::from(f.esi)),
        ("edi", u64::from(f.edi)),
        ("error", u64::from(code)),
    ];
    crate::process::report_current(&what, &registers, u64::from(user.esp));
    crate::process::kill_current(name);
}

/// `int 0x80`: the number in eax, in ebx the address of the six
/// arguments (u64s, abi::Arguments), the answer in edx:eax - and a
/// register message's (K251) in the block's words 1 to 5. Every other
/// register goes back as it came. A block that is not the program's
/// memory is the call's BadAddress, as a bad pointer argument is.
fn system_call(user: &mut UserTrapFrame) {
    // Interrupts in from here, as `dispatch` lets them in: the copy may
    // wait for a page.
    crate::arch::enable_interrupts();
    let number = u64::from(user.frame.eax);
    let block = u64::from(user.frame.ebx);
    let mut args = match crate::process::copy_from_user(block, kernel64::i686::ARGUMENTS_SIZE) {
        Ok(bytes) => kernel64::i686::arguments(&bytes),
        Err(error) => {
            set_answer(user, abi::encode(Err(error)));
            crate::signals::deliver_pending(user);
            return;
        }
    };
    if number == abi::call::SIGNAL_RETURN {
        // Every register from the context; then, as below, the end of a
        // system call - where another signal may be waiting.
        crate::signals::return_from(user, args[0]);
        crate::signals::on_return(user);
        return;
    }
    // A register message's answer (K251) goes back into the block.
    let answer = crate::syscall::dispatch_block(number, block, &mut args);
    set_answer(user, answer);
    crate::signals::deliver_pending(user);
}

fn set_answer(user: &mut UserTrapFrame, answer: u64) {
    (user.frame.eax, user.frame.edx) = (answer as u32, (answer >> 32) as u32);
}

/// The flags a program may set, and its context may give it back: the
/// arithmetic ones, the direction flag and alignment check - nothing
/// that changes privilege (IOPL) or traps - with interrupts on (and bit
/// 1, which always reads as 1). x86_64's mask.
pub const fn user_flags(flags: u32) -> u32 {
    (flags & USER_FLAGS) | INTERRUPTS_ON | 0x2
}

const USER_FLAGS: u32 = 0x8D5 | 0x400 | 0x40000;
const INTERRUPTS_ON: u32 = 0x200;

/// A program's registers as a signal's context, and back (k175-6a's
/// places, which debug reads): eax, ebx, ecx, edx, esi, edi and ebp in
/// x86_64's first seven slots, zero-extended; the rest 0. A handler is
/// entered with the signal in eax and the context's address in edx, the
/// stack pointer at the context (libc's `__taaj_signal_entry` for i686).
impl crate::signals::UserFrame for UserTrapFrame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        let f = &self.frame;
        kernel64::i686::registers_to_context(&mut context, [f.eax, f.ebx, f.ecx, f.edx, f.esi, f.edi, f.ebp], self.esp, f.eip, f.eflags);
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        let (r, esp, eip, eflags) = kernel64::i686::context_to_registers(context);
        let f = &mut self.frame;
        (f.eax, f.ebx, f.ecx, f.edx, f.esi, f.edi, f.ebp) = (r[0], r[1], r[2], r[3], r[4], r[5], r[6]);
        self.esp = esp;
        f.eip = eip;
        f.eflags = user_flags(eflags);
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.frame.eip = entry as u32;
        self.esp = stack as u32;
        self.frame.eax = signal as u32;
        self.frame.edx = context as u32;
    }

    fn stack(&self) -> u64 {
        u64::from(self.esp)
    }

    fn pc(&self) -> u64 {
        u64::from(self.frame.eip)
    }

    // No single-step for programs on i686 yet: debug.rs's STEP answers
    // UnknownCall here, so nothing asks for one.
    fn set_step(&mut self, _on: bool) {}
}

fn read_cr2() -> u32 {
    let address: u32;
    // SAFETY: reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
    address
}

/// A fault in the kernel: what, where, the registers; then the kernel
/// stops.
fn fatal(frame: &InterruptFrame, vector: u32) -> ! {
    let what = NAMES.get(vector as usize).copied().unwrap_or("an interrupt nothing asked for");
    kprintln!();
    kprintln!("*** EXCEPTION {vector}: {what}, error code {:#x}", frame.error_code);
    kprintln!(
        "    eip {:#010x}  cs {:#06x}  eflags {:#010x}  (ring {})",
        frame.eip,
        frame.cs,
        frame.eflags,
        frame.cs & 3
    );
    if vector == PAGE_FAULT {
        let address = read_cr2();
        let code = frame.error_code;
        kprintln!(
            "    address {address:#010x}: {}, {}, {}{}{}",
            if code & 1 != 0 { "a protection violation" } else { "not present" },
            if code & 2 != 0 { "writing" } else { "reading" },
            if code & 4 != 0 { "ring 3" } else { "ring 0" },
            if code & 16 != 0 { ", fetching an instruction" } else { "" },
            if crate::mm::is_stack_guard(u64::from(address)) { " (a kernel stack's guard page)" } else { "" }
        );
    }
    kprintln!(
        "    eax {:#010x}  ebx {:#010x}  ecx {:#010x}  edx {:#010x}",
        frame.eax,
        frame.ebx,
        frame.ecx,
        frame.edx
    );
    kprintln!(
        "    esi {:#010x}  edi {:#010x}  ebp {:#010x}  esp {:#010x}",
        frame.esi,
        frame.edi,
        frame.ebp,
        // The interrupted code's ESP, in ring 0: just above the CPU's
        // three words (pushad saw it below the stub's two and those).
        frame.esp_pushed + 5 * 4
    );
    panic!("unhandled {what} at {:#010x} in the kernel", frame.eip);
}

/// The double fault's task (gdt.rs): the kernel's stack ran out, most
/// often - the page fault on its guard could not push its frame - so
/// this runs on a stack of its own, says where the CPU was, and stops.
extern "C" fn double_fault() -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU stops after the report; a lock someone held will
    // never be released.
    unsafe { crate::console::break_lock() };
    let (eip, esp) = super::gdt::interrupted_task();
    let address = read_cr2();
    kprintln!();
    kprintln!("*** EXCEPTION 8: double fault (#DF), on its own task's stack");
    kprintln!("    the CPU was at eip {eip:#010x}, esp {esp:#010x}; the last page fault's address {address:#010x}");
    if crate::mm::is_stack_guard(u64::from(address)) || crate::mm::is_stack_guard(u64::from(esp)) {
        kprintln!("    kernel stack overflow (hit a stack's guard page)");
    }
    crate::arch::halt_forever()
}

/// Drops to ring 3 at `entry` (k175-6b's convention): the program's
/// stack pointer `stack` (its top - ENTRY_STACK_GAP), the two arguments
/// written there as if `_start` had been called with two u64s - [esp]
/// 0 for the return address, [esp + 4] `first`, [esp + 12] `second`.
/// Every general register 0, DS and ES the flat user segment, FS null,
/// GS the thread pointer's (the switch to this thread loaded it). The frame is
/// made where a program's trap would leave one, at the top of the
/// thread's kernel stack, and taken by the common way out.
///
/// # Safety
/// The current address space must be the program's, and
/// `set_kernel_stack` must have named this thread's kernel stack.
pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
    debug_assert!(!step, "i686 cannot single-step a program yet");
    if crate::process::copy_to_user(stack, &kernel64::i686::entry_words(first, second)).is_err() {
        crate::process::kill_current("no memory for its first stack page");
    }
    let top = super::gdt::kernel_stack() as u32;
    assert!(top != 0, "a program started on a thread without a kernel stack of its own");
    let flags = user_flags(0);
    // SAFETY: the caller's promise; the frame is built at the top of the
    // stack this code runs on, from registers only - whatever was there
    // is abandoned, never needed again.
    unsafe {
        asm!(
            "cli",
            "mov esp, eax",
            "push {ss}",
            "push ecx",          // the program's stack pointer
            "push edx",          // eflags
            "push {cs}",
            "push edi",          // eip
            "push 0",            // the error code's place
            "push 0",            // the vector's
            "xor eax, eax",
            "push eax", "push eax", "push eax", "push eax", // pushad's eax, ecx, edx, ebx
            "push eax", "push eax", "push eax", "push eax", // esp, ebp, esi, edi
            "push {ss}",         // ds
            "push {ss}",         // es
            "push 0",            // fs: null, as a program finds it
            "xor ecx, ecx",
            "xor edx, edx",
            "xor edi, edi",
            "jmp isr32_return",
            ss = const USER_DATA as u32,
            cs = const USER_CODE as u32,
            in("eax") top,
            in("ecx") stack as u32,
            in("edx") flags,
            in("edi") entry as u32,
            options(noreturn),
        )
    }
}

/// The IDT: 256 eight-byte gates.
struct Table(UnsafeCell<[u64; 256]>);

// SAFETY: written once by `init`, on one CPU, before anything reads it;
// then only the CPU reads it.
unsafe impl Sync for Table {}

static IDT: Table = Table(UnsafeCell::new([0; 256]));

/// A 32-bit interrupt gate (present, ring 0, type 0xE: interrupts off on
/// entry) to `handler` in the kernel's code segment.
const fn gate(handler: u32) -> u64 {
    let handler = handler as u64;
    (handler & 0xFFFF) | (KERNEL_CODE as u64) << 16 | 0x8E00 << 32 | (handler >> 16) << 48
}

/// The same, ring 3 may raise it with `int` (DPL 3): the system call's.
const fn user_gate(handler: u32) -> u64 {
    gate(handler) | 0x6000 << 32
}

/// A task gate (present, ring 0, type 5) to the TSS `selector` names:
/// the double fault's.
const fn task_gate(selector: u16) -> u64 {
    (selector as u64) << 16 | 0x8500 << 32
}

const _: () = assert!(gate(0x8012_3456) == 0x8012_8E00_0008_3456);
const _: () = assert!(user_gate(0x8012_3456) == 0x8012_EE00_0008_3456);
const _: () = assert!(task_gate(0x38) == 0x0000_8500_0038_0000);
const DOUBLE_FAULT: usize = 8;

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u32,
}

/// Fills the IDT and loads it.
///
/// # Safety
/// Once, on the boot CPU, interrupts disabled, after the GDT (`gdt::init`).
pub unsafe fn init() {
    // SAFETY: the caller's promise: nothing reads the table yet.
    let table = unsafe { &mut *IDT.0.get() };
    // SAFETY: the stubs' table and the first stub are static, in .rodata
    // and .text.
    let (exceptions, first) = unsafe { (&*&raw const isr32_exception_stubs, &raw const isr32_irq_stubs as u32) };
    for (vector, entry) in table.iter_mut().enumerate() {
        let handler = match exceptions.get(vector) {
            Some(&stub) => stub,
            None => first + 16 * (vector as u32 - 32),
        };
        *entry = match vector {
            DOUBLE_FAULT => task_gate(DOUBLE_FAULT_TSS),
            v if v == SYSCALL_VECTOR as usize => user_gate(handler),
            _ => gate(handler),
        };
    }
    // SAFETY: filled just now.
    unsafe { load() };
}

/// Loads the IDT on the CPU this runs on: the one table every CPU
/// shares (k175-7: the other CPUs load it as they start).
///
/// # Safety
/// After `init` (on the boot CPU), and after this CPU's GDT is loaded.
pub unsafe fn load() {
    let pointer = Pointer { limit: (size_of::<[u64; 256]>() - 1) as u16, base: IDT.0.get() as u32 };
    // SAFETY: a well-formed table that lives for ever.
    unsafe { asm!("lidt [{}]", in(reg) &raw const pointer, options(nostack)) };
}
