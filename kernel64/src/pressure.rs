//! The memory-pressure signal (K86, TheTaaJ memory-1): a handle
//! (call::MEMORY_PRESSURE) that any program may wait on, with the others
//! it waits on (OBJECT_WAIT), and that is ready while free frames are
//! under twice the kernel's reserve - before the calls that allocate are
//! refused (at half of it, `mm::kernel_room`). A program that keeps a
//! cache gives some back when it is ready; it stays ready, as a channel
//! with a message does, until there is room again, so a program that has
//! given back what it can waits on it with a deadline or not at all.
//!
//! It turns ready as the frame that crosses the level is taken (K50:
//! `note`), so a program that looks at it while it allocates sees it
//! however late a tick is. The boot CPU's timer tick looks too: it wakes
//! the waiters when it has turned - not on every tick after - and it
//! alone clears it.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

/// The level: twice the reserve.
pub fn low(free: usize, reserve: usize) -> bool {
    free < reserve.saturating_mul(2)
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
/// frames are left. Turns the signal on if that is low. Only on - the
/// tick clears it - and wakes nobody: the caller may hold a process's
/// tables or the scheduler's lock, so the waiters are the tick's.
///
/// K50: with the tick alone, a host that gave CPU 0 no time for a while
/// let a program on another CPU take everything from the level to the
/// reserve between two looks. It was ended for want of memory without
/// having been told that memory was low (bigmem64-test, 1 run of 30).
pub fn note(free: usize, reserve: usize) {
    if !LOW.load(Ordering::Relaxed) && low(free.saturating_sub(PRETEND_TAKEN.load(Ordering::Relaxed)), reserve) {
        LOW.store(true, Ordering::Relaxed);
    }
}

/// The self-test's: `frames` more pretended gone, and nobody looking -
/// the next frame taken is to notice.
pub fn pretend_taken_unseen(frames: usize) {
    PRETEND_TAKEN.store(frames, Ordering::Relaxed);
}

/// Looks again; wakes the waiters if memory has just turned low. The
/// timer tick's (boot CPU), and the self-test's.
pub fn check() {
    let turned_low = {
        let _looking = LOOKING.lock();
        let taken = PRETEND_TAKEN.load(Ordering::Relaxed);
        let now = crate::mm::with_frames(|frames| {
            let now = low(frames.free_frames().saturating_sub(taken), frames.reserve());
            LOW.store(now, Ordering::Relaxed);
            now
        });
        TOLD.swap(now, Ordering::Relaxed) != now && now
    };
    // Woken outside the lock: the waiters' queue has a lock of its own.
    if turned_low {
        WAITERS.wake_all();
    }
}

/// The self-test's: pretends `frames` more are gone (0: none).
pub fn pretend_taken(frames: usize) {
    PRETEND_TAKEN.store(frames, Ordering::Relaxed);
    // A look that read the old count ends before this one starts, or
    // starts after it and reads the new count.
    check();
}
