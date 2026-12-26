//! Exceptions on ARMv7-A: the vector table, every entry's common frame,
//! the system call, a program's faults and the kernel's (K175,
//! k175-armv7-1).
//!
//! ARMv7 has eight vectors (VBAR, 32-byte aligned) and a mode for each
//! kind of exception, with its own banked sp, lr and SPSR: IRQ, abort
//! (data and prefetch), undefined, and supervisor - which is the
//! kernel's own mode, and where `svc` lands. Every entry here comes to
//! supervisor mode at once and builds one frame on the supervisor
//! stack, Linux's way with ARMv6's instructions:
//!
//! ```text
//!   sub lr, lr, #n      the return address (each kind's offset)
//!   srsdb sp!, #0x13    that and the mode's SPSR, onto the SVC stack
//!   cps #0x13           to supervisor mode
//!   ...                 the program's sp and lr (stm ^), r0-r12, lr_svc
//! ```
//!
//! so the IRQ, abort and undefined modes' own stacks are never used.
//! The frame (`Frame`, 80 bytes) is the same for every kind, and so is
//! the way out: r0-r12 and lr_svc back, the user sp and lr (ldm ^),
//! then `rfeia` - pc and CPSR at once, which also returns to user mode.
//!
//! A trap from a program finds the supervisor stack pointer at the top
//! of its thread's kernel stack: a program is entered by the same way
//! out, from a frame at the very top of that stack (`enter_user`), and
//! every trap takes off what it put on. A switch to another thread
//! happens inside `trap`, on that stack, and comes back to it. So,
//! unlike the PC's TSS or RISC-V's sscratch, nothing need say where the
//! kernel stack is: the banked sp_svc is it.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::armv7::{fault, regs, user};

/// What every entry saves, low address first.
#[repr(C)]
pub struct Frame {
    pub r: [u32; 13],
    /// Supervisor mode's lr when the trap came (the kernel's own, when it
    /// was the kernel that was interrupted).
    pub lr_svc: u32,
    /// The program's sp and lr (user mode's banked registers).
    pub sp_usr: u32,
    pub lr_usr: u32,
    /// Which vector (`kind`).
    pub kind: u32,
    /// The supervisor stack pointer before the trap.
    pub sp_svc: u32,
    /// Where to go back to, and the CPSR there (srs's two words).
    pub pc: u32,
    pub cpsr: u32,
}

pub const FRAME: usize = core::mem::size_of::<Frame>();
const _: () = assert!(FRAME == 80 && FRAME % 8 == 0);
const _: () = assert!(core::mem::offset_of!(Frame, kind) == 64 && core::mem::offset_of!(Frame, pc) == 72);

/// The vectors, as `Frame::kind` names them.
pub mod kind {
    pub const UNDEFINED: u32 = 1;
    pub const SVC: u32 = 2;
    pub const PREFETCH_ABORT: u32 = 3;
    pub const DATA_ABORT: u32 = 4;
    pub const RESERVED: u32 = 5;
    pub const IRQ: u32 = 6;
    pub const FIQ: u32 = 7;
    pub const RESET: u32 = 8;

    pub fn name(kind: u32) -> &'static str {
        match kind {
            UNDEFINED => "undefined instruction",
            SVC => "supervisor call",
            PREFETCH_ABORT => "prefetch abort",
            DATA_ABORT => "data abort",
            IRQ => "IRQ",
            FIQ => "FIQ",
            RESET => "reset",
            _ => "reserved vector",
        }
    }
}

/// The instruction the breakpoint check runs: permanently undefined
/// (`udf #0xFE`, A32), the kernel's own.
const BREAKPOINT_IMMEDIATE: u32 = 0xFE;
const BREAKPOINT_INSTRUCTION: u32 = 0xE7F0_00F0 | (BREAKPOINT_IMMEDIATE & 0xFFF0) << 4 | (BREAKPOINT_IMMEDIATE & 0xF);

global_asm!(
    r#"
    .section .text.vectors, "ax"
    .arm
    .balign 32
    .global vector_table
vector_table:
    b       .Lreset
    b       .Lundefined
    b       .Lsvc
    b       .Lprefetch
    b       .Ldata
    b       .Lreserved
    b       .Lirq
    b       .Lfiq

    // The return address's offset from lr, per kind (ARM DDI 0406C,
    // B1.8.3): data abort lr - 8 (the instruction again), prefetch
    // abort and IRQ lr - 4; undefined and SVC lr itself (the next
    // instruction: `trap` steps back for a report).
    .macro TRAP kind, adjust
    .if \adjust
    sub     lr, lr, #\adjust
    .endif
    srsdb   sp!, #0x13
    cps     #0x13
    sub     sp, sp, #8
    stmdb   sp, {{sp, lr}}^
    sub     sp, sp, #8
    push    {{r0-r12, lr}}
    mov     r0, #\kind
    b       .Lcommon
    .endm

.Lreset:     TRAP {reset}, 0
.Lundefined: TRAP {undefined}, 0
.Lsvc:       TRAP {svc}, 0
.Lprefetch:  TRAP {prefetch}, 4
.Ldata:      TRAP {data}, 8
.Lreserved:  TRAP {reserved}, 0
.Lirq:       TRAP {irq}, 4
.Lfiq:       TRAP {fiq}, 4

.Lcommon:
    str     r0, [sp, #64]
    add     r1, sp, #{frame}
    str     r1, [sp, #68]
    mov     r4, sp
    bic     sp, sp, #7
    mov     r0, r4
    bl      {trap}
    cpsid   i
    // r4: the frame - kept across `trap` by the calling convention,
    // and by a switch to another thread and back.
    .global trap_return
trap_return:
    mov     sp, r4
    clrex
    pop     {{r0-r12, lr}}
    ldmia   sp, {{sp, lr}}^
    nop
    add     sp, sp, #16
    rfeia   sp!

    // enter_frame(frame, top): a program's first frame, copied from
    // `frame` to the top of its thread's kernel stack, then taken as
    // every trap's way out (`enter_user`). The copy is here, after the
    // frame is whole, and backwards (`frame` is below the top): the
    // callers' frames - which the arguments it was made from were in -
    // may be where it goes.
    .global enter_frame
enter_frame:
    cpsid   i
    sub     r4, r1, #{frame}
    add     r0, r0, #{frame}
2:  ldr     r2, [r0, #-4]!
    str     r2, [r1, #-4]!
    cmp     r1, r4
    bne     2b
    b       trap_return

    // exception_round_trip(out: *mut [u32; 13]): a known value in each
    // of r0 to r12, the breakpoint, and what they hold after.
    .global exception_round_trip
exception_round_trip:
    push    {{r4-r11, lr}}
    push    {{r0}}
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12
    movw    r\n, #0xA00 + \n
    .endr
    .inst   {breakpoint}
    push    {{r0-r12}}
    ldr     r0, [sp, #52]
    mov     r1, sp
    mov     r2, #13
1:  ldr     r3, [r1], #4
    str     r3, [r0], #4
    subs    r2, r2, #1
    bne     1b
    add     sp, sp, #56
    pop     {{r4-r11, pc}}

    // interrupt_round_trip(ticks: *const u32, wait: u32, out: *mut [u32; 12]):
    // a known value in r0 to r11 while the count's low word at `ticks`
    // goes up `wait` times - interrupts, each saving and restoring
    // everything - then what they hold. lr and r12 run the loop.
    .global interrupt_round_trip
interrupt_round_trip:
    push    {{r4-r11, lr}}
    push    {{r2}}
    mov     lr, r0
    ldr     r12, [lr]
    add     r12, r12, r1
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11
    movw    r\n, #0xA00 + \n
    .endr
2:  push    {{r0}}
    ldr     r0, [lr]
    cmp     r0, r12
    pop     {{r0}}
    blo     2b
    push    {{r0-r11}}
    ldr     r0, [sp, #48]
    mov     r1, sp
    mov     r2, #12
3:  ldr     r3, [r1], #4
    str     r3, [r0], #4
    subs    r2, r2, #1
    bne     3b
    add     sp, sp, #52
    pop     {{r4-r11, pc}}
"#,
    reset = const kind::RESET,
    undefined = const kind::UNDEFINED,
    svc = const kind::SVC,
    prefetch = const kind::PREFETCH_ABORT,
    data = const kind::DATA_ABORT,
    reserved = const kind::RESERVED,
    irq = const kind::IRQ,
    fiq = const kind::FIQ,
    frame = const FRAME,
    trap = sym trap,
    breakpoint = const BREAKPOINT_INSTRUCTION,
);

extern "C" {
    fn enter_frame(frame: *const Frame, top: u32) -> !;
    fn exception_round_trip(out: *mut [u32; 13]);
    fn interrupt_round_trip(ticks: *const u32, wait: u32, out: *mut [u32; 12]);
}

static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Runs the breakpoint with a known value in each of r0 to r12; how
/// many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u32; 13];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps what the calling convention asks, and
    // writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u32).count() as u64
}

/// Waits, with a known value in each of r0 to r11, for `wait` more
/// interrupts counted at `ticks`; how many registers came back
/// different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u32) -> u64 {
    let mut out = [0u32; 12];
    // SAFETY: as `round_trip`; the counter's low word is read (the
    // little-endian u64's first), never written.
    unsafe { interrupt_round_trip(ticks.as_ptr() as *const u32, wait, &mut out) };
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u32).count() as u64
}

impl Frame {
    /// Whether the trap came from a program (the saved CPSR's mode).
    pub fn from_program(&self) -> bool {
        self.cpsr & regs::MODE_MASK == regs::MODE_USER
    }

    /// The address of the instruction that trapped: `pc` less what the
    /// entry left it past (an undefined instruction's and an `svc`'s lr
    /// is the next one; the aborts' entries stepped back already).
    fn faulting_pc(&self) -> u32 {
        let step = if self.cpsr & regs::CPSR_T != 0 { 2 } else { 4 };
        match self.kind {
            kind::UNDEFINED | kind::SVC => self.pc.wrapping_sub(step),
            _ => self.pc,
        }
    }
}

/// The fault status and address registers of the abort being handled.
fn data_fault() -> (u32, u32) {
    let (status, address): (u32, u32);
    // SAFETY: reading DFSR and DFAR.
    unsafe {
        asm!("mrc p15, 0, {}, c5, c0, 0", out(reg) status, options(nomem, nostack, preserves_flags));
        asm!("mrc p15, 0, {}, c6, c0, 0", out(reg) address, options(nomem, nostack, preserves_flags));
    }
    (status, address)
}

fn prefetch_fault() -> (u32, u32) {
    let (status, address): (u32, u32);
    // SAFETY: reading IFSR and IFAR.
    unsafe {
        asm!("mrc p15, 0, {}, c5, c0, 1", out(reg) status, options(nomem, nostack, preserves_flags));
        asm!("mrc p15, 0, {}, c6, c0, 2", out(reg) address, options(nomem, nostack, preserves_flags));
    }
    (status, address)
}

/// Every exception, after the entry saved the frame.
extern "C" fn trap(frame: &mut Frame) {
    if frame.kind == kind::IRQ {
        // The profiler's sample (K140), as on the other CPUs.
        crate::tracing::point(abi::trace::kind::SAMPLE, u64::from(frame.pc));
        super::interrupt();
        if frame.from_program() {
            crate::signals::on_return(frame);
        }
        return;
    }
    if frame.from_program() {
        return from_program(frame);
    }
    if frame.kind == kind::UNDEFINED {
        // SAFETY: the instruction just run: code, mapped and readable.
        let instruction = unsafe { (frame.faulting_pc() as *const u32).read_volatile() };
        if instruction == BREAKPOINT_INSTRUCTION && frame.cpsr & regs::CPSR_T == 0 {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    fatal(frame)
}

/// A program's exception: a system call, a page to fill, or a rule
/// broken - which ends the program (or runs its handler), never the
/// kernel.
fn from_program(frame: &mut Frame) {
    if frame.kind == kind::SVC {
        system_call(frame);
        crate::arch::disable_interrupts();
        return;
    }
    let (fsr, address, write) = match frame.kind {
        kind::DATA_ABORT => {
            let (fsr, address) = data_fault();
            (fsr, address, fsr & fault::WRITE != 0)
        }
        kind::PREFETCH_ABORT => {
            let (fsr, address) = prefetch_fault();
            (fsr, address, false)
        }
        _ => (0, 0, false),
    };
    let what = fault::kind(fsr);
    // A program's breakpoint under a debugger (K142) is the debugger's;
    // a `bkpt` is a prefetch abort with a debug event.
    if frame.kind == kind::PREFETCH_ABORT && what == fault::Kind::Debug && crate::debug::breakpoint(u64::from(frame.pc)) {
        crate::signals::on_return(frame);
        return;
    }
    // Nothing at the address for a read or a write, or a write to a page
    // that is there but still shared with its file: filled, or copied,
    // and the instruction runs again. Not for fetching instructions.
    if frame.kind == kind::DATA_ABORT && fault::may_fill(what) {
        crate::arch::enable_interrupts();
        let filled = crate::process::fault_in(u64::from(address), write);
        crate::arch::disable_interrupts();
        match filled {
            crate::process::Fault::Filled => {
                crate::signals::on_return(frame);
                return;
            }
            crate::process::Fault::NotOurs => {}
            fault => {
                kprintln!("[process] data abort at {:#x} in user mode, for {:#x}", frame.pc, address);
                crate::process::out_of_memory(fault);
            }
        }
    }
    let signal = match frame.kind {
        kind::UNDEFINED => Some(abi::signal::SIGILL),
        kind::DATA_ABORT | kind::PREFETCH_ABORT => fault::signal(what),
        _ => None,
    };
    if let Some(signal) = signal {
        if let Some(entry) = crate::process::fault_signal(signal) {
            crate::signals::deliver(frame, signal, entry);
            return;
        }
    }
    let name = kind::name(frame.kind);
    let pc = frame.faulting_pc();
    kprintln!("[process] {name} at {pc:#x} in user mode");
    let what = match frame.kind {
        kind::DATA_ABORT | kind::PREFETCH_ABORT => {
            let access = if frame.kind == kind::PREFETCH_ABORT { "running" } else if write { "writing" } else { "reading" };
            kprintln!("    address {address:#x}: {}, {access} (status {fsr:#x}); sp {:#x}, lr {:#x}", fault::name(what), frame.sp_usr, frame.lr_usr);
            alloc::format!("{name} at {pc:#x}, {access} {address:#x}: {}", fault::name(what))
        }
        _ => alloc::format!("{name} at {pc:#x}"),
    };
    let mut registers = [("", 0u64); 17];
    registers[0] = ("pc", u64::from(pc));
    registers[1] = ("sp", u64::from(frame.sp_usr));
    registers[2] = ("lr", u64::from(frame.lr_usr));
    registers[3] = ("cpsr", u64::from(frame.cpsr));
    for n in 0..13 {
        registers[4 + n] = (NAMES[n], u64::from(frame.r[n]));
    }
    crate::process::report_current(&what, &registers, u64::from(frame.sp_usr));
    crate::process::kill_current(name);
}

/// `svc #0`: the number in r7, the six u64 arguments in a block at r0
/// (abi::Arguments, k175-1's convention), the answer in r1:r0 - and a
/// register message's (K251) in the block's words 1 to 5. Every other
/// register comes back as it was.
fn system_call(frame: &mut Frame) {
    // Interrupts in from here, as `dispatch` lets them in: the copy may
    // wait for a page.
    crate::arch::enable_interrupts();
    let number = u64::from(frame.r[7]);
    let block = u64::from(frame.r[0]);
    let mut args = match crate::process::copy_from_user(block, user::ARGUMENTS_SIZE) {
        Ok(bytes) => user::arguments(&bytes),
        Err(error) => {
            set_answer(frame, abi::encode(Err(error)));
            crate::signals::deliver_pending(frame);
            return;
        }
    };
    if number == abi::call::SIGNAL_RETURN {
        crate::signals::return_from(frame, args[0]);
        crate::signals::on_return(frame);
        return;
    }
    // A register message's answer (K251) goes back into the block.
    let answer = crate::syscall::dispatch_block(number, block, &mut args);
    set_answer(frame, answer);
    crate::signals::deliver_pending(frame);
}

fn set_answer(frame: &mut Frame, answer: u64) {
    (frame.r[0], frame.r[1]) = user::answer(answer);
}

/// A program's registers as a signal's context, and back
/// (`kernel64::armv7::user`'s places). A handler is entered with the
/// signal in r0 and the context's address in r1, the stack pointer at
/// the context.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        user::registers_to_context(&mut context, &self.r, self.sp_usr, self.lr_usr, self.pc, self.cpsr);
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        let (r, sp, lr, pc, cpsr) = user::context_to_registers(context);
        self.r = r;
        self.sp_usr = sp;
        self.lr_usr = lr;
        self.pc = pc;
        self.cpsr = user::user_cpsr(self.cpsr, cpsr);
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        let (pc, state) = user::entry_state(entry as u32);
        self.pc = pc;
        self.cpsr = self.cpsr & !regs::CPSR_T | state & regs::CPSR_T;
        self.sp_usr = stack as u32;
        self.r[0] = signal as u32;
        self.r[1] = context as u32;
    }

    fn stack(&self) -> u64 {
        u64::from(self.sp_usr)
    }

    // No single step a program can be given here yet: the debug
    // registers' mismatch breakpoints are a later step. debug.rs's STEP
    // answers UnknownCall for ARMv7.
    fn set_step(&mut self, _on: bool) {}
}

/// Starts a program: at `top`, the top of this thread's kernel stack,
/// the frame a program would have left had it trapped at its first
/// instruction - every register 0 but r0-r3 (the two u64 arguments),
/// sp, pc and the CPSR (user mode, interrupts on) - and the way out
/// from it. Whatever was on this stack is abandoned.
///
/// The frame is made here, and copied to the top only by `enter_frame`:
/// a thread's first frames are shallow, and the arguments - some of
/// them on the stack, in the callers' frames - can be in the top 80
/// bytes. Written there field by field, the compiler read `stack` after
/// it had written over it, and a new thread started with sp 0 (the
/// first init boot: logd, packages, settingsd and init killed).
///
/// # Safety
/// The current address space must map `entry` and the stack for
/// programs; `top` must be this thread's kernel stack's top.
pub unsafe fn enter_user(top: u64, entry: u64, stack: u64, first: u64, second: u64) -> ! {
    let (pc, cpsr) = user::entry_state(entry as u32);
    let r = user::entry_registers(first, second);
    let at = top as usize - FRAME;
    let mut regs = [0u32; 13];
    regs[..4].copy_from_slice(&r);
    let frame = core::hint::black_box(Frame { r: regs, lr_svc: 0, sp_usr: stack as u32, lr_usr: 0, kind: 0, sp_svc: top as u32, pc, cpsr });
    // The copy runs backwards: right only if the frame is below where
    // it goes (this function is several calls below the top).
    assert!((&raw const frame as usize) <= at, "enter_user's frame is above the top frame");
    // SAFETY: the top FRAME bytes of this thread's kernel stack, which
    // only abandoned frames use; then the way out of a trap from it.
    unsafe { enter_frame(&frame, top as u32) }
}

/// A fault in the kernel: what, where, the registers, how it got there;
/// then the kernel stops.
fn fatal(frame: &Frame) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    let name = kind::name(frame.kind);
    kprintln!();
    kprintln!("[cpu] {name} in the kernel at {:#x} ({} mode, CPSR {:#x})", frame.faulting_pc(), regs::mode_name(frame.cpsr), frame.cpsr);
    let fault = match frame.kind {
        kind::DATA_ABORT => Some(data_fault()),
        kind::PREFETCH_ABORT => Some(prefetch_fault()),
        _ => None,
    };
    if let Some((fsr, address)) = fault {
        let in_guard = crate::mm::is_stack_guard(u64::from(address)) || {
            let guard = crate::mm::kernel_layout().stack_guard;
            (guard..guard + kernel64::memory::addr::PAGE_SIZE).contains(&u64::from(address))
        };
        kprintln!(
            "    address {address:#x}: {} (status {fsr:#x}, {}){}",
            fault::name(fault::kind(fsr)),
            if fsr & fault::WRITE != 0 && frame.kind == kind::DATA_ABORT { "writing" } else { "reading" },
            if in_guard { " - a stack's guard page: the stack overflowed" } else { "" }
        );
    }
    for row in (0..13).step_by(4) {
        let mut line = alloc::string::String::new();
        for n in row..(row + 4).min(13) {
            line.push_str(&alloc::format!("  {:>3} {:#010x}", NAMES[n], frame.r[n]));
        }
        kprintln!("  {line}");
    }
    kprintln!("     sp {:#010x}   lr {:#010x}", frame.sp_svc, frame.lr_svc);
    crate::backtrace::report(Some(u64::from(frame.faulting_pc())), Some(u64::from(frame.lr_svc)), u64::from(frame.r[11]));
    crate::arch::halt_forever()
}

const NAMES: [&str; 13] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12"];
