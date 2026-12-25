//! The timer self-tests' windows, judged by the counter (tick-window-1).
//!
//! The self-tests (`selftest::timer`, each CPU's `selftest_interrupts`)
//! check the timer against a counter that runs on its own: CNTVCT on
//! AArch64, the TSC on a PC, `rdtime` on RISC-V, the stable counter on
//! LoongArch. A virtual machine's host may stop the virtual CPU anywhere
//! and for any time; the counter runs on meanwhile. Two rules make the
//! checks right whatever the host does, and still wrong for a wrong
//! timer:
//!
//! 1. **Every reading of the tick count is bracketed by the counter**
//!    (`Bracket`). The count was true at some instant between the two
//!    counter readings. Between two bracketed readings the count can have
//!    moved by no fewer than the whole periods in the shortest span the
//!    brackets allow, and by no more than those in the longest, plus one
//!    for where the first fell (`TickWindow`). A stop anywhere only makes
//!    the spans longer, in the direction each bound allows.
//!    - The flaw this fixes: AArch64's masked-interrupts check read the
//!      ticks, and only then the counter that timed the window. A stop
//!      between the two gave the ticks time the counter's span did not
//!      have: "5 ticks were counted in 37 ms: more than the 4 periods that
//!      passed" (aarch64-test's `reserved-high` boot, a loaded host). The
//!      same order, the other way round, could fail the lower bound.
//! 2. **A rate is judged only from a window the CPU ran all through**
//!    (`RateWindow`). The window is watched by spinning on the counter;
//!    the longest gap between two looks is how long the CPU was away
//!    (an interrupt's handler, or the host). A gap of more than a quarter
//!    period means the host stopped it, and that window says nothing
//!    about the rate: interrupts owed come together after it (AArch64),
//!    or are lost into one (a PC's APIC timer). It is measured again. A
//!    window with no such gap must have the programmed rate within a
//!    fifth, so a timer twice too fast or too slow fails at once.
//!    - Like the PIT's windows (tsc-3, `tscrate::Window::clean`): a
//!      window the host spoilt is set aside, not allowed for.

/// One reading of something (the tick count) between two readings of
/// the counter: it was true at some instant in `first..=last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bracket {
    pub first: u64,
    pub last: u64,
}

impl Bracket {
    /// `read()` between two readings of `counter()`.
    pub fn read<T>(mut counter: impl FnMut() -> u64, read: impl FnOnce() -> T) -> (T, Bracket) {
        let first = counter();
        let value = read();
        let last = counter();
        (value, Bracket { first, last })
    }
}

/// How far a clock's rate may differ from the counter's stated one:
/// x86_64's clock runs at a rate refined after boot (tsc-2: the CMOS
/// clock, kvmclock), within 1000 ppm of the first (tsc-1's check), while
/// `arch::clock_hz` stays the first. Twice that, in parts per million.
pub const RATE_SLACK_PPM: u64 = 2000;

const MILLION: u128 = 1_000_000;

/// The whole periods of a `hz`-a-second tick in `steps` of a counter
/// running at `counter_hz`, with the span stretched by `ppm` parts per
/// million (shrunk if `shrink`).
fn periods(steps: u64, counter_hz: u64, hz: u64, ppm: u64, shrink: bool) -> u64 {
    if counter_hz == 0 {
        return 0;
    }
    let scale = if shrink { MILLION - u128::from(ppm) } else { MILLION + u128::from(ppm) };
    let n = u128::from(steps) * scale * u128::from(hz) / (u128::from(counter_hz) * MILLION);
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Counter steps as milliseconds, rounded up: a span printed so that a
/// reader's "periods in it, plus one" is never below the kernel's own.
pub fn ms_up(steps: u64, counter_hz: u64) -> u64 {
    if counter_hz == 0 {
        return 0;
    }
    u64::try_from((u128::from(steps) * 1000).div_ceil(u128::from(counter_hz))).unwrap_or(u64::MAX)
}

/// Counter steps as milliseconds, rounded down.
pub fn ms_down(steps: u64, counter_hz: u64) -> u64 {
    if counter_hz == 0 {
        return 0;
    }
    u64::try_from(u128::from(steps) * 1000 / u128::from(counter_hz)).unwrap_or(u64::MAX)
}

/// What a tick count may have moved by between two bracketed readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickWindow {
    pub least: u64,
    pub most: u64,
    /// The span from the first bracket's end to the second's start: the
    /// time surely between the readings.
    pub shortest: u64,
    /// From the first bracket's start to the second's end: the most
    /// there can have been.
    pub longest: u64,
}

impl TickWindow {
    /// `start` and `end` bracket the two readings; the counter runs at
    /// `counter_hz`, the tick at `hz`. `from_interrupts`: the count is
    /// moved by the timer's interrupts only (the clock has not started,
    /// as on LoongArch now), so either reading may lag a period that
    /// ended just before it, its interrupt not yet taken: one more at
    /// the top, one fewer at the bottom. (A check that masked interrupts
    /// for a known time knows its periods were all taken at the unmask,
    /// and may ask for them: the 35 ms checks ask for 3.)
    pub fn new(start: Bracket, end: Bracket, counter_hz: u64, hz: u64, from_interrupts: bool) -> TickWindow {
        let shortest = end.first.saturating_sub(start.last);
        let longest = end.last.saturating_sub(start.first);
        let least = periods(shortest, counter_hz, hz, RATE_SLACK_PPM, true).saturating_sub(u64::from(from_interrupts));
        let most = periods(longest, counter_hz, hz, RATE_SLACK_PPM, false) + 1 + u64::from(from_interrupts);
        TickWindow { least, most, shortest, longest }
    }

    pub fn holds(&self, moved: u64) -> bool {
        (self.least..=self.most).contains(&moved)
    }
}

/// A window of timer interrupts, timed by the counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateWindow {
    /// Interrupts counted from the one lined up with to the end.
    pub interrupts: u64,
    /// Counter steps from the look that saw the first to the look that
    /// saw the last.
    pub steps: u64,
    /// The longest gap between two looks at the counter, the one that saw
    /// the lined-up interrupt included: how long the CPU was away.
    pub longest_gap: u64,
}

/// What a window says about the timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    /// The CPU ran all through, and the interrupts came at the rate.
    Right,
    /// The CPU was stopped for more than a quarter period: the window
    /// says nothing. Measure again.
    Stopped,
    /// The CPU ran all through and the rate is wrong (none at all, or
    /// more than a fifth off).
    Wrong,
}

impl RateWindow {
    /// Lines up with a timer interrupt, then counts `want` more, looking
    /// at `counter()` and `interrupts()` in turn. Gives up `limit` steps
    /// after the start (lining up included): a timer that never
    /// interrupts ends here, with what came.
    pub fn measure(mut counter: impl FnMut() -> u64, mut interrupts: impl FnMut() -> u64, want: u64, limit: u64) -> RateWindow {
        let begin = counter();
        let first = interrupts();
        let mut last = begin;
        let mut lining_gap = 0;
        // Lined up: the gap of the look that saw the interrupt counts,
        // as it holds how late that interrupt was taken. Given up on, the
        // longest gap while lining up says whether the CPU ran.
        let (start, start_count, mut longest_gap) = loop {
            let now = counter();
            let gap = now.wrapping_sub(last);
            last = now;
            lining_gap = lining_gap.max(gap);
            let count = interrupts();
            if count != first {
                break (now, count, gap);
            }
            if now.wrapping_sub(begin) >= limit {
                return RateWindow { interrupts: 0, steps: now.wrapping_sub(begin), longest_gap: lining_gap };
            }
            core::hint::spin_loop();
        };
        loop {
            let now = counter();
            longest_gap = longest_gap.max(now.wrapping_sub(last));
            last = now;
            let count = interrupts().wrapping_sub(start_count);
            if count >= want || now.wrapping_sub(begin) >= limit {
                return RateWindow { interrupts: count, steps: now.wrapping_sub(start), longest_gap };
            }
            core::hint::spin_loop();
        }
    }

    /// The window judged against a timer of `hz` interrupts a second.
    pub fn judge(&self, counter_hz: u64, hz: u64) -> Rate {
        let period = counter_hz / hz.max(1);
        if self.longest_gap > period / 4 {
            return Rate::Stopped;
        }
        if self.interrupts == 0 {
            return Rate::Wrong;
        }
        // Each end is at most a quarter period late (the gap rule); a
        // fifth of the whole for a rate measured against a counter whose
        // own rate is known no better than tsc-1's bound, and more.
        let expected = u128::from(self.interrupts) * u128::from(period);
        let off = u128::from(self.steps).abs_diff(expected);
        if off <= expected / 5 + u128::from(period / 2) {
            Rate::Right
        } else {
            Rate::Wrong
        }
    }
}

/// The time this CPU ran, as a spinning loop sees it: the gaps between
/// its looks at the counter, those of a quarter period or more left out
/// (the host's, or another thread's). For a wait that gives up after a
/// time: given up after this CPU's own time, not the counter's, a wait
/// is not failed by a host that stopped it for longer (the night test
/// saw 31 s).
#[derive(Clone, Copy, Debug)]
pub struct Ran {
    last: u64,
    quarter: u64,
    /// Counter steps run so far.
    pub ran: u64,
    /// The longest gap seen.
    pub longest_gap: u64,
}

impl Ran {
    /// From `now`, a counter at `counter_hz`, a tick of `hz`.
    pub fn new(now: u64, counter_hz: u64, hz: u64) -> Ran {
        Ran { last: now, quarter: counter_hz / hz.max(1) / 4, ran: 0, longest_gap: 0 }
    }

    /// One more look, at `now`: the steps run so far.
    pub fn look(&mut self, now: u64) -> u64 {
        let gap = now.wrapping_sub(self.last);
        self.last = now;
        self.longest_gap = self.longest_gap.max(gap);
        if gap < self.quarter {
            self.ran += gap;
        }
        self.ran
    }

    /// Whether the CPU was away for a quarter period or more at a time.
    pub fn stopped(&self) -> bool {
        self.longest_gap >= self.quarter
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const F: u64 = 62_500_000; // QEMU virt's counter
    const HZ: u64 = 100;
    const P: u64 = F / HZ;

    fn b(first: u64, last: u64) -> Bracket {
        Bracket { first, last }
    }

    /// The clock's tick count at counter value `c` (`clock::ticks`).
    fn ticks_at(c: u64) -> u64 {
        c / P
    }

    #[test]
    fn the_reported_failure_now_holds() {
        // The old order: ticks read at 0.5 ms; the host stops the CPU for
        // 14 ms; the counter that timed the window (`start`) read then;
        // the ticks read again 37 ms after `start`, and the elapsed time.
        let t0 = P / 20;
        let start = t0 + P * 14 / 10;
        let t1 = start + P * 37 / 10;
        let moved = ticks_at(t1) - ticks_at(t0);
        assert_eq!(moved, 5);
        // The old rule's bound: 37 ms from `start`, 3 periods and one.
        let old_most = ms_down(t1 - start, F) * HZ / 1000 + 1;
        assert_eq!(old_most, 4, "the old rule failed a true count of 5");
        // Bracketed, the stop is inside the first bracket: it holds.
        let w = TickWindow::new(b(t0 - 10, start), b(t1, t1 + 10), F, HZ, false);
        assert!(w.holds(moved), "{w:?}");
    }

    #[test]
    fn a_stop_anywhere_never_fails_a_true_count() {
        // Every placement of a stop of every length, around a 35 ms
        // window: the true count (counter-derived) always holds.
        for phase in (0..P).step_by((P / 7) as usize) {
            for stop in [0, P / 3, P, P * 3 + 1, P * 25] {
                for at in 0..6 {
                    let mut t = phase + P * 10;
                    let mut add = |n: u64, here: u64| {
                        t += n + if at == here { stop } else { 0 };
                        t
                    };
                    let a1 = add(0, 0);
                    let tk1 = add(5, 1);
                    let b1 = add(5, 2);
                    // Spun until 35 ms after `b1`.
                    let a2 = add(P * 35 / 10, 3);
                    let tk2 = add(5, 4);
                    let b2 = add(5, 5);
                    let w = TickWindow::new(b(a1, b1), b(a2, b2), F, HZ, false);
                    let moved = ticks_at(tk2) - ticks_at(tk1);
                    assert!(w.holds(moved), "phase {phase} stop {stop} at {at}: {moved} {w:?}");
                    assert!(w.least >= 3, "35 ms spun after the bracket: at least 3 ({w:?})");
                }
            }
        }
    }

    #[test]
    fn a_count_ahead_or_behind_fails() {
        let w = TickWindow::new(b(0, 10), b(P * 35 / 10, P * 35 / 10 + 10), F, HZ, false);
        assert_eq!((w.least, w.most), (3, 4));
        assert!(!w.holds(2), "a tick lost");
        assert!(!w.holds(5), "a tick counted twice");
        assert!(!w.holds(7), "a counter frequency half the true one");
        assert!(!w.holds(0), "a stuck count");
        // Counted from interrupts: one more allowed at the top only.
        let wi = TickWindow::new(b(0, 10), b(P * 35 / 10, P * 35 / 10 + 10), F, HZ, true);
        assert_eq!((wi.least, wi.most), (2, 5));
    }

    #[test]
    fn rate_slack_covers_a_refined_clock() {
        // The clock's ticks 1000 ppm faster than `clock_hz` says. The
        // first reading just before a tick of its own; 3.999 periods of
        // the counter are 4.003 of the clock, so the count moves on by 5.
        let clock = |c: u64| (u128::from(c) * 1_001_000 / 1_000_000 / u128::from(P)) as u64;
        let t0 = P - P / 1000 - 2; // just before the clock's first tick
        assert_eq!(clock(t0), 0);
        let t1 = t0 + P * 3999 / 1000;
        let moved = clock(t1) - clock(t0);
        assert_eq!(moved, 5);
        let w = TickWindow::new(b(t0, t0), b(t1, t1), F, HZ, false);
        assert!(w.holds(moved), "{moved} {w:?}");
    }

    #[test]
    fn ms_rounding() {
        assert_eq!(ms_up(F / 1000, F), 1);
        assert_eq!(ms_up(F / 1000 + 1, F), 2);
        assert_eq!(ms_down(F / 1000 * 2 - 1, F), 1);
        assert_eq!(ms_up(5, 0), 0);
    }

    /// A machine for `RateWindow::measure`: each look at the counter
    /// costs `look` steps; the host stops the CPU for `stop` steps when
    /// the counter passes `stop_at`; the timer's deadlines are every
    /// `period` from `phase`. `catch_up`: a late interrupt counts every
    /// period that passed (AArch64); else it is one (a PC's APIC timer).
    struct Machine {
        now: Cell<u64>,
        look: u64,
        stop_at: u64,
        stop: u64,
        stopped: Cell<bool>,
        phase: u64,
        period: u64,
        catch_up: bool,
        handled_to: Cell<u64>,
        count: Cell<u64>,
    }

    impl Machine {
        fn new(period: u64, catch_up: bool) -> Machine {
            Machine {
                now: Cell::new(1000),
                look: 300,
                stop_at: u64::MAX,
                stop: 0,
                stopped: Cell::new(false),
                phase: 777,
                period,
                catch_up,
                handled_to: Cell::new(0),
                count: Cell::new(0),
            }
        }
        fn counter(&self) -> u64 {
            let mut t = self.now.get() + self.look;
            if !self.stopped.get() && t >= self.stop_at {
                self.stopped.set(true);
                t += self.stop;
            }
            self.now.set(t);
            // Interrupts are taken between looks.
            if self.period != 0 {
                let due = t.saturating_sub(self.phase) / self.period;
                let done = self.handled_to.get();
                if due > done {
                    let n = if self.catch_up { due - done } else { 1 };
                    self.count.set(self.count.get() + n);
                    self.handled_to.set(due);
                }
            }
            t
        }
        fn measure(&self) -> RateWindow {
            RateWindow::measure(|| self.counter(), || self.count.get(), 10, P * 40)
        }
    }

    #[test]
    fn a_right_timer_is_right_on_a_quiet_host() {
        for catch_up in [false, true] {
            let m = Machine::new(P, catch_up);
            let w = m.measure();
            assert_eq!(w.interrupts, 10);
            assert_eq!(w.judge(F, HZ), Rate::Right, "{w:?}");
        }
    }

    #[test]
    fn a_stop_is_seen_and_not_judged() {
        // Stops of 3 ms to 300 ms, before the line-up and inside the
        // window, either kind of timer: never Wrong.
        for catch_up in [false, true] {
            for stop in [P / 3, P * 2, P * 7, P * 30] {
                for at in [P / 2, P * 3, P * 9 + P / 2] {
                    let mut m = Machine::new(P, catch_up);
                    m.stop_at = 1000 + at;
                    m.stop = stop;
                    let w = m.measure();
                    let rate = w.judge(F, HZ);
                    assert_ne!(rate, Rate::Wrong, "stop {stop} at {at} catch_up {catch_up}: {w:?}");
                }
            }
        }
        // A stop just before the lined-up interrupt is Stopped too: that
        // interrupt was taken late, and the window starts from it.
        for catch_up in [false, true] {
            let mut m = Machine::new(P, catch_up);
            m.stop_at = 1000 + P / 2;
            m.stop = P * 2;
            let w = m.measure();
            assert_eq!(w.judge(F, HZ), Rate::Stopped, "catch_up {catch_up}: {w:?}");
        }
        // A stop inside the window is Stopped (the old check took 7
        // owed periods as 10 interrupts in 37 ms: measured again then
        // only by luck).
        let mut m = Machine::new(P, true);
        m.stop_at = 1000 + P * 3;
        m.stop = P * 7;
        let w = m.measure();
        assert_eq!(w.judge(F, HZ), Rate::Stopped, "{w:?}");
    }

    #[test]
    fn a_stop_longer_than_the_limit_is_not_wrong() {
        // Stopped for a second while lining up, or in the window: the
        // limit passes with nothing, and that is the host's doing.
        for at in [P / 2, P * 4] {
            let mut m = Machine::new(P, false);
            m.stop_at = 1000 + at;
            m.stop = F;
            let w = m.measure();
            assert_eq!(w.judge(F, HZ), Rate::Stopped, "at {at}: {w:?}");
        }
        // A timer that never interrupts, and the host stopped the CPU
        // past the limit while lining up: nothing can be said.
        let mut m = Machine::new(0, false);
        m.stop_at = 1000 + P;
        m.stop = F;
        let w = m.measure();
        assert_eq!(w.judge(F, HZ), Rate::Stopped, "{w:?}");
    }

    #[test]
    fn ran_leaves_out_the_hosts_time() {
        let mut r = Ran::new(100, F, HZ);
        assert_eq!(r.look(400), 300);
        assert!(!r.stopped());
        // Stopped for a second: not run.
        assert_eq!(r.look(400 + F), 300);
        assert!(r.stopped());
        assert_eq!(r.look(400 + F + P / 4 - 1), 300 + P / 4 - 1);
        // A quarter period exactly is away.
        assert_eq!(r.look(400 + F + P / 2 - 1), 300 + P / 4 - 1);
    }

    #[test]
    fn a_wrong_timer_is_wrong() {
        for catch_up in [false, true] {
            // Period doubled, period halved: on a quiet host.
            for period in [P * 2, P / 2, P * 13 / 10] {
                let m = Machine::new(period, catch_up);
                let w = m.measure();
                assert_eq!(w.judge(F, HZ), Rate::Wrong, "period {period}: {w:?}");
            }
            // Never interrupts (never armed, or masked): Wrong at the
            // limit, not Stopped.
            let m = Machine::new(0, catch_up);
            let w = m.measure();
            assert_eq!(w.interrupts, 0);
            assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
        }
    }

    #[test]
    fn a_stuck_timer_is_wrong() {
        // One interrupt, then none (a compare value never moved on):
        // lined up, then nothing until the limit.
        let m = Machine::new(P, false);
        let w = RateWindow::measure(
            || m.counter(),
            || m.count.get().min(1),
            10,
            P * 40,
        );
        assert_eq!(w.interrupts, 0);
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
    }
}
