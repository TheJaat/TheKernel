//! Job control's stop (K45): a process held stopped by a signal, and
//! what its waiters are told.
//!
//! SIGSTOP (and SIGTSTP, SIGTTIN, SIGTTOU not caught) stops a process:
//! each of its threads is held on its way back to the program, where the
//! debugger's stops are (process.rs, `job_checkpoint`) - never inside the
//! kernel, never holding a lock. SIGCONT lets them go. A waiter that
//! asks (process_wait_events) is told of each stop and each continue,
//! once.
//!
//! This is the state alone, one word changed by compare-and-swap, so
//! that a stop, a continue and any number of waiters may race: the host
//! tests below run them on threads. Whether a thread is held is
//! `exec::stays_stopped(job.stopped(), must_stop)` - j57-4's rule, the
//! debugger's: never while its process must stop (a kill - SIGKILL
//! included - or an exec), so a stopped process always ends when killed.

use core::sync::atomic::{AtomicU64, Ordering};

/// Stopped now.
const STOPPED: u64 = 1 << 0;
/// A stop no waiter has been told of.
const STOP_NEWS: u64 = 1 << 1;
/// A continue no waiter has been told of.
const CONTINUE_NEWS: u64 = 1 << 2;
/// The signal that stopped it, above the flags.
const SIGNAL_SHIFT: u32 = 8;

/// What a waiter is told (abi::wait_events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Stopped by this signal.
    Stopped(u64),
    Continued,
}

/// One process's job state.
pub struct Job {
    state: AtomicU64,
}

impl Default for Job {
    fn default() -> Job {
        Job::new()
    }
}

impl Job {
    pub const fn new() -> Job {
        Job { state: AtomicU64::new(0) }
    }

    /// Stopped by `signal`. True if it was running: the caller then wakes
    /// its waiters. A stop of a stopped process changes nothing, and a
    /// continue not yet told is dropped: the waiter is told the newest
    /// state, as POSIX's waitpid tells only the last change.
    pub fn stop(&self, signal: u64) -> bool {
        let mut now = self.state.load(Ordering::Acquire);
        loop {
            if now & STOPPED != 0 {
                return false;
            }
            let new = STOPPED | STOP_NEWS | (signal << SIGNAL_SHIFT);
            match self.state.compare_exchange_weak(now, new, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(seen) => now = seen,
            }
        }
    }

    /// Continued (SIGCONT). True if it was stopped: the caller then lets
    /// its threads go and wakes its waiters. A stop not yet told is
    /// dropped for the continue.
    pub fn resume(&self) -> bool {
        let mut now = self.state.load(Ordering::Acquire);
        loop {
            if now & STOPPED == 0 {
                return false;
            }
            match self.state.compare_exchange_weak(now, CONTINUE_NEWS, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(seen) => now = seen,
            }
        }
    }

    pub fn stopped(&self) -> bool {
        self.state.load(Ordering::Acquire) & STOPPED != 0
    }

    /// Whether `take` with these options would tell something.
    pub fn has_news(&self, options: u64) -> bool {
        news(self.state.load(Ordering::Acquire), options).is_some()
    }

    /// What a waiter with these options (abi::wait_events::STOPPED,
    /// CONTINUED) is told, if anything: each stop and continue once, to
    /// one waiter.
    pub fn take(&self, options: u64) -> Option<Event> {
        let mut now = self.state.load(Ordering::Acquire);
        loop {
            let (event, bit) = news(now, options)?;
            match self.state.compare_exchange_weak(now, now & !bit, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(event),
                Err(seen) => now = seen,
            }
        }
    }
}

/// The news in `state` for these options, and its bit.
fn news(state: u64, options: u64) -> Option<(Event, u64)> {
    if state & STOP_NEWS != 0 && options & abi::wait_events::STOPPED != 0 {
        Some((Event::Stopped(state >> SIGNAL_SHIFT), STOP_NEWS))
    } else if state & CONTINUE_NEWS != 0 && options & abi::wait_events::CONTINUED != 0 {
        Some((Event::Continued, CONTINUE_NEWS))
    } else {
        None
    }
}

/// The signal defaults for a process: (ignored by default, stopping by
/// default). A system process (abi::SPAWN_SYSTEM: keeper, init, every
/// service init starts) is never stopped: for it the stop signals are
/// ignored by default instead - as if it had ignored them itself, which
/// is what POSIX does with SIGTSTP for a process no terminal controls.
pub fn defaults(system: bool) -> (u64, u64) {
    use abi::signal::{IGNORED_BY_DEFAULT, STOPPED_BY_DEFAULT};
    match system {
        false => (IGNORED_BY_DEFAULT, STOPPED_BY_DEFAULT),
        true => (IGNORED_BY_DEFAULT | STOPPED_BY_DEFAULT, 0),
    }
}

/// JOB_TERMINAL's CHECK (K45's SIGTTOU, k45-k253-1): for a program
/// whose word is `word`, about to do `what` (abi::job_terminal's OUTPUT
/// or SETTINGS), with `decision` what a SIGTTOU sent to it now would do
/// (`exec::decide`, by its handlers, ignored set and defaults) - the
/// answer, and whether SIGTTOU is sent. None for a `what` that is no
/// op. POSIX: not sent, and the write or change goes ahead, if the
/// program ignores SIGTTOU (a system process, which nothing stops,
/// ignores it by default: `defaults`); sent otherwise - to stop it by
/// default (STOPPED: its thread is held on the way back until SIGCONT,
/// then it asks again), or to its handler (CAUGHT; libc's too when it
/// keeps SIGTTOU for a mask - libc does not ask at all while it blocks
/// SIGTTOU, as POSIX lets a blocked one write).
pub fn terminal_check(word: u64, what: u64, decision: crate::exec::Decision) -> Option<(u64, bool)> {
    use crate::exec::Decision;
    use abi::job_terminal::{must_stop, CAUGHT, GO, STOPPED};
    if !must_stop(word, what)? {
        return Some((GO, false));
    }
    Some(match decision {
        Decision::Stop => (STOPPED, true),
        Decision::Pending => (CAUGHT, true),
        // Ignored. (End cannot be: SIGTTOU stops or is ignored by
        // default - not sent, rather than end a program for a write.)
        Decision::Nothing | Decision::End => (GO, false),
    })
}

/// What process_wait_events does after one look at the processes it
/// watches (`look`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// Tell this: the index, and the words to write.
    Event(usize, [u64; abi::wait_events::OUT_WORDS]),
    /// Nothing to tell, and NOHANG asked not to wait: TimedOut, now.
    Nothing,
    /// Nothing to tell yet: wait, and look again.
    Wait,
}

/// One look by process_wait_events at `count` processes: the first that
/// has ended (`ended(n)`, its exit code), else the first with news it
/// asked for (`take(n)`, taking it - once), else `Nothing` with NOHANG,
/// `Wait` without. Pure, for the host tests; the kernel's call passes
/// its processes' own.
pub fn look(
    count: usize,
    options: u64,
    mut ended: impl FnMut(usize) -> Option<i64>,
    mut take: impl FnMut(usize, u64) -> Option<Event>,
) -> Told {
    use abi::wait_events::{Event as Words, NOHANG, OPTIONS};
    if let Some((n, code)) = (0..count).find_map(|n| ended(n).map(|code| (n, code))) {
        return Told::Event(n, Words::Ended(code).to_words());
    }
    if options & OPTIONS != 0 {
        if let Some((n, event)) = (0..count).find_map(|n| take(n, options & OPTIONS).map(|event| (n, event))) {
            return Told::Event(n, words(event));
        }
    }
    if options & NOHANG != 0 {
        Told::Nothing
    } else {
        Told::Wait
    }
}

/// The words process_wait_events writes for an event.
pub fn words(event: Event) -> [u64; abi::wait_events::OUT_WORDS] {
    use abi::wait_events::Event as Told;
    match event {
        Event::Stopped(signal) => Told::Stopped(signal),
        Event::Continued => Told::Continued,
    }
    .to_words()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{decide, default_of, stays_stopped, take, Decision, Take};
    use abi::signal::{bit, IGNORED_BY_DEFAULT, SIGCONT, SIGINT, SIGKILL, SIGSTOP, SIGTSTP, SIGTTIN, STOPPED_BY_DEFAULT};
    use abi::wait_events::{CONTINUED, OPTIONS, STOPPED as ASK_STOPPED};
    extern crate std;
    use core::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::Arc;
    use std::thread;
    use std::vec::Vec;

    #[test]
    fn a_stop_and_a_continue_are_each_told_once() {
        let job = Job::new();
        assert!(!job.stopped() && job.take(OPTIONS).is_none());
        assert!(job.stop(SIGTSTP));
        assert!(job.stopped());
        assert!(!job.stop(SIGSTOP), "already stopped: nothing changes");
        assert_eq!(job.take(OPTIONS), Some(Event::Stopped(SIGTSTP)), "the first signal's");
        assert_eq!(job.take(OPTIONS), None, "told once");
        assert!(job.stopped(), "telling it does not continue it");
        assert!(job.resume());
        assert!(!job.stopped());
        assert!(!job.resume(), "running: nothing to continue");
        assert_eq!(job.take(OPTIONS), Some(Event::Continued));
        assert_eq!(job.take(OPTIONS), None);
    }

    /// NOHANG (TheJat-WSL's WNOHANG): a look that finds nothing answers
    /// at once; a stop is told once; then nothing again.
    #[test]
    fn nohang_answers_at_once_and_tells_a_stop_once() {
        use abi::wait_events::NOHANG;
        let jobs = [Job::new(), Job::new()];
        let running = |_| None;
        let look_now = |options| look(jobs.len(), options, running, |n, options| jobs[n].take(options));
        // Nothing pending: at once, nothing - and without NOHANG, a wait.
        assert_eq!(look_now(ASK_STOPPED | NOHANG), Told::Nothing);
        assert_eq!(look_now(OPTIONS | NOHANG), Told::Nothing);
        assert_eq!(look_now(NOHANG), Told::Nothing, "ends only, none ended");
        assert_eq!(look_now(ASK_STOPPED), Told::Wait);
        // A stop pending on the second: told once, with its index.
        jobs[1].stop(SIGTSTP);
        assert_eq!(look_now(CONTINUED | NOHANG), Told::Nothing, "a stop not asked for");
        assert_eq!(look_now(ASK_STOPPED | NOHANG), Told::Event(1, words(Event::Stopped(SIGTSTP))));
        // Then nothing: told once.
        assert_eq!(look_now(OPTIONS | NOHANG), Told::Nothing);
        assert!(jobs[1].stopped(), "still stopped: only the news was taken");
        // A continue, asked for: told once too.
        jobs[1].resume();
        assert_eq!(look_now(OPTIONS | NOHANG), Told::Event(1, words(Event::Continued)));
        assert_eq!(look_now(OPTIONS | NOHANG), Told::Nothing);
    }

    #[test]
    fn an_end_is_told_before_news_and_with_or_without_nohang() {
        use abi::wait_events::{Event as Words, NOHANG};
        let jobs = [Job::new(), Job::new()];
        jobs[0].stop(SIGSTOP);
        let ended = |n| (n == 1).then_some(-3);
        let take = |n: usize, options| jobs[n].take(options);
        let end = Told::Event(1, Words::Ended(-3).to_words());
        assert_eq!(look(2, OPTIONS | NOHANG, ended, take), end);
        assert_eq!(look(2, 0, ended, take), end, "process_wait's own answer");
        // The stop is still there to be told: an end takes no news.
        assert_eq!(look(2, ASK_STOPPED | NOHANG, |_| None, take), Told::Event(0, words(Event::Stopped(SIGSTOP))));
    }

    #[test]
    fn a_waiter_is_told_only_what_it_asked_for() {
        let job = Job::new();
        job.stop(SIGSTOP);
        assert_eq!(job.take(0), None, "process_wait's own options: ends only");
        assert_eq!(job.take(CONTINUED), None);
        assert!(job.has_news(ASK_STOPPED));
        assert_eq!(job.take(ASK_STOPPED), Some(Event::Stopped(SIGSTOP)));
        job.resume();
        assert_eq!(job.take(ASK_STOPPED), None, "a continue is not a stop");
        assert_eq!(job.take(CONTINUED), Some(Event::Continued));
    }

    #[test]
    fn the_newest_change_is_what_is_told() {
        // Stopped and continued before anyone looked: only the continue.
        let job = Job::new();
        job.stop(SIGTSTP);
        job.resume();
        assert_eq!(job.take(OPTIONS), Some(Event::Continued));
        assert_eq!(job.take(OPTIONS), None);
        // Continued, then stopped again: only the stop.
        job.stop(SIGTTIN);
        assert_eq!(job.take(OPTIONS), Some(Event::Stopped(SIGTTIN)));
        assert_eq!(job.take(OPTIONS), None);
        assert_eq!(words(Event::Stopped(SIGTTIN)), [abi::wait_events::STOPPED_EVENT, SIGTTIN]);
        assert_eq!(words(Event::Continued), [abi::wait_events::CONTINUED_EVENT, 0]);
    }

    #[test]
    fn many_waiters_one_is_told() {
        for _ in 0..50 {
            let job = Arc::new(Job::new());
            let told = Arc::new(AtomicUsize::new(0));
            job.stop(SIGSTOP);
            let waiters: Vec<_> = (0..8)
                .map(|_| {
                    let (job, told) = (Arc::clone(&job), Arc::clone(&told));
                    thread::spawn(move || {
                        if job.take(OPTIONS).is_some() {
                            told.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                })
                .collect();
            for waiter in waiters {
                waiter.join().unwrap();
            }
            assert_eq!(told.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn stops_and_continues_racing_leave_one_state_and_its_news() {
        for _ in 0..50 {
            let job = Arc::new(Job::new());
            let workers: Vec<_> = (0..4)
                .map(|n| {
                    let job = Arc::clone(&job);
                    thread::spawn(move || {
                        for _ in 0..200 {
                            if n % 2 == 0 {
                                job.stop(SIGSTOP);
                            } else {
                                job.resume();
                            }
                        }
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
            // Whatever won, the news matches the state, and is told once.
            let told = job.take(OPTIONS);
            match job.stopped() {
                true => assert_eq!(told, Some(Event::Stopped(SIGSTOP))),
                false => assert!(matches!(told, Some(Event::Continued) | None)),
            }
            assert_eq!(job.take(OPTIONS), None);
        }
    }

    #[test]
    fn the_stop_signals_stop_unless_caught_ignored_or_the_process_is_a_systems() {
        let stops = STOPPED_BY_DEFAULT;
        // Not caught: a stop. SIGINT still ends, SIGCONT still does nothing.
        for signal in [SIGSTOP, SIGTSTP, SIGTTIN] {
            assert_eq!(decide(bit(signal), 0, 0, 0, IGNORED_BY_DEFAULT, stops), Decision::Stop);
        }
        assert_eq!(default_of(bit(SIGINT), IGNORED_BY_DEFAULT, stops), Decision::End);
        assert_eq!(default_of(bit(SIGCONT), IGNORED_BY_DEFAULT, stops), Decision::Nothing);
        // Caught or ignored SIGTSTP: the handler's, or nothing.
        assert_eq!(decide(bit(SIGTSTP), bit(SIGTSTP), 0, 0, IGNORED_BY_DEFAULT, stops), Decision::Pending);
        assert_eq!(decide(bit(SIGTSTP), 0, bit(SIGTSTP), 0, IGNORED_BY_DEFAULT, stops), Decision::Nothing);
        // A system process (SPAWN_SYSTEM: init, keeper, every service):
        // never stopped - each stop signal does nothing.
        let (ignored, stopping) = defaults(true);
        for signal in [SIGSTOP, SIGTSTP, SIGTTIN] {
            assert_eq!(decide(bit(signal), 0, 0, 0, ignored, stopping), Decision::Nothing);
        }
        // Its other signals as anyone's.
        assert_eq!(default_of(bit(SIGINT), ignored, stopping), Decision::End);
        assert_eq!(defaults(false), (IGNORED_BY_DEFAULT, stops));
        // Taken on the way back with no entry: the default, a stop.
        assert_eq!(take(bit(SIGTSTP), 0, 0, IGNORED_BY_DEFAULT, stops), Some(Take::Default(SIGTSTP, Decision::Stop)));
        assert_eq!(take(bit(SIGTSTP), 0, 0, ignored, stopping), Some(Take::Default(SIGTSTP, Decision::Nothing)));
    }

    /// A stopped process's thread, as `job_checkpoint` holds it: waiting
    /// while `stays_stopped(stopped, must_stop)`, looking at two atomics
    /// and holding nothing. SIGKILL (or any kill, or an exec) sets
    /// must_stop and wakes it: it leaves, and the way back ends it.
    #[test]
    fn sigkill_always_ends_a_stopped_process() {
        for _ in 0..50 {
            let job = Arc::new(Job::new());
            let killed = Arc::new(AtomicBool::new(false));
            let parked = Arc::new(AtomicUsize::new(0));
            assert!(job.stop(SIGSTOP));
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    let (job, killed, parked) = (Arc::clone(&job), Arc::clone(&killed), Arc::clone(&parked));
                    thread::spawn(move || {
                        parked.fetch_add(1, Ordering::AcqRel);
                        while stays_stopped(job.stopped(), killed.load(Ordering::Acquire)) {
                            thread::yield_now();
                        }
                        // The way back: the kill ends it here.
                        assert!(killed.load(Ordering::Acquire), "let go only by the kill");
                    })
                })
                .collect();
            while parked.load(Ordering::Acquire) < 4 {
                thread::yield_now();
            }
            // SIGKILL: never caught, ignored or stopped - the kill itself.
            assert_eq!(decide(bit(SIGKILL), 0, 0, 0, IGNORED_BY_DEFAULT, STOPPED_BY_DEFAULT), Decision::End);
            killed.store(true, Ordering::Release);
            for thread in threads {
                thread.join().unwrap();
            }
            assert!(job.stopped(), "still marked stopped: the end, not a continue, let it go");
        }
    }

    #[test]
    fn sigcont_lets_every_held_thread_go() {
        let job = Arc::new(Job::new());
        job.stop(SIGTSTP);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let job = Arc::clone(&job);
                thread::spawn(move || {
                    while stays_stopped(job.stopped(), false) {
                        thread::yield_now();
                    }
                })
            })
            .collect();
        assert!(job.resume());
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(job.take(OPTIONS), Some(Event::Continued));
    }

    #[test]
    fn sigttou_by_the_terminal_rule() {
        // K45's SIGTTOU (k45-k253-1).
        use crate::exec::Decision::{End, Nothing, Pending, Stop};
        use abi::job_terminal::{BACKGROUND, CAUGHT, GO, OUTPUT, SETTINGS, STOPPED, TOSTOP};
        // In front, or behind without tostop: the write goes, nothing sent.
        assert_eq!(terminal_check(0, OUTPUT, Stop), Some((GO, false)));
        assert_eq!(terminal_check(TOSTOP, OUTPUT, Stop), Some((GO, false)));
        assert_eq!(terminal_check(BACKGROUND, OUTPUT, Stop), Some((GO, false)));
        // Behind with tostop: stopped by default, its handler run if caught,
        // nothing (the write goes) if ignored.
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, Stop), Some((STOPPED, true)));
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, Pending), Some((CAUGHT, true)));
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, Nothing), Some((GO, false)));
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, End), Some((GO, false)));
        // A change of the settings behind: always, tostop or not.
        assert_eq!(terminal_check(BACKGROUND, SETTINGS, Stop), Some((STOPPED, true)));
        assert_eq!(terminal_check(TOSTOP, SETTINGS, Stop), Some((GO, false)));
        assert_eq!(terminal_check(BACKGROUND, 9, Stop), None);
        // A system process ignores the stop signals by default: SIGTTOU
        // stops it never (the decision its defaults give).
        let (by_default, stopping) = defaults(true);
        let decision = crate::exec::decide(abi::signal::bit(abi::signal::SIGTTOU), 0, 0, 0, by_default, stopping);
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, decision), Some((GO, false)));
        let (by_default, stopping) = defaults(false);
        let decision = crate::exec::decide(abi::signal::bit(abi::signal::SIGTTOU), 0, 0, 0, by_default, stopping);
        assert_eq!(terminal_check(BACKGROUND | TOSTOP, OUTPUT, decision), Some((STOPPED, true)));
    }
}
