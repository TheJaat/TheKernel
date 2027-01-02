//! Delivering a signal: making a thread that is about to return to its
//! program return somewhere else first.
//!
//! The thread is on its way back to user mode - at the end of a system
//! call, or of an interrupt or fault that came while the program ran -
//! with the program's registers saved on its kernel stack. Delivering
//! changes those saved registers before they are loaded:
//!
//!   1. The registers as they are (a `Context`) are written onto the
//!      program's own stack, below whatever it had there.
//!   2. The saved program counter becomes the program's signal entry
//!      (libc's trampoline), the stack pointer the context's address,
//!      and the first two arguments the signal and that address.
//!
//! The thread then "returns" into the trampoline, which saves the
//! floating-point registers, runs the handler, puts them back, and asks
//! for signal_return(context): the kernel reads the context back into
//! the saved registers and returns to where the program really was.
//!
//! Nothing of this needs the kernel to remember anything per signal:
//! the context is in the program's memory, which is why handlers can
//! nest - a second signal during a handler pushes a second context
//! below the first. And it is why signal_return has to be careful: the
//! context is the program's to change, so the kernel takes from it only
//! what a program may set anyway (`UserFrame::restore`).

use abi::signal::{Context, Info, CONTEXT_SIZE, INFO_SIZE, STACK_SKIP};

use crate::process;

/// A thread's saved user registers, however its architecture and the
/// way it entered the kernel laid them out.
pub trait UserFrame {
    /// The registers, as a context (its `signal` not yet set).
    fn context(&self) -> Context;
    /// Every register from `context` - the flags only as far as a
    /// program may set them.
    fn restore(&mut self, context: &Context);
    /// Return to `entry(signal, context)`, with the stack at `stack`.
    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64);
    /// The program's stack pointer.
    fn stack(&self) -> u64;
    /// Where the program goes on from.
    fn pc(&self) -> u64 {
        self.context().pc
    }
    /// The CPU's single-step for the way back (the debugger's STEP,
    /// debug.rs): x86's trap flag, AArch64's PSTATE.SS.
    fn set_step(&mut self, on: bool);
    /// Goes back past a hardware breakpoint at the pc without taking it
    /// again: x86's resume flag. Nothing on AArch64 (debug.rs steps
    /// over it with the slots off).
    fn set_resume(&mut self) {}
}

/// On the way back to user mode: delivers a caught signal, if one is
/// waiting for the process.
pub fn deliver_pending(frame: &mut impl UserFrame) {
    if let Some((info, entry)) = process::take_signal() {
        deliver_with(frame, &info, entry);
    }
}

/// Delivers a fault's `signal` (SIGSEGV, SIGILL, ...) to the program
/// `frame` belongs to, at `entry`: the kernel's own (SI_KERNEL).
pub fn deliver(frame: &mut impl UserFrame, signal: u64, entry: u64) {
    deliver_with(frame, &Info::kernel(signal), entry);
}

/// A touch of a page whose pager is gone, no new one attached in time
/// (k88-restart-1, `process::Fault::PagerGone`): SIGBUS - the program's
/// handler runs if it catches it; else it ends, by SIGBUS.
pub fn bus_error(frame: &mut impl UserFrame) {
    match process::fault_signal(abi::signal::SIGBUS) {
        Some(entry) => deliver(frame, abi::signal::SIGBUS, entry),
        None => process::out_of_memory(process::Fault::PagerGone),
    }
}

/// Delivers `info`'s signal to the program `frame` belongs to, at
/// `entry`, the info right above the context (sigqueue-1): the handler
/// finds it at `context + CONTEXT_SIZE`. A program whose stack cannot
/// take the two - overflowed, or not memory at all - ends: there is
/// nowhere to run its handler.
pub fn deliver_with(frame: &mut impl UserFrame, info: &Info, entry: u64) {
    let signal = u64::from(info.signal);
    let mut context = frame.context();
    context.signal = signal;
    // On the thread's signal stack, if the signal asks for it and the
    // thread has one it is not already on (a signal during a handler
    // there stacks below the first, as on any stack). That is how a
    // program hears of its own stack overflowing: its stack has no room
    // for the context, the signal stack has.
    let (base, size) = crate::threads::signal_stack();
    let sp = frame.stack();
    let top = if size != 0 && !(base..base + size).contains(&sp) && crate::process::signal_on_stack(signal) {
        base + size
    } else {
        sp
    };
    // 16-byte aligned, below the red zone. The stack is the program's;
    // a value that wraps is no stack at all. One copy of both: the
    // context, and the info above it.
    let mut bytes = [0u8; CONTEXT_SIZE + INFO_SIZE];
    bytes[..CONTEXT_SIZE].copy_from_slice(&context.to_bytes());
    bytes[CONTEXT_SIZE..].copy_from_slice(&info.to_bytes());
    // PowerPC64's ELFv2 (K171) gives a function 288 bytes below its
    // stack pointer, not x86_64's 128: those are left alone there.
    #[cfg(target_arch = "powerpc64")]
    let at = kernel64::ppc64::elfv2::signal_frame(top, bytes.len() as u64);
    #[cfg(not(target_arch = "powerpc64"))]
    let at = top.checked_sub(STACK_SKIP + bytes.len() as u64).map(|at| at & !15);
    match at.map(|at| (at, process::copy_to_user(at, &bytes))) {
        Some((at, Ok(()))) => {
            frame.enter(entry, at, signal, at);
            // In the signal's entry until its next system call: no other
            // signal on an interrupt's way back meanwhile (sigqueue-2,
            // `on_return`).
            crate::threads::set_signal_entry(true);
        }
        _ => process::kill_current("no room on its stack for a signal"),
    }
}

/// signal_return(pointer): back to where the program was when the
/// signal came, as the context at `pointer` says. A pointer to no
/// context, or one whose program counter is not the program's, ends the
/// process: there is nowhere sensible to return to.
pub fn return_from(frame: &mut impl UserFrame, pointer: u64) {
    // A system call: the entry, if the thread was still in one, is over.
    crate::threads::set_signal_entry(false);
    let context = process::copy_from_user(pointer, CONTEXT_SIZE as u64).ok().and_then(|bytes| Context::from_bytes(&bytes));
    match context {
        Some(context) if context.pc < abi::USER_END => frame.restore(&context),
        _ => process::kill_current("returned from a signal to no context"),
    }
}

/// `on_return` after a page fault the kernel filled (ipc-fast-2): with
/// nothing to do on the way back (`threads::fault_way_back_quiet`), it
/// goes back at once - as a system call does, its way back looked at
/// once (`threads::way_back_work`).
pub fn on_return_filled(frame: &mut impl UserFrame) {
    if crate::threads::fault_way_back_quiet() {
        return;
    }
    on_return(frame);
}

/// What every return to user mode does: the process ends there if it
/// was asked to; otherwise a caught signal is delivered there.
pub fn on_return(frame: &mut impl UserFrame) {
    // Stopped by a debugger (K142): here, until let go.
    crate::debug::checkpoint(frame);
    // Stopped by job control (K45): here, until SIGCONT or a kill. Held
    // there, a debugger may have stopped it meanwhile: its checkpoint
    // again.
    while process::job_checkpoint() {
        crate::debug::checkpoint(frame);
    }
    // Its scheduling context's budget spent (K97): it waits here for
    // the next period - every way back passes, a program that never
    // makes a system call included (the timer's interrupt).
    crate::threads::throttle_if_spent();
    process::stop_if_killed();
    // Not into a signal's entry (sigqueue-2): a thread a signal was
    // delivered to runs its library's entry until that blocks what the
    // handler blocks - the signal itself, its mask - which it tells the
    // kernel with a system call (SIGNAL_HOLD, SIGNAL_SETUP); until then
    // the kernel blocks nothing. An interrupt in that window delivered
    // the next real-time signal on top, and its handler ran first: in
    // clib's checks, the 5 queued SIGRTMIN ran 1 2 3 4 0, and the 49th
    // of 64 ran after the kill. Its next system call (`syscall::dispatch`,
    // `return_from`) ends the entry, and what waits is delivered on that
    // call's way back - as Linux blocks the signal and the handler's
    // mask itself as it delivers. Ended by a kill, it still ends here.
    if !crate::threads::in_signal_entry() {
        deliver_pending(frame);
    }
    // A stop signal's default taken just now (K45): held here, before
    // the program runs another instruction; a kill meanwhile ends it.
    if process::job_checkpoint() {
        process::stop_if_killed();
    }
    // A debugger's step put back, or ended at a signal's handler; the
    // CPU's debug registers this thread's (K262).
    crate::debug::after_return(frame);
}
