//! A process's pending signals' infos (sigqueue-1, M4): who sent each
//! and why (abi::signal::Info), kept beside the pending bits.
//!
//! A standard signal is pending once however often it is sent: its
//! first info is kept, and the sends after it while it waits are merged
//! into it (POSIX). A real-time one (abi::signal::RTMIN..=RTMAX) is
//! queued: every send is its own record and its own delivery, in the
//! order sent, at most abi::signal::QUEUE_MAX of them for the process -
//! a send past that fails (QueueFull, C's EAGAIN), as Linux's past
//! RLIMIT_SIGPENDING - unless kill or the kernel sent it (a code of 0
//! or more: SI_USER, SI_KERNEL, ...), which is never refused: it merges
//! into the signal's pending bit with no record of its own, as Linux's
//! does (`__send_signal`: only a code other than SI_USER gets EAGAIN).
//! Which signal goes first is the pending bits' business (the lowest
//! number, `exec::take`); this only says which of that signal's sends.
//!
//! Fixed arrays, no allocation: the queue is changed under the process's
//! IrqLock, from a sender's call or an alarm, with interrupts off.

use abi::signal::{is_realtime, Info, QUEUE_MAX, RTMIN};

/// What became of an info put in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    /// Kept: its signal is pending now (the caller sets the bit).
    Kept,
    /// A standard signal already pending: merged into it, the first
    /// info kept. Still pending: the send did what it asked.
    Merged,
    /// A real-time signal, with QUEUE_MAX waiting already: not sent.
    /// Only for a code below 0 (sigqueue's SI_QUEUE, a thread's
    /// SI_TKILL): the sender can be told, and asked for a queue.
    Full,
}

pub struct Queue {
    /// The first info of each standard signal pending, by its number;
    /// `signal` 0 where none is kept (slot 0 is no signal).
    first: [Info; RTMIN as usize],
    /// Every real-time send not yet taken, in the order they came.
    queued: [Info; QUEUE_MAX],
    len: usize,
}

impl Default for Queue {
    fn default() -> Queue {
        Queue::new()
    }
}

impl Queue {
    pub const fn new() -> Queue {
        Queue { first: [Info::none(); RTMIN as usize], queued: [Info::none(); QUEUE_MAX], len: 0 }
    }

    /// Puts `info` in, for its signal (1 to abi::signal::MAX).
    pub fn put(&mut self, info: Info) -> Put {
        let signal = u64::from(info.signal);
        if is_realtime(signal) {
            if self.len == QUEUE_MAX {
                // kill's SI_USER (and the kernel's own) is not refused:
                // POSIX's kill has no EAGAIN. It merges - its bit set,
                // its info lost: `take` gives the kernel's once no
                // record of the signal is left (sigqueue-1, the second
                // review, finding 8: kill(getpid(), SIGRTMIN) failed).
                return if info.code >= 0 { Put::Merged } else { Put::Full };
            }
            self.queued[self.len] = info;
            self.len += 1;
            return Put::Kept;
        }
        match self.first.get_mut(signal as usize) {
            Some(slot) if signal != 0 && slot.signal == 0 => {
                *slot = info;
                Put::Kept
            }
            _ => Put::Merged,
        }
    }

    /// Takes `signal`'s next info: (the info, whether more of `signal`
    /// wait after it - its pending bit then stays). Always an info: for
    /// a signal pending with none kept - carried by an exec from the
    /// library's own pending set, which has none - the kernel's.
    pub fn take(&mut self, signal: u64) -> (Info, bool) {
        if is_realtime(signal) {
            let Some(at) = self.queued[..self.len].iter().position(|info| u64::from(info.signal) == signal) else {
                return (Info::kernel(signal), false);
            };
            let info = self.queued[at];
            self.queued.copy_within(at + 1..self.len, at);
            self.len -= 1;
            self.queued[self.len] = Info::none();
            return (info, self.count(signal) != 0);
        }
        match self.first.get_mut(signal as usize) {
            Some(slot) if slot.signal != 0 => (core::mem::replace(slot, Info::none()), false),
            _ => (Info::kernel(signal), false),
        }
    }

    /// Forgets every info of `signal`: its pending bit was cleared
    /// without a delivery (SIGCONT drops a stop signal waiting, and a
    /// stop signal a SIGCONT).
    pub fn forget(&mut self, signal: u64) {
        while self.count(signal) != 0 {
            self.take(signal);
        }
        if let Some(slot) = self.first.get_mut(signal as usize) {
            *slot = Info::none();
        }
    }

    /// How many sends of `signal` wait (a standard signal's: 0 or 1).
    pub fn count(&self, signal: u64) -> usize {
        if is_realtime(signal) {
            self.queued[..self.len].iter().filter(|info| u64::from(info.signal) == signal).count()
        } else {
            self.first.get(signal as usize).map_or(0, |slot| usize::from(slot.signal != 0))
        }
    }

    /// Every real-time send waiting.
    pub fn queued(&self) -> usize {
        self.len
    }
}

/// SIGNAL_TAKE's choice: the lowest signal of `set` that is pending and
/// held (signal_hold's mask) - one the program waits for with
/// sigwaitinfo rather than a handler, so not delivered meanwhile.
pub fn awaited(pending: u64, held: u64, set: u64) -> Option<u64> {
    let ready = pending & held & set & !abi::signal::UNBLOCKABLE;
    (ready != 0).then(|| u64::from(ready.trailing_zeros()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use abi::signal::{code, SIGCHLD, SIGUSR1};

    fn queued(signal: u64, value: u64) -> Info {
        Info { signal: signal as u32, code: code::SI_QUEUE, pid: 5, uid: 0, status: 0, value }
    }

    #[test]
    fn real_time_sends_are_each_kept_in_order() {
        let mut queue = Queue::new();
        for value in 0..5 {
            assert_eq!(queue.put(queued(RTMIN, value)), Put::Kept);
        }
        assert_eq!(queue.count(RTMIN), 5);
        for value in 0..5 {
            let (info, more) = queue.take(RTMIN);
            assert_eq!(info.value, value, "in the order sent");
            assert_eq!(more, value < 4, "the bit stays while more wait");
        }
        assert_eq!(queue.queued(), 0);
    }

    #[test]
    fn real_time_signals_interleaved_keep_their_own_order() {
        let mut queue = Queue::new();
        queue.put(queued(RTMIN + 1, 10));
        queue.put(queued(RTMIN, 20));
        queue.put(queued(RTMIN + 1, 11));
        queue.put(queued(RTMIN, 21));
        // The lowest number first is the pending bits' (exec::take): each
        // signal's own sends come in their order.
        assert_eq!(queue.take(RTMIN), (queued(RTMIN, 20), true));
        assert_eq!(queue.take(RTMIN), (queued(RTMIN, 21), false));
        assert_eq!(queue.take(RTMIN + 1), (queued(RTMIN + 1, 10), true));
        assert_eq!(queue.take(RTMIN + 1), (queued(RTMIN + 1, 11), false));
    }

    #[test]
    fn the_cap_refuses_one_more() {
        let mut queue = Queue::new();
        for n in 0..QUEUE_MAX as u64 {
            assert_eq!(queue.put(queued(RTMIN + n % 3, n)), Put::Kept);
        }
        assert_eq!(queue.put(queued(RTMIN, 99)), Put::Full);
        assert_eq!(queue.put(queued(abi::signal::RTMAX, 99)), Put::Full, "the cap is the process's, not a signal's");
        // A standard signal is never refused: it merges.
        assert_eq!(queue.put(Info::user(SIGUSR1, 5)), Put::Kept);
        queue.take(RTMIN);
        assert_eq!(queue.put(queued(RTMIN, 100)), Put::Kept, "room again once one is taken");
    }

    #[test]
    fn kill_past_the_cap_merges_and_is_never_refused() {
        let mut queue = Queue::new();
        for n in 0..QUEUE_MAX as u64 {
            assert_eq!(queue.put(queued(RTMIN, n)), Put::Kept);
        }
        // kill's SI_USER and the kernel's own: merged, never refused.
        assert_eq!(queue.put(Info::user(RTMIN + 1, 9)), Put::Merged, "kill of another real-time signal");
        assert_eq!(queue.put(Info::user(RTMIN, 9)), Put::Merged, "kill of the queued one");
        assert_eq!(queue.put(Info::kernel(RTMIN + 2)), Put::Merged);
        // sigqueue's SI_QUEUE and a thread's SI_TKILL still are.
        assert_eq!(queue.put(queued(RTMIN + 1, 9)), Put::Full);
        let tkill = Info { signal: (RTMIN + 1) as u32, code: code::SI_TKILL, pid: 5, uid: 0, status: 0, value: 0 };
        assert_eq!(queue.put(tkill), Put::Full);
        assert_eq!(queue.queued(), QUEUE_MAX, "a merged one takes no record");
        // Its bit, set by the caller, is taken with the kernel's info.
        assert_eq!(queue.take(RTMIN + 1), (Info::kernel(RTMIN + 1), false));
    }

    #[test]
    fn standard_signals_merge_keeping_the_first() {
        let mut queue = Queue::new();
        assert_eq!(queue.put(Info::user(SIGUSR1, 7)), Put::Kept);
        for pid in 8..12 {
            assert_eq!(queue.put(Info::user(SIGUSR1, pid)), Put::Merged);
        }
        assert_eq!(queue.count(SIGUSR1), 1);
        assert_eq!(queue.take(SIGUSR1), (Info::user(SIGUSR1, 7), false));
        assert_eq!(queue.take(SIGUSR1), (Info::kernel(SIGUSR1), false), "none kept: the kernel's");
        assert_eq!(queue.put(Info::user(SIGUSR1, 12)), Put::Kept, "a new one after the take");
    }

    #[test]
    fn a_child_news_is_kept_with_its_pid() {
        let mut queue = Queue::new();
        queue.put(Info::child_job(42, abi::signal::SIGTSTP));
        let (info, _) = queue.take(SIGCHLD);
        assert_eq!((info.code, info.pid), (code::CLD_STOPPED, 42));
    }

    #[test]
    fn forget_drops_every_send() {
        let mut queue = Queue::new();
        queue.put(queued(RTMIN, 1));
        queue.put(queued(RTMIN, 2));
        queue.put(queued(RTMIN + 2, 3));
        queue.put(Info::user(SIGUSR1, 1));
        queue.forget(RTMIN);
        queue.forget(SIGUSR1);
        assert_eq!((queue.count(RTMIN), queue.count(SIGUSR1), queue.queued()), (0, 0, 1));
    }

    #[test]
    fn numbers_out_of_range_are_never_kept() {
        let mut queue = Queue::new();
        assert_eq!(queue.put(Info::user(0, 1)), Put::Merged);
        assert_eq!(queue.count(0), 0);
        assert_eq!(queue.take(200).1, false);
    }

    #[test]
    fn a_wait_takes_only_held_signals_of_its_set_lowest_first() {
        let rt = |n: u64| 1u64 << n;
        let pending = rt(RTMIN) | rt(RTMIN + 1) | rt(SIGUSR1);
        assert_eq!(awaited(pending, rt(RTMIN) | rt(RTMIN + 1), rt(RTMIN) | rt(RTMIN + 1)), Some(RTMIN));
        assert_eq!(awaited(pending, rt(RTMIN + 1), !0), Some(RTMIN + 1), "only the held");
        assert_eq!(awaited(pending, !0, rt(RTMIN + 1)), Some(RTMIN + 1), "only the set's");
        assert_eq!(awaited(pending, 0, !0), None);
        assert_eq!(awaited(rt(abi::signal::SIGKILL), !0, !0), None);
    }
}
