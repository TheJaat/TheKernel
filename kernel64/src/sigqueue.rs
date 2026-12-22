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
//! or more: SI_USER, SI_KERNEL, ...), which is never refused, as on
//! Linux (`__send_signal`: only a code other than SI_USER gets EAGAIN,
//! and an SI_USER send past the limit is still queued, `override_rlimit`).
//! Such a send is queued past QUEUE_MAX as a record of its own, up to
//! RECORDS_MAX; past even that, it is kept as its signal's `overflow`
//! - the first such send's info, later ones merged into it - taken
//! after every record of the signal. So a kill is never lost (TheJat-
//! WSL's mail 356, finding 2: past QUEUE_MAX it set only the pending
//! bit, which a queued record of the same signal had set already, and
//! the bit was cleared with the last record: the kill was never
//! delivered).
//! Which signal goes first is the pending bits' business (the lowest
//! number, `exec::take`); this only says which of that signal's sends.
//!
//! Fixed arrays, no allocation: the queue is changed under the process's
//! IrqLock, from a sender's call or an alarm, with interrupts off.

use abi::signal::{is_realtime, Info, QUEUE_MAX, RTMIN};

/// The most records the queue holds: QUEUE_MAX for every sender, and
/// as many again for kill's and the kernel's (a code of 0 or more),
/// which are never refused. Twice: libc's hand-off of a kill (SI_USER,
/// sent on to itself by the thread that took it) and the kills of a
/// busy program both fit, while one process's queue stays bounded -
/// 4 KiB of records, nothing allocated.
pub const RECORDS_MAX: usize = 2 * QUEUE_MAX;

/// The real-time signals, RTMIN to abi::signal::MAX.
const REALTIME_COUNT: usize = (abi::signal::MAX - RTMIN + 1) as usize;

/// What became of an info put in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    /// Kept: its signal is pending now (the caller sets the bit).
    Kept,
    /// A standard signal already pending: merged into it, the first
    /// info kept. Still pending: the send did what it asked. Also a
    /// real-time kill past RECORDS_MAX: merged into its signal's
    /// `overflow`, delivered after its records.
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
    /// Every real-time send not yet taken, in the order they came: at
    /// most QUEUE_MAX of them for a code below 0, RECORDS_MAX in all.
    queued: [Info; RECORDS_MAX],
    len: usize,
    /// For each real-time signal (by its number less RTMIN), a kill or
    /// the kernel's send that found RECORDS_MAX queued: its info, and
    /// any after it merged in; `signal` 0 where none is.
    overflow: [Info; REALTIME_COUNT],
}

impl Default for Queue {
    fn default() -> Queue {
        Queue::new()
    }
}

impl Queue {
    pub const fn new() -> Queue {
        Queue {
            first: [Info::none(); RTMIN as usize],
            queued: [Info::none(); RECORDS_MAX],
            len: 0,
            overflow: [Info::none(); REALTIME_COUNT],
        }
    }

    /// Puts `info` in, for its signal (1 to abi::signal::MAX).
    pub fn put(&mut self, info: Info) -> Put {
        let signal = u64::from(info.signal);
        if is_realtime(signal) {
            // A code below 0 (sigqueue's, a thread's SI_TKILL) may be
            // refused: QUEUE_MAX is its limit. kill's SI_USER and the
            // kernel's own may not (POSIX's kill has no EAGAIN): queued
            // up to RECORDS_MAX, and past that merged into the signal's
            // overflow - its bit is set by the caller, and `take` gives
            // the overflow after the signal's last record, so the kill
            // is delivered (the second review's finding 8 merged into
            // the bit alone, and a kill of a signal with records queued
            // was lost: mail 356, finding 2).
            if info.code < 0 && self.len >= QUEUE_MAX {
                return Put::Full;
            }
            if self.len == RECORDS_MAX {
                let slot = &mut self.overflow[(signal - RTMIN) as usize];
                if slot.signal == 0 {
                    *slot = info;
                }
                return Put::Merged;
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
    /// wait after it - its pending bit then stays). A real-time
    /// signal's records first, in the order sent, then its overflow.
    /// Always an info: for a signal pending with none kept - carried by
    /// an exec from the library's own pending set, which has none - the
    /// kernel's.
    pub fn take(&mut self, signal: u64) -> (Info, bool) {
        if is_realtime(signal) {
            let overflow = &mut self.overflow[(signal - RTMIN) as usize];
            let Some(at) = self.queued[..self.len].iter().position(|info| u64::from(info.signal) == signal) else {
                if overflow.signal != 0 {
                    return (core::mem::replace(overflow, Info::none()), false);
                }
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

    /// How many sends of `signal` wait (a standard signal's: 0 or 1; a
    /// real-time one's records, and 1 for its overflow).
    pub fn count(&self, signal: u64) -> usize {
        if is_realtime(signal) {
            let records = self.queued[..self.len].iter().filter(|info| u64::from(info.signal) == signal).count();
            records + usize::from(self.overflow[(signal - RTMIN) as usize].signal != 0)
        } else {
            self.first.get(signal as usize).map_or(0, |slot| usize::from(slot.signal != 0))
        }
    }

    /// Every real-time record waiting (overflows not counted).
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

    /// Takes every send of `signal`: their infos, in order, and checks
    /// `more` says so until the last.
    fn drain(queue: &mut Queue, signal: u64) -> Vec<Info> {
        let mut taken = Vec::new();
        loop {
            let (info, more) = queue.take(signal);
            taken.push(info);
            assert_eq!(more, queue.count(signal) != 0, "more says whether any wait");
            if !more {
                return taken;
            }
        }
    }

    #[test]
    fn kill_past_the_cap_is_queued_and_never_refused() {
        let mut queue = Queue::new();
        for n in 0..QUEUE_MAX as u64 {
            assert_eq!(queue.put(queued(RTMIN, n)), Put::Kept);
        }
        // kill's SI_USER and the kernel's own: never refused - a record
        // of its own past QUEUE_MAX, as Linux's override_rlimit.
        assert_eq!(queue.put(Info::user(RTMIN, 9)), Put::Kept, "kill of the queued one");
        assert_eq!(queue.put(Info::user(RTMIN + 1, 9)), Put::Kept, "kill of another real-time signal");
        assert_eq!(queue.put(Info::kernel(RTMIN + 2)), Put::Kept);
        // sigqueue's SI_QUEUE and a thread's SI_TKILL still are.
        assert_eq!(queue.put(queued(RTMIN + 1, 9)), Put::Full);
        let tkill = Info { signal: (RTMIN + 1) as u32, code: code::SI_TKILL, pid: 5, uid: 0, status: 0, value: 0 };
        assert_eq!(queue.put(tkill), Put::Full);
        assert_eq!(queue.queued(), QUEUE_MAX + 3);
        // Drained and counted (mail 356, finding 2: the kill of the
        // queued signal was lost - its bit cleared with the last record):
        // 64 sigqueue and the kill, last, SI_USER with its pid.
        let taken = drain(&mut queue, RTMIN);
        assert_eq!(taken.len(), QUEUE_MAX + 1, "every sigqueue and the kill");
        assert!(taken[..QUEUE_MAX].iter().enumerate().all(|(n, info)| *info == queued(RTMIN, n as u64)), "in order");
        assert_eq!(taken[QUEUE_MAX], Info::user(RTMIN, 9), "the kill, SI_USER, its sender");
        assert_eq!(drain(&mut queue, RTMIN + 1), [Info::user(RTMIN + 1, 9)]);
        assert_eq!(drain(&mut queue, RTMIN + 2), [Info::kernel(RTMIN + 2)]);
        assert_eq!(queue.queued(), 0);
    }

    #[test]
    fn kill_past_every_record_merges_and_is_still_delivered() {
        let mut queue = Queue::new();
        for n in 0..QUEUE_MAX as u64 {
            assert_eq!(queue.put(queued(RTMIN, n)), Put::Kept);
        }
        for pid in 0..QUEUE_MAX as u64 {
            assert_eq!(queue.put(Info::user(RTMIN, 100 + pid)), Put::Kept);
        }
        assert_eq!(queue.queued(), RECORDS_MAX);
        // Past every record: merged into the signal's overflow, the
        // first kept, never refused and never lost.
        assert_eq!(queue.put(Info::user(RTMIN, 7)), Put::Merged);
        assert_eq!(queue.put(Info::user(RTMIN, 8)), Put::Merged);
        assert_eq!(queue.put(Info::user(RTMIN + 1, 6)), Put::Merged, "another signal's own overflow");
        assert_eq!(queue.put(queued(RTMIN, 99)), Put::Full);
        assert_eq!(queue.count(RTMIN), RECORDS_MAX + 1);
        let taken = drain(&mut queue, RTMIN);
        assert_eq!(taken.len(), RECORDS_MAX + 1, "each record, then the overflow");
        assert_eq!(taken[RECORDS_MAX - 1], Info::user(RTMIN, 100 + QUEUE_MAX as u64 - 1));
        assert_eq!(taken[RECORDS_MAX], Info::user(RTMIN, 7), "the overflow: the first merged kill's info");
        // A signal with only its overflow: one take, then none.
        assert_eq!(queue.take(RTMIN + 1), (Info::user(RTMIN + 1, 6), false));
        assert_eq!(queue.count(RTMIN + 1), 0);
        // forget drops an overflow too.
        for n in 0..RECORDS_MAX as u64 {
            queue.put(Info::user(RTMIN + 2, n));
        }
        queue.put(Info::user(RTMIN + 3, 1));
        queue.forget(RTMIN + 3);
        assert_eq!(queue.count(RTMIN + 3), 0);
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
