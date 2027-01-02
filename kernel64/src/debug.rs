//! The debugger's call (TheTaaJ K142, abi::debug): stop a process, read
//! and write its memory and its stopped threads' registers, and stop it
//! at breakpoints - on a process handle with `rights::DEBUG`, which only
//! whoever started the process holds.
//!
//! A thread stops at its next return to the program (`checkpoint`,
//! called first thing by `signals::on_return`): its registers are then
//! what it will go back to, kept here as a `signal::Context` while it
//! waits - read, and perhaps changed, by the debugger - and put back
//! when it is let go. A thread waiting in a system call is woken by
//! STOP and records its stop where it waits (`park_in_call`, K262): its
//! registers those the call came in with, its call not cut short
//! (kernel64::incall has the rules). It stops for real when the call
//! returns, if its process is still stopped then.
//!
//! A stopped thread is named by its own id (the kernel's thread id),
//! the same at each of its stops and never another thread's, so that a
//! debugger can follow threads from stop to stop (`op::THREADS` lists
//! them). A program started with `abi::SPAWN_STOPPED` stops before its
//! first instruction (`entry`).
//!
//! The debugger is whoever last used the call on the process. When it
//! lets go of it - closes its last handle with DEBUG to it, or ends -
//! the process is detached (`detach`): nothing stays stopped, and a
//! breakpoint is passed over again as if no debugger had come.
//!
//! The CPU's own debugging (K262, debug-kernel-2):
//! - Single-step (`op::STEP`): one thread goes on for one instruction
//!   with x86's trap flag or AArch64's PSTATE.SS set on its way back
//!   (`after_return`), and stops at the debug exception that follows
//!   (`stepped`). The flag is never in what the program or the debugger
//!   sees: taken off at every way in (`checkpoint`), put back at the way
//!   out. A system call is one instruction: the step ends at its return
//!   (`after_syscall`). A page fault, an interrupt or anything else that
//!   brings the thread back to the same pc is not the step's end: the
//!   flag goes back on and the instruction runs again. A signal handler
//!   entered on the way back ends the step at its first instruction.
//! - Hardware breakpoints and watchpoints (`op::HW_SET`): a process's
//!   slots, in the CPU's registers only while one of its threads runs on
//!   it - loaded at the switch to it, cleared at the switch to any other
//!   (`switching`) - and matching in user mode only. A hit stops the
//!   thread (`hardware`). On x86-64 the kernel's own touching of a
//!   watched address (copying for a system call) also raises the
//!   exception: swallowed, and counted (`kernel_hit`), told at detach.
//!   Going on past a breakpoint: x86's resume flag; on AArch64 the
//!   thread steps over it with its slots off.
//! - Detaching clears all of it: every step, every slot; the registers
//!   of every CPU are cleared at its next switch or way back.
//!
//! Memory for the debugger (k262-4, `op::ALLOCATE` and `op::FREE`):
//! pages in the process, mapped at once with the access asked - written
//! and run too - where lldb puts the code its expressions compile to and
//! the values they work on (process::debug_allocate). Only what
//! ALLOCATE made may be freed here (`State::allocations`).

use crate::ipc::Object;
use crate::process::{self, Process};
use crate::signals::UserFrame;
use crate::threads::WaitQueue;
use abi::debug::{op, reason, Stop};
use abi::signal::Context;
use abi::{rights, Error};
use kernel64::cap::Handle;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use kernel64::cap::Rights;
use kernel64::hwdebug::{self, Kind, Slots};
use kernel64::smp::MAX_CPUS;
use kernel64::exec::LettingGo;

/// Processes a debugger is attached to now (`State::attached`): with
/// none, a wait does not look further for a stop to record (`park_due`).
static ATTACHED: AtomicUsize = AtomicUsize::new(0);

/// `state` attached, counted once.
fn attach(state: &mut State) {
    if !state.attached {
        state.attached = true;
        ATTACHED.fetch_add(1, Ordering::AcqRel);
    }
}

/// A process's debugging, in its `Process`.
#[derive(Default)]
pub struct State {
    /// A debugger has used the call on it: a breakpoint then stops it
    /// (otherwise, as before, it is passed over).
    attached: bool,
    /// Its threads are to stop at their next return to the program.
    stop: bool,
    /// The threads stopped now.
    stopped: Vec<Stopped>,
    /// Why threads are to stop, if not as asked: (thread, reason,
    /// address) - thread 0 for whichever stops first (ENTRY's).
    pending: Vec<(u64, u64, u64)>,
    /// The debugger's pid: whoever last used the call - 0 for none yet,
    /// as for a program started stopped, until its holder uses it.
    debugger: u64,
    /// The threads single-stepping now.
    steps: Vec<Step>,
    /// The hardware breakpoints and watchpoints.
    slots: Slots,
    /// Changed with `slots`: what a CPU's registers were loaded from.
    generation: u64,
    /// Where op::ALLOCATE put memory for the debugger (k262-4), not yet
    /// given back: what op::FREE may give back. Kept through a detach -
    /// the pages stay the process's until it ends - so a later debugger
    /// may still free them.
    allocations: Vec<u64>,
}

#[derive(Clone, Copy)]
struct Step {
    thread: u64,
    /// The pc it went on from: the step has ended once it is elsewhere.
    from: u64,
    /// Stopped and told when done (STEP); not for AArch64's own step
    /// over a hardware breakpoint after CONTINUE.
    report: bool,
    /// Its slots off meanwhile: AArch64 going on past a breakpoint or
    /// watchpoint, which would otherwise match again at once.
    disarm: bool,
    /// The CPU said the instruction is done (its debug exception).
    trapped: bool,
}

/// Steps under way, everywhere; processes with a slot set; and what each
/// CPU's debug registers hold (`key`, 0 for nothing). With all three 0,
/// the way back and the switch do nothing here.
static STEPPING: AtomicUsize = AtomicUsize::new(0);
static ARMED: AtomicUsize = AtomicUsize::new(0);
static LOADED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Whether no debugger can want anything of a thread's way back to its
/// program on this CPU (ipc-fast-2, `signals::on_return_filled`): no
/// process is debugged (every stop is asked of an attached one -
/// `attach` comes first in `call`, `stop_at_entry`, and `breakpoint`
/// asks `attached`), no step is under way, no slot set anywhere, and
/// this CPU's debug registers hold nothing - `checkpoint` and
/// `after_return` would then both do nothing.
pub fn quiet_here() -> bool {
    ATTACHED.load(Ordering::Acquire) == 0
        && STEPPING.load(Ordering::Acquire) == 0
        && ARMED.load(Ordering::Acquire) == 0
        && LOADED[crate::arch::cpu()].load(Ordering::Relaxed) == 0
}

/// Whether a step is under way anywhere (STEPPING): with none, a system
/// call's way back has nothing of a debugger's to do - `after_syscall` and
/// `steps_from` read only STEPPING too - and `threads::quick_call` may
/// answer it.
pub fn stepping() -> bool {
    STEPPING.load(Ordering::Acquire) != 0
}
/// LOADED's value that matches no key: reload at the next chance.
const UNKNOWN: u64 = u64::MAX;

struct Stopped {
    /// The thread's id.
    number: u64,
    context: Context,
    changed: bool,
    reason: u64,
    address: u64,
    /// Told to the debugger by WAIT.
    reported: bool,
    /// Let go on its own (STEP), the others staying stopped.
    release: bool,
    /// Recorded where it waits in a system call (K262, `park_in_call`),
    /// not held: its registers read-only, forgotten at CONTINUE.
    parked: bool,
}

/// Every stopping and every letting go: what stopped threads and a
/// debugger in WAIT wait on.
static CHANGED: WaitQueue = WaitQueue::new();

/// On the way back to the program: if the process is to stop, this
/// thread stops here until it is let go, its registers given to the
/// debugger - and back, as the debugger left them.
pub fn checkpoint(frame: &mut impl UserFrame) {
    let Some(process) = process::current() else { return };
    let me = crate::threads::current();
    if STEPPING.load(Ordering::Acquire) != 0 {
        let mut state = process.debug.lock();
        if let Some(at) = state.steps.iter().position(|s| s.thread == me) {
            // Never in what anyone sees; back on at the way out.
            frame.set_step(false);
            let step = state.steps[at];
            if !step.trapped && frame.pc() == step.from {
                // Not done (a fault, an interrupt): it goes on, alone.
                return;
            }
            state.steps.remove(at);
            STEPPING.fetch_sub(1, Ordering::AcqRel);
            if step.report {
                state.stop = true;
                state.pending.push((me, reason::STEP, frame.pc()));
            }
        }
    }
    // Not stopped while its process is to stop - a kill, or an exec
    // stopping its threads (J57): the return path then ends this thread,
    // which the exec waits for (Track A's review of j57-4). `stop_here`
    // checks again, under the lock.
    if !kernel64::exec::stays_stopped(process.debug.lock().stop, process.must_stop()) {
        return;
    }
    let (changed, why) = stop_here(&process, frame.context());
    if let Some(changed) = changed {
        frame.restore(&changed);
    }
    if why & 0xff == reason::HARDWARE {
        // Past the breakpoint it stopped at, not into it again (x86's
        // resume flag; on AArch64 its step over it, set by CONTINUE or
        // STEP).
        frame.set_resume();
    }
}

/// At the very end of the way back to the program (after a signal's
/// delivery): a step under way gets its flag back - or, if a signal's
/// handler is where it goes now, ends there, before the handler's first
/// instruction. Then this CPU's debug registers are made this thread's.
pub fn after_return(frame: &mut impl UserFrame) {
    let cpu = crate::arch::cpu();
    if STEPPING.load(Ordering::Acquire) == 0 && ARMED.load(Ordering::Acquire) == 0 && LOADED[cpu].load(Ordering::Relaxed) == 0 {
        return;
    }
    let Some(process) = process::current() else { return };
    let me = crate::threads::current();
    loop {
        if STEPPING.load(Ordering::Acquire) == 0 {
            break;
        }
        let mut state = process.debug.lock();
        let Some(at) = state.steps.iter().position(|s| s.thread == me) else { break };
        let step = state.steps[at];
        if frame.pc() == step.from {
            frame.set_step(true);
            break;
        }
        // Moved without running an instruction: a signal's handler.
        state.steps.remove(at);
        STEPPING.fetch_sub(1, Ordering::AcqRel);
        if !step.report {
            break;
        }
        state.stop = true;
        state.pending.push((me, reason::STEP, frame.pc()));
        drop(state);
        let (changed, _) = stop_here(&process, frame.context());
        if let Some(changed) = changed {
            frame.restore(&changed);
        }
        // And round again: it may have been told to step once more.
    }
    load(crate::arch::cpu(), Some(&process), me);
}

/// The end of a system call: a thread stepping over its `syscall` or
/// `svc` stops here, the step done - once, just after it.
pub fn after_syscall(frame: &mut impl UserFrame) {
    if STEPPING.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(process) = process::current() else { return };
    let me = crate::threads::current();
    if !process.debug.lock().steps.iter().any(|s| s.thread == me) {
        return;
    }
    drop(process);
    checkpoint(frame);
    after_return(frame);
}

/// Whether the current thread is to step from `pc` on its way back - for
/// x86's system call return, which sets the trap flag itself.
pub fn steps_from(pc: u64) -> bool {
    if STEPPING.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(process) = process::current() else { return false };
    let me = crate::threads::current();
    let found = process.debug.lock().steps.iter().any(|s| s.thread == me && s.from == pc);
    found
}

/// The debug exception that ends a step (x86's DR6.BS, AArch64's
/// software-step exception), from a program. One nobody asked for - a
/// program setting its own trap flag, or a step left over by a detach -
/// is dropped, with the flag.
pub fn stepped(frame: &mut impl UserFrame) {
    let me = crate::threads::current();
    let ours = process::current().is_some_and(|process| {
        let mut state = process.debug.lock();
        state.steps.iter_mut().find(|s| s.thread == me).map(|step| step.trapped = true).is_some()
    });
    if !ours {
        frame.set_step(false);
        // AArch64's MDSCR_EL1.SS may be left on: reloaded on the way back.
        LOADED[crate::arch::cpu()].store(UNKNOWN, Ordering::Relaxed);
    }
}

/// What a hardware slot reported.
pub enum Hit {
    /// x86-64: DR6's B0-B3, the slots that matched.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    Slots(u8),
    /// AArch64: a breakpoint, at this pc.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    Breakpoint(u64),
    /// AArch64: a watchpoint, for this address (FAR_EL1).
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    Watchpoint(u64),
}

/// A program's thread hit a hardware breakpoint or watchpoint: it stops
/// on its way back, reason HARDWARE with the slot. A hit of a slot no
/// longer set (detached, cleared) is dropped: the way back reloads the
/// registers without it.
pub fn hardware(frame: &impl UserFrame, hit: Hit) {
    let Some(process) = process::current() else { return };
    let me = crate::threads::current();
    let mut state = process.debug.lock();
    if !state.attached {
        LOADED[crate::arch::cpu()].store(UNKNOWN, Ordering::Relaxed);
        return;
    }
    let found = match hit {
        Hit::Slots(mask) => (0..4).find(|&n| mask & 1 << n != 0 && state.slots[n].is_some()).map(|n| {
            let slot = state.slots[n].expect("checked");
            (n, if slot.kind == Kind::Execute { frame.pc() } else { slot.address })
        }),
        Hit::Breakpoint(pc) => (0..hwdebug::WATCH_BASE).find(|&n| state.slots[n].is_some_and(|s| s.address == pc)).map(|n| (n, pc)),
        Hit::Watchpoint(address) => (hwdebug::WATCH_BASE..hwdebug::SLOTS)
            .find(|&n| state.slots[n].is_some_and(|s| address >= s.address & !7 && address < s.address + s.length))
            .map(|n| (n, address)),
    };
    let Some((slot, address)) = found else {
        LOADED[crate::arch::cpu()].store(UNKNOWN, Ordering::Relaxed);
        return;
    };
    let number = (slot - if slot >= hwdebug::WATCH_BASE && cfg!(target_arch = "aarch64") { hwdebug::WATCH_BASE } else { 0 }) as u64;
    state.stop = true;
    state.pending.push((me, reason::HARDWARE | number << 8, address));
}

/// x86-64: a debug exception in the kernel - a watched address touched
/// by the kernel itself, copying for the program: not the program's
/// doing, so not a stop - but counted, so that a watchpoint that missed
/// writes the kernel made is seen to have (told at every detach). One
/// count for the machine, not the process: this may run where GS is
/// still the program's (a #DB held back by `mov ss` past a `syscall`),
/// so it touches nothing but this.
pub fn kernel_hit() {
    KERNEL_HITS.fetch_add(1, Ordering::Relaxed);
}

static KERNEL_HITS: AtomicU64 = AtomicU64::new(0);

/// The switch to `thread` of `process` (None: a kernel thread), on this
/// CPU: its debug registers made the arriving thread's - its process's
/// slots, its step - or cleared. Nothing when no process has any and
/// the registers hold nothing.
pub fn switching(process: Option<&Arc<Process>>, thread: u64) {
    let cpu = crate::arch::cpu();
    if ARMED.load(Ordering::Acquire) == 0 && STEPPING.load(Ordering::Acquire) == 0 && LOADED[cpu].load(Ordering::Relaxed) == 0 {
        return;
    }
    load(cpu, process, thread);
}

/// This CPU's debug registers, for `thread` of `process` - written only
/// if what they hold is not that already.
fn load(cpu: usize, process: Option<&Arc<Process>>, thread: u64) {
    let (key, slots, step) = match process {
        Some(process) => wanted(process, thread),
        None => (0, None, false),
    };
    if LOADED[cpu].load(Ordering::Relaxed) == key {
        return;
    }
    regs::apply(slots.as_ref(), step);
    LOADED[cpu].store(key, Ordering::Relaxed);
}

/// What `thread` of `process` wants in the registers, and a key naming
/// it (0: nothing): the process, its slots' generation, whether it
/// steps, whether its slots are off meanwhile.
fn wanted(process: &Process, thread: u64) -> (u64, Option<Slots>, bool) {
    let state = process.debug.lock();
    if !state.attached {
        return (0, None, false);
    }
    let any = state.slots.iter().any(Option::is_some);
    let step = state.steps.iter().find(|s| s.thread == thread);
    // x86's step is the trap flag, in the thread's own flags.
    let stepping = step.is_some() && cfg!(target_arch = "aarch64");
    let disarm = step.is_some_and(|s| s.disarm);
    if !any && !stepping {
        return (0, None, false);
    }
    let key = 1 << 62 | process.pid << 24 | (state.generation & 0x3f_ffff) << 2 | u64::from(stepping) << 1 | u64::from(disarm);
    (key, (any && !disarm).then_some(state.slots), stepping)
}

/// The CPU's debug registers, where the kernel has them.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod regs {
    pub use crate::arch::debugregs::{apply, slot_counts, CPU};
    pub const STEPS: bool = true;
}

/// None elsewhere (RISC-V, so far): STEP, HW_SET and HW_SLOTS answer
/// UnknownCall.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
mod regs {
    pub const CPU: kernel64::hwdebug::Cpu = kernel64::hwdebug::Cpu::X86_64;
    pub const STEPS: bool = false;
    pub fn apply(_slots: Option<&kernel64::hwdebug::Slots>, _step: bool) {}
    pub fn slot_counts() -> (usize, usize) {
        (0, 0)
    }
}

/// A process's first thread, before its first instruction: if it was
/// started stopped, it stops here, as at a checkpoint, with the
/// registers it is about to start with. Returns what it starts with -
/// changed, if the debugger changed the pc, the stack pointer or the
/// first two argument registers (the rest are not the start's to give).
/// The last: whether it starts single-stepping (the debugger's STEP at
/// the entry), this CPU's registers then set for it.
pub fn entry(entry: u64, stack: u64, first: u64, second: u64) -> (u64, u64, u64, u64, bool) {
    let Some(process) = process::current() else { return (entry, stack, first, second, false) };
    if !process.debug.lock().stop {
        return (entry, stack, first, second, false);
    }
    let mut context = Context::zeroed();
    context.pc = entry;
    context.sp = stack;
    context.registers[FIRST] = first;
    context.registers[SECOND] = second;
    context.flags = ENTRY_FLAGS;
    let (changed, _) = stop_here(&process, context);
    let me = crate::threads::current();
    let step = process.debug.lock().steps.iter().any(|s| s.thread == me);
    if step {
        load(crate::arch::cpu(), Some(&process), me);
    }
    // Killed while it waited (the debugger's `kill`): it ends here,
    // before its first instruction, as the return path would end it.
    drop(process);
    process::stop_if_killed();
    let (entry, stack, first, second) = match changed {
        // Only user addresses: never a start in the kernel's half.
        Some(changed) if changed.pc < abi::USER_END && changed.sp < abi::USER_END => {
            (changed.pc, changed.sp, changed.registers[FIRST], changed.registers[SECOND])
        }
        _ => (entry, stack, first, second),
    };
    (entry, stack, first, second, step)
}

/// Where a `Context` keeps the first two argument registers, and the
/// flags a program starts with (as `enter_user` sets them): rdi and rsi,
/// interrupts on; x0 and x1, EL0.
#[cfg(target_arch = "x86_64")]
const FIRST: usize = 5;
#[cfg(target_arch = "x86_64")]
const SECOND: usize = 4;
#[cfg(target_arch = "x86_64")]
const ENTRY_FLAGS: u64 = 0x202;
#[cfg(not(target_arch = "x86_64"))]
const FIRST: usize = 0;
#[cfg(not(target_arch = "x86_64"))]
const SECOND: usize = 1;
#[cfg(not(target_arch = "x86_64"))]
const ENTRY_FLAGS: u64 = 0;

/// Stops the current thread, its registers `context`, until it is let
/// go - all together (CONTINUE), or alone (STEP) - or detached, or
/// killed: then the return path ends it. Returns its registers if the
/// debugger changed them, and why it stopped.
fn stop_here(process: &Process, context: Context) -> (Option<Context>, u64) {
    let number = crate::threads::current();
    let why = {
        let mut state = process.debug.lock();
        // j57-4's rule: never stopped while its process must stop.
        if !kernel64::exec::stays_stopped(state.stop, process.must_stop()) {
            return (None, 0);
        }
        let pending = state.pending.iter().position(|p| p.0 == number).or_else(|| state.pending.iter().position(|p| p.0 == 0));
        let (_, reason, address) = pending.map_or((0, reason::ASKED, context.pc), |at| state.pending.remove(at));
        // Its record from inside the call it now returns from (K262):
        // replaced by this stop, and told again (`reported_after_park`):
        // its registers are now the call's answer, and writable.
        let parked = state.stopped.iter().position(|s| s.number == number && s.parked).map(|at| state.stopped.remove(at).reported);
        let reported = kernel64::incall::reported_after_park(parked);
        let first = state.stopped.is_empty();
        state.stopped.push(Stopped { number, context, changed: false, reason, address, reported, release: false, parked: false });
        (reason, first)
    };
    let (why, first) = why;
    CHANGED.wake_all();
    // The process's first stopped thread (a breakpoint, a step's end, a
    // watchpoint): the others asleep in system calls record theirs too
    // (K262), as STOP has them - all-stop, as a debugger expects.
    if first {
        wake_threads(process);
    }
    // Until let go - all, or this one alone (STEP) - or killed, or an
    // exec stops its threads (j57-4's rule): then the return path ends it,
    // and the exec, which waits for it, goes on. (Cut short by a signal,
    // it goes on: its next return stops it again.)
    let held = || {
        let state = process.debug.lock();
        kernel64::exec::stays_stopped(state.stop, process.must_stop()) && !state.stopped.iter().any(|s| s.number == number && s.release)
    };
    let _ = CHANGED.wait_while(held);
    let mut state = process.debug.lock();
    let Some(at) = state.stopped.iter().position(|s| s.number == number) else { return (None, why) };
    let stopped = state.stopped.remove(at);
    (stopped.changed.then_some(stopped.context), why)
}

/// Every thread of `target` woken (K262): one waiting in a system call
/// looks, finds its process stopping, and records its stop there
/// (`park_in_call`); a running or held one is not affected (a wake of a
/// thread not asleep does nothing; a held one looks again and waits on).
fn wake_threads(target: &Process) {
    for id in target.thread_ids() {
        crate::threads::wake(id);
    }
}

/// A system call begins, its program's registers in `frame` (K262): kept
/// for `park_in_call` until `call_ends`. Only x86_64 and AArch64 call it;
/// elsewhere a thread waiting in a call stops when the call returns.
/// (x86-64's: `call_begins_off`.)
#[cfg(not(target_arch = "x86_64"))]
pub fn call_begins<F: UserFrame>(frame: &F) {
    crate::threads::set_call_frame(Some((frame as *const F as usize, context_at::<F>)));
}

/// `call_begins` with interrupts off already (x86-64's entry).
#[cfg(target_arch = "x86_64")]
pub fn call_begins_off<F: UserFrame>(frame: &F) {
    crate::threads::set_call_frame_off(Some((frame as *const F as usize, context_at::<F>)));
}

/// `call_ends` with interrupts off already: x86-64's, after
/// `syscall::dispatch`, which goes back with them off.
#[cfg(target_arch = "x86_64")]
pub fn call_ends_off() {
    crate::threads::set_call_frame_off(None);
}

/// The system call that `call_begins` began has returned.
#[cfg(not(target_arch = "x86_64"))]
pub fn call_ends() {
    crate::threads::set_call_frame(None);
}

/// The registers in the frame at `at`, which is an `F`.
///
/// # Safety
/// `at` must be the frame `call_begins` was given, by the thread still
/// in that call: on its own kernel stack, below everything the call
/// does, and not written during it (the way in copied the arguments
/// out; the answer is written after `call_ends`).
unsafe fn context_at<F: UserFrame>(at: usize) -> Context {
    // SAFETY: as the function's.
    unsafe { (*(at as *const F)).context() }
}

/// For a wait, with interrupts off, after its "I am waiting" (threads.rs,
/// rule 2): whether the current thread, in a system call, is to record a
/// debugger's stop of its process before waiting on (`park_in_call`).
/// Nothing is looked up unless some process has a debugger.
pub fn park_due() -> bool {
    if ATTACHED.load(Ordering::Acquire) == 0 || crate::threads::call_frame().is_none() {
        return false;
    }
    let Some(process) = process::current() else { return false };
    let me = crate::threads::current();
    let state = process.debug.lock();
    let stepping = state.steps.iter().any(|s| s.thread == me);
    let recorded = state.stopped.iter().any(|s| s.number == me);
    kernel64::incall::parks(state.stop, process.must_stop(), stepping, recorded)
}

/// The current thread, waiting in a system call, records its stop there
/// (K262): its registers as the call came in (the frame `call_begins`
/// kept), reason ASKED with IN_CALL, told by WAIT as any stop. It is not
/// held: the caller goes back to its wait. Interrupts on, no lock held.
pub fn park_in_call() {
    let Some(process) = process::current() else { return };
    let Some((at, read)) = crate::threads::call_frame() else { return };
    // SAFETY: the frame this thread's own call began with; it is in that
    // call now (`call_ends` clears it before the call's answer is written).
    let context = unsafe { read(at) };
    let me = crate::threads::current();
    {
        let mut state = process.debug.lock();
        let stepping = state.steps.iter().any(|s| s.thread == me);
        let recorded = state.stopped.iter().any(|s| s.number == me);
        if !kernel64::incall::parks(state.stop, process.must_stop(), stepping, recorded) {
            return;
        }
        state.stopped.push(Stopped {
            number: me,
            context,
            changed: false,
            reason: reason::ASKED | reason::IN_CALL,
            address: context.pc,
            reported: false,
            release: false,
            parked: true,
        });
    }
    CHANGED.wake_all();
}

/// `process` is to be started stopped (abi::SPAWN_STOPPED), for whoever
/// holds its handle with DEBUG: its first thread stops at `entry` (above), reason ENTRY.
pub fn stop_at_entry(process: &Process, entry: u64) {
    let mut state = process.debug.lock();
    attach(&mut state);
    // Not yet claimed: the starter may pass the handle on (init does,
    // to whoever asked it) - the debugger is whoever uses it first.
    // Until then, whoever lets go of a handle with DEBUG to it frees it.
    state.debugger = 0;
    state.stop = true;
    state.pending.push((0, reason::ENTRY, entry));
}

/// The debugger has let go of `target`: nothing it asked for stays. Its
/// stopped threads go on (with the registers it gave them), threads
/// stop no more, and a breakpoint left in the code is passed over, as
/// in a process never debugged.
pub fn detach(target: &Process) -> bool {
    let Some(stopped) = clear(target) else { return false };
    let missed = KERNEL_HITS.swap(0, Ordering::Relaxed);
    // Said, so that a test (debug-test) and a person can see it happen.
    kprintln!(
        "[debug] {} {:?} detached: {stopped} stopped threads let go; {missed} touches of watched memory by the kernel not reported (since the last detach, any process)",
        target.pid,
        target.name
    );
    true
}

/// Every trace of debugging gone from `target`: not attached, no stop,
/// no step (the trap flag and PSTATE.SS are put back by nobody, and one
/// still on a running thread is dropped at its exception: `stepped`),
/// no slot (each CPU's registers cleared at its next switch or way back:
/// their key no longer matches). Its stopped threads let go. None if it
/// was not attached; else how many were stopped.
fn clear(target: &Process) -> Option<usize> {
    let stopped = {
        let mut state = target.debug.lock();
        if !state.attached {
            return None;
        }
        state.attached = false;
        ATTACHED.fetch_sub(1, Ordering::AcqRel);
        state.stop = false;
        state.pending.clear();
        state.debugger = 0;
        STEPPING.fetch_sub(state.steps.len(), Ordering::AcqRel);
        state.steps.clear();
        if state.slots.iter().any(Option::is_some) {
            ARMED.fetch_sub(1, Ordering::AcqRel);
        }
        state.slots = [None; hwdebug::SLOTS];
        state.generation += 1;
        // Those recorded in a call (K262) were never held: forgotten, and
        // not counted among those let go.
        state.stopped.retain(|s| !s.parked);
        state.stopped.len()
    };
    CHANGED.wake_all();
    Some(stopped)
}

/// `process` is ending: whatever debugging it had is gone with it,
/// quietly (its steps and slots no longer counted).
pub fn ending(process: &Process) {
    let _ = clear(process);
}

/// `closer` closed a handle to `target` that had DEBUG: if it is the
/// debugger (or none has claimed `target` yet) and holds no other such
/// handle, `target` is detached.
pub fn closed(target: &Arc<Process>, closer: &Process) {
    if !lets_go(target, closer.pid) {
        return;
    }
    let still = closer.handles.lock().any(|object, rights| {
        rights.contains(Rights(rights::DEBUG)) && matches!(object, Object::Process(other) if Arc::ptr_eq(other, target))
    });
    if !still {
        detach(target);
    }
}

/// `ending` is ending, its handles closed: every process it was
/// debugging - or held with DEBUG, not yet claimed - is detached.
pub fn ended(ending: &Process, objects: &[(Object, Rights)]) {
    for (object, rights) in objects {
        if let Object::Process(target) = object {
            if rights.contains(Rights(rights::DEBUG)) && lets_go(target, ending.pid) {
                detach(target);
            }
        }
    }
}

/// A handle with DEBUG to `target` was in a message nobody received,
/// buried with the channel end it waited at (ipc.rs `bury`): nobody
/// holds it now. If nobody has claimed `target` yet - a process started
/// stopped, whose handle was on its way to whoever asked for it - it is
/// detached and goes on; else its debugger keeps it (debug-buried-1).
pub fn buried(target: &Process) {
    if lets_go_as(target, LettingGo::Buried) {
        detach(target);
    }
}

/// Whether `pid`, letting go of a handle with DEBUG to `target`, lets
/// go of the debugging: it is the debugger, or there is none yet.
fn lets_go(target: &Process, pid: u64) -> bool {
    lets_go_as(target, LettingGo::Holder(pid))
}

fn lets_go_as(target: &Process, who: LettingGo) -> bool {
    let state = target.debug.lock();
    kernel64::exec::lets_go(state.attached, state.debugger, who)
}

/// A breakpoint was reached at `address` in the current process. True
/// if a debugger is attached - the process then stops, this thread
/// first (its caller goes on to the return path); false if not: the
/// breakpoint is passed over, as before.
pub fn breakpoint(address: u64) -> bool {
    let Some(process) = process::current() else { return false };
    let mut state = process.debug.lock();
    if !state.attached {
        return false;
    }
    state.stop = true;
    state.pending.push((crate::threads::current(), reason::BREAKPOINT, address));
    true
}

fn target(handle: Handle) -> Result<Arc<Process>, Error> {
    match process::current().ok_or(Error::InvalidHandle)?.handles.lock().get(handle, Rights(rights::DEBUG))? {
        Object::Process(target) => Ok(Arc::clone(target)),
        _ => Err(Error::WrongType),
    }
}

/// The most bytes READ and WRITE move in one call.
const BYTES_MAX: u64 = 4096;

/// `process_debug(handle, op, a, b, c)`.
pub fn call(handle: Handle, operation: u64, a: u64, b: u64, c: u64) -> Result<u64, Error> {
    let target = target(handle)?;
    {
        let mut state = target.debug.lock();
        // Refused once the process execs (J57, Track A's review of
        // j57-4) - every operation, STEP and the slots too: the exec let
        // the debugger go, and a STOP or a step now would park the old
        // program's threads where the exec waits for them. Checked under
        // the debug lock, which `detach` takes after the exec began: a
        // call that saw it running is undone by the detach, and a stop
        // after that is let go by `stop_here`'s rule.
        if !target.debuggable() {
            return Err(Error::Interrupted);
        }
        attach(&mut state);
        state.debugger = process::current().map_or(0, |me| me.pid);
    }
    match operation {
        op::STOP => {
            target.debug.lock().stop = true;
            // Its threads waiting in system calls record their stops
            // where they wait (K262): woken to look, after the flag.
            wake_threads(&target);
            Ok(0)
        }
        op::CONTINUE => {
            let mut state = target.debug.lock();
            state.stop = false;
            // Those recorded in a call (K262) were never held: they wait
            // on in their calls, forgotten here.
            state.stopped.retain(|s| !s.parked);
            // AArch64: a thread at a hardware breakpoint or watchpoint
            // steps past it with its slots off, first (no resume flag).
            if cfg!(target_arch = "aarch64") {
                let past: Vec<Step> = state
                    .stopped
                    .iter()
                    .filter(|s| s.reason & 0xff == reason::HARDWARE && !state.steps.iter().any(|t| t.thread == s.number))
                    .map(|s| Step { thread: s.number, from: s.context.pc, report: false, disarm: true, trapped: false })
                    .collect();
                STEPPING.fetch_add(past.len(), Ordering::AcqRel);
                state.steps.extend(past);
            }
            drop(state);
            CHANGED.wake_all();
            Ok(0)
        }
        op::STEP => {
            if !regs::STEPS {
                return Err(Error::UnknownCall);
            }
            let mut state = target.debug.lock();
            if state.steps.iter().any(|s| s.thread == a) {
                return Err(Error::InvalidArgument);
            }
            let stopped = state.stopped.iter_mut().find(|s| s.number == a && !s.release).ok_or(Error::InvalidArgument)?;
            // Recorded in a call (K262): the step is the call's end - a
            // system call is one instruction. Its record goes; it stops
            // just after the call returns: its step is `trapped` already,
            // so the checkpoint on the call's way back takes it - before
            // any signal is delivered (a handler, if one is due, runs
            // after this stop, when the thread is let go).
            if stopped.parked {
                let from = stopped.context.pc;
                state.stopped.retain(|s| s.number != a);
                state.steps.push(Step { thread: a, from, report: true, disarm: false, trapped: true });
                STEPPING.fetch_add(1, Ordering::AcqRel);
                return Ok(0);
            }
            stopped.release = true;
            let step = Step {
                thread: a,
                from: stopped.context.pc,
                report: true,
                disarm: cfg!(target_arch = "aarch64") && stopped.reason & 0xff == reason::HARDWARE,
                trapped: false,
            };
            state.steps.push(step);
            STEPPING.fetch_add(1, Ordering::AcqRel);
            drop(state);
            CHANGED.wake_all();
            Ok(0)
        }
        op::HW_SET => {
            let (breakpoints, watchpoints) = regs::slot_counts();
            if breakpoints + watchpoints == 0 {
                return Err(Error::UnknownCall);
            }
            let index = hwdebug::index(regs::CPU, a, breakpoints, watchpoints).ok_or(Error::InvalidArgument)?;
            let slot = if b == 0 { None } else { Some(hwdebug::check(regs::CPU, index, b, c, abi::USER_END)?) };
            // (x86-64: a read watch on what `mov ss` loads, or a step
            // from it, holds the #DB back past a following `syscall`
            // into the kernel's entry: idt.rs's `debug_entry` drops it
            // there - hwdebug::debug_entry says how.)
            let mut state = target.debug.lock();
            let had = state.slots.iter().any(Option::is_some);
            state.slots[index] = slot;
            let has = state.slots.iter().any(Option::is_some);
            if had != has {
                if has {
                    ARMED.fetch_add(1, Ordering::AcqRel);
                } else {
                    ARMED.fetch_sub(1, Ordering::AcqRel);
                }
            }
            // Its threads load the change at their next switch or way
            // back: a running one within a tick.
            state.generation += 1;
            Ok(0)
        }
        op::HW_SLOTS => {
            let (breakpoints, watchpoints) = regs::slot_counts();
            if breakpoints + watchpoints == 0 {
                return Err(Error::UnknownCall);
            }
            let kept = |n: usize| n.min(hwdebug::WATCH_BASE) as u64;
            Ok(kept(breakpoints) | kept(watchpoints) << 32)
        }
        op::WAIT => {
            // Polled a tick at a time: a debugger waits for a person.
            for tick in 0..=a {
                let found = {
                    let mut state = target.debug.lock();
                    state.stopped.iter_mut().find(|s| !s.reported).map(|s| {
                        s.reported = true;
                        (s.number, Stop { reason: s.reason, address: s.address, pid: target.pid })
                    })
                };
                if let Some((number, stop)) = found {
                    let words = stop.to_words();
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
                    process::copy_to_user(b, &bytes)?;
                    return Ok(number);
                }
                if tick < a && !crate::threads::sleep(1) {
                    return Err(Error::Interrupted);
                }
            }
            Err(Error::TimedOut)
        }
        op::READ => {
            if c > BYTES_MAX {
                return Err(Error::InvalidArgument);
            }
            let mut bytes = alloc::vec![0u8; c as usize];
            target.debug_memory(a, &mut bytes, false)?;
            process::copy_to_user(b, &bytes)?;
            Ok(c)
        }
        op::WRITE => {
            if c > BYTES_MAX {
                return Err(Error::InvalidArgument);
            }
            let mut bytes = process::copy_from_user(b, c)?;
            target.debug_memory(a, &mut bytes, true)?;
            Ok(c)
        }
        op::GET_REGISTERS => {
            let bytes = {
                let state = target.debug.lock();
                state.stopped.iter().find(|s| s.number == a).ok_or(Error::InvalidArgument)?.context.to_bytes()
            };
            process::copy_to_user(b, &bytes)?;
            Ok(0)
        }
        op::IMAGES => {
            let biases = process::image_biases(&target);
            let words: Vec<u8> = biases.iter().take(c as usize).flat_map(|bias| bias.to_ne_bytes()).collect();
            process::copy_to_user(b, &words)?;
            Ok(biases.len() as u64)
        }
        op::THREADS => {
            let ids = target.thread_ids();
            let words: Vec<u8> = ids.iter().take(c as usize).flat_map(|id| id.to_ne_bytes()).collect();
            process::copy_to_user(b, &words)?;
            Ok(ids.len() as u64)
        }
        op::ALLOCATE => {
            let start = process::debug_allocate(&target, a, b)?;
            target.debug.lock().allocations.push(start);
            Ok(start)
        }
        op::FREE => {
            {
                let mut state = target.debug.lock();
                let n = state.allocations.iter().position(|&start| start == a).ok_or(Error::InvalidArgument)?;
                state.allocations.swap_remove(n);
            }
            process::debug_free(&target, a)
        }
        op::SET_REGISTERS => {
            let bytes = process::copy_from_user(b, abi::signal::CONTEXT_SIZE as u64)?;
            let context = Context::from_bytes(&bytes).ok_or(Error::InvalidArgument)?;
            let mut state = target.debug.lock();
            let stopped = state.stopped.iter_mut().find(|s| s.number == a).ok_or(Error::InvalidArgument)?;
            // Recorded in a call (K262): its call has not answered, and
            // what it answers goes into these registers - not changed.
            if stopped.parked {
                return Err(Error::InvalidArgument);
            }
            stopped.context = context;
            stopped.changed = true;
            Ok(0)
        }
        _ => Err(Error::InvalidArgument),
    }
}
