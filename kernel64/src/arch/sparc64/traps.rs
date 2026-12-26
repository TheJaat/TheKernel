//! Traps on SPARC64 (K173): the general path every trap the table does
//! not handle itself takes (entry.rs's `GENERIC` entries), into Rust.
//! Its assembly, `trap_common`, is in entry.rs beside the table: the
//! table's short branches (`ba,pt`, R_SPARC_WDISP19) must be resolved by
//! the assembler, which lld cannot do across sections. Its frame's
//! layout is here (`Frame`).
//!
//! SPARC V9's trap does not change the register window: it saves CCR,
//! ASI, PSTATE and CWP in TSTATE, the PC and next PC in TPC and TNPC,
//! raises the trap level and switches to the alternate (or MMU) globals.
//! So `trap_common`:
//!
//!   1. makes a frame: on the stack the trap came from for the kernel's
//!      traps; for a program's (k173-5) on the thread's kernel stack, after
//!      the context and the program's windows are made the kernel's to
//!      manage (entry.rs, "Register windows"); then reads TSTATE, TPC,
//!      TNPC, TT and TL into the new window's locals and Y;
//!   2. back to the normal globals with interrupts off, and trap level 0
//!      - so that a TLB miss or a window trap in Rust is taken as usual,
//!      and a thread switch in `interrupt_done` is a plain function call;
//!   3. saves the normal globals, the trapped window's outs (the new
//!      window's ins: a program's arguments and stack pointer) and the
//!      trap registers in the frame and calls `sparc_trap(frame)`, which
//!      may change any of them (a `ta` returns past itself: TPC = TNPC);
//!   4. on the way back: the globals, then the trap level and registers
//!      again under the alternate globals, `restore` to the trapped
//!      window, and `retry`. TSTATE's CWP is written as the window number
//!      is now: the same window's registers, but a thread switched away
//!      and back may come back with another number.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::sparc64::{pstate, trap, tstate, windows, MINIMUM_FRAME, STACK_BIAS};

/// What the general path saves: the normal globals (slot 0 holds
/// nothing: %g0), the trapped window's outs, the trap's registers, and
/// Y.
#[repr(C)]
pub struct Frame {
    pub g: [u64; 8],
    pub o: [u64; 8],
    pub tstate: u64,
    pub tpc: u64,
    pub tnpc: u64,
    pub tt: u64,
    pub tl: u64,
    pub y: u64,
    pad: [u64; 2],
}

pub(super) const FRAME: u64 = core::mem::size_of::<Frame>() as u64;
const _: () = assert!(FRAME == 192);
pub(super) const O: u64 = core::mem::offset_of!(Frame, o) as u64;
pub(super) const TSTATE: u64 = core::mem::offset_of!(Frame, tstate) as u64;
pub(super) const TPC: u64 = core::mem::offset_of!(Frame, tpc) as u64;
pub(super) const TNPC: u64 = core::mem::offset_of!(Frame, tnpc) as u64;
pub(super) const TT: u64 = core::mem::offset_of!(Frame, tt) as u64;
pub(super) const TL: u64 = core::mem::offset_of!(Frame, tl) as u64;
pub(super) const Y: u64 = core::mem::offset_of!(Frame, y) as u64;

global_asm!(
    r#"
    .section .text
    ! exception_round_trip(out: *mut [u64; 19]): a known value in each of
    ! %g1-%g5, %o0-%o5 and %l0-%l7, `ta 1`, and what they hold after.
    .global exception_round_trip
exception_round_trip:
    save    %sp, -{frame}, %sp
    mov     0xA01, %g1
    mov     0xA02, %g2
    mov     0xA03, %g3
    mov     0xA04, %g4
    mov     0xA05, %g5
    mov     0xB00, %o0
    mov     0xB01, %o1
    mov     0xB02, %o2
    mov     0xB03, %o3
    mov     0xB04, %o4
    mov     0xB05, %o5
    mov     0xC00, %l0
    mov     0xC01, %l1
    mov     0xC02, %l2
    mov     0xC03, %l3
    mov     0xC04, %l4
    mov     0xC05, %l5
    mov     0xC06, %l6
    mov     0xC07, %l7
    ta      1
    ba,pt   %xcc, .Lstore_round_trip
    nop

    ! interrupted_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 19]):
    ! the same values while the count at `ticks` goes up `wait` times.
    .global interrupted_round_trip
interrupted_round_trip:
    save    %sp, -{frame}, %sp
    ldx     [%i0], %i3
    add     %i3, %i1, %i3                   ! %i3: the count to wait for
    mov     %i0, %i4                        ! %i4: the count's address
    mov     %i2, %i0                        ! %i0: out
    mov     0xA01, %g1
    mov     0xA02, %g2
    mov     0xA03, %g3
    mov     0xA04, %g4
    mov     0xA05, %g5
    mov     0xB00, %o0
    mov     0xB01, %o1
    mov     0xB02, %o2
    mov     0xB03, %o3
    mov     0xB04, %o4
    mov     0xB05, %o5
    mov     0xC00, %l0
    mov     0xC01, %l1
    mov     0xC02, %l2
    mov     0xC03, %l3
    mov     0xC04, %l4
    mov     0xC05, %l5
    mov     0xC06, %l6
    mov     0xC07, %l7
2:  ldx     [%i4], %i5
    cmp     %i5, %i3
    blu,pt  %xcc, 2b
    nop
.Lstore_round_trip:
    stx     %g1, [%i0 + 0]
    stx     %g2, [%i0 + 8]
    stx     %g3, [%i0 + 16]
    stx     %g4, [%i0 + 24]
    stx     %g5, [%i0 + 32]
    stx     %o0, [%i0 + 40]
    stx     %o1, [%i0 + 48]
    stx     %o2, [%i0 + 56]
    stx     %o3, [%i0 + 64]
    stx     %o4, [%i0 + 72]
    stx     %o5, [%i0 + 80]
    stx     %l0, [%i0 + 88]
    stx     %l1, [%i0 + 96]
    stx     %l2, [%i0 + 104]
    stx     %l3, [%i0 + 112]
    stx     %l4, [%i0 + 120]
    stx     %l5, [%i0 + 128]
    stx     %l6, [%i0 + 136]
    stx     %l7, [%i0 + 144]
    ret
    restore
"#,
    frame = const MINIMUM_FRAME,
);

extern "C" {
    fn exception_round_trip(out: *mut [u64; 19]);
    fn interrupted_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 19]);
}

/// The values the round trips put in %g1-%g5, %o0-%o5, %l0-%l7.
fn expected(n: usize) -> u64 {
    match n {
        0..=4 => 0xA01 + n as u64,
        5..=10 => 0xB00 + (n - 5) as u64,
        _ => 0xC00 + (n - 11) as u64,
    }
}

/// Breakpoints taken (`ta 1`), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a breakpoint with a known value in each of 19 registers and
/// returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 19];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to (its own window; %g1-%g5 are the caller's to lose), and
    // writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != expected(n)).count() as u64
}

/// Waits, with a known value in each of 19 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 19];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupted_round_trip(ticks.as_ptr(), wait, &mut out) };
    out.iter().enumerate().filter(|&(n, &value)| value != expected(n)).count() as u64
}

/// The address the miss handler could not answer (its tag: address and
/// context), kept in TLB_ROOTS[3].
fn unanswered() -> u64 {
    super::entry::TLB_ROOTS[3].load(Ordering::Relaxed)
}

/// Every trap the table does not handle itself, after the general path
/// saved the registers.
#[no_mangle]
extern "C" fn sparc_trap(frame: &mut Frame) {
    if frame.tl > 1 {
        fatal(frame, "a trap inside a trap handler");
    }
    let from_program = !tstate::from_kernel(frame.tstate);
    if frame.tt == trap::INTERRUPT_VECTOR {
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.tpc);
        super::vector();
        if from_program {
            crate::signals::on_return(frame);
            back_to_program(frame);
        }
        return;
    }
    if let Some(level) = trap::interrupt_level(frame.tt) {
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.tpc);
        super::interrupt(level);
        if from_program {
            crate::signals::on_return(frame);
            back_to_program(frame);
        }
        return;
    }
    if from_program {
        program_trap(frame);
        back_to_program(frame);
        return;
    }
    match frame.tt {
        trap::BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.tpc = frame.tnpc;
            frame.tnpc += 4;
        }
        _ => fatal(frame, trap::name(frame.tt)),
    }
}

/// The address the miss handler could not answer, without its context.
fn unanswered_address() -> u64 {
    unanswered() & !0x1FFF
}

/// A program's trap, case by case, as MIPS's (arch/mips64/traps.rs).
fn program_trap(frame: &mut Frame) {
    let which = frame.tt;
    // `ta 0x6d`: the number in %g1, the arguments in %o0-%o5, the answer
    // in %o0 (k173-2's convention); back past the `ta`, as `done`.
    if which == trap::SYSCALL {
        frame.tpc = frame.tnpc;
        frame.tnpc = frame.tnpc.wrapping_add(4);
        if frame.g[1] == abi::call::SIGNAL_RETURN {
            let context = frame.o[0];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [frame.o[0], frame.o[1], frame.o[2], frame.o[3], frame.o[4], frame.o[5]];
        let number = frame.g[1];
        frame.o[0] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs; ports-64-jit-1):
        // back in %o1 to %o5.
        if crate::syscall::returns_args(number) {
            frame.o[1..6].copy_from_slice(&args[1..6]);
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first floating-point instruction (context.rs), or one after it
    // turned FPRS.FEF off itself: on again, and run again.
    if which == trap::FP_DISABLED && super::context::fp_disabled() {
        crate::signals::on_return(frame);
        return;
    }
    if which == trap::BREAKPOINT && crate::debug::breakpoint(frame.tpc) {
        crate::signals::on_return(frame);
        return;
    }
    // No page (filled, then run again), or one not writable (copied).
    // A data miss does not say whether it was a write: as a read first;
    // a write to the page then takes the protection trap.
    let fault = match which {
        trap::INSTRUCTION_MISS | trap::DATA_MISS => Some((unanswered_address(), false)),
        trap::DATA_PROTECTION => Some((unanswered_address(), true)),
        // Its own spill or fill faulted (entry.rs, `sparc_nested`): the
        // stack's page, from the nested miss. A spill's window is in the
        // buffer already, written back below or the program stopped.
        trap::SPILL_PROGRAM | trap::FILL_PROGRAM => {
            let nested = super::entry::TLB_ROOTS[4].load(Ordering::Relaxed);
            if nested == trap::DATA_MISS || nested == trap::DATA_PROTECTION {
                Some((unanswered_address(), which == trap::SPILL_PROGRAM || nested == trap::DATA_PROTECTION))
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some((address, write)) = fault {
        match crate::process::fault_in(address, write) {
            crate::process::Fault::Filled => {
                crate::signals::on_return(frame);
                return;
            }
            crate::process::Fault::NotOurs => {}
            fault => {
                kprintln!("[process] {} at {:#x}, for {address:#x}", trap::name(which), frame.tpc);
                crate::process::out_of_memory(fault);
            }
        }
    }
    let signal = trap::signal(which);
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let address = fault.map_or_else(fault_address, |(address, _)| address);
    stop(frame, trap::name(which), address);
}

/// The data MMU's fault address (SFAR), for a trap that is not a miss.
fn fault_address() -> u64 {
    let sfar: u64;
    // SAFETY: reading the data MMU's fault address register.
    unsafe {
        asm!("ldxa [{a}] 0x58, {v}", a = in(reg) kernel64::sparc64::mmu_register::SFAR, v = out(reg) sfar, options(nostack, preserves_flags))
    };
    sfar
}

/// The program is stopped: what, where, its registers.
fn stop(frame: &Frame, name: &str, address: u64) -> ! {
    kprintln!("[process] {name} at {:#x} in user mode, address {address:#x}", frame.tpc);
    let what = alloc::format!("{name} at {:#x}, address {address:#x}", frame.tpc);
    let mut registers = [("", 0u64); 19];
    registers[0] = ("pc", frame.tpc);
    registers[1] = ("npc", frame.tnpc);
    registers[2] = ("tstate", frame.tstate);
    for n in 1..8 {
        registers[2 + n] = (NAMES[n], frame.g[n]);
    }
    for n in 0..8 {
        registers[10 + n] = (NAMES[8 + n], frame.o[n]);
    }
    registers[18] = ("y", frame.y);
    crate::process::report_current(&what, &registers, frame.o[6].wrapping_add(STACK_BIAS));
    crate::process::kill_current(name)
}

/// The registers' names: the globals, then the outs.
const NAMES: [&str; 16] = ["g0", "g1", "g2", "g3", "g4", "g5", "g6", "g7", "o0", "o1", "o2", "o3", "o4", "o5", "sp", "o7"];

/// The way back to a program, last of all: the windows the kernel took
/// into the buffer written to the program's stack, where its `restore`s
/// will find them (entry.rs). Writing may wait (a page to fill), and the
/// kernel may take more windows meanwhile: so the buffer is taken whole,
/// emptied, written out, and looked at again, until it is found empty
/// with interrupts off - which they stay until the `retry`. A window
/// that cannot be written stops the program: its stack is not memory it
/// may write. Then the FPU for the way back, as the thread has it.
///
/// If no window of the program is left in the CPU, the way back fills
/// the one it trapped in from its stack, two trap levels deep, where a
/// fault cannot be recovered: so that stack is first checked readable
/// here (a signal handler's return, say, to a stack pointer it changed).
fn back_to_program(frame: &mut Frame) {
    let mut checked = false;
    loop {
        super::disable_interrupts();
        let base = (super::entry::SPARC_KERNEL_STACK.load(Ordering::Relaxed) - windows::SIZE) as *mut u64;
        // SAFETY: the buffer at the top of this thread's kernel stack,
        // which only this thread's traps write, and none can come with
        // interrupts off.
        let count = unsafe { base.read_volatile() }.min(windows::SLOTS) as usize;
        if count == 0 {
            if checked || other_windows() > 0 {
                break;
            }
            super::enable_interrupts();
            let at = frame.o[6].wrapping_add(STACK_BIAS);
            if crate::process::check_readable(at, 128).is_err() {
                stop(frame, "a register window could not be read from its stack", at);
            }
            checked = true;
            continue;
        }
        let mut slots = [[0u64; windows::WORDS as usize]; windows::SLOTS as usize];
        for (n, slot) in slots.iter_mut().enumerate().take(count) {
            for (word, value) in slot.iter_mut().enumerate() {
                // SAFETY: as above; slot n is inside the buffer.
                *value = unsafe { base.add((windows::slot(n as u64) / 8) as usize + word).read_volatile() };
            }
        }
        // SAFETY: as above.
        unsafe { base.write_volatile(0) };
        super::enable_interrupts();
        for slot in &slots[..count] {
            let at = slot[(windows::SP / 8) as usize].wrapping_add(STACK_BIAS);
            let mut bytes = [0u8; 128];
            for (n, word) in slot[..16].iter().enumerate() {
                bytes[8 * n..8 * n + 8].copy_from_slice(&word.to_ne_bytes());
            }
            if crate::process::copy_to_user(at, &bytes).is_err() {
                stop(frame, "a register window could not be written to its stack", at);
            }
        }
    }
    frame.tstate = tstate::with_fpu(frame.tstate, super::context::fpu_on());
}

/// A program's registers as a signal's context, and back: %g1-%g7 in
/// `registers` 0-6, %o0-%o7 in 7-14 (%o6, the stack pointer, also as
/// `sp`, biased as the program has it), the next pc in 15, the
/// condition codes in 16. Nothing else of TSTATE is taken back.
///
/// The windows: a handler starts with every one of the program's
/// written to its stack (`enter`: the context's own window among them,
/// at the stack pointer it had), and on its return the CPU's windows are
/// the handler's - dropped, so that the window the program was in is
/// filled from its stack again (`restore`). See `windows_to_stack`.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers[..7].copy_from_slice(&self.g[1..]);
        context.registers[7..15].copy_from_slice(&self.o);
        context.registers[15] = self.tnpc;
        context.registers[16] = tstate::ccr(self.tstate);
        context.sp = self.o[6];
        context.pc = self.tpc;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        self.g[1..].copy_from_slice(&context.registers[..7]);
        self.o.copy_from_slice(&context.registers[7..15]);
        self.o[6] = context.sp;
        self.tpc = context.pc;
        self.tnpc = context.registers[15];
        self.tstate = tstate::with_ccr(self.tstate, context.registers[16]);
        drop_program_windows();
    }

    /// The handler at `entry`, its window's save area below the context
    /// (its own %sp, biased), every window of the program on its stack.
    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        windows_to_stack();
        // The handler's window is filled from its save area on the way
        // back: written once here, so that its page is there.
        let _ = crate::process::copy_to_user(stack.wrapping_sub(MINIMUM_FRAME), &[0u8; 128]);
        self.tpc = entry;
        self.tnpc = entry.wrapping_add(4);
        self.o[6] = stack.wrapping_sub(MINIMUM_FRAME).wrapping_sub(STACK_BIAS);
        self.o[0] = signal;
        self.o[1] = context;
        self.o[7] = 0;
    }

    fn stack(&self) -> u64 {
        self.o[6].wrapping_add(STACK_BIAS)
    }

    // No single-step for a program here (debug.rs), as on MIPS.
    fn set_step(&mut self, _on: bool) {}
}

/// How many of the program's windows the CPU holds (%otherwin).
fn other_windows() -> u64 {
    let value: u64;
    // SAFETY: reading a window register.
    unsafe { asm!("rdpr %otherwin, {}", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Every window of the program in the CPU into the buffer (`flushw`
/// spills the other windows through spill_1_other), for
/// `back_to_program` to write to its stack.
fn windows_to_stack() {
    // SAFETY: spills windows to where their handlers put them.
    unsafe { asm!("flushw", options(nostack, preserves_flags)) };
}

/// The program's windows in the CPU and in the buffer dropped: those of
/// a signal handler that returned. %otherwin's are given to %cansave.
fn drop_program_windows() {
    let were_enabled = super::disable_interrupts();
    // SAFETY: the windows given up are the program's, which nothing will
    // fill again (the way back fills from its stack instead); the
    // window counts stay consistent (CANSAVE + CANRESTORE + OTHERWIN).
    unsafe {
        asm!(
            "rdpr %otherwin, {o}",
            "rdpr %cansave, {c}",
            "add {c}, {o}, {c}",
            "wrpr {c}, 0, %cansave",
            "wrpr %g0, 0, %otherwin",
            o = out(reg) _,
            c = out(reg) _,
            options(nomem, nostack, preserves_flags),
        );
        let base = (super::entry::SPARC_KERNEL_STACK.load(Ordering::Relaxed) - windows::SIZE) as *mut u64;
        base.write_volatile(0);
    }
    super::restore_interrupts(were_enabled);
}

/// A fault in the kernel: what, where, the registers; then the kernel
/// stops.
fn fatal(frame: &Frame, what: &str) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    let (sfsr, sfar): (u64, u64);
    // SAFETY: reading the data MMU's fault registers.
    unsafe {
        asm!(
            "ldxa [{s}] 0x58, {sfsr}",
            "ldxa [{a}] 0x58, {sfar}",
            s = in(reg) kernel64::sparc64::mmu_register::SFSR,
            a = in(reg) kernel64::sparc64::mmu_register::SFAR,
            sfsr = out(reg) sfsr,
            sfar = out(reg) sfar,
            options(nostack, preserves_flags),
        )
    };
    kprintln!();
    kprintln!(
        "[cpu] {what} (trap type {:#x}) in the kernel at {:#x}, next {:#x}, trap level {}, tstate {:#x}",
        frame.tt,
        frame.tpc,
        frame.tnpc,
        frame.tl,
        frame.tstate
    );
    kprintln!("[cpu] miss not answered: {:#x}; SFSR {sfsr:#x}, SFAR {sfar:#x}", unanswered());
    for row in (0..8).step_by(4) {
        kprintln!(
            "    g{} {:#018x}  g{} {:#018x}  g{} {:#018x}  g{} {:#018x}",
            row,
            frame.g[row],
            row + 1,
            frame.g[row + 1],
            row + 2,
            frame.g[row + 2],
            row + 3,
            frame.g[row + 3]
        );
    }
    crate::backtrace::report(Some(frame.tpc), None, 0);
    crate::arch::halt_forever()
}
