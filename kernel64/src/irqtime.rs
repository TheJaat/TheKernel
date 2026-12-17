//! Time spent in interrupt handlers, kept apart from threads' CPU time
//! (irq-time-1).
//!
//! A thread's CPU time is the time since its CPU last counted (a switch
//! or a tick, `threads::charge`). Without this, an interrupt taken
//! while a thread runs is counted as that thread's. Most interrupts are
//! short, but the serial port's are not under a hypervisor. Under KVM
//! each byte written to the 16550 is an exit to QEMU (about 14 us on
//! MaK-WSL), and its transmit interrupts come back to back while the
//! log has bytes queued, up to the port's share of each tick
//! (`console::SHARE_NS`, 5 ms of 10). The thread the tick woke was
//! billed for all of it. That was e1000's poll on the PC, which `ps`
//! showed at 150-220 ms a window while 17 KB went to the log, against
//! 20 ms in a quiet window. It sent two investigations after the wrong
//! process (onecpu-1's trap 1, display-present-1's e1000 note).
//!
//! Linux's answer is IRQ_TIME_ACCOUNTING: time from a handler's entry
//! to just before its preemption point is the CPU's interrupt time, and
//! is left out of the task's run time (`rq->clock_task`). The same
//! here. Each architecture's handler opens the clock at its entry and
//! closes it before `interrupts::interrupt_done` (`enter`, `leave`).
//! That function may switch threads, and a clock left open across a
//! switch would charge the next thread's time as interrupt time until
//! it was itself interrupted. `take`, at each charge, gives the time
//! since the last charge, including an interrupt still running (the
//! tick charges from inside its own handler).
//!
//! Per CPU, touched only by that CPU with its interrupts off: relaxed
//! atomics, for the `static` only.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// One CPU's interrupt clock.
pub struct IrqClock {
    /// Handlers running on this CPU now, nested ones too (an exception
    /// in a handler, a non-maskable interrupt). Only the outermost is
    /// timed.
    depth: AtomicU64,
    /// When the time not yet counted began: the outermost handler's
    /// entry, or the last `take` if one came during it. 0: before the
    /// clock started (`clock::monotonic` reads 0 until then - on
    /// LoongArch the self-tests run before it). Such a stretch counts
    /// nothing: counted from 0, a handler that ended after the clock
    /// started would add the whole uptime (TheJat-WSL's review of
    /// irq-time-1, mail 250).
    since: AtomicU64,
    /// Time in handlers that ended since the last `take`.
    spent: AtomicU64,
    /// All the interrupt time `take` has handed out.
    total: AtomicU64,
}

impl IrqClock {
    pub const fn new() -> IrqClock {
        IrqClock { depth: AtomicU64::new(0), since: AtomicU64::new(0), spent: AtomicU64::new(0), total: AtomicU64::new(0) }
    }

    /// A handler begins, at `now` (`clock::monotonic`).
    pub fn enter(&self, now: u64) {
        if self.depth.fetch_add(1, Relaxed) == 0 {
            self.since.store(now, Relaxed);
        }
    }

    /// The handler ends, before anything that may switch threads. One
    /// without an `enter` (none should come) is ignored, not counted.
    pub fn leave(&self, now: u64) {
        match self.depth.load(Relaxed) {
            0 => {}
            1 => {
                self.depth.store(0, Relaxed);
                self.spent.fetch_add(elapsed(self.since.load(Relaxed), now), Relaxed);
            }
            more => self.depth.store(more - 1, Relaxed),
        }
    }

    /// The interrupt time since the last `take`, at `now`: the handlers
    /// that ended, and the part of one still running. Added to `total`.
    pub fn take(&self, now: u64) -> u64 {
        let mut time = self.spent.swap(0, Relaxed);
        if self.depth.load(Relaxed) > 0 {
            time += elapsed(self.since.swap(now, Relaxed), now);
        }
        self.total.fetch_add(time, Relaxed);
        time
    }

    /// What `take` would give at `now`, taking nothing: for a reader of
    /// a thread's CPU time between two charges (`PROCESS_CPU`), which
    /// must leave out what the next charge will.
    pub fn pending(&self, now: u64) -> u64 {
        let running = if self.depth.load(Relaxed) > 0 { elapsed(self.since.load(Relaxed), now) } else { 0 };
        self.spent.load(Relaxed) + running
    }

    /// All the interrupt time counted on this CPU, in nanoseconds.
    pub fn total(&self) -> u64 {
        self.total.load(Relaxed)
    }
}

/// The time from `since` to `now`: nothing if it began before the clock
/// started (0), or if the clock seems to have gone back.
fn elapsed(since: u64, now: u64) -> u64 {
    if since == 0 { 0 } else { now.saturating_sub(since) }
}

impl Default for IrqClock {
    fn default() -> IrqClock {
        IrqClock::new()
    }
}

#[cfg(test)]
mod tests {
    use super::IrqClock;

    #[test]
    fn handlers_that_ended_are_taken_once() {
        let clock = IrqClock::new();
        clock.enter(100);
        clock.leave(130);
        clock.enter(200);
        clock.leave(205);
        assert_eq!(clock.pending(300), 35);
        assert_eq!(clock.take(300), 35);
        assert_eq!(clock.take(400), 0);
        assert_eq!(clock.total(), 35);
    }

    #[test]
    fn a_take_inside_a_handler_counts_its_part_and_the_rest_later() {
        // The tick charges from inside its own handler.
        let clock = IrqClock::new();
        clock.enter(1_000);
        assert_eq!(clock.pending(1_010), 10);
        assert_eq!(clock.take(1_010), 10);
        clock.leave(1_025);
        assert_eq!(clock.take(2_000), 15);
        assert_eq!(clock.total(), 25);
    }

    #[test]
    fn only_the_outermost_handler_is_timed() {
        let clock = IrqClock::new();
        clock.enter(10);
        clock.enter(12);
        clock.leave(15);
        assert_eq!(clock.pending(16), 6);
        clock.leave(20);
        assert_eq!(clock.take(50), 10);
    }

    #[test]
    fn a_leave_without_an_enter_counts_nothing() {
        let clock = IrqClock::new();
        clock.leave(100);
        assert_eq!(clock.take(200), 0);
        clock.enter(300);
        clock.leave(310);
        assert_eq!(clock.take(400), 10);
    }

    #[test]
    fn a_handler_begun_before_the_clock_started_counts_nothing_of_that_stretch() {
        // LoongArch: an interrupt opened while the clock still read 0,
        // closed 5 s later, is not 5 s of interrupt time.
        let clock = IrqClock::new();
        clock.enter(0);
        assert_eq!(clock.pending(5_000_000_000), 0);
        clock.leave(5_000_000_000);
        assert_eq!(clock.take(5_000_000_100), 0);
        // One begun before, with a take after the clock started: timed
        // from the take on.
        clock.enter(0);
        assert_eq!(clock.take(6_000), 0);
        clock.leave(6_040);
        assert_eq!(clock.take(7_000), 40);
    }

    #[test]
    fn a_clock_that_seems_to_go_back_counts_nothing() {
        let clock = IrqClock::new();
        clock.enter(500);
        clock.leave(400);
        assert_eq!(clock.take(600), 0);
    }
}
