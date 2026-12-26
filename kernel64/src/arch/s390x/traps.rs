//! Interruptions: everything that takes the CPU from what it was doing
//! to the kernel.
//!
//! s390x has six classes - restart, external, SVC, program, machine
//! check, I/O - each with its new PSW in the lowcore. The CPU stores
//! where it was (the old PSW) and the details (codes, the address at
//! fault) in the lowcore, and loads the new PSW: here, every one is the
//! kernel's (translation on through the home space, control register
//! 13, the kernel's own tables; every interruption masked) at one of the
//! entries below. Nothing else changes: all 16 registers are still the
//! interrupted code's.
//!
//! So an entry's first instruction stores them all in the lowcore's save
//! area, reached by displacement alone: the kernel's tables map the
//! lowcore at virtual 0 (mmu.rs; the boot tables too). Then the frame
//! goes on the stack - the thread's kernel stack (lowcore `KERNEL_STACK`)
//! if a program was interrupted, the same stack if the kernel was - the
//! registers, the old PSW and the details copied there, and Rust is
//! called with it. The way back copies the frame's PSW to the lowcore's
//! `RETURN_PSW`, loads the 16 registers and `lpswe`s it: `lpswe` reaches
//! only 4 KiB from base 0, the reason the lowcore must be at 0 (QEMU
//! 10.2 has no `lpswey`).
//!
//! Programs run on their own tables (control register 1, the primary
//! space), which never map the lowcore: the kernel reaches a program's
//! memory only through its frames (process.rs's copies), never through
//! the program's addresses.
//!
//! # The wait state
//!
//! The idle loop loads a wait PSW with I/O and external interruptions
//! let in (mod.rs, `halt_masked`). The old PSW of what wakes it is that
//! wait PSW: the entry takes its wait bit off and masks the
//! interruptions again, so the idle loop goes on after its `lpswe`,
//! masked, as the other CPUs' `wfi` does.
//!
//! # A stack that has run out
//!
//! As on RISC-V: an interruption of the kernel with the stack pointer in
//! the bottom two pages of a stack slot is handled on a stack of its
//! own, to say what happened.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::memory::addr::PAGE_SIZE;
use kernel64::s390x::{class, lowcore, program, psw, teid};

use crate::mm::STACK_SLOT;

/// As RISC-V's: the guard and the page above it, a power of two.
pub const OVERFLOW_MARGIN: u64 = {
    let two_pages = 2 * PAGE_SIZE;
    if two_pages <= STACK_SLOT / 2 { two_pages } else { STACK_SLOT / 2 }
};
const OVERFLOW_MASK: u64 = (STACK_SLOT - 1) & !(OVERFLOW_MARGIN - 1);
const _: () = assert!(OVERFLOW_MARGIN.is_power_of_two() && STACK_SLOT.is_power_of_two());
const _: () = assert!(OVERFLOW_MASK < 1 << 31);

/// What the entry saves: r0 to r15 as they were, the old PSW, the class,
/// and the lowcore's details from 0x80 (the codes, the address at fault,
/// the I/O words).
#[repr(C)]
pub struct Frame {
    pub r: [u64; 16],
    pub mask: u64,
    pub address: u64,
    pub class: u64,
    pub details: [u8; DETAILS],
}

const DETAILS: usize = 72;
const _: () = assert!((lowcore::DETAILS_END - lowcore::DETAILS_START) as usize <= DETAILS);
const FRAME: usize = core::mem::size_of::<Frame>();
const _: () = assert!(FRAME == 224 && FRAME % 8 == 0);
/// The register save area every s390x function may use in its caller's
/// frame: the entry leaves one below the frame for `trap`.
const SAVE: u64 = 160;
const OFF_MASK: u64 = SAVE + 128;
const OFF_ADDRESS: u64 = SAVE + 136;
const OFF_CLASS: u64 = SAVE + 144;
const OFF_DETAILS: u64 = SAVE + 152;

impl Frame {
    fn half(&self, place: u64) -> u16 {
        let at = (place - lowcore::DETAILS_START) as usize;
        u16::from_be_bytes([self.details[at], self.details[at + 1]])
    }

    fn word(&self, place: u64) -> u32 {
        let at = (place - lowcore::DETAILS_START) as usize;
        u32::from_be_bytes(self.details[at..at + 4].try_into().expect("four bytes"))
    }

    fn double(&self, place: u64) -> u64 {
        let at = (place - lowcore::DETAILS_START) as usize;
        u64::from_be_bytes(self.details[at..at + 8].try_into().expect("eight bytes"))
    }

    pub fn external_code(&self) -> u16 {
        self.half(lowcore::EXTERNAL_CODE)
    }

    pub fn external_parameter(&self) -> u32 {
        self.word(lowcore::EXTERNAL_PARAMETER)
    }

    pub fn program_code(&self) -> u16 {
        self.half(lowcore::PROGRAM_CODE)
    }

    /// The interrupted instruction's length in bytes (2, 4 or 6): the
    /// length code's bits 13-14 of the halfword.
    pub fn program_length(&self) -> u64 {
        u64::from(self.half(lowcore::PROGRAM_LENGTH) & 0x6)
    }

    pub fn translation(&self) -> u64 {
        self.double(lowcore::TRANSLATION)
    }

    pub fn subchannel(&self) -> u32 {
        self.word(lowcore::SUBCHANNEL_ID)
    }

    pub fn io_parameter(&self) -> u32 {
        self.word(lowcore::IO_PARAMETER)
    }

    /// Whether a program was interrupted (the problem state).
    pub fn from_program(&self) -> bool {
        psw::from_program(self.mask)
    }
}

global_asm!(
    r#"
    .section .text
    .balign 8
    .global restart_entry
restart_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_restart}
    j       .Lcommon
    .global external_entry
external_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_external}
    j       .Lcommon
    .global svc_entry
svc_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_svc}
    j       .Lcommon
    .global program_entry
program_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_program}
    j       .Lcommon
    .global machine_check_entry
machine_check_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_machine_check}
    j       .Lcommon
    .global io_entry
io_entry:
    stmg    %r0, %r15, {save_area}
    lghi    %r1, {class_io}

    // r1 = the class. Every register is in the save area: any may be
    // used from here.
.Lcommon:
    sllg    %r2, %r1, 4
    lg      %r3, {old_psws}(%r2)        // the old PSW's mask
    lg      %r4, {old_psws} + 8(%r2)    // and address
    // A wait PSW (the idle loop's): back after its lpswe, masked.
    tmhh    %r3, 0x0002
    jz      1f
    nihh    %r3, 0xFCFD                 // no wait, no I/O, no external
1:  tmhh    %r3, 0x0001                 // the problem state?
    jnz     .Lfrom_program

    // The kernel's: the same stack - unless it has run out.
    lgfi    %r5, {overflow_mask}
    ngr     %r5, %r15
    jz      .Loverflow
    j       .Lframe

.Lfrom_program:
    lg      %r15, {kernel_stack}

.Lframe:
    aghi    %r15, -{frame_total}
    mvc     {off_regs}(128,%r15), {save_area}
    stg     %r3, {off_mask}(%r15)
    stg     %r4, {off_address}(%r15)
    stg     %r1, {off_class}(%r15)
    mvc     {off_details}({details},%r15), {details_start}
    xc      0(8,%r15), 0(%r15)          // no back chain
    // No frame above, for a backtrace, when a program was interrupted.
    tmhh    %r3, 0x0001
    jz      2f
    lghi    %r11, 0
2:  la      %r2, {off_regs}(%r15)
    brasl   %r14, {trap}

    // Back where the frame says: its PSW, its registers. The thread may
    // come back here on another CPU, much later: the frame is the
    // thread's, the lowcore this CPU's.
.Lreturn:
    stnsm   {mask_scratch}, 0xFC        // I/O and external masked
    mvc     {return_psw}(16), {off_mask}(%r15)
    lmg     %r0, %r15, {off_regs}(%r15)
    lpswe   {return_psw}

    // void enter_user_frame(u64 top, u64 entry, u64 stack, u64 first, u64 second)
    //
    // Starts a program: the frame a program would have left at the top
    // of this thread's kernel stack had it been interrupted at its first
    // instruction, then "returns" to it. Every register zero but r2 and
    // r3 (the two arguments) and r15 (the stack); the PSW a program's,
    // at the entry. The thread pointer is in a0/a1, loaded at the switch
    // (context.rs).
    .global enter_user_frame
enter_user_frame:
    stnsm   {mask_scratch}, 0xFC
    lgr     %r15, %r2
    aghi    %r15, -{frame_total}
    xc      0(256,%r15), 0(%r15)
    xc      256(128,%r15), 256(%r15)
    stg     %r5, {off_regs} + 2 * 8(%r15)   // r2
    stg     %r6, {off_regs} + 3 * 8(%r15)   // r3
    stg     %r4, {off_regs} + 15 * 8(%r15)  // r15
    llihh   %r1, {user_mask_hh}
    oihl    %r1, {user_mask_hl}
    oilh    %r1, {user_mask_lh}
    stg     %r1, {off_mask}(%r15)
    stg     %r3, {off_address}(%r15)
    j       .Lreturn

.Loverflow:
    // The stack has run out: say so from a stack that has not - this
    // CPU's own (lowcore OVERFLOW_STACK), or the image's.
    lg      %r15, {overflow_stack}
    ltgr    %r15, %r15
    jnz     3f
    larl    %r15, overflow_stack_top
3:  aghi    %r15, -160
    lg      %r2, {save_area} + 15 * 8   // the stack pointer it had
    lgr     %r3, %r4                    // where
    lgr     %r4, %r1                    // the class
    lg      %r5, {translation}          // the address at fault
    llgh    %r6, {program_code}
    brasl   %r14, {stack_ran_out}

    // exception_round_trip(out: *mut [u64; 15])
    //
    // A known value in each of r0-r14, an operation exception (the
    // 2-byte opcode 0x0001, Linux's breakpoint), then each register as
    // it came back into `out`.
    .global exception_round_trip
exception_round_trip:
    stmg    %r6, %r15, 48(%r15)
    aghi    %r15, -(160 + 128)
    stg     %r2, 160 + 120(%r15)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14
    lghi    %r\n, 0xA00 + \n
    .endr
    .short  0x0001
    stmg    %r0, %r14, 160(%r15)
    lg      %r2, 160 + 120(%r15)
    mvc     0(120,%r2), 160(%r15)
    aghi    %r15, 160 + 128
    lmg     %r6, %r15, 48(%r15)
    br      %r14

    // interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 15])
    //
    // A known value in each of r0 and r3-r14, a spin with interrupts let
    // in until `wait` more are counted at `ticks`, then the registers
    // into `out` (r1 and r2 are the spin's).
    .global interrupt_round_trip
interrupt_round_trip:
    stmg    %r6, %r15, 48(%r15)
    aghi    %r15, -(160 + 128)
    stg     %r4, 160 + 120(%r15)
    lg      %r1, 0(%r2)
    agr     %r1, %r3
    lghi    %r0, 0xA00
    .irp    n, 3,4,5,6,7,8,9,10,11,12,13,14
    lghi    %r\n, 0xA00 + \n
    .endr
4:  clg     %r1, 0(%r2)
    jh      4b
    stmg    %r0, %r14, 160(%r15)
    lg      %r2, 160 + 120(%r15)
    mvc     0(120,%r2), 160(%r15)
    aghi    %r15, 160 + 128
    lmg     %r6, %r15, 48(%r15)
    br      %r14
"#,
    save_area = const lowcore::SAVE_AREA,
    old_psws = const lowcore::RESTART_OLD,
    kernel_stack = const lowcore::KERNEL_STACK,
    overflow_stack = const lowcore::OVERFLOW_STACK,
    return_psw = const lowcore::RETURN_PSW,
    mask_scratch = const lowcore::MASK_SCRATCH,
    details_start = const lowcore::DETAILS_START,
    translation = const lowcore::TRANSLATION,
    program_code = const lowcore::PROGRAM_CODE,
    details = const DETAILS,
    class_restart = const class::RESTART,
    class_external = const class::EXTERNAL,
    class_svc = const class::SVC,
    class_program = const class::PROGRAM,
    class_machine_check = const class::MACHINE_CHECK,
    class_io = const class::IO,
    overflow_mask = const OVERFLOW_MASK,
    frame_total = const SAVE + FRAME as u64,
    off_regs = const SAVE,
    off_mask = const OFF_MASK,
    off_address = const OFF_ADDRESS,
    off_class = const OFF_CLASS,
    off_details = const OFF_DETAILS,
    user_mask_hh = const psw::USER >> 48,
    user_mask_hl = const (psw::USER >> 32) & 0xFFFF,
    user_mask_lh = const (psw::USER >> 16) & 0xFFFF,
    trap = sym trap,
    stack_ran_out = sym stack_ran_out,
);

// `enter_user_frame` builds `psw::USER` from three halfwords; the
// frame is cleared in two `xc`s.
const _: () = assert!(psw::USER & 0xFFFF == 0);
const _: () = assert!(SAVE + FRAME as u64 <= 384);

extern "C" {
    static restart_entry: u8;
    static external_entry: u8;
    static svc_entry: u8;
    static program_entry: u8;
    static machine_check_entry: u8;
    static io_entry: u8;
    fn exception_round_trip(out: *mut [u64; 15]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 15]);
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64) -> !;
}

/// Writes the six new PSWs: the kernel's, at the entries above.
///
/// # Safety
/// Once per CPU, with its lowcore mapped at 0 (the boot tables, or the
/// kernel's), before any interruption is let in.
pub unsafe fn init() {
    let entries = [
        (class::RESTART, &raw const restart_entry),
        (class::EXTERNAL, &raw const external_entry),
        (class::SVC, &raw const svc_entry),
        (class::PROGRAM, &raw const program_entry),
        (class::MACHINE_CHECK, &raw const machine_check_entry),
        (class::IO, &raw const io_entry),
    ];
    for (which, entry) in entries {
        let place = lowcore::new_psw(which) as *mut u64;
        // SAFETY: this CPU's lowcore, at virtual 0 (the caller's
        // promise); nothing is interrupted while the PSW is half written,
        // since every interruption is masked.
        unsafe {
            place.write_volatile(psw::KERNEL);
            place.add(1).write_volatile(entry as u64);
        }
    }
}

/// Reads the lowcore's u64 at `place`.
pub fn lowcore_read(place: u64) -> u64 {
    // SAFETY: this CPU's lowcore is mapped at 0 in every table the kernel
    // runs on; an aligned doubleword of it.
    unsafe { (place as *const u64).read_volatile() }
}

/// Writes the lowcore's u64 at `place`.
pub fn lowcore_write(place: u64, value: u64) {
    // SAFETY: as `lowcore_read`; only the kernel's own places, past
    // low-address protection's 512 bytes.
    unsafe { (place as *mut u64).write_volatile(value) };
}

/// The top of the kernel stack a program's interruption on this CPU
/// lands on: the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    lowcore_write(lowcore::KERNEL_STACK, top);
}

/// The top this CPU's lowcore names, for `enter_user`.
pub fn kernel_stack() -> u64 {
    lowcore_read(lowcore::KERNEL_STACK)
}

/// Breakpoints taken (the operation exception), for the round-trip
/// check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises an operation exception with a known value in each of 15
/// registers and returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 15];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to, and writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u64).count() as u64
}

/// Waits, with a known value in each of 13 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 15];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupt_round_trip(ticks.as_ptr(), wait, &mut out) };
    let registers = core::iter::once(0).chain(3..=14);
    registers.filter(|&n| out[n] != 0xA00 + n as u64).count() as u64
}

/// Every interruption, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    match frame.class {
        class::EXTERNAL => {
            // The profiler's sample (K140), as on the other CPUs.
            crate::tracing::point(abi::trace::kind::SAMPLE, frame.address);
            super::external(frame.external_code(), frame.external_parameter());
            if frame.from_program() {
                crate::signals::on_return(frame);
            }
        }
        class::IO => {
            crate::tracing::point(abi::trace::kind::SAMPLE, frame.address);
            super::io(frame.subchannel(), frame.io_parameter());
            if frame.from_program() {
                crate::signals::on_return(frame);
            }
        }
        _ if frame.from_program() => from_program(frame),
        class::PROGRAM if program::exception(frame.program_code()) == program::OPERATION => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        _ => fatal(frame),
    }
}

/// A program's SVC or program interruption, as RISC-V's (traps.rs
/// there), case by case.
fn from_program(frame: &mut Frame) {
    use kernel64::s390x::syscall::{ANSWER, FIRST_ARGUMENT, NUMBER};

    if frame.class == class::SVC {
        // `svc 0`: the number in r1, the arguments in r2-r7, the answer
        // in r2 (k172-1). The old PSW already points past the `svc`.
        let number = frame.r[NUMBER];
        if number == abi::call::SIGNAL_RETURN {
            let context = frame.r[FIRST_ARGUMENT];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args: [u64; 6] = core::array::from_fn(|n| frame.r[FIRST_ARGUMENT + n]);
        frame.r[ANSWER] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs; ports-64-jit-1):
        // back in r3 to r7.
        if crate::syscall::returns_args(number) {
            frame.r[FIRST_ARGUMENT + 1..FIRST_ARGUMENT + 6].copy_from_slice(&args[1..6]);
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    let code = frame.program_code();
    if frame.class == class::PROGRAM {
        // No page, or a store to a page not writable (yet): filled or
        // copied, and the instruction run again. A translation exception
        // nullifies it (the PSW points at it); a protection exception
        // suppresses it (the PSW points past it), so the PSW is taken
        // back by its length, as Linux's do_protection_exception does.
        // Only DAT protection is a page not writable yet: with ESOP, the
        // TEID's bits 56 and 61 say which protection it was (0, 1: DAT;
        // 1, 1: execute protection; 1, 0: low-address protection).
        let at = teid::address(frame.translation());
        let dat_protection = program::is_protection(code) && frame.translation() & 0x84 == 0x04;
        if program::is_missing(code) || dat_protection {
            let write = teid::is_store(frame.translation()) || dat_protection;
            match crate::process::fault_in(at, write) {
                crate::process::Fault::Filled => {
                    if dat_protection {
                        frame.address -= frame.program_length();
                    }
                    crate::signals::on_return(frame);
                    return;
                }
                crate::process::Fault::NotOurs => {}
                fault => {
                    kprintln!("[process] {} at {:#x}, for {:#x}", program::name(code), frame.address, at);
                    crate::process::out_of_memory(fault);
                }
            }
        }
    }
    let signal = if frame.class == class::PROGRAM { program::signal(code) } else { abi::signal::SIGILL };
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let name = if frame.class == class::PROGRAM { program::name(code) } else { "interruption" };
    let at = teid::address(frame.translation());
    kprintln!("[process] {name} at {:#x} in the problem state, address {at:#x}", frame.address);
    let what = alloc::format!("{name} at {:#x}, address {at:#x}", frame.address);
    let mut registers = [("", 0u64); 18];
    registers[0] = ("pc", frame.address);
    registers[1] = ("psw", frame.mask);
    for n in 0..16 {
        registers[2 + n] = (NAMES[n], frame.r[n]);
    }
    crate::process::report_current(&what, &registers, frame.r[15]);
    crate::process::kill_current(name);
}

/// A program's registers as a signal's context, and back: r0 to r15 in
/// `registers` (r15 also as `sp`), the PSW's address as `pc`, its mask
/// as `flags`. Of the mask only the condition code and the program mask
/// are taken back (`psw::user_mask`): a handler cannot give its program
/// the supervisor state or the kernel's space.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers[..16].copy_from_slice(&self.r);
        context.sp = self.r[15];
        context.pc = self.address;
        context.flags = self.mask;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        self.r.copy_from_slice(&context.registers[..16]);
        self.r[15] = context.sp;
        self.address = context.pc;
        self.mask = psw::user_mask(context.flags);
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.address = entry;
        self.r[15] = stack;
        self.r[2] = signal;
        self.r[3] = context;
    }

    fn stack(&self) -> u64 {
        self.r[15]
    }

    // No single-step for a program here yet: the debugger's STEP
    // answers UnknownCall on s390x (debug.rs), so nothing asks.
    fn set_step(&mut self, _on: bool) {}
}

/// An interruption the kernel cannot take: what, where, the registers,
/// how it got there; then the kernel stops.
fn fatal(frame: &Frame) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    kprintln!();
    let what = match frame.class {
        class::PROGRAM => program::name(frame.program_code()),
        class::SVC => "SVC",
        class::MACHINE_CHECK => "machine check",
        class::RESTART => "restart",
        _ => "interruption",
    };
    kprintln!(
        "[cpu] {what} in the kernel at {:#x}, address {:#x} (psw {:#018x}, code {:#x})",
        frame.address,
        teid::address(frame.translation()),
        frame.mask,
        frame.program_code()
    );
    dump(frame);
    crate::backtrace::report(Some(frame.address), Some(frame.r[14]), frame.r[11]);
    crate::arch::halt_forever()
}

const NAMES: [&str; 16] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];

/// The registers, four to a line.
fn dump(frame: &Frame) {
    for row in (0..16).step_by(4) {
        kprintln!(
            "    {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}",
            NAMES[row],
            frame.r[row],
            NAMES[row + 1],
            frame.r[row + 1],
            NAMES[row + 2],
            frame.r[row + 2],
            NAMES[row + 3],
            frame.r[row + 3]
        );
    }
}

/// An interruption arrived with the stack pointer at `sp`, in the bottom
/// two pages of its slot: the stack has run out, or is about to.
extern "C" fn stack_ran_out(sp: u64, address: u64, which: u64, translation: u64, code: u64) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: as in `fatal`.
    unsafe { crate::console::break_lock() };
    let at = teid::address(translation);
    let guard = crate::mm::kernel_layout().stack_guard;
    let in_guard = which == class::PROGRAM && ((guard..guard + PAGE_SIZE).contains(&at) || crate::mm::is_stack_guard(at));
    let what = if which == class::PROGRAM { program::name(code as u16) } else { "interruption" };
    kprintln!();
    kprintln!(
        "[cpu] kernel stack overflow: {what} at {address:#x}, address {at:#x}{}, stack pointer {sp:#x}",
        if in_guard { " (the stack's guard page)" } else { "" }
    );
    crate::arch::halt_forever()
}

/// Whether interruptions are let in now (the PSW's I/O and external
/// bits; the kernel sets and clears both together).
pub fn interrupts_enabled() -> bool {
    let high: u64;
    // SAFETY: reads the PSW's first word.
    unsafe { asm!("epsw {high}, {low}", high = out(reg) high, low = out(reg) _, options(nomem, nostack, preserves_flags)) };
    high & (1 << 24) != 0
}
