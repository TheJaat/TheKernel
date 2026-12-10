//! The debugger's call (TheTaaJ K142, abi::debug): stop a process, read
//! and write its memory and its stopped threads' registers, and stop it
//! at breakpoints - on a process handle with `rights::DEBUG`, which only
//! whoever started the process holds.
//!
//! A thread stops at its next return to the program (`checkpoint`,
//! called first thing by `signals::on_return`): its registers are then
//! what it will go back to, kept here as a `signal::Context` while it
//! waits - read, and perhaps changed, by the debugger - and put back
//! when it is let go. A thread waiting in a system call stops when the
//! call returns.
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
use kernel64::cap::Rights;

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
    /// Why the next thread to stop does: a breakpoint's, else ASKED.
    pending: Option<(u64, u64)>,
    /// The debugger's pid: whoever last used the call - 0 for none yet,
    /// as for a program started stopped, until its holder uses it.
    debugger: u64,
}

struct Stopped {
    /// The thread's id.
    number: u64,
    context: Context,
    changed: bool,
    reason: u64,
    address: u64,
    /// Told to the debugger by WAIT.
    reported: bool,
}

/// Every stopping and every letting go: what stopped threads and a
/// debugger in WAIT wait on.
static CHANGED: WaitQueue = WaitQueue::new();

/// On the way back to the program: if the process is to stop, this
/// thread stops here until it is let go, its registers given to the
/// debugger - and back, as the debugger left them.
pub fn checkpoint(frame: &mut impl UserFrame) {
    let Some(process) = process::current() else { return };
    if !process.debug.lock().stop {
        return;
    }
    if let Some(changed) = stop_here(&process, frame.context()) {
        frame.restore(&changed);
    }
}

/// A process's first thread, before its first instruction: if it was
/// started stopped, it stops here, as at a checkpoint, with the
/// registers it is about to start with. Returns what it starts with -
/// changed, if the debugger changed the pc, the stack pointer or the
/// first two argument registers (the rest are not the start's to give).
pub fn entry(entry: u64, stack: u64, first: u64, second: u64) -> (u64, u64, u64, u64) {
    let Some(process) = process::current() else { return (entry, stack, first, second) };
    if !process.debug.lock().stop {
        return (entry, stack, first, second);
    }
    let mut context = Context::zeroed();
    context.pc = entry;
    context.sp = stack;
    context.registers[FIRST] = first;
    context.registers[SECOND] = second;
    context.flags = ENTRY_FLAGS;
    let changed = stop_here(&process, context);
    // Killed while it waited (the debugger's `kill`): it ends here,
    // before its first instruction, as the return path would end it.
    drop(process);
    process::stop_if_killed();
    match changed {
        // Only user addresses: never a start in the kernel's half.
        Some(changed) if changed.pc < abi::USER_END && changed.sp < abi::USER_END => {
            (changed.pc, changed.sp, changed.registers[FIRST], changed.registers[SECOND])
        }
        Some(_) => (entry, stack, first, second),
        None => (entry, stack, first, second),
    }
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
/// go - or detached, or killed: then the return path ends it. Returns
/// its registers if the debugger changed them.
fn stop_here(process: &Process, context: Context) -> Option<Context> {
    let number = crate::threads::current();
    {
        let mut state = process.debug.lock();
        if !state.stop {
            return None;
        }
        let (reason, address) = state.pending.take().unwrap_or((reason::ASKED, context.pc));
        state.stopped.push(Stopped { number, context, changed: false, reason, address, reported: false });
    }
    CHANGED.wake_all();
    // (Cut short by a signal, it goes on: its next return stops it again.)
    let _ = CHANGED.wait_while(|| process.debug.lock().stop && !process.kill_requested());
    let mut state = process.debug.lock();
    let at = state.stopped.iter().position(|s| s.number == number)?;
    let stopped = state.stopped.remove(at);
    stopped.changed.then_some(stopped.context)
}

/// `process` is to be started stopped (abi::SPAWN_STOPPED), for whoever
/// holds its handle with DEBUG: its first thread stops at `entry` (above), reason ENTRY.
pub fn stop_at_entry(process: &Process, entry: u64) {
    let mut state = process.debug.lock();
    state.attached = true;
    // Not yet claimed: the starter may pass the handle on (init does,
    // to whoever asked it) - the debugger is whoever uses it first.
    // Until then, whoever lets go of a handle with DEBUG to it frees it.
    state.debugger = 0;
    state.stop = true;
    state.pending = Some((reason::ENTRY, entry));
}

/// The debugger has let go of `target`: nothing it asked for stays. Its
/// stopped threads go on (with the registers it gave them), threads
/// stop no more, and a breakpoint left in the code is passed over, as
/// in a process never debugged.
pub fn detach(target: &Process) {
    let stopped = {
        let mut state = target.debug.lock();
        if !state.attached {
            return;
        }
        state.attached = false;
        state.stop = false;
        state.pending = None;
        state.debugger = 0;
        state.stopped.len()
    };
    CHANGED.wake_all();
    // Said, so that a test (debug-test) and a person can see it happen.
    kprintln!("[debug] {} {:?} detached: {stopped} stopped threads let go", target.pid, target.name);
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

/// Whether `pid`, letting go of a handle with DEBUG to `target`, lets
/// go of the debugging: it is the debugger, or there is none yet.
fn lets_go(target: &Process, pid: u64) -> bool {
    let state = target.debug.lock();
    state.attached && (state.debugger == pid || state.debugger == 0)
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
    state.pending = Some((reason::BREAKPOINT, address));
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
        state.attached = true;
        state.debugger = process::current().map_or(0, |me| me.pid);
    }
    match operation {
        op::STOP => {
            target.debug.lock().stop = true;
            Ok(0)
        }
        op::CONTINUE => {
            target.debug.lock().stop = false;
            CHANGED.wake_all();
            Ok(0)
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
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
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
        op::THREADS => {
            let ids = target.thread_ids();
            let words: Vec<u8> = ids.iter().take(c as usize).flat_map(|id| id.to_le_bytes()).collect();
            process::copy_to_user(b, &words)?;
            Ok(ids.len() as u64)
        }
        op::SET_REGISTERS => {
            let bytes = process::copy_from_user(b, abi::signal::CONTEXT_SIZE as u64)?;
            let context = Context::from_bytes(&bytes).ok_or(Error::InvalidArgument)?;
            let mut state = target.debug.lock();
            let stopped = state.stopped.iter_mut().find(|s| s.number == a).ok_or(Error::InvalidArgument)?;
            stopped.context = context;
            stopped.changed = true;
            Ok(0)
        }
        _ => Err(Error::InvalidArgument),
    }
}
