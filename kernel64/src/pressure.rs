//! The memory-pressure signal (K86, TheTaaJ memory-1): a handle
//! (call::MEMORY_PRESSURE) that any program may wait on, with the others
//! it waits on (OBJECT_WAIT), and that is ready while free frames are
//! under the swap level (`memory::reclaim_level`: 3 x the kernel's
//! reserve on most machines; twice it until swap-stall-1), where reclaim
//! starts too - before the calls that allocate are refused (at half the
//! reserve, `mm::kernel_room`). A program that keeps a
//! cache gives some back when it is ready; it stays ready, as a channel
//! with a message does, until there is room again, so a program that has
//! given back what it can waits on it with a deadline or not at all.
//!
//! It turns ready as the frame that crosses the level is taken (K50:
//! `note`), so a program that looks at it while it allocates sees it
//! however late a tick is. The boot CPU's timer tick looks too: it wakes
//! the waiters when it has turned - not on every tick after - and it
//! alone clears it.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::irqlock::IrqLock;
use crate::threads::WaitQueue;

/// The threads waiting on a pressure handle.
pub static WAITERS: WaitQueue = WaitQueue::new();

/// Whether free frames were under the level at the last look. Written
/// with the frame allocator's lock held, so that a look that counted
/// before another never writes after it.
static LOW: AtomicBool = AtomicBool::new(false);

/// What the last tick's look found: the waiters are woken when that
/// turns. Not LOW's own turning: `note` may have turned it before.
static TOLD: AtomicBool = AtomicBool::new(false);

/// Frames the self-test pretends are gone, to see the signal without
/// running the machine out of memory.
static PRETEND_TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The level: the swap level (`memory::reclaim_level`, 3 x reserve on
/// most machines), where reclaim starts. Twice the reserve until
/// swap-stall-1: with reclaim at 3 x reserve since swap-restart-1, fs's
/// cache grew under reclaim by the very pages it sent to swap, and
/// swapping crawled. One level: caches give back where programs swap.
///
/// k175-9: `free_low` is low memory's (memory::frame's
/// `free_low_frames`): on a 32-bit kernel with high memory the kernel's
/// own memory - the heap, page tables, memory objects, DMA - can run out
/// while most free memory is high memory, and that is pressure too
/// (`reclaim_level::memory_short`). On 64 bits the two counts are one.
pub fn low(free: usize, free_low: usize, reserve: usize) -> bool {
    kernel64::memory::reclaim_level::memory_short(free, free_low, reserve)
}

/// Whether a pressure handle is ready.
pub fn ready() -> bool {
    LOW.load(Ordering::Relaxed)
}

/// One look at a time. The tick's look and the self-test's raced: the
/// tick read PRETEND_TAKEN as 0, the self-test set it and found memory
/// low, and the tick then put its own answer - not low - over that one,
/// so the self-test's next `ready()` said no (a boot panicked so in a
/// whole `make test64`). Held, the count read, the frames counted and
/// LOW set go together, so the last look's answer is a whole one.
static LOOKING: IrqLock<()> = IrqLock::new(());

/// The frame allocator was just used (its lock still held): `free`
/// frames are left, `free_low` of them low memory (k175-9). Turns the
/// signal on if that is low. Only on - the
/// tick clears it - and wakes nobody: the caller may hold a process's
/// tables or the scheduler's lock, so the waiters are the tick's.
///
/// K50: with the tick alone, a host that gave CPU 0 no time for a while
/// let a program on another CPU take everything from the level to the
/// reserve between two looks. It was ended for want of memory without
/// having been told that memory was low (bigmem64-test, 1 run of 30).
pub fn note(free: usize, free_low: usize, reserve: usize) {
    let taken = PRETEND_TAKEN.load(Ordering::Relaxed);
    if !LOW.load(Ordering::Relaxed) && low(free.saturating_sub(taken), free_low.saturating_sub(taken), reserve) {
        LOW.store(true, Ordering::Relaxed);
    }
}

/// The self-test's: `frames` more pretended gone, and nobody looking -
/// the next frame taken is to notice.
pub fn pretend_taken_unseen(frames: usize) {
    PRETEND_TAKEN.store(frames, Ordering::Relaxed);
}

/// Looks again; wakes the waiters if memory has just turned low. The
/// timer tick's (boot CPU), and the self-test's. Says what the look
/// found (k175-9's self-test asks: LOW alone would not show a wrong
/// look, since `with_frames`'s own `note` turns it on again).
pub fn check() -> bool {
    let (now, turned_low) = {
        let _looking = LOOKING.lock();
        let taken = PRETEND_TAKEN.load(Ordering::Relaxed);
        let now = crate::mm::with_frames(|frames| {
            let now = low(frames.free_frames().saturating_sub(taken), frames.free_low_frames().saturating_sub(taken), frames.reserve());
            LOW.store(now, Ordering::Relaxed);
            now
        });
        (now, TOLD.swap(now, Ordering::Relaxed) != now && now)
    };
    // Woken outside the lock: the waiters' queue has a lock of its own.
    if turned_low {
        WAITERS.wake_all();
    }
    now
}

/// The self-test's: pretends `frames` more are gone (0: none).
pub fn pretend_taken(frames: usize) {
    PRETEND_TAKEN.store(frames, Ordering::Relaxed);
    // A look that read the old count ends before this one starts, or
    // starts after it and reads the new count.
    check();
}

// ---- the memory manager (K86, memory-manager-1) ------------------------------
//
// With no frame left, the kernel used to end whichever program touched a
// page next: often a service that needed one page, while the program that
// had taken the rest went on. Whom to end is a choice, and choices are
// user space's. So a program that finds no frame waits, the manager's
// handle turns ready, and the manager ends one of its choosing
// (MEMORY_STOP), which gives its frames back. With no manager - it is not
// started yet, or it ended - nobody waits, and it is as it was. And
// nobody waits for longer than WAIT_TICKS: a manager that does nothing
// costs that, not the machine.

/// The managers' handles that exist.
static MANAGERS: AtomicUsize = AtomicUsize::new(0);
/// The threads waiting for memory, and the managers waiting for those.
static STARVED: AtomicUsize = AtomicUsize::new(0);
pub static MANAGERS_WAITING: WaitQueue = WaitQueue::new();

/// What a manager's handle holds: there is one for as long as this lives.
pub struct Manager {
    /// Its process: it never waits for itself.
    pid: u64,
}

/// The last manager's process (there is one, in this system).
static MANAGER_PID: AtomicU64 = AtomicU64::new(0);

impl Manager {
    pub fn new(pid: u64) -> Manager {
        MANAGER_PID.store(pid, Ordering::Relaxed);
        MANAGERS.fetch_add(1, Ordering::AcqRel);
        Manager { pid }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        MANAGERS.fetch_sub(1, Ordering::AcqRel);
        // Not another's that came meanwhile.
        let _ = MANAGER_PID.compare_exchange(self.pid, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// Whether a manager's handle is ready: somebody waits for memory.
pub fn starved() -> bool {
    STARVED.load(Ordering::Acquire) > 0
}

/// One thread's wait for memory, counted while this lives.
pub struct Waiting {
    process: Arc<crate::process::Process>,
    until: u64,
}

/// How a tick of it went.
pub enum Waited {
    Tick,
    TooLong,
    CutShort,
}

impl Waiting {
    /// None if there is no manager to wait for, or this is it.
    pub fn begin() -> Option<Waiting> {
        let process = crate::process::current()?;
        if MANAGERS.load(Ordering::Acquire) == 0 || process.pid == MANAGER_PID.load(Ordering::Relaxed) {
            return None;
        }
        process.waiting_for_memory.fetch_add(1, Ordering::AcqRel);
        STARVED.fetch_add(1, Ordering::AcqRel);
        MANAGERS_WAITING.wake_all();
        Some(Waiting { process, until: crate::interrupts::ticks() + abi::memory_manager::WAIT_TICKS })
    }

    pub fn a_tick(&self) -> Waited {
        // The manager gone meanwhile: nobody will do anything.
        if crate::interrupts::ticks() >= self.until || MANAGERS.load(Ordering::Acquire) == 0 {
            return Waited::TooLong;
        }
        if crate::threads::sleep(1) { Waited::Tick } else { Waited::CutShort }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.process.waiting_for_memory.fetch_sub(1, Ordering::AcqRel);
        STARVED.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `attempt`, done again at every tick for as long as it fails for want
/// of a frame (`no_frame` says which failures are that) and a manager
/// may free one - the wait `process::fault_in` gives a program's own
/// touch, given to a system call's work (K86's rest, memory-wait-1).
///
/// Only for work done with no lock held: the thread sleeps here. With no
/// manager, or after WAIT_TICKS, or when a kill or a signal cuts the
/// wait short, the last failure is the answer, as it was before.
pub fn retry_for_memory<T, E>(mut attempt: impl FnMut() -> Result<T, E>, no_frame: impl Fn(&E) -> bool) -> Result<T, E> {
    let mut last = attempt();
    if !matches!(&last, Err(error) if no_frame(error)) {
        return last;
    }
    // The built-in programs' unpacked copies let go (boot-fast-2): a
    // cache, and on a machine with no paged objects reclaim never runs
    // to let it go.
    crate::programs::forget_unpacked();
    let Some(waiting) = Waiting::begin() else { return last };
    loop {
        match waiting.a_tick() {
            Waited::Tick => {}
            Waited::TooLong | Waited::CutShort => return last,
        }
        last = attempt();
        if !matches!(&last, Err(error) if no_frame(error)) {
            // Rare - only with memory gone - and the boot test's proof
            // that the wait, not luck, let the call through.
            let waited = crate::interrupts::ticks() + abi::memory_manager::WAIT_TICKS - waiting.until;
            kprintln!(
                "[memory] {} {:?}: a system call waited {} ms for memory, and went on",
                waiting.process.pid,
                waiting.process.name,
                waited * 1000 / crate::interrupts::HZ
            );
            return last;
        }
    }
}
