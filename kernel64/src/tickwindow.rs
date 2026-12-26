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
//!    - Each look reads the interrupt count before the counter
//!      (tick-window-2), so that a stop is always inside a look's gap.
//!    - A window the CPU ran all through but with one or two interrupts
//!      held back outside it (TCG's APIC timer, delivered by QEMU's main
//!      loop) is set aside too (`Rate::Delayed`), when the rest stay on
//!      the timer's grid of one period: a timer of a wrong rate drifts
//!      off that grid, or steps by other than one period, at almost every
//!      interrupt.
//!
//! Waits that give up after a time count this CPU's own time (`Ran`),
//! with a backstop in the counter's time for a CPU that hardly runs at
//! all (an interrupt storm); and interrupt time's share is judged with
//! the away time taken out of both sides (`share_within`).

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

/// A quarter of a `hz` tick, in steps of a counter at `counter_hz`: a
/// gap between two looks at the counter of this or more is time the CPU
/// was away (the host's, or a handler's). `RateWindow::judge` and `Ran`
/// draw the line in the same place (a gap of exactly a quarter is away).
pub fn quarter(counter_hz: u64, hz: u64) -> u64 {
    counter_hz / hz.max(1) / 4
}

/// The most interrupts a `RateWindow` keeps the times of.
pub const RATE_MOST: usize = 16;

/// A window of timer interrupts, timed by the counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateWindow {
    /// Interrupts counted from the one lined up with to the end.
    pub interrupts: u64,
    /// Counter steps from the look that saw the first to the look that
    /// saw the last.
    pub steps: u64,
    /// The longest gap between two looks at the counter, the one that saw
    /// the lined-up interrupt and the one before it included: how long
    /// the CPU was away.
    pub longest_gap: u64,
    /// For each interrupt counted after the lined-up one, in order, the
    /// steps from the line-up to the look that saw it counted (the first
    /// `RATE_MOST`). Several counted at one look (AArch64's catch-up)
    /// share that look's time.
    pub seen: [u64; RATE_MOST],
}

/// What a window says about the timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    /// The CPU ran all through, and the interrupts came at the rate.
    Right,
    /// The CPU was stopped for a quarter period or more: the window says
    /// nothing. Measure again.
    Stopped,
    /// The CPU ran all through, and an interrupt came late while the
    /// others kept the rate: its delivery was held back outside the CPU
    /// (TCG's APIC timer is QEMU's main loop's to deliver). Measure
    /// again (tick-window-2).
    Delayed,
    /// The CPU ran all through and the rate is wrong (none at all, or
    /// more than a fifth off).
    Wrong,
}

/// Whether `interrupts` in `steps` keep a rate of one a `period`: within
/// a fifth, and half a period for where each end fell.
fn on_rate(interrupts: u64, steps: u64, period: u64) -> bool {
    let expected = u128::from(interrupts) * u128::from(period);
    u128::from(steps).abs_diff(expected) <= expected / 5 + u128::from(period / 2)
}

impl RateWindow {
    /// Lines up with a timer interrupt, then counts `want` more (at most
    /// `RATE_MOST` are timed), looking at `interrupts()` and then at
    /// `counter()` in turn. Gives up `limit` steps after the start
    /// (lining up included): a timer that never interrupts ends here,
    /// with what came.
    ///
    /// The count is read before the counter, in every look
    /// (tick-window-2). Every reading of the count then lies between two
    /// readings of the counter, so wherever the host stops the CPU, the
    /// stop is inside one look's gap, and the window ends at a counter
    /// reading after the count that ended it. The other order left the
    /// last count unbracketed: on AArch64, RISC-V and LoongArch one late
    /// interrupt counts every period that passed (`timer_tick` once for
    /// each), so a stop between a look's counter and its count made the
    /// count reach `want` at once, with `steps` timed from before the
    /// stop and no look after it to show the gap - "Wrong", and a panic
    /// with no retry, for a right timer on a busy host.
    pub fn measure(mut counter: impl FnMut() -> u64, mut interrupts: impl FnMut() -> u64, want: u64, limit: u64) -> RateWindow {
        let begin = counter();
        let first = interrupts();
        let mut last = begin;
        let mut lining_gap = 0;
        let mut previous_gap = 0;
        // Lined up: the gaps of the look that saw the interrupt and of
        // the one before count, as the interrupt came after the earlier
        // look's count and was taken in one of them: they hold how late.
        // Given up on, the longest gap while lining up says whether the
        // CPU ran.
        let (start, start_count, mut longest_gap) = loop {
            let count = interrupts();
            let now = counter();
            let gap = now.wrapping_sub(last);
            last = now;
            lining_gap = lining_gap.max(gap);
            if count != first {
                break (now, count, gap.max(previous_gap));
            }
            if now.wrapping_sub(begin) >= limit {
                return RateWindow { interrupts: 0, steps: now.wrapping_sub(begin), longest_gap: lining_gap, seen: [0; RATE_MOST] };
            }
            previous_gap = gap;
            core::hint::spin_loop();
        };
        let mut seen = [0; RATE_MOST];
        let mut timed = 0;
        loop {
            let count = interrupts().wrapping_sub(start_count);
            let now = counter();
            longest_gap = longest_gap.max(now.wrapping_sub(last));
            last = now;
            while timed < RATE_MOST && (timed as u64) < count {
                seen[timed] = now.wrapping_sub(start);
                timed += 1;
            }
            if count >= want || now.wrapping_sub(begin) >= limit {
                return RateWindow { interrupts: count, steps: now.wrapping_sub(start), longest_gap, seen };
            }
            core::hint::spin_loop();
        }
    }

    /// The window judged against a timer of `hz` interrupts a second.
    pub fn judge(&self, counter_hz: u64, hz: u64) -> Rate {
        let period = counter_hz / hz.max(1);
        if self.longest_gap >= quarter(counter_hz, hz) {
            return Rate::Stopped;
        }
        if self.interrupts == 0 {
            return Rate::Wrong;
        }
        // Each end is at most two looks late, under half a period (the
        // gap rule); a fifth of the whole for a rate measured against a
        // counter whose own rate is known no better than tsc-1's bound,
        // and more.
        if on_rate(self.interrupts, self.steps, period) {
            Rate::Right
        } else if self.delayed(period) {
            Rate::Delayed
        } else {
            Rate::Wrong
        }
    }

    /// Whether the window, off the rate, is one with a delivery held
    /// back. A PC counts one interrupt however late (the APIC timer's
    /// are folded into one), so one held back three periods makes ten
    /// interrupts take twelve or thirteen. Held back or not, the timer's
    /// deadlines stay on its grid: the next interrupt after a held one
    /// comes at its deadline again. So (second review, tick-window-2):
    /// with the grid of one period laid through one of the interrupts
    /// (the lined-up one at 0 included; each is tried, as any may be the
    /// held one), every interrupt is within a quarter period of a grid
    /// point, one period after the one before, but for at most
    /// `MOST_HELD` irregular ones - an interrupt off the grid, or a step
    /// of more (or fewer) than one period. The tolerance is fixed, not a
    /// share of the count: the on-grid interrupts keep the rate within a
    /// quarter period over the whole window. A timer of a wrong rate
    /// drifts off the grid (1.3 times too slow is off it by the third
    /// interrupt), and one that is steady but slow (twice: every step two
    /// periods) or slow and jittering (one period then three) has an
    /// irregular step at almost every interrupt: Wrong. A window given
    /// up at its limit (the last interrupt not at its end) is not held
    /// back either: a timer that stops is Wrong.
    fn delayed(&self, period: u64) -> bool {
        let Some(timed) = usize::try_from(self.interrupts).ok().filter(|&n| (1..=RATE_MOST).contains(&n)) else { return false };
        if self.steps != self.seen[timed - 1] {
            return false;
        }
        let mut points = [0; RATE_MOST + 1];
        points[1..=timed].copy_from_slice(&self.seen[..timed]);
        let points = &points[..=timed];
        points.iter().any(|&anchor| (1..=MOST_HELD).contains(&irregular(points, anchor, period)))
    }
}

/// The most interrupts a window held back may have off the timer's grid
/// (`RateWindow::delayed`).
const MOST_HELD: usize = 2;

/// How many of `points` (counter steps, in order) are irregular on a grid
/// of `period` through `anchor`: off it by more than a quarter period, or
/// on it but not one period after the last one on it - unless an
/// off-grid one came between (third review, tick-window-2): a delivery
/// held back to no whole number of periods is one event, its point off
/// the grid and the next back on it, not two.
fn irregular(points: &[u64], anchor: u64, period: u64) -> usize {
    let p = i128::from(period.max(1));
    let (mut count, mut last, mut after_off) = (0, None::<i128>, false);
    for &at in points {
        let x = i128::from(at) - i128::from(anchor);
        let n = (2 * x + p).div_euclid(2 * p);
        if (x - n * p).abs() * 4 > p {
            count += 1;
            after_off = true;
            continue;
        }
        if !after_off && last.is_some_and(|last| n - last != 1) {
            count += 1;
        }
        after_off = false;
        last = Some(n);
    }
    count
}

/// Where a wait stands after a look (`Ran::wait`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Not over: look again.
    Going,
    /// This CPU has run the wait's whole time: what was waited for did
    /// not come.
    Ran,
    /// The backstop (`Ran::backstop`): the counter's time passed many
    /// times over and the CPU was hardly ever let run - an interrupt
    /// storm, or a host that keeps it from running. Said, not waited on
    /// for ever.
    Backstop,
}

/// Gaps this long or longer are left out of the backstop's time: the
/// host's, as the night test's 31 s was (entry 454). No handler keeps a
/// CPU a second at a time and lets a spinning loop look between.
const BACKSTOP_GAP_SECONDS: u64 = 1;

/// The backstop's cap (`Ran::wait`): this many gaps of a second or more.
/// Counted in gaps, not in time (third review, tick-window-2): one host
/// suspend of any length is one gap, and a CPU let run only in moments a
/// second or more apart still ends here, after ten minutes at least.
const BACKSTOP_LONG_GAPS: u64 = 600;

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
    counter_hz: u64,
    /// Counter steps run so far.
    pub ran: u64,
    /// Counter steps in gaps of a quarter period or more: away.
    pub away: u64,
    /// Counter steps in gaps under a second: the backstop's time.
    pub waited: u64,
    /// Every counter step since the start, gaps of a second or more
    /// included (said at the backstop).
    pub total: u64,
    /// Gaps of a second or more: the backstop's cap (`Ran::wait`).
    pub long_gaps: u64,
    /// The longest gap seen.
    pub longest_gap: u64,
}

impl Ran {
    /// From `now`, a counter at `counter_hz`, a tick of `hz`.
    pub fn new(now: u64, counter_hz: u64, hz: u64) -> Ran {
        Ran { last: now, quarter: quarter(counter_hz, hz), counter_hz, ran: 0, away: 0, waited: 0, total: 0, long_gaps: 0, longest_gap: 0 }
    }

    /// One more look, at `now`: the steps run so far.
    pub fn look(&mut self, now: u64) -> u64 {
        let gap = now.wrapping_sub(self.last);
        self.last = now;
        self.longest_gap = self.longest_gap.max(gap);
        if gap < self.quarter {
            self.ran += gap;
        } else {
            self.away += gap;
        }
        if gap < self.counter_hz.saturating_mul(BACKSTOP_GAP_SECONDS) {
            self.waited += gap;
        } else {
            self.long_gaps += 1;
        }
        self.total = self.total.saturating_add(gap);
        self.ran
    }

    /// Whether the CPU was away for a quarter period or more at a time.
    pub fn stopped(&self) -> bool {
        self.longest_gap >= self.quarter
    }

    /// The backstop for a wait of `limit` steps of this CPU's own time:
    /// twenty times that, and ten seconds more, of the counter's (gaps
    /// of a second or more left out). If every gap is a quarter period or
    /// more - an interrupt storm, each handler keeping the CPU that long
    /// - `ran` never grows, and a wait by it alone would spin for ever
    /// (tick-window-2).
    pub fn backstop(&self, limit: u64) -> u64 {
        limit.saturating_mul(20).saturating_add(self.counter_hz.saturating_mul(10))
    }

    /// One more look, at `now`, for a wait of `limit` steps of this
    /// CPU's own time.
    pub fn wait(&mut self, now: u64, limit: u64) -> Wait {
        if self.look(now) >= limit {
            Wait::Ran
        } else if self.waited >= self.backstop(limit) || self.long_gaps >= BACKSTOP_LONG_GAPS {
            Wait::Backstop
        } else {
            Wait::Going
        }
    }

    /// What a wait given up at the backstop says.
    pub fn backstop_said(&self) -> impl core::fmt::Display {
        let hz = self.counter_hz;
        BackstopSaid { total: ms_down(self.total, hz), waited: ms_down(self.waited, hz), ran: ms_down(self.ran, hz), long_gaps: self.long_gaps }
    }
}

struct BackstopSaid {
    total: u64,
    long_gaps: u64,
    waited: u64,
    ran: u64,
}

impl core::fmt::Display for BackstopSaid {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{} ms passed by the counter and this CPU ran only {} ms of it, the rest in gaps of a quarter period or more (an interrupt storm, or a host that hardly lets it run); {} ms in all, with {} gaps of a second or more",
            self.waited, self.ran, self.total, self.long_gaps
        )
    }
}

/// irq-time-1's share: whether `spent` of handlers' time, in a window of
/// `elapsed` in which a spinning loop saw the CPU away for `away` (gaps
/// of a quarter period or more), is within three quarters. All three in
/// the same unit.
///
/// The away time is taken out of both sides (tick-window-2), so a window
/// the host stopped is judged too. A gap that long is the host's or a
/// handler's: with handlers' true time `h` (`g` of it in long gaps),
/// stops inside handlers `s_in` and outside `s_out`, and the time the CPU
/// ran `R`, `spent = h + s_in`, `elapsed = R + s_in + s_out` and `away =
/// g + s_in + s_out`. Then `spent - away = h - g - s_out` and `elapsed -
/// away = R - g`, and a kernel within the share (`h < 3R/4`) has `h - g
/// < 3R/4 - g <= 3(R - g)/4`: never failed, wherever the host stops. A
/// clock left open counts all of the window (`spent = elapsed`) and
/// fails. A window with nothing outside long gaps (`elapsed <= away`)
/// says nothing, and holds. With no gap that long it is the plain rule,
/// `spent <= 3 elapsed / 4`.
pub fn share_within(spent: u64, elapsed: u64, away: u64) -> bool {
    let left = u128::from(elapsed.saturating_sub(away));
    u128::from(spent.saturating_sub(away)) * 4 <= left * 3
}

/// Whether `spent` is over three quarters of `elapsed`, as measured: the
/// share with nothing taken out. A window the host stopped inside a
/// handler can be so once; a handler that keeps its CPU that long, or a
/// clock left open, is so in every window.
pub fn share_over(spent: u64, elapsed: u64) -> bool {
    u128::from(spent) * 4 > u128::from(elapsed) * 3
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

    /// A machine for `RateWindow::measure`: each reading (of the counter
    /// or of the count) costs half of `look` steps; the host stops the
    /// CPU for `stop` steps when the time passes `stop_at`, in whichever
    /// reading that falls - or, if `stop_at_count` is set, in the first
    /// reading of the count that finds it there, before it is read (so
    /// between a counter reading and a count reading). The timer's
    /// deadlines are every `period` from `phase`; interrupts are taken
    /// before each reading. `catch_up`: a late interrupt counts every
    /// period that passed (AArch64, RISC-V, LoongArch); else it is one (a
    /// PC's APIC timer). `held`: the deadline of that number (from 1) is
    /// delivered that many steps late, and those after it wait behind it
    /// (TCG's main loop busy while the CPU runs).
    struct Machine {
        now: Cell<u64>,
        look: u64,
        stop_at: u64,
        stop_at_count: Option<u64>,
        stop: u64,
        stopped: Cell<bool>,
        phase: u64,
        period: u64,
        catch_up: bool,
        held: Option<(u64, u64)>,
        handled_to: Cell<u64>,
        count: Cell<u64>,
    }

    impl Machine {
        fn new(period: u64, catch_up: bool) -> Machine {
            Machine {
                now: Cell::new(1000),
                look: 300,
                stop_at: u64::MAX,
                stop_at_count: None,
                stop: 0,
                stopped: Cell::new(false),
                phase: 777,
                period,
                catch_up,
                held: None,
                handled_to: Cell::new(0),
                count: Cell::new(0),
            }
        }
        /// Deadlines delivered by `t`.
        fn due(&self, t: u64) -> u64 {
            if self.period == 0 {
                return 0;
            }
            let passed = t.saturating_sub(self.phase) / self.period;
            match self.held {
                Some((at, late)) if passed >= at && t < self.phase + at * self.period + late => at - 1,
                _ => passed,
            }
        }
        fn take_interrupts(&self) {
            let due = self.due(self.now.get());
            let done = self.handled_to.get();
            if due > done {
                let n = if self.catch_up { due - done } else { 1 };
                self.count.set(self.count.get() + n);
                self.handled_to.set(due);
            }
        }
        fn host_stops(&self) {
            self.stopped.set(true);
            self.now.set(self.now.get() + self.stop);
            self.take_interrupts();
        }
        fn step(&self) {
            self.now.set(self.now.get() + self.look / 2);
            if !self.stopped.get() && self.stop_at_count.is_none() && self.now.get() >= self.stop_at {
                self.host_stops();
            }
            self.take_interrupts();
        }
        fn counter(&self) -> u64 {
            self.step();
            self.now.get()
        }
        fn interrupts(&self) -> u64 {
            self.step();
            if self.stop_at_count.is_some_and(|at| !self.stopped.get() && self.count.get() >= at) {
                self.host_stops();
            }
            self.count.get()
        }
        fn measure(&self) -> RateWindow {
            RateWindow::measure(|| self.counter(), || self.interrupts(), 10, P * 40)
        }
    }

    /// tick-window-1's order (the counter, then the count, in each look),
    /// for the tests that show the new order is what holds.
    fn measure_counter_first(m: &Machine) -> RateWindow {
        let (want, limit) = (10, P * 40);
        let begin = m.counter();
        let first = m.interrupts();
        let mut last = begin;
        let (start, start_count, mut longest_gap) = loop {
            let now = m.counter();
            let gap = now - last;
            last = now;
            let count = m.interrupts();
            if count != first {
                break (now, count, gap);
            }
            assert!(now - begin < limit);
        };
        loop {
            let now = m.counter();
            longest_gap = longest_gap.max(now - last);
            last = now;
            let count = m.interrupts() - start_count;
            if count >= want || now - begin >= limit {
                return RateWindow { interrupts: count, steps: now - start, longest_gap, seen: [0; RATE_MOST] };
            }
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
        let w = RateWindow::measure(|| m.counter(), || m.interrupts().min(1), 10, P * 40);
        assert_eq!(w.interrupts, 0);
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
    }

    #[test]
    fn a_stop_between_a_looks_two_readings_is_seen() {
        // The review's probe (tick-window-2): AArch64's catch-up, the
        // count at 5 when the host stops the CPU for 100 ms, between a
        // look's reading of the counter and its reading of the count.
        let probe = || {
            let mut m = Machine::new(P, true);
            m.stop_at_count = Some(5);
            m.stop = P * 10;
            m
        };
        // tick-window-1's order: ten interrupts and more at once, timed
        // from before the stop, with no look after it - Wrong, a panic.
        let old = measure_counter_first(&probe());
        assert!(old.interrupts >= 10 && old.steps < P * 5, "{old:?}");
        assert_eq!(old.judge(F, HZ), Rate::Wrong, "{old:?}");
        // The count first: the stop is in that look's gap.
        let new = probe().measure();
        assert_eq!(new.judge(F, HZ), Rate::Stopped, "{new:?}");
    }

    #[test]
    fn a_stop_at_any_reading_is_never_wrong() {
        // At the reading of the count that finds each count from 1 to 12,
        // and at the readings around each deadline (counter or count,
        // whichever the time falls in), stops of a third of a period to
        // ten periods, either kind of timer: never Wrong. With the old
        // order some are.
        let mut old_wrong = 0;
        for catch_up in [false, true] {
            for stop in [P / 3, P, P * 3 + 1, P * 10] {
                let mut machines = Vec::new();
                for count in 1..=12 {
                    let mut m = Machine::new(P, catch_up);
                    m.stop_at_count = Some(count);
                    m.stop = stop;
                    machines.push(m);
                }
                for deadline in 1..=12u64 {
                    for off in [0, 100, 150, 200, 300, 450, 600] {
                        let mut m = Machine::new(P, catch_up);
                        m.stop_at = 777 + deadline * P - 300 + off;
                        m.stop = stop;
                        machines.push(m);
                    }
                }
                for m in &machines {
                    let w = m.measure();
                    assert_ne!(w.judge(F, HZ), Rate::Wrong, "stop {stop} at {} / count {:?}, catch_up {catch_up}: {w:?}", m.stop_at, m.stop_at_count);
                }
                for count in 1..=12 {
                    let mut m = Machine::new(P, catch_up);
                    m.stop_at_count = Some(count);
                    m.stop = stop;
                    if measure_counter_first(&m).judge(F, HZ) == Rate::Wrong {
                        old_wrong += 1;
                    }
                }
            }
        }
        assert!(old_wrong > 0, "the old order failed none: the machine does not put a stop between the readings");
    }

    #[test]
    fn a_delivery_held_back_is_measured_again_and_a_slow_timer_still_fails() {
        // TCG's APIC timer, delivered by QEMU's main loop: one deadline
        // held back while the CPU runs on, no gap in its looks. A PC folds
        // what was owed into one interrupt.
        for at in [2, 5, 9] {
            for late in [P * 2, P * 3, P * 5 / 2, P * 6] {
                let mut m = Machine::new(P, false);
                m.held = Some((at, late));
                let w = m.measure();
                let rate = w.judge(F, HZ);
                assert_ne!(rate, Rate::Wrong, "held {late} at {at}: {w:?}");
                if late >= P * 3 {
                    // Ten in over twelve and a half periods: tick-window-1
                    // took it as Wrong, with no retry.
                    assert!(!on_rate(w.interrupts, w.steps, P), "{w:?}");
                    assert_eq!(rate, Rate::Delayed, "held {late} at {at}: {w:?}");
                }
            }
        }
        // AArch64's catch-up keeps the count: Right, or set aside.
        for late in [P * 2, P * 5] {
            let mut m = Machine::new(P, true);
            m.held = Some((4, late));
            let w = m.measure();
            assert_ne!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
        }
        // A timer of a wrong rate, steady: never set aside as held back.
        for catch_up in [false, true] {
            for period in [P * 2, P * 16 / 10, P * 14 / 10, P * 13 / 10, P * 3, P / 2] {
                let m = Machine::new(period, catch_up);
                let w = m.measure();
                assert_eq!(w.judge(F, HZ), Rate::Wrong, "period {period}: {w:?}");
            }
        }
        // A timer 1.4 times too slow, one of whose interrupts was also
        // held back: the others drift off the grid, so Wrong.
        let mut m = Machine::new(P * 14 / 10, false);
        m.held = Some((4, P * 3));
        let w = m.measure();
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
        // Two held back in one window, each three periods: ten
        // interrupts in fourteen, the rest on the grid - set aside. A
        // third is too many (second review: all but one or two on time).
        assert_eq!(spaced(&[1, 3, 1, 1, 1, 1, 3, 1, 1, 1], 0).judge(F, HZ), Rate::Delayed);
        assert_eq!(spaced(&[1, 3, 1, 1, 3, 1, 1, 3, 1, 1], 0).judge(F, HZ), Rate::Wrong);
        // The lined-up interrupt itself late by half a period, and one
        // held five: the grid is laid through another interrupt.
        let w = spaced(&[1, 1, 1, 1, 5, 1, 1, 1, 1, 1], P / 2);
        assert_eq!(w.judge(F, HZ), Rate::Delayed, "{w:?}");
        // And one held back past the window's end, after which none came
        // (a timer that stops): Wrong, not held back.
        let mut m = Machine::new(P, false);
        m.held = Some((5, P * 100));
        let w = m.measure();
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
    }

    /// A window with these spacings (in periods), the first interrupt
    /// `first` steps early (the lined-up one at 0 late by that much).
    fn spaced(spacings: &[u64], first: u64) -> RateWindow {
        let mut seen = [0; RATE_MOST];
        let mut at = 0;
        for (n, &spacing) in spacings.iter().enumerate() {
            at += spacing * P;
            seen[n] = at - first;
        }
        RateWindow { interrupts: spacings.len() as u64, steps: at - first, longest_gap: 300, seen }
    }

    /// Alternating spacings of `a` and `b` (in tenths of a period).
    fn alternating(a: u64, b: u64) -> RateWindow {
        let mut seen = [0; RATE_MOST];
        let mut at = 0;
        for (n, slot) in seen.iter_mut().take(10).enumerate() {
            at += if n % 2 == 0 { a } else { b } * P / 10;
            *slot = at;
        }
        RateWindow { interrupts: 10, steps: at, longest_gap: 300, seen }
    }

    #[test]
    fn a_slow_timer_that_jitters_is_not_held_back() {
        // The second review's probe: alternating spacings, slow by 1.33,
        // 1.45, 1.5 and 2 times, were all set aside as held back, so a
        // timer that slow passed (after 20 windows, the old bounds).
        for (a, b) in [(11, 155), (13, 16), (9, 21), (10, 30), (15, 14), (10, 20), (12, 18)] {
            let w = alternating(a, b);
            assert_eq!(w.judge(F, HZ), Rate::Wrong, "{a}/{b}: {w:?}");
        }
        // Held back once and once only in a window otherwise on time:
        // still set aside.
        let w = spaced(&[1, 1, 1, 4, 1, 1, 1, 1, 1, 1], 0);
        assert_eq!(w.judge(F, HZ), Rate::Delayed, "{w:?}");
        // A spacing held back to no whole number of periods, the next
        // back on the grid: one off it, one irregular step - set aside.
        let mut w = spaced(&[1, 1, 1, 1, 1, 1, 1, 1, 1, 1], 0);
        for at in &mut w.seen[3..10] {
            *at += P * 3;
        }
        w.seen[3] += P / 2;
        w.steps = w.seen[9];
        assert_eq!(w.judge(F, HZ), Rate::Delayed, "{w:?}");
        // Off the grid twice (each with the step after it one event, third
        // review): set aside; three times - Wrong.
        w.seen[6] += P / 2;
        assert_eq!(w.judge(F, HZ), Rate::Delayed, "{w:?}");
        w.seen[8] += P / 2;
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
        // One held back, then none until the limit (a timer that stops
        // after it): the window ended by its limit, not its count - Wrong.
        let mut w = spaced(&[1, 1, 3, 1, 1], 0);
        w.steps += P * 20;
        assert_eq!(w.judge(F, HZ), Rate::Wrong, "{w:?}");
    }

    /// A window whose interrupts came at these times, in tenths of a
    /// period after the lined-up one.
    fn at_tenths(tenths: &[u64]) -> RateWindow {
        let mut seen = [0; RATE_MOST];
        for (slot, &t) in seen.iter_mut().zip(tenths) {
            *slot = t * P / 10;
        }
        RateWindow { interrupts: tenths.len() as u64, steps: seen[tenths.len() - 1], longest_gap: 300, seen }
    }

    #[test]
    fn a_right_timer_disturbed_twice_under_tcg_is_held_back() {
        // The third review's cases, all of a right timer, all Wrong (a
        // panic) when an off-grid point and the step after it were two:
        // - the lined-up interrupt 0.3 or 0.4 periods late, and one held
        //   back 3.5 or 3.6 periods;
        // - two held back 2.6 periods each (ten in fourteen);
        // - one held back four whole periods and one 0.3 late (thirteen).
        for tenths in [
            [7, 17, 27, 72, 77, 87, 97, 107, 117, 127],
            [6, 16, 26, 72, 76, 86, 96, 106, 116, 126],
            [10, 20, 56, 60, 70, 106, 110, 120, 130, 140],
            [10, 20, 30, 70, 80, 93, 100, 110, 120, 130],
        ] {
            let w = at_tenths(&tenths);
            assert!(!on_rate(w.interrupts, w.steps, P), "{w:?}");
            assert_eq!(w.judge(F, HZ), Rate::Delayed, "{tenths:?}");
        }
    }

    #[test]
    fn a_wrong_rate_with_jitter_is_never_held_back() {
        // Rates from 0.5 to 0.74 and from 1.26 to 3 times the period,
        // each interrupt moved by up to half a period either way (a
        // fixed pseudo-random sequence): never Delayed.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut windows = 0;
        for hundredths in (50..=74).chain(126..=300) {
            for _ in 0..40 {
                let mut seen = [0; RATE_MOST];
                let mut before = 0;
                for (n, slot) in seen.iter_mut().take(10).enumerate() {
                    let ideal = (n as u64 + 1) * hundredths * P / 100;
                    let jitter = next() % (P + 1);
                    let at = (ideal + jitter).saturating_sub(P / 2).max(before + 1);
                    *slot = at;
                    before = at;
                }
                let w = RateWindow { interrupts: 10, steps: seen[9], longest_gap: 300, seen };
                assert_ne!(w.judge(F, HZ), Rate::Delayed, "rate {hundredths}/100: {w:?}");
                windows += 1;
            }
        }
        assert_eq!(windows, 200 * 40);
    }

    #[test]
    fn the_spacings_are_kept() {
        let w = Machine::new(P, false).measure();
        assert_eq!(w.interrupts, 10);
        for (n, &at) in w.seen[..10].iter().enumerate() {
            let want = P * (n as u64 + 1);
            assert!(at.abs_diff(want) <= 600, "interrupt {n} seen at {at}, its deadline {want}: {w:?}");
        }
        assert_eq!(&w.seen[10..], &[0; RATE_MOST - 10]);
    }

    #[test]
    fn the_stopped_line_is_drawn_in_one_place() {
        // A gap of exactly a quarter period is away for both.
        let q = quarter(F, HZ);
        let w = RateWindow { interrupts: 10, steps: P * 10, longest_gap: q, seen: [0; RATE_MOST] };
        assert_eq!(w.judge(F, HZ), Rate::Stopped);
        let w = RateWindow { longest_gap: q - 1, ..w };
        assert_eq!(w.judge(F, HZ), Rate::Right);
        let mut r = Ran::new(0, F, HZ);
        r.look(q);
        assert!(r.stopped());
        assert_eq!((r.ran, r.away), (0, q));
        let mut r = Ran::new(0, F, HZ);
        r.look(q - 1);
        assert!(!r.stopped());
        assert_eq!((r.ran, r.away), (q - 1, 0));
    }

    #[test]
    fn a_wait_has_a_backstop() {
        // An interrupt storm: every gap a quarter period, so the CPU never
        // runs by `Ran` - the wait still ends, at the backstop.
        let limit = F * 4 / 10;
        let mut r = Ran::new(0, F, HZ);
        let backstop = r.backstop(limit);
        assert_eq!(backstop, limit * 20 + F * 10);
        let mut now = 0;
        let ended = loop {
            now += quarter(F, HZ);
            match r.wait(now, limit) {
                Wait::Going => assert!(now <= backstop, "past the backstop"),
                ended => break ended,
            }
        };
        assert_eq!(ended, Wait::Backstop);
        assert!(now >= backstop && now <= backstop + P, "{now} {backstop}");
        assert_eq!(r.ran, 0);
        let said = format!("{}", r.backstop_said());
        assert!(said.starts_with(&format!("{} ms passed by the counter and this CPU ran only 0 ms", backstop * 1000 / F)), "{said}");
        // A host stop of 31 s (entry 454) is not the backstop's: gaps of
        // a second or more are left out of it.
        let mut r = Ran::new(0, F, HZ);
        assert_eq!(r.wait(F * 31, limit), Wait::Going);
        assert_eq!(r.waited, 0);
        // But gaps of a second or more and nothing else end at the cap:
        // 600 of them (third review: counted in gaps, not time).
        let mut r = Ran::new(0, F, HZ);
        let mut now = 0;
        let ended = loop {
            now += F * 2;
            match r.wait(now, limit) {
                Wait::Going => assert!(r.long_gaps < 600 && now < F * 2 * 700, "past the cap"),
                ended => break ended,
            }
        };
        assert_eq!(ended, Wait::Backstop);
        assert_eq!((r.long_gaps, r.waited, now), (600, 0, F * 2 * 600));
        assert!(format!("{}", r.backstop_said()).ends_with("1200000 ms in all, with 600 gaps of a second or more"));
        // One host suspend of twenty minutes inside a wait is one gap:
        // the wait goes on, and ends as Ran when the CPU runs again.
        let mut r = Ran::new(0, F, HZ);
        assert_eq!(r.wait(F * 1200, limit), Wait::Going);
        let mut now = F * 1200;
        while r.wait(now, limit) == Wait::Going {
            now += 300;
        }
        assert!(r.ran >= limit && r.long_gaps == 1);
        // And a wait the CPU ran ends as Ran.
        let mut r = Ran::new(0, F, HZ);
        let mut now = 0;
        while r.wait(now, limit) == Wait::Going {
            now += 300;
        }
        assert!(r.ran >= limit && now < limit + 600);
    }

    #[test]
    fn the_share_is_judged_with_the_away_time_out() {
        let ms = 1_000_000u64;
        // No long gap: the plain rule.
        assert!(share_within(37 * ms, 50 * ms, 0));
        assert!(!share_within(38 * ms, 50 * ms, 0));
        // The host stopped the CPU 200 ms inside a handler of a window it
        // otherwise ran 50 ms: over as measured, within with it out.
        assert!(share_over(201 * ms, 250 * ms));
        assert!(share_within(201 * ms, 250 * ms, 200 * ms));
        // A clock left open counts all of the window, stopped or not.
        assert!(!share_within(250 * ms, 250 * ms, 200 * ms));
        assert!(!share_within(50 * ms, 50 * ms, 0));
        // Nothing outside long gaps: nothing said.
        assert!(share_within(80 * ms, 80 * ms, 90 * ms));
        // Every true kernel within the share holds, wherever the host
        // stops it: h handlers' time (g of it in long gaps), s_in stops
        // inside handlers, s_out outside, R the time it ran.
        for r in [10, 50, 200] {
            for h_quarters in 0..3 {
                let r = r * ms;
                let h = r * h_quarters / 4 + r / 8; // up to 5/8 of R
                for g in [0, h / 2, h] {
                    for s_in in [0, 7 * ms, 300 * ms] {
                        for s_out in [0, 3 * ms, 400 * ms] {
                            let (spent, elapsed, away) = (h + s_in, r + s_in + s_out, g + s_in + s_out);
                            assert!(share_within(spent, elapsed, away), "h {h} g {g} R {r} in {s_in} out {s_out}");
                        }
                    }
                }
            }
        }
    }
}
