//! When a held sync wake-up is let go (ipc-direct-1): the choice the
//! mechanism (`threads.rs`) makes at the end of each system call and at
//! an early timer interrupt, kept here, apart from it, to be tested.
//!
//! A sync wake-up puts the woken thread in its waker's CPU's queue and
//! offers it to no other CPU, since its waker is expected to wait soon
//! and this CPU then runs it, with no wake-up across CPUs:
//!
//! - `Kind::Now` (a call's request): released at the end of the system
//!   call that made it - its caller waits for the answer within it.
//! - `Kind::Held` (an answer, a pipe's write): held up to `HOLD_NS` for a
//!   waker that most likely waits soon - a server's next wait, a pipe
//!   writer's read. Released at the end of the first system call made
//!   that long after it, or at the tick.
//!
//! A pipe's writer that goes on working without a system call held its
//! reader to the tick - a slice, 10 ms, another CPU idling: 2.6 ms a
//! chunk behind a writer computing 5 ms between writes, where no hold
//! gave 0.1 ms. So a pipe's hold still waiting when its writer returns
//! to its program sets the CPU's timer for when the hold is due
//! (`Step::ArmAt`), and that interrupt lets it go: held `HOLD_NS` at
//! most, however long the writer computes.
//!
//! But not for a writer known to wait soon (`quick`): one that last
//! waited while its own pipe hold was still young - a ping-pong's
//! writer, whose read follows its write. Setting the timer at every
//! write's return cost such a writer a timer write and, a round trip
//! being about as long as the hold, an early interrupt nearly every
//! round - each a VM exit under KVM: pipe_proc 19.5 us against 13.8 with
//! no hold at all. Quick lapses (`QUICK_NS`): a writer's last such wait
//! counts only so long, so that a producer that once waited soon - on a
//! full pipe, say - and now computes between writes sets the timer
//! again. A writer that turns to computing within that time holds its
//! reader to its next system call or the tick once, and is quick no more
//! (`threads.rs`'s `stream_released`). An answer's hold sets no timer: a server's next
//! system call comes soon, and its wait for the next request sooner
//! still.

/// How long a held wake-up is held at most for a waker that has not
/// waited yet. Against what holding it saves: a wake-up across CPUs,
/// 20-56 us under KVM (entry 181, call-reply-1), more on a PC whose other
/// CPU sleeps deeply. Long enough for a server's few closing calls
/// before its wait (2-5 us under KVM); short enough that a server that
/// goes on working - init's log line after a start, 0.1-3 ms - delays
/// its caller by less than the wake-up it would have saved.
pub const HOLD_NS: u64 = 10_000;

/// How long a writer's wait soon after its own hold (`quick_after_wait`)
/// keeps it quick: a ping-pong's writer waits again every round trip,
/// microseconds later; a producer that waited once on a full pipe and
/// then computes for longer than this between writes is not one.
pub const QUICK_NS: u64 = 1_000_000;

/// At an early timer interrupt, a hold due within this much is taken as
/// due: the timer is set in its own steps, rounded down (x86-64's APIC
/// counts the bus clock), and may come a hair before the time asked -
/// set again for that same time, it would interrupt once more at once.
pub const TIMER_SLACK_NS: u64 = 1_000;

/// The kind of sync wake-up a CPU keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// None kept.
    None,
    /// Released at the end of the system call that made it.
    Now,
    /// Held up to `HOLD_NS`.
    Held,
}

/// Where the choice is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// The end of a system call, the thread about to return to its
    /// program.
    CallEnd,
    /// An early timer interrupt, which may come in the middle of a
    /// system call - before the wait a `Kind::Now` waker is about to
    /// make, which must not be undone.
    Timer,
}

/// What to do with the sync wake-up a CPU keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing now.
    Keep,
    /// Let it go: offered to another CPU if its thread still waits here.
    Release,
    /// Keep it, the CPU's timer set to interrupt by this time (ns, the
    /// monotonic clock's) - when it is due.
    ArmAt(u64),
}

/// The choice for a sync wake-up of `kind` made at `since` - a pipe's
/// whose writer is the thread running (`stream`) or not, by a writer
/// known to wait soon (`quick`) or not - at `now`, `at` the end of a
/// system call or a timer interrupt.
pub fn step(kind: Kind, stream: bool, quick: bool, since: u64, now: u64, at: At) -> Step {
    let slack = match at {
        At::CallEnd => 0,
        At::Timer => TIMER_SLACK_NS,
    };
    match kind {
        Kind::None => Step::Keep,
        Kind::Now => match at {
            At::CallEnd => Step::Release,
            At::Timer => Step::Keep,
        },
        Kind::Held if now.saturating_sub(since).saturating_add(slack) >= HOLD_NS => Step::Release,
        Kind::Held if stream && !quick => Step::ArmAt(since.saturating_add(HOLD_NS)),
        Kind::Held => Step::Keep,
    }
}

/// Whether the pipe hold a CPU keeps, made by the thread whose handle is
/// `by` (0: none, or not a pipe's), is the running thread's own
/// (`current`): only its writer, returning to its program or interrupted
/// in it, has the timer set for it. A writer not running here left the
/// CPU - it waited, and its reader ran here - and the thread running now
/// (most often that reader, at its own call's end) has no say in it.
pub fn writer_runs(by: usize, current: usize) -> bool {
    by != 0 && by == current
}

/// Whether the thread `me`, about to wait, is a writer that waits soon
/// after a write: the hold its CPU keeps is a held one (`held`) made by
/// it (`by`), younger than HOLD_NS at `now`.
pub fn quick_after_wait(by: usize, me: usize, held: bool, since: u64, now: u64) -> bool {
    held && writer_runs(by, me) && now.saturating_sub(since) < HOLD_NS
}

/// Whether a writer whose last quick wait was at `quick_at` (0: none)
/// is still quick at `now`.
pub fn still_quick(quick_at: u64, now: u64) -> bool {
    quick_at != 0 && now.saturating_sub(quick_at) < QUICK_NS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_kept_nothing_done() {
        for at in [At::CallEnd, At::Timer] {
            for stream in [false, true] {
                assert_eq!(step(Kind::None, stream, false, 0, u64::MAX, at), Step::Keep);
            }
        }
    }

    #[test]
    fn a_calls_request_goes_at_the_calls_end_never_at_an_interrupt_inside_it() {
        assert_eq!(step(Kind::Now, false, false, 100, 100, At::CallEnd), Step::Release);
        // An interrupt between the request's wake-up and its caller's
        // wait: undone, the server would go to another CPU for nothing.
        assert_eq!(step(Kind::Now, false, false, 100, 100 + HOLD_NS * 5, At::Timer), Step::Keep);
        assert_eq!(step(Kind::Now, true, false, 100, 100 + HOLD_NS * 5, At::Timer), Step::Keep);
    }

    #[test]
    fn a_held_wake_up_goes_once_held_its_time_and_not_before() {
        for at in [At::CallEnd, At::Timer] {
            assert_eq!(step(Kind::Held, false, false, 1_000, 1_000 + HOLD_NS, at), Step::Release, "{at:?}: due");
            assert_eq!(step(Kind::Held, true, false, 1_000, 1_000 + HOLD_NS, at), Step::Release, "{at:?}: due");
            let early = 1_000 + HOLD_NS - TIMER_SLACK_NS - 1; // before the timer's slack too
            assert_eq!(step(Kind::Held, false, false, 1_000, early, at), Step::Keep, "{at:?}: an answer, early");
            assert_eq!(step(Kind::Held, false, false, 1_000, 1_000 + HOLD_NS - 1, At::CallEnd), Step::Keep, "a call's end has no slack");
        }
    }

    #[test]
    fn a_pipes_hold_not_yet_due_sets_the_timer_for_when_it_is() {
        for at in [At::CallEnd, At::Timer] {
            assert_eq!(step(Kind::Held, true, false, 1_000, 1_000, at), Step::ArmAt(1_000 + HOLD_NS));
            assert_eq!(step(Kind::Held, true, false, 1_000, 1_000 + HOLD_NS - TIMER_SLACK_NS - 1, at), Step::ArmAt(1_000 + HOLD_NS));
        }
        assert_eq!(step(Kind::Held, true, false, 1_000, 1_000 + HOLD_NS - 1, At::CallEnd), Step::ArmAt(1_000 + HOLD_NS));
        // An answer's hold sets none: its server waits soon.
        assert_eq!(step(Kind::Held, false, false, 1_000, 1_000, At::CallEnd), Step::Keep);
    }

    #[test]
    fn a_timer_for_an_older_hold_re_arms_for_the_newer() {
        // Armed for a hold made at 0, which its writer's wait took; a new
        // one made at 7 000: the interrupt at 10 000 sets the timer again
        // for 17 000, rather than let it go early or forget it.
        assert_eq!(step(Kind::Held, true, false, 7_000, HOLD_NS, At::Timer), Step::ArmAt(7_000 + HOLD_NS));
    }

    #[test]
    fn a_writer_known_to_wait_soon_sets_no_timer() {
        // A ping-pong's writer: its read follows its write - no timer
        // write, no early interrupt nearly every round.
        for at in [At::CallEnd, At::Timer] {
            assert_eq!(step(Kind::Held, true, true, 1_000, 1_000, at), Step::Keep);
            // Due all the same: let go, quick or not.
            assert_eq!(step(Kind::Held, true, true, 1_000, 1_000 + HOLD_NS, at), Step::Release);
        }
        assert_eq!(step(Kind::Now, true, true, 0, 0, At::CallEnd), Step::Release);
    }

    #[test]
    fn a_timer_a_hair_early_lets_the_hold_go_rather_than_come_again_at_once() {
        let since = 1_000;
        let early = since + HOLD_NS - TIMER_SLACK_NS;
        assert_eq!(step(Kind::Held, true, false, since, early, At::Timer), Step::Release);
        assert_eq!(step(Kind::Held, true, false, since, early - 1, At::Timer), Step::ArmAt(since + HOLD_NS));
        // At a call's end, no slack: held its whole time.
        assert_eq!(step(Kind::Held, true, false, since, early, At::CallEnd), Step::ArmAt(since + HOLD_NS));
        assert_eq!(step(Kind::Held, false, false, since, early, At::CallEnd), Step::Keep);
    }

    #[test]
    fn only_the_writer_running_owns_its_pipe_hold() {
        assert!(writer_runs(7, 7));
        assert!(!writer_runs(7, 8), "the reader's call end, its writer gone from the CPU");
        assert!(!writer_runs(0, 0), "no pipe hold: nobody's, not even a handle 0's");
        assert!(!writer_runs(0, 8));
    }

    #[test]
    fn a_wait_soon_after_its_own_young_hold_makes_a_writer_quick() {
        assert!(quick_after_wait(7, 7, true, 1_000, 1_000 + HOLD_NS - 1));
        assert!(!quick_after_wait(7, 7, true, 1_000, 1_000 + HOLD_NS), "the hold already due");
        assert!(!quick_after_wait(7, 8, true, 1_000, 1_000), "another writer's hold");
        assert!(!quick_after_wait(0, 0, true, 1_000, 1_000), "no pipe hold");
        assert!(!quick_after_wait(7, 7, false, 1_000, 1_000), "a call's request, not a held one");
    }

    #[test]
    fn quick_lapses() {
        assert!(!still_quick(0, 5), "never quick");
        assert!(still_quick(100, 100));
        assert!(still_quick(100, 100 + QUICK_NS - 1));
        assert!(!still_quick(100, 100 + QUICK_NS), "a producer that once waited soon, computing since");
        assert!(still_quick(100, 50), "a clock read before the mark: not lapsed");
    }

    #[test]
    fn a_clock_read_before_the_hold_was_made_is_not_due() {
        // `since` read on this CPU after `now` was (a hold made in an
        // interrupt between): not due, never a wrapped difference.
        assert_eq!(step(Kind::Held, true, false, 5_000, 4_000, At::CallEnd), Step::ArmAt(5_000 + HOLD_NS));
        assert_eq!(step(Kind::Held, true, false, u64::MAX - 5, u64::MAX - 5, At::Timer), Step::ArmAt(u64::MAX));
    }
}
