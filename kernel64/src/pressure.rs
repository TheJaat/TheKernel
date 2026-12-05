//! The memory-pressure signal (K86, TheTaaJ memory-1): a handle
//! (call::MEMORY_PRESSURE) that any program may wait on, with the others
//! it waits on (OBJECT_WAIT), and that is ready while free frames are
//! under twice the kernel's reserve - before the calls that allocate are
//! refused (at half of it, `mm::kernel_room`). A program that keeps a
//! cache gives some back when it is ready; it stays ready, as a channel
//! with a message does, until there is room again, so a program that has
//! given back what it can waits on it with a deadline or not at all.
//!
//! Looked at on the boot CPU's timer tick: the waiters are woken when it
//! turns ready, not on every tick after.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::irqlock::IrqLock;
use crate::threads::WaitQueue;

/// The threads waiting on a pressure handle.
pub static WAITERS: WaitQueue = WaitQueue::new();

/// Whether free frames were under the level at the last look.
static LOW: AtomicBool = AtomicBool::new(false);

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

/// Looks again; wakes the waiters if memory has just turned low. The
/// timer tick's (boot CPU), and the self-test's.
pub fn check() {
    let turned_low = {
        let _looking = LOOKING.lock();
        let taken = PRETEND_TAKEN.load(Ordering::Relaxed);
        let now = crate::mm::with_frames(|frames| low(frames.free_frames().saturating_sub(taken), frames.reserve()));
        LOW.swap(now, Ordering::Relaxed) != now && now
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
