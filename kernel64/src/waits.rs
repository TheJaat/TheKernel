//! Before a wait (portwait-1): whether it need wait at all.
//!
//! A wait with a deadline already gone - a file service asking "any more
//! requests?" with `deadline = now` - went the whole way: on the wait
//! queues, marked as sleeping, this CPU's timer set for a time already
//! past, then taken back (`threads::wait_any_until_ns`). Under KVM the
//! timer alone is two exits from the guest and an interrupt, some 18 us
//! a request (smallfiles-2, J115).
//!
//! `before_waiting` answers first what that path would have answered,
//! in its order, when the answer is already known: what was waited for
//! is there (`Ready`); or the deadline is now or past and the wait is
//! interrupted (`Interrupted`) or not (`TimedOut`). Only otherwise does
//! the caller wait (`Wait`). Pure, for the host's tests; the kernel
//! gives it the clock and the interruption check.

/// What a wait ends with before it waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// What was waited for is there: the wait ends as `Done` would.
    Ready,
    /// The deadline is now or past, nothing is there, and the thread was
    /// asked to stop (a kill, a caught signal, THREAD_INTERRUPT).
    Interrupted,
    /// The deadline is now or past and nothing is there.
    TimedOut,
    /// Nothing is there and there is time: wait.
    Wait,
}

/// `nothing_yet`: the wait's condition - true while what is waited for
/// has not come (as `threads::wait_any_until_ns` takes it). `deadline`
/// and `now` in the same nanoseconds; `deadline` None waits for ever.
/// `interrupted` is asked only for a deadline gone, and only once: it
/// may take what it finds (THREAD_INTERRUPT is taken by the wait it
/// ends, as the waiting path takes it).
pub fn before_waiting(nothing_yet: bool, deadline: Option<u64>, now: u64, interrupted: impl FnOnce() -> bool) -> Before {
    if !nothing_yet {
        return Before::Ready;
    }
    // The waiting path's own test: `now_ns() >= deadline`.
    if deadline.is_some_and(|deadline| now >= deadline) {
        return if interrupted() { Before::Interrupted } else { Before::TimedOut };
    }
    Before::Wait
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn ready_with_a_deadline_gone_gives_what_is_ready() {
        let asked = Cell::new(false);
        assert_eq!(before_waiting(false, Some(0), 5_000, || { asked.set(true); true }), Before::Ready);
        assert_eq!(before_waiting(false, Some(5_000), 5_000, || true), Before::Ready);
        assert_eq!(before_waiting(false, None, 5_000, || true), Before::Ready);
        // Ready comes first, as `Done` does on the waiting path: an
        // interruption is not even looked at (nor taken).
        assert!(!asked.get());
    }

    #[test]
    fn empty_with_a_deadline_gone_times_out_without_waiting() {
        // 0, a time gone, and exactly now (the waiting path's `>=`).
        for deadline in [0, 1, 4_999, 5_000] {
            assert_eq!(before_waiting(true, Some(deadline), 5_000, || false), Before::TimedOut, "deadline {deadline}");
        }
    }

    #[test]
    fn an_interruption_comes_before_the_time_out_as_it_did() {
        let asked = Cell::new(0);
        let interrupted = || {
            asked.set(asked.get() + 1);
            true
        };
        assert_eq!(before_waiting(true, Some(0), 5_000, interrupted), Before::Interrupted);
        assert_eq!(asked.get(), 1, "asked once");
    }

    #[test]
    fn with_time_left_or_no_deadline_it_waits() {
        let asked = Cell::new(false);
        assert_eq!(before_waiting(true, Some(5_001), 5_000, || { asked.set(true); true }), Before::Wait);
        assert_eq!(before_waiting(true, None, 5_000, || { asked.set(true); true }), Before::Wait);
        // An interruption is the waiting path's to find: not taken here.
        assert!(!asked.get());
    }
}
