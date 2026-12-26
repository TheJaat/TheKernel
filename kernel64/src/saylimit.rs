//! A limit on how many lines of one kind the log takes in a while
//! (k221-rest-2's ninth review): an IOMMU's refusals, which a device
//! the firmware left mastering, now switched off from its memory, may
//! raise until it is reset - one line each would fill the log and keep
//! the CPU in the fault interrupt. No lock: atomics only, for
//! interrupt handlers on any CPU.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// At most `most` lines in each window of `per` ticks; the rest counted.
pub struct SayLimit {
    /// The window the counts are for (`now / per`), plus 1: 0 is none yet.
    window: AtomicU64,
    /// Lines said in that window.
    said: AtomicU32,
    /// Lines not said since the count was last given.
    hidden: AtomicU32,
}

impl SayLimit {
    pub const fn new() -> Self {
        Self { window: AtomicU64::new(0), said: AtomicU32::new(0), hidden: AtomicU32::new(0) }
    }

    /// Moves to `now`'s window, if it is a new one.
    fn roll(&self, now: u64, per: u64) {
        let window = now / per.max(1) + 1;
        let old = self.window.load(Ordering::Relaxed);
        if old != window && self.window.compare_exchange(old, window, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            self.said.store(0, Ordering::Relaxed);
        }
    }

    /// Whether a line may be said now (tick `now`). Some(n): yes, and
    /// n lines were not said before it (to be said with it); None: not
    /// said, and counted.
    pub fn ask(&self, now: u64, per: u64, most: u32) -> Option<u32> {
        self.roll(now, per);
        if self.said.fetch_add(1, Ordering::Relaxed) < most {
            Some(self.hidden.swap(0, Ordering::Relaxed))
        } else {
            self.hidden.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// From a tick: the count of lines not said, once a new window has
    /// begun with nothing said in it yet, so a burst that ended is not
    /// left unsaid; 0 if none.
    pub fn hidden_after(&self, now: u64, per: u64) -> u32 {
        self.roll(now, per);
        if self.said.load(Ordering::Relaxed) == 0 {
            self.hidden.swap(0, Ordering::Relaxed)
        } else {
            0
        }
    }
}

impl Default for SayLimit {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_most_so_many_lines_a_window_and_the_rest_counted() {
        let limit = SayLimit::new();
        // 3 a window of 100 ticks.
        assert_eq!(limit.ask(5, 100, 3), Some(0));
        assert_eq!(limit.ask(6, 100, 3), Some(0));
        assert_eq!(limit.ask(7, 100, 3), Some(0));
        assert_eq!(limit.ask(8, 100, 3), None);
        assert_eq!(limit.ask(99, 100, 3), None);
        // Still in the window: nothing to give from a tick.
        assert_eq!(limit.hidden_after(99, 100), 0);
        // The next window: the first line says the two not said.
        assert_eq!(limit.ask(100, 100, 3), Some(2));
        assert_eq!(limit.ask(101, 100, 3), Some(0));
        // A burst that ends: given from the tick once a window starts
        // with nothing said.
        assert_eq!(limit.ask(102, 100, 3), Some(0));
        assert_eq!(limit.ask(103, 100, 3), None);
        assert_eq!(limit.hidden_after(150, 100), 0, "this window said lines");
        assert_eq!(limit.hidden_after(250, 100), 1);
        assert_eq!(limit.hidden_after(251, 100), 0, "given once");
        // The very first window is window 0 too: tick 0 counts.
        let fresh = SayLimit::new();
        assert_eq!(fresh.hidden_after(0, 100), 0);
        assert_eq!(fresh.ask(0, 100, 1), Some(0));
        assert_eq!(fresh.ask(1, 100, 1), None);
    }
}
