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

/// A job's word at its terminal (K45's SIGTTOU), kept on its group of
/// processes (`sched::Group`, k45-2): abi::job_terminal's BACKGROUND
/// and TOSTOP, whether a word was set at all (a group nobody set is no
/// job's, and says nothing), who set it - the shell, by its pid - and
/// whether that one has ended (orphaned). One word, so that a SET and
/// the setter's end, racing, never leave a mixture: `orphan` changes it
/// only if it is still the ended setter's.
#[derive(Default)]
pub struct Terminal(AtomicU64);

/// `Terminal`'s bits above the word's two: a word was set; its setter
/// has ended. The setter's pid above them.
const TERMINAL_SET: u64 = 1 << 8;
const TERMINAL_ORPHANED: u64 = 1 << 9;
const TERMINAL_SETTER_SHIFT: u32 = 16;

/// One group's word, as CHECK reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub word: u64,
    /// Its setter has ended: nobody could continue what it stops.
    pub orphaned: bool,
}

impl Terminal {
    /// `word` set by the process `setter` (its pid): the job's place
    /// from now on - and its own again, if it was orphaned.
    pub fn set(&self, word: u64, setter: u64) {
        self.0.store(setter << TERMINAL_SETTER_SHIFT | TERMINAL_SET | (word & abi::job_terminal::ALL), Ordering::Release);
    }

    /// Its word, or None if nobody set one.
    pub fn level(&self) -> Option<Level> {
        let state = self.0.load(Ordering::Acquire);
        (state & TERMINAL_SET != 0).then_some(Level { word: state & abi::job_terminal::ALL, orphaned: state & TERMINAL_ORPHANED != 0 })
    }

    /// The word (0 if none was set).
    pub fn word(&self) -> u64 {
        self.level().map_or(0, |level| level.word)
    }

    /// The process `setter` has ended: the word is orphaned if `setter`
    /// set it - not if another has set it since. True if it was.
    pub fn orphan(&self, setter: u64) -> bool {
        let mut state = self.0.load(Ordering::Acquire);
        loop {
            if state & TERMINAL_SET == 0 || state >> TERMINAL_SETTER_SHIFT != setter {
                return false;
            }
            match self.0.compare_exchange_weak(state, state | TERMINAL_ORPHANED, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(now) => state = now,
            }
        }
    }
}

/// What GET says of a program whose groups' words are `levels`: every
/// one of them together - behind if any group around it is, TOSTOP if
/// any shell around it has `stty tostop` on (what tcgetattr reports).
pub fn terminal_word(levels: &[Level]) -> u64 {
    levels.iter().fold(0, |word, level| word | level.word)
}

/// JOB_TERMINAL's CHECK (K45's SIGTTOU, k45-k253-1, k45-2): for a
/// program about to do `what` (abi::job_terminal's OUTPUT or SETTINGS),
/// whose groups with a word are `levels` - innermost first: its job's,
/// then an outer shell's job's around that - with `decision` what a
/// SIGTTOU sent to it now would do (`exec::decide`, by its handlers,
/// ignored set and defaults) and `held` whether it holds SIGTTOU (the
/// kernel's hold of an exec's mask): the answer, and to which level's
/// group SIGTTOU is sent (None: nothing sent). None for a `what` that is
/// no op.
///
/// POSIX: a write (with TOSTOP) or a change of settings from a
/// background job sends SIGTTOU to its process group - unless the
/// program ignores or blocks SIGTTOU, when it goes ahead and nothing is
/// sent (a system process, which nothing stops, ignores it by default:
/// `defaults`); and from an orphaned group, nothing is sent and it fails
/// with EIO (ORPHANED). Sent: to stop it by default (STOPPED: its thread
/// held on the way back until SIGCONT, then it asks again), or to its
/// handler (CAUGHT). Any level may stop it (no program escapes its job
/// by a group of its own); the innermost one whose shell is still there
/// is the group signalled - and only when every level that would stop it
/// is orphaned does it fail.
pub fn terminal_check(levels: &[Level], what: u64, decision: crate::exec::Decision, held: bool) -> Option<(u64, Option<usize>)> {
    use crate::exec::Decision;
    use abi::job_terminal::{must_stop, CAUGHT, GO, ORPHANED, STOPPED};
    must_stop(0, what)?;
    let mut stopping = false;
    let mut live = None;
    for (n, level) in levels.iter().enumerate() {
        if must_stop(level.word, what)? {
            stopping = true;
            if !level.orphaned && live.is_none() {
                live = Some(n);
            }
        }
    }
    // Held (blocked) or ignored: POSIX's two exceptions - on, nothing
    // sent. (End cannot be: SIGTTOU stops or is ignored by default -
    // not sent, rather than end a program for a write.)
    if !stopping || held || matches!(decision, Decision::Nothing | Decision::End) {
        return Some((GO, None));
    }
    Some(match (decision, live) {
        (_, None) => (ORPHANED, None),
        (Decision::Stop, live) => (STOPPED, live),
        (_, live) => (CAUGHT, live),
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
        // K45's SIGTTOU (k45-k253-1), one group with a word.
        use crate::exec::Decision::{End, Nothing, Pending, Stop};
        use abi::job_terminal::{BACKGROUND, CAUGHT, GO, OUTPUT, SETTINGS, STOPPED, TOSTOP};
        let one = |word| [Level { word, orphaned: false }];
        // In front, or behind without tostop: the write goes, nothing sent.
        assert_eq!(terminal_check(&one(0), OUTPUT, Stop, false), Some((GO, None)));
        assert_eq!(terminal_check(&one(TOSTOP), OUTPUT, Stop, false), Some((GO, None)));
        assert_eq!(terminal_check(&one(BACKGROUND), OUTPUT, Stop, false), Some((GO, None)));
        // Behind with tostop: stopped by default, its handler run if caught,
        // nothing (the write goes) if ignored.
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, Stop, false), Some((STOPPED, Some(0))));
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, Pending, false), Some((CAUGHT, Some(0))));
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, Nothing, false), Some((GO, None)));
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, End, false), Some((GO, None)));
        // A change of the settings behind: always, tostop or not.
        assert_eq!(terminal_check(&one(BACKGROUND), SETTINGS, Stop, false), Some((STOPPED, Some(0))));
        assert_eq!(terminal_check(&one(TOSTOP), SETTINGS, Stop, false), Some((GO, None)));
        assert_eq!(terminal_check(&one(BACKGROUND), 9, Stop, false), None);
        assert_eq!(terminal_check(&[], 9, Stop, false), None, "an unknown `what` is refused with no word too");
        // No group with a word around it: no job's - on.
        assert_eq!(terminal_check(&[], SETTINGS, Stop, false), Some((GO, None)));
        // A system process ignores the stop signals by default: SIGTTOU
        // stops it never (the decision its defaults give).
        let (by_default, stopping) = defaults(true);
        let decision = crate::exec::decide(abi::signal::bit(abi::signal::SIGTTOU), 0, 0, 0, by_default, stopping);
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, decision, false), Some((GO, None)));
        let (by_default, stopping) = defaults(false);
        let decision = crate::exec::decide(abi::signal::bit(abi::signal::SIGTTOU), 0, 0, 0, by_default, stopping);
        assert_eq!(terminal_check(&one(BACKGROUND | TOSTOP), OUTPUT, decision, false), Some((STOPPED, Some(0))));
    }

    #[test]
    fn a_held_sigttou_sends_nothing() {
        // k45-2 (TheJat-WSL's review, mail 449): a program holding SIGTTOU
        // (the kernel's hold - `exec::decide` makes it Pending, as caught)
        // writes, and nothing is sent: POSIX's blocked exception. Before,
        // CAUGHT and SIGTTOU sent, kept pending, stopping it at its unhold.
        use abi::job_terminal::{BACKGROUND, GO, OUTPUT, SETTINGS, TOSTOP};
        let behind = [Level { word: BACKGROUND | TOSTOP, orphaned: false }];
        let decision = crate::exec::decide(abi::signal::bit(abi::signal::SIGTTOU), 0, 0, abi::signal::bit(abi::signal::SIGTTOU), 0, 0);
        assert_eq!(decision, crate::exec::Decision::Pending, "held is Pending to exec::decide");
        assert_eq!(terminal_check(&behind, OUTPUT, decision, true), Some((GO, None)));
        assert_eq!(terminal_check(&behind, SETTINGS, crate::exec::Decision::Stop, true), Some((GO, None)));
    }

    #[test]
    fn an_orphaned_job_is_refused_not_stopped() {
        // k45-2 (mail 449, bug 1): the shell gone, nobody could continue a
        // stopped job - POSIX's EIO, nothing sent.
        use crate::exec::Decision::{Nothing, Pending, Stop};
        use abi::job_terminal::{BACKGROUND, GO, ORPHANED, OUTPUT, SETTINGS, TOSTOP};
        let orphan = |word| [Level { word, orphaned: true }];
        assert_eq!(terminal_check(&orphan(BACKGROUND | TOSTOP), OUTPUT, Stop, false), Some((ORPHANED, None)));
        assert_eq!(terminal_check(&orphan(BACKGROUND | TOSTOP), OUTPUT, Pending, false), Some((ORPHANED, None)), "caught too");
        assert_eq!(terminal_check(&orphan(BACKGROUND), SETTINGS, Stop, false), Some((ORPHANED, None)));
        // Not stopping anyway: on, orphaned or not.
        assert_eq!(terminal_check(&orphan(BACKGROUND), OUTPUT, Stop, false), Some((GO, None)), "a write without tostop");
        assert_eq!(terminal_check(&orphan(TOSTOP), SETTINGS, Stop, false), Some((GO, None)), "in front");
        // Ignored or held: on, as POSIX says (the EIO is for the others).
        assert_eq!(terminal_check(&orphan(BACKGROUND | TOSTOP), OUTPUT, Nothing, false), Some((GO, None)));
        assert_eq!(terminal_check(&orphan(BACKGROUND | TOSTOP), OUTPUT, Stop, true), Some((GO, None)));
    }

    #[test]
    fn groups_inside_groups() {
        // k45-2: levels innermost first. Any level behind stops it; the
        // innermost live one is signalled; refused only if every stopping
        // level is orphaned.
        use crate::exec::Decision::Stop;
        use abi::job_terminal::{BACKGROUND, GO, ORPHANED, OUTPUT, STOPPED, TOSTOP};
        let front = Level { word: TOSTOP, orphaned: false };
        let behind = Level { word: BACKGROUND | TOSTOP, orphaned: false };
        let gone = Level { word: BACKGROUND | TOSTOP, orphaned: true };
        // A program's own group set to the front cannot undo its job's.
        assert_eq!(terminal_check(&[front, behind], OUTPUT, Stop, false), Some((STOPPED, Some(1))));
        // An inner shell's background job, its own job in front.
        assert_eq!(terminal_check(&[behind, front], OUTPUT, Stop, false), Some((STOPPED, Some(0))));
        assert_eq!(terminal_check(&[front, front], OUTPUT, Stop, false), Some((GO, None)));
        // Both behind: the innermost job is the one signalled - the
        // program's own process group, as on Unix.
        assert_eq!(terminal_check(&[front, behind, behind], OUTPUT, Stop, false), Some((STOPPED, Some(1))));
        // The inner shell gone, the outer one there: stopped for the outer.
        assert_eq!(terminal_check(&[gone, behind], OUTPUT, Stop, false), Some((STOPPED, Some(1))));
        assert_eq!(terminal_check(&[gone, front], OUTPUT, Stop, false), Some((ORPHANED, None)));
        assert_eq!(terminal_check(&[gone, gone], OUTPUT, Stop, false), Some((ORPHANED, None)));
        assert_eq!(terminal_word(&[front, Level { word: BACKGROUND, orphaned: false }]), BACKGROUND | TOSTOP);
        assert_eq!(terminal_word(&[]), 0);
    }

    #[test]
    fn a_groups_word_and_its_setter() {
        // k45-2: the word on a job's group, its setter by pid.
        use abi::job_terminal::{BACKGROUND, TOSTOP};
        let terminal = Terminal::default();
        assert_eq!(terminal.level(), None, "nobody set it: no job's group");
        assert!(!terminal.orphan(7), "nothing set, nothing orphaned");
        assert_eq!(terminal.level(), None);
        terminal.set(BACKGROUND | TOSTOP | 0x40, 7);
        assert_eq!(terminal.level(), Some(Level { word: BACKGROUND | TOSTOP, orphaned: false }), "unknown bits dropped");
        assert!(!terminal.orphan(8), "another's end orphans nothing");
        assert!(terminal.orphan(7));
        assert_eq!(terminal.level(), Some(Level { word: BACKGROUND | TOSTOP, orphaned: true }));
        // Set again (by a new shell, or the same): its own again.
        terminal.set(BACKGROUND, 9);
        assert_eq!(terminal.level(), Some(Level { word: BACKGROUND, orphaned: false }));
        assert!(!terminal.orphan(7), "the old setter's end comes after another set it");
        assert_eq!(terminal.word(), BACKGROUND);
        // A pid as large as any the kernel gives keeps its place.
        terminal.set(0, 1 << 40);
        assert!(!terminal.orphan(1 << 39));
        assert!(terminal.orphan(1 << 40));
    }
}
