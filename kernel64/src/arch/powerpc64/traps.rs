//! Interrupts: everything that takes the CPU from what it was doing to
//! the kernel - a program's `sc`, a fault, the decrementer, an external
//! interrupt.
//!
//! The CPU saves where it was in SRR0 and its MSR in SRR1, turns
//! translation on or off as the vector's place says (entry.rs), clears
//! MSR[EE], [PR], [RI] and the FP, VMX and VSX units, and jumps. The
//! stub at the vector leaves r13 in SPRG1, this CPU's `Area` in r13, the
//! interrupted r12, r11 and CTR in the area, the vector in r12 - and
//! comes here, `trap_entry`, through the area's handler address.
//!
//! # The frame
//!
//! A program's interrupt (SRR1's PR) goes on its thread's kernel stack,
//! which the area names (`set_kernel_stack`, at every switch); the
//! kernel's on the stack it was on - with no red zone to skip, since the
//! kernel is built without one (its target's `disable-redzone`). Below
//! the frame, 32 bytes: the ELFv2 frame header `trap` may store its
//! return address into, its back chain 0 so that a backtrace stops
//! there. Once every register is in the frame, MSR[RI] is set again:
//! from there an interrupt - a fault in `trap` - is recoverable. The way
//! back is the reverse, with MSR[EE] and [RI] clear from the first SRR
//! load to the `rfid`.
//!
//! In the kernel r13 is this CPU's area (Rust never touches r13, the
//! ELFv2 thread pointer, in code without thread-locals); in a program it
//! is the program's thread pointer. Both come back from the frame.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::ppc64::{dsisr, msr, program, vector};
use kernel64::smp::MAX_CPUS;

/// What the entry saves: r0 to r31 (r1's slot the stack pointer before
/// the interrupt, r13's the interrupted r13), the link register, CTR,
/// CR, XER, then what the CPU wrote: SRR0, SRR1, DAR and DSISR; the
/// vector; a word to keep the size a multiple of 16.
#[repr(C)]
pub struct Frame {
    pub r: [u64; 32],
    pub lr: u64,
    pub ctr: u64,
    pub cr: u64,
    pub xer: u64,
    pub srr0: u64,
    pub srr1: u64,
    pub dar: u64,
    pub dsisr: u64,
    pub vector: u64,
    pad: u64,
}

const FRAME: usize = core::mem::size_of::<Frame>();
/// The ELFv2 frame header under the frame.
const HEADER: usize = 32;
const _: () = assert!(FRAME == 336 && (FRAME + HEADER) % 16 == 0);

/// A CPU's own place, which SPRG0 holds: the stubs' scratch words, the
/// entry's handler, the thread's kernel stack, the kernel's TOC, and
/// whether a program's FP/VMX/VSX registers are live in the CPU
/// (context.rs).
#[repr(C, align(128))]
pub struct Area {
    r12: AtomicU64,
    r11: AtomicU64,
    ctr: AtomicU64,
    handler: AtomicU64,
    kernel_stack: AtomicU64,
    toc: AtomicU64,
    cr: AtomicU64,
    pub cpu: AtomicU64,
    pub units_live: AtomicU64,
}

/// Each CPU's area, by its number.
pub static AREAS: [Area; MAX_CPUS] = [const {
    Area {
        r12: AtomicU64::new(0),
        r11: AtomicU64::new(0),
        ctr: AtomicU64::new(0),
        handler: AtomicU64::new(0),
        kernel_stack: AtomicU64::new(0),
        toc: AtomicU64::new(0),
        cr: AtomicU64::new(0),
        cpu: AtomicU64::new(0),
        units_live: AtomicU64::new(0),
    }
}; MAX_CPUS];

// The stubs (entry.rs) use these places: keep them where they are.
const _: () = {
    assert!(core::mem::offset_of!(Area, r12) == 0);
    assert!(core::mem::offset_of!(Area, r11) == 8);
    assert!(core::mem::offset_of!(Area, ctr) == 16);
    assert!(core::mem::offset_of!(Area, handler) == 24);
};

global_asm!(
    r#"
    .section .text
    .global trap_entry
trap_entry:
    mfcr    11
    std     11, {cr}(13)
    mfsrr1  11
    andi.   11, 11, {pr}
    mr      11, 1
    beq     1f
    ld      1, {kernel_stack}(13)   // a program's: its thread's kernel stack
1:  addi    1, 1, -({frame} + {header})
    std     11, {header} + 8(1)     // r1
    li      11, 0
    std     11, 0(1)                // the back chain ends here
    std     0, {header}(1)
    .irp    n, 2,3,4,5,6,7,8,9,10
    std     \n, {header} + \n * 8(1)
    .endr
    ld      11, 8(13)
    std     11, {header} + 11 * 8(1)
    ld      11, 0(13)
    std     11, {header} + 12 * 8(1)
    mfsprg1 11
    std     11, {header} + 13 * 8(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, {header} + \n * 8(1)
    .endr
    mflr    11
    std     11, {header} + 256(1)
    ld      11, 16(13)
    std     11, {header} + 264(1)
    ld      11, {cr}(13)
    std     11, {header} + 272(1)
    mfxer   11
    std     11, {header} + 280(1)
    mfsrr0  11
    std     11, {header} + 288(1)
    mfsrr1  11
    std     11, {header} + 296(1)
    mfdar   11
    std     11, {header} + 304(1)
    mfdsisr 11
    std     11, {header} + 312(1)
    std     12, {header} + 320(1)
    // Everything saved: recoverable again (EE stays clear).
    li      11, {ri}
    mtmsrd  11, 1
    ld      2, {toc}(13)
    addi    3, 1, {header}
    bl      {trap}
    nop

    // Back where the frame says. The thread may come back here on
    // another CPU, much later: nothing of the area is needed.
    .global trap_return
trap_return:
    li      11, 0
    mtmsrd  11, 1                   // EE and RI clear: SRR0/1 are about to hold the way back
    ld      11, {header} + 256(1)
    mtlr    11
    ld      11, {header} + 264(1)
    mtctr   11
    ld      11, {header} + 272(1)
    mtcr    11
    ld      11, {header} + 280(1)
    mtxer   11
    ld      11, {header} + 288(1)
    mtsrr0  11
    ld      11, {header} + 296(1)
    mtsrr1  11
    ld      0, {header}(1)
    .irp    n, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      \n, {header} + \n * 8(1)
    .endr
    ld      1, {header} + 8(1)
    rfid

    // void enter_user_frame(u64 top, u64 entry, u64 stack, u64 first,
    //                       u64 second, u64 pointer)
    //
    // Starts a program, as on the other CPUs: the frame a program would
    // have left at the top of this thread's kernel stack had it been
    // interrupted at its first instruction, then "returns" to it. Every
    // register zero but r1 (the stack), r3 and r4 (the arguments), r12
    // (the entry: ELFv2's global entry computes the TOC from it) and r13
    // (the thread pointer); SRR0 the entry, SRR1 the problem state with
    // interrupts on and the FP units off.
    .global enter_user_frame
enter_user_frame:
    li      11, 0
    mtmsrd  11, 1
    addi    1, 3, -({frame} + {header})
    mr      10, 1
2:  std     11, 0(10)
    addi    10, 10, 8
    cmpld   10, 3
    blt     2b
    std     5, {header} + 8(1)
    std     6, {header} + 3 * 8(1)
    std     7, {header} + 4 * 8(1)
    std     4, {header} + 12 * 8(1)
    std     8, {header} + 13 * 8(1)
    std     4, {header} + 288(1)
    li      11, {user_low}
    ori     11, 11, {user_ee}
    li      12, 1
    rldicr  12, 12, 63, 0
    or      11, 11, 12
    std     11, {header} + 296(1)
    b       trap_return

    // ---- checks -----------------------------------------------------

    // exception_round_trip(out: *mut [u64; 31]): a known value in r0 and
    // r2-r31, `trap` (a program interrupt the kernel steps over), and
    // what they hold afterwards, written out.
    .global exception_round_trip
exception_round_trip:
    mflr    0
    std     0, 16(1)
    stdu    1, -(32 + 32 * 8 + 32 * 8)(1)
    std     3, 24(1)
    std     2, 32 + 2 * 8(1)
    std     13, 32 + 13 * 8(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, 32 + \n * 8(1)
    .endr
    mfcr    0
    std     0, 32(1)
    .irp    n, 0,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      \n, 0xA00 + \n
    .endr
    trap
    std     0, 32 + 32 * 8(1)
    .irp    n, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, 32 + 32 * 8 + (\n - 1) * 8(1)
    .endr
    ld      3, 24(1)
    addi    4, 1, 32 + 32 * 8
    li      5, 31
    mtctr   5
3:  ld      6, 0(4)
    std     6, 0(3)
    addi    4, 4, 8
    addi    3, 3, 8
    bdnz    3b
    ld      0, 32(1)
    mtcr    0
    ld      2, 32 + 2 * 8(1)
    ld      13, 32 + 13 * 8(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      \n, 32 + \n * 8(1)
    .endr
    addi    1, 1, 32 + 32 * 8 + 32 * 8
    ld      0, 16(1)
    mtlr    0
    blr

    // interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 29]):
    // a known value in r0 and r2-r29 while the count at `ticks` goes up
    // `wait` times - interrupts, each saving and restoring everything -
    // then what they hold, written out. r30 and r31 run the loop.
    .global interrupt_round_trip
interrupt_round_trip:
    mflr    0
    std     0, 16(1)
    stdu    1, -(32 + 32 * 8 + 32 * 8)(1)
    std     5, 24(1)
    std     2, 32 + 2 * 8(1)
    std     13, 32 + 13 * 8(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    std     \n, 32 + \n * 8(1)
    .endr
    mfcr    0
    std     0, 32(1)
    mr      30, 3
    ld      31, 0(3)
    add     31, 31, 4
    .irp    n, 0,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29
    li      \n, 0xA00 + \n
    .endr
4:  ld      12, 0(30)
    cmpld   12, 31
    li      12, 0xA00 + 12
    blt     4b
    std     0, 32 + 32 * 8(1)
    .irp    n, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29
    std     \n, 32 + 32 * 8 + (\n - 1) * 8(1)
    .endr
    ld      3, 24(1)
    addi    4, 1, 32 + 32 * 8
    li      5, 29
    mtctr   5
5:  ld      6, 0(4)
    std     6, 0(3)
    addi    4, 4, 8
    addi    3, 3, 8
    bdnz    5b
    ld      0, 32(1)
    mtcr    0
    ld      2, 32 + 2 * 8(1)
    ld      13, 32 + 13 * 8(1)
    .irp    n, 14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      \n, 32 + \n * 8(1)
    .endr
    addi    1, 1, 32 + 32 * 8 + 32 * 8
    ld      0, 16(1)
    mtlr    0
    blr
"#,
    frame = const FRAME,
    header = const HEADER,
    cr = const core::mem::offset_of!(Area, cr),
    kernel_stack = const core::mem::offset_of!(Area, kernel_stack),
    toc = const core::mem::offset_of!(Area, toc),
    pr = const msr::PR,
    ri = const msr::RI,
    user_low = const (msr::USER & 0x7FFF) as i64,
    user_ee = const msr::USER & 0x8000,
    trap = sym trap,
);

// The parts of the user MSR the two instructions above build.
const _: () = assert!(msr::USER == msr::SF | (msr::USER & 0x7FFF) | (msr::USER & 0x8000));

extern "C" {
    fn exception_round_trip(out: *mut [u64; 31]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 29]);
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> !;
    static trap_entry: u8;
}

/// This CPU's area, as SPRG0 holds it.
pub fn area() -> &'static Area {
    let address: u64;
    // SAFETY: reads SPRG0, which `init` set to this CPU's area.
    unsafe { asm!("mfsprg0 {}", out(reg) address, options(nomem, nostack, preserves_flags)) };
    // SAFETY: SPRG0 holds one of AREAS's addresses from `init` on.
    unsafe { &*(address as *const Area) }
}

/// SPRG0 is this CPU's area, which gets the entry's address, the
/// kernel's TOC and the CPU's number.
///
/// # Safety
/// Once per CPU, before the first interrupt.
pub unsafe fn init(cpu: usize) {
    let area = &AREAS[cpu];
    let toc: u64;
    // SAFETY: reads r2, the kernel's TOC pointer since the first
    // instructions.
    unsafe { asm!("mr {}, 2", out(reg) toc, options(nomem, nostack, preserves_flags)) };
    area.toc.store(toc, Ordering::Relaxed);
    area.handler.store(&raw const trap_entry as u64, Ordering::Relaxed);
    area.cpu.store(cpu as u64, Ordering::Relaxed);
    // SAFETY: SPRG0 is the kernel's alone; the stubs read it.
    unsafe { asm!("mtsprg0 {}", in(reg) area as *const Area as u64, options(nomem, nostack, preserves_flags)) };
}

/// The top of the kernel stack a program's interrupt on this CPU lands
/// on: the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    area().kernel_stack.store(top, Ordering::Relaxed);
}

pub fn kernel_stack() -> u64 {
    area().kernel_stack.load(Ordering::Relaxed)
}

/// Breakpoints taken (`trap` in the kernel), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a program interrupt (`trap`) with a known value in each of 31
/// registers and returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 31];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to, and writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    let registers = core::iter::once(0).chain(2..=31);
    out.iter().zip(registers).filter(|&(&value, n)| value != 0xA00 + n).count() as u64
}

/// Waits, with a known value in each of 29 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 29];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupt_round_trip(ticks.as_ptr(), wait, &mut out) };
    let registers = core::iter::once(0).chain(2..=29);
    out.iter().zip(registers).filter(|&(&value, n)| value != 0xA00 + n).count() as u64
}

impl Frame {
    fn from_program(&self) -> bool {
        msr::from_user(self.srr1)
    }

    /// The address an interrupt is about: DAR for a data access (and an
    /// alignment interrupt), SRR0 - the instruction - for the rest.
    fn fault_address(&self) -> u64 {
        match self.vector {
            vector::DATA_STORAGE | vector::DATA_SEGMENT | vector::ALIGNMENT => self.dar,
            _ => self.srr0,
        }
    }

    fn is_write(&self) -> bool {
        self.vector == vector::DATA_STORAGE && dsisr::is_write(self.dsisr)
    }
}

/// Every interrupt, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    match frame.vector {
        vector::DECREMENTER => {
            // The profiler's sample (K140), as on the other CPUs.
            crate::tracing::point(abi::trace::kind::SAMPLE, frame.srr0);
            super::decrementer();
            if frame.from_program() {
                crate::signals::on_return(frame);
            }
        }
        vector::EXTERNAL | vector::DOORBELL => {
            crate::tracing::point(abi::trace::kind::SAMPLE, frame.srr0);
            super::external();
            if frame.from_program() {
                crate::signals::on_return(frame);
            }
        }
        _ if frame.from_program() => from_program(frame),
        vector::PROGRAM if frame.srr1 & program::TRAP != 0 => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.srr0 += 4;
        }
        _ => fatal(frame),
    }
    // The FP, VMX and VSX units on for the program exactly when its
    // registers are the CPU's (context.rs) - whichever thread this frame
    // is now returning to.
    if frame.from_program() {
        frame.srr1 = super::context::units_for_return(frame.srr1);
    }
}

/// A program's interrupt, as on the other CPUs, case by case.
fn from_program(frame: &mut Frame) {
    let which = frame.vector;
    // `sc`: the number in r0, the arguments in r3 to r8, the answer in
    // r3 (k171-1's convention). SRR0 is already past the `sc`.
    if which == vector::SYSTEM_CALL {
        if frame.r[0] == abi::call::SIGNAL_RETURN {
            let context = frame.r[3];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [frame.r[3], frame.r[4], frame.r[5], frame.r[6], frame.r[7], frame.r[8]];
        let number = frame.r[0];
        frame.r[3] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs; ports-64-jit-1):
        // back in r4 to r8.
        if crate::syscall::returns_args(number) {
            frame.r[4..9].copy_from_slice(&args[1..6]);
        }
        // THREAD_POINTER: the thread pointer is the program's own r13,
        // restored from this frame on the way back - so the frame is
        // where it is set, as RISC-V's `tp`. The call has checked the
        // value; it answers 0 when it took it.
        if number == abi::call::THREAD_POINTER && frame.r[3] == 0 {
            frame.r[13] = args[0];
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first FP, VMX or VSX instruction: the registers cleared and
    // made the CPU's, and the instruction run again (context.rs).
    if vector::is_unit_unavailable(which) && super::context::fp_first_use() {
        crate::signals::on_return(frame);
        return;
    }
    if which == vector::PROGRAM && frame.srr1 & program::TRAP != 0 && crate::debug::breakpoint(frame.srr0) {
        crate::signals::on_return(frame);
        return;
    }
    // No page, or a write to a page not writable (yet): filled or
    // copied, and run again.
    if vector::is_page_fault(which) {
        match crate::process::fault_in(frame.fault_address(), frame.is_write()) {
            crate::process::Fault::Filled => {
                crate::signals::on_return(frame);
                return;
            }
            crate::process::Fault::NotOurs => {}
            fault => {
                kprintln!("[process] {} at {:#x}, for {:#x}", vector::name(which), frame.srr0, frame.fault_address());
                crate::process::out_of_memory(fault);
            }
        }
    }
    let signal = vector::signal(which, frame.srr1);
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let name = if which == vector::PROGRAM { program::name(frame.srr1) } else { vector::name(which) };
    kprintln!("[process] {name} at {:#x} in problem state, address {:#x}", frame.srr0, frame.fault_address());
    let what = alloc::format!("{name} at {:#x}, address {:#x}", frame.srr0, frame.fault_address());
    let mut registers = [("", 0u64); 38];
    registers[0] = ("pc", frame.srr0);
    registers[1] = ("sp", frame.r[1]);
    registers[2] = ("lr", frame.lr);
    registers[3] = ("ctr", frame.ctr);
    registers[4] = ("cr", frame.cr);
    registers[5] = ("msr", frame.srr1);
    for n in 0..32 {
        registers[6 + n] = (NAMES[n], frame.r[n]);
    }
    crate::process::report_current(&what, &registers, frame.r[1]);
    crate::process::kill_current(name);
}

/// The slot of `Context::registers` that holds CTR, not r13: r13 is the
/// thread pointer, the same before and after a handler, and is left as
/// the frame has it.
const CTR_SLOT: usize = 12;

/// A program's registers as a signal's context, and back. `registers`:
/// r0, then r2 to r31 - but CTR in r13's place (`CTR_SLOT`); `sp` r1,
/// `pc` SRR0; `flags` CR (low half) and XER (high half); `reserved` the
/// link register. Nothing of the MSR is taken back: a handler cannot
/// make its program return in supervisor state.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers[0] = self.r[0];
        context.registers[1..].copy_from_slice(&self.r[2..]);
        context.registers[CTR_SLOT] = self.ctr;
        context.sp = self.r[1];
        context.pc = self.srr0;
        context.flags = (self.cr & 0xFFFF_FFFF) | (self.xer & 0xFFFF_FFFF) << 32;
        context.reserved = self.lr;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        let thread_pointer = self.r[13];
        self.r[0] = context.registers[0];
        self.r[2..].copy_from_slice(&context.registers[1..]);
        self.r[13] = thread_pointer;
        self.ctr = context.registers[CTR_SLOT];
        self.r[1] = context.sp;
        self.srr0 = context.pc;
        self.cr = context.flags & 0xFFFF_FFFF;
        self.xer = context.flags >> 32;
        self.lr = context.reserved;
    }

    /// The handler starts at `entry` with r12 holding it too (ELFv2's
    /// global entry computes the TOC from it), and its stack pointer 32
    /// bytes below the context: the frame header it may store its
    /// return address into is not the context's.
    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        let (sp, r12) = kernel64::ppc64::elfv2::handler(entry, stack);
        self.srr0 = entry;
        self.r[12] = r12;
        self.r[1] = sp;
        self.r[3] = signal;
        self.r[4] = context;
    }

    fn stack(&self) -> u64 {
        self.r[1]
    }

    // No single-step for a program yet (MSR[SE] would do it): STEP
    // answers UnknownCall here (debug.rs), as on s390x.
    fn set_step(&mut self, _on: bool) {}
}

/// A fault in the kernel: what, where, the registers, how it got there;
/// then the kernel stops.
fn fatal(frame: &Frame) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    kprintln!();
    let name = if frame.vector == vector::PROGRAM { program::name(frame.srr1) } else { vector::name(frame.vector) };
    kprintln!(
        "[cpu] {} ({:#x}) in the kernel at {:#x}, address {:#x} (dsisr {:#x}, msr {:#x})",
        name,
        frame.vector,
        frame.srr0,
        frame.dar,
        frame.dsisr,
        frame.srr1
    );
    if vector::is_unit_unavailable(frame.vector) {
        kprintln!("[cpu] the kernel ran an FP, VMX or VSX instruction: its code must have none (src/ppc64.rs)");
    }
    dump(frame);
    crate::backtrace::report(Some(frame.srr0), Some(frame.lr), 0);
    crate::arch::halt_forever()
}

const NAMES: [&str; 32] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15", "r16", "r17", "r18", "r19", "r20", "r21",
    "r22", "r23", "r24", "r25", "r26", "r27", "r28", "r29", "r30", "r31",
];

/// The registers, four to a line, then LR, CTR, CR and XER.
fn dump(frame: &Frame) {
    for row in (0..32).step_by(4) {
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
    kprintln!("      lr {:#018x}   ctr {:#018x}    cr {:#018x}   xer {:#018x}", frame.lr, frame.ctr, frame.cr, frame.xer);
}
