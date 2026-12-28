//! The time page (spawn-fast-1): the kernel's clock, read by a program
//! without a system call - Linux's vDSO data page (vvar), Windows'
//! KUSER_SHARED_DATA.
//!
//! The kernel keeps its time as a line through the CPU's counter
//! (kernel64's clock.rs): MONOTONIC is `ns` at counter `at`, counted on
//! at `hz`; the time of day is MONOTONIC plus `epoch`, and a slew under
//! way (K156, ntp-slew-1). A program that asked CLOCK paid a system call
//! (130 ns on bench-1's machine, against Linux's vDSO at 20) for a sum
//! it can do itself, given the line and the counter. This page is the
//! line, in memory the kernel writes and every program may map, read
//! only (call::TIME_PAGE): the same numbers CLOCK works from, so a
//! reading here is the reading CLOCK would have given at that counter.
//!
//! **What is in it**: only what CLOCK already tells anyone - the
//! counter's rate, where the line starts, the boot's time of day, a
//! slew. No handle, no address, nothing of any process: a program that
//! maps it learns nothing it could not ask, and can change nothing (the
//! handle has READ alone, so no mapping of it is ever writable).
//!
//! **The words**, u64s, little-endian, from the page's start
//! (`SEQ`..`WORDS`); the rest of the page is zero:
//!
//! | Word | What |
//! |---|---|
//! | 0 `SEQ` | even while steady, odd while the kernel writes |
//! | 1 `LAYOUT` | `VERSION` |
//! | 2 `COUNTER` | how a program reads the counter (`counter`): NONE - it cannot, CLOCK is to be asked |
//! | 3 `AT` | the counter where the line starts |
//! | 4 `NS` | MONOTONIC there, in nanoseconds |
//! | 5 `HZ` | the counter's rate; 0 before the clock starts |
//! | 6 `EPOCH` | the time of day at MONOTONIC 0, ns since 1970 |
//! | 7 `SLEW_TOTAL` | a slew's nanoseconds, an i64's bits; 0 for none |
//! | 8 `SLEW_START` | MONOTONIC where it began |
//! | 9 `MULT` | nanoseconds a count, times 2^`SHIFT` (`factor`) |
//! | 10 `SHIFT` | as above |
//!
//! **The read rule** (`read`), a sequence lock, as Linux's vDSO reads its
//! page: SEQ (Acquire), even, or wait; the words and the counter; a fence;
//! SEQ again, the same, or start over. The counter is read inside, so a
//! reading begun before the kernel moved its line - a rate refined, a
//! resume from hibernation, the time of day set - is started over, not
//! mixed. After `TRIES` the reader gives up and asks CLOCK.
//!
//! **The write rule** (`Page::write`): SEQ to odd, a fence, the words,
//! SEQ to the next even (Release). One writer at a time: the kernel's
//! lock around it.
//!
//! **The sum** (`scale`), as Linux's clocksource: nanoseconds are the
//! counts since `AT` times `MULT`, shifted right by `SHIFT` - a multiply
//! and a shift, where `counts * 10^9 / HZ` was a 128-bit division (a
//! library routine on x86-64, about 40 cycles). `factor` makes the two
//! from the rate, as finely as 64 bits hold: off from the exact sum by
//! under a nanosecond in a century of counting at any rate there is.
//!
//! The sums are the kernel's own, exactly - `monotonic`, `realtime` and
//! `slew_taken` are what clock.rs and kernel64's slew.rs compute, which
//! call these - so a time read here and one CLOCK gives agree to the
//! nanosecond at the same counter.

use core::sync::atomic::{fence, AtomicU64, Ordering};

/// The layout's version: `LAYOUT`'s word. 2 from spawn-fast-1's second
/// round, which added MULT and SHIFT: a program built with version 1's
/// reader (counts * 10^9 / hz) asks CLOCK on this page, and one built
/// with this reader asks CLOCK on a version 1 page (whose MULT is 0, which
/// would stop its clock) - neither reads a sum other than the kernel's.
pub const VERSION: u64 = 2;

pub const SEQ: usize = 0;
pub const LAYOUT: usize = 1;
pub const COUNTER: usize = 2;
pub const AT: usize = 3;
pub const NS: usize = 4;
pub const HZ: usize = 5;
pub const EPOCH: usize = 6;
pub const SLEW_TOTAL: usize = 7;
pub const SLEW_START: usize = 8;
pub const MULT: usize = 9;
pub const SHIFT: usize = 10;
/// The words the kernel writes.
pub const WORDS: usize = 11;

/// How many times a reader starts over before it asks CLOCK instead: a
/// write takes the kernel well under a microsecond, so only a reader
/// that keeps meeting writes - or interrupted one on its own CPU, which
/// cannot happen to a program - gets this far.
pub const TRIES: u32 = 64;

/// How a program reads the counter under the line (`COUNTER`'s word).
/// A new way is a new number: a reader reads only the page that names
/// its own (`read`'s `kind`), so an older program asks CLOCK instead.
pub mod counter {
    /// It cannot: CLOCK is to be asked (a CPU whose counter a program
    /// may not read, or one this crate has no reading for yet).
    pub const NONE: u64 = 0;
    /// x86-64's time-stamp counter, by RDTSC: the kernel's own clock
    /// (arch/x86_64's `tsc`), which it leaves readable in user mode.
    pub const X86_TSC: u64 = 1;
}

/// How fast a slew takes its correction in (K156): 500 parts in a
/// million of the time that passes - kernel64's slew.rs, which uses this.
pub const SLEW_RATE_PPM: u64 = 500;

const NANOS: u64 = 1_000_000_000;

/// The kernel's line, as the page holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub counter: u64,
    pub at: u64,
    pub ns: u64,
    pub hz: u64,
    pub epoch: u64,
    pub slew_total: i64,
    pub slew_start: u64,
    /// `factor(hz)`: the kernel works them out once, where the rate is
    /// set, and both it and a program count with them.
    pub mult: u64,
    pub shift: u64,
}

impl Line {
    /// MONOTONIC at counter `count`: clock.rs's `monotonic`. Never behind
    /// the line's start (a counter read a little before it gives `ns`);
    /// 0 before the clock starts (`hz` 0).
    #[inline]
    pub fn monotonic(&self, count: u64) -> u64 {
        if self.hz == 0 {
            return 0;
        }
        self.ns.wrapping_add(scale(count.saturating_sub(self.at), self.mult, self.shift))
    }

    /// The time of day at MONOTONIC `mono`: clock.rs's `day`.
    #[inline]
    pub fn realtime(&self, mono: u64) -> u64 {
        day(self.epoch, self.slew_total, self.slew_start, mono)
    }
}

/// `(MULT, SHIFT)` for a counter at `hz`: nanoseconds a count, as
/// `MULT / 2^SHIFT`, with the largest SHIFT (at most 63) that leaves
/// MULT in 64 bits - the finest - and MULT rounded to the nearest. (0, 0)
/// for a rate of 0 (the clock not started).
pub const fn factor(hz: u64) -> (u64, u64) {
    if hz == 0 {
        return (0, 0);
    }
    // A shift of 0 always fits (10^9 / hz is at most 10^9): the loop
    // ends there at the latest.
    let mut shift = 63;
    loop {
        let mult = (((NANOS as u128) << shift) + (hz as u128) / 2) / hz as u128;
        if mult <= u64::MAX as u128 || shift == 0 {
            return (mult as u64, shift);
        }
        shift -= 1;
    }
}

/// `counts` in nanoseconds by a factor (`factor`): one 64 x 64 multiply
/// and a shift. Never smaller for more counts; cut to 64 bits as the
/// kernel's sum always was.
#[inline]
pub const fn scale(counts: u64, mult: u64, shift: u64) -> u64 {
    ((counts as u128 * mult as u128) >> shift) as u64
}

/// The fewest counts that `scale` makes `ns` or more: what a timer is
/// set to, to be due by `ns` (clock.rs's `counter_at`). u64::MAX if no
/// count does.
pub fn counts_for(ns: u64, mult: u64, shift: u64) -> u64 {
    if mult == 0 {
        return u64::MAX;
    }
    // ceil(ns * 2^shift / mult): then scale(counts) >= ns, and one count
    // fewer is below it.
    let counts = ((u128::from(ns) << shift) + u128::from(mult) - 1) / u128::from(mult);
    if counts > u128::from(u64::MAX) || scale(counts as u64, mult, shift) < ns {
        return u64::MAX;
    }
    counts as u64
}

/// How much of a slew of `total_ns` has been taken in `elapsed_ns` after
/// it began: SLEW_RATE_PPM of the time, never more than the total, with
/// its sign (kernel64's slew.rs, `taken`).
#[inline]
pub fn slew_taken(total_ns: i64, elapsed_ns: u64) -> i64 {
    let most = (u128::from(elapsed_ns) * u128::from(SLEW_RATE_PPM) / 1_000_000).min(u128::from(total_ns.unsigned_abs())) as i64;
    if total_ns < 0 {
        -most
    } else {
        most
    }
}

/// The time of day at MONOTONIC `mono`, from the boot's time of day
/// `epoch` and a slew of `total` begun at `start` (clock.rs's `day`):
/// never below 0 nor past u64::MAX.
#[inline]
pub fn day(epoch: u64, total: i64, start: u64, mono: u64) -> u64 {
    let slewed = slew_taken(total, mono.saturating_sub(start));
    (i128::from(epoch) + i128::from(mono) + i128::from(slewed)).clamp(0, i128::from(u64::MAX)) as u64
}

/// The page's words, as the kernel and a program both see them.
#[repr(C)]
pub struct Page {
    pub words: [AtomicU64; WORDS],
}

impl Page {
    /// A page of zeros: SEQ even, COUNTER NONE.
    pub const fn new() -> Page {
        Page { words: [const { AtomicU64::new(0) }; WORDS] }
    }

    /// Writes `line` (the write rule). The caller keeps other writers
    /// out; readers start over while it writes.
    pub fn write(&self, line: &Line) {
        let seq = self.words[SEQ].load(Ordering::Relaxed);
        // Odd whatever it was: a page found odd (a writer stopped half way,
        // which the kernel never does) still turns even at the end.
        let odd = seq | 1;
        self.words[SEQ].store(odd, Ordering::Relaxed);
        fence(Ordering::Release);
        let values = [VERSION, line.counter, line.at, line.ns, line.hz, line.epoch, line.slew_total as u64, line.slew_start, line.mult, line.shift];
        for (word, value) in self.words[LAYOUT..].iter().zip(values) {
            word.store(value, Ordering::Relaxed);
        }
        self.words[SEQ].store(odd.wrapping_add(1), Ordering::Release);
    }
}

impl Default for Page {
    fn default() -> Page {
        Page::new()
    }
}

/// The read rule: the line, and the counter `count` read within it, as
/// they were while no write was under way. `kind` is the way `count`
/// reads the counter (`counter`): a page that says another - NONE, or a
/// kind added later, which an older program must never take for the
/// one it reads - is not read. None then, and if the page is of another
/// layout, the clock has not started, or TRIES readings all met a
/// write: CLOCK is then to be asked.
// Inlined into its caller (spawn-fast-1's second round): the Line then
// stays in registers, not copied out through memory at every reading.
#[inline(always)]
pub fn read(page: &Page, kind: u64, mut count: impl FnMut() -> u64) -> Option<(Line, u64)> {
    let w = &page.words;
    for _ in 0..TRIES {
        let seq = w[SEQ].load(Ordering::Acquire);
        if seq & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let layout = w[LAYOUT].load(Ordering::Relaxed);
        let line = Line {
            counter: w[COUNTER].load(Ordering::Relaxed),
            at: w[AT].load(Ordering::Relaxed),
            ns: w[NS].load(Ordering::Relaxed),
            hz: w[HZ].load(Ordering::Relaxed),
            epoch: w[EPOCH].load(Ordering::Relaxed),
            slew_total: w[SLEW_TOTAL].load(Ordering::Relaxed) as i64,
            slew_start: w[SLEW_START].load(Ordering::Relaxed),
            mult: w[MULT].load(Ordering::Relaxed),
            shift: w[SHIFT].load(Ordering::Relaxed),
        };
        if layout != VERSION || kind == counter::NONE || line.counter != kind || line.hz == 0 || line.mult == 0 || line.shift > 63 {
            return None;
        }
        let now = count();
        fence(Ordering::Acquire);
        if w[SEQ].load(Ordering::Relaxed) == seq {
            return Some((line, now));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::Cell;

    const FACTOR: (u64, u64) = factor(3_000_000_000);
    const LINE: Line = Line { counter: counter::X86_TSC, at: 1000, ns: 5_000_000, hz: 3_000_000_000, epoch: 1_700_000_000_000_000_000, slew_total: 0, slew_start: 0, mult: FACTOR.0, shift: FACTOR.1 };

    #[test]
    fn the_words_are_where_the_table_says() {
        assert_eq!((SEQ, LAYOUT, COUNTER, AT, NS, HZ, EPOCH, SLEW_TOTAL, SLEW_START, MULT, SHIFT, WORDS), (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11));
        assert_eq!(core::mem::size_of::<Page>(), WORDS * 8);
        assert!(core::mem::size_of::<Page>() <= 4096, "one page, the smallest any CPU has");
        let page = Page::new();
        page.write(&Line { slew_total: -7, ..LINE });
        let words: std::vec::Vec<u64> = page.words.iter().map(|w| w.load(Ordering::Relaxed)).collect();
        // 2: the layout with MULT and SHIFT (version 1 had neither).
        assert_eq!(VERSION, 2);
        assert_eq!(words, [2, VERSION, counter::X86_TSC, 1000, 5_000_000, 3_000_000_000, LINE.epoch, (-7i64) as u64, 0, FACTOR.0, FACTOR.1]);
    }

    #[test]
    fn a_steady_page_reads_back_its_line_and_the_counter() {
        let page = Page::new();
        page.write(&LINE);
        assert_eq!(read(&page, counter::X86_TSC, || 4000), Some((LINE, 4000)));
        // Each write moves SEQ by two and leaves it even.
        page.write(&LINE);
        assert_eq!(page.words[SEQ].load(Ordering::Relaxed), 4);
    }

    #[test]
    fn nothing_to_read_means_ask_the_kernel() {
        // Never written: no layout.
        assert_eq!(read(&Page::new(), counter::X86_TSC, || 1), None);
        // A CPU whose counter a program cannot read.
        let page = Page::new();
        page.write(&Line { counter: counter::NONE, ..LINE });
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        assert_eq!(read(&page, counter::NONE, || 1), None);
        // A counter of another kind than the reader's: one added later,
        // which an older program must not read as its own.
        page.write(&Line { counter: counter::X86_TSC + 1, ..LINE });
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        // The clock not started.
        page.write(&Line { hz: 0, ..LINE });
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        // A shift no 64-bit sum takes (never the kernel's).
        page.write(&Line { shift: 64, ..LINE });
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        // Another layout than this crate knows.
        page.write(&LINE);
        page.words[LAYOUT].store(VERSION + 1, Ordering::Relaxed);
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        // Version 1's page, an older kernel's: no MULT or SHIFT words
        // (both 0), which would stop the clock at its line.
        page.write(&Line { mult: 0, shift: 0, ..LINE });
        page.words[LAYOUT].store(1, Ordering::Relaxed);
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
        // Its words with this layout's number: a mult of 0 still refused.
        page.write(&Line { mult: 0, ..LINE });
        assert_eq!(read(&page, counter::X86_TSC, || 1), None);
    }

    #[test]
    fn a_reading_that_meets_a_write_starts_over() {
        let page = Page::new();
        page.write(&LINE);
        let moved = Line { at: 2000, ns: 9_000_000, ..LINE };
        // The kernel writes while the counter is read: the first reading
        // is thrown away, the second is of the new line.
        let tries = Cell::new(0);
        let got = read(&page, counter::X86_TSC, || {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                page.write(&moved);
            }
            7000
        });
        assert_eq!(got, Some((moved, 7000)));
        assert_eq!(tries.get(), 2);
    }

    #[test]
    fn a_page_that_stays_odd_is_given_up_on() {
        let page = Page::new();
        page.write(&LINE);
        page.words[SEQ].store(5, Ordering::Relaxed);
        let read_counter = Cell::new(false);
        assert_eq!(read(&page, counter::X86_TSC, || { read_counter.set(true); 1 }), None);
        assert!(!read_counter.get(), "nothing read while a write is under way");
        // And one that a write keeps moving under every reading.
        page.words[SEQ].store(6, Ordering::Relaxed);
        let tries = Cell::new(0u32);
        assert_eq!(read(&page, counter::X86_TSC, || { tries.set(tries.get() + 1); page.write(&LINE); 1 }), None);
        assert_eq!(tries.get(), TRIES);
        // A writer found an odd page (never the kernel's) still leaves
        // it even.
        page.words[SEQ].store(9, Ordering::Relaxed);
        page.write(&LINE);
        assert_eq!(page.words[SEQ].load(Ordering::Relaxed), 10);
    }

    #[test]
    fn monotonic_is_the_kernel_s_sum() {
        // 3 GHz: 3000 counts after the line's start are a microsecond.
        assert_eq!(LINE.monotonic(1000 + 3000), 5_000_000 + 1000);
        // A counter a little behind the line (another CPU's) gives its start.
        assert_eq!(LINE.monotonic(999), 5_000_000);
        assert_eq!(Line { hz: 0, ..LINE }.monotonic(1 << 40), 0);
        // In 128 bits: an hour of a 3 GHz counter does not overflow.
        let hour = 3_000_000_000u64 * 3600;
        assert_eq!(LINE.monotonic(1000 + hour), 5_000_000 + 3600 * NANOS);
        // Rounded down, as the kernel's.
        assert_eq!(LINE.monotonic(1000 + 2), 5_000_000);
        assert_eq!(LINE.monotonic(1000 + 3), 5_000_001);
    }

    /// The factor's sum against the exact one, `counts * 10^9 / hz`
    /// rounded down: never more than a nanosecond apart, at the rates of
    /// every counter TheTaaJ runs on and the extremes, over a century.
    #[test]
    fn the_factor_is_the_exact_sum_to_a_nanosecond() {
        let century = |hz: u64| (u128::from(hz) * 100 * 365 * 86_400).min(u128::from(u64::MAX)) as u64;
        for hz in [1, 7, 1_000_000, 10_000_000, 19_200_000, 24_000_000, 62_500_000, 1_000_000_000, 1_193_182, 2_399_999_999, 3_071_999_000, 3_000_000_000, 5_000_000_000, u64::MAX] {
            let (mult, shift) = factor(hz);
            assert!(shift <= 63, "{hz} Hz");
            assert!(mult > 0, "{hz} Hz");
            // The finest: one shift more would not fit in 64 bits.
            assert!(shift == 63 || mult > u64::MAX / 2, "{hz} Hz: shift {shift} is not the finest");
            let top = century(hz);
            for counts in [0, 1, 2, 3, hz / 2, hz.saturating_sub(1), hz, hz.saturating_add(1), top / 3, top / 2, top.saturating_sub(1), top] {
                let exact = (u128::from(counts) * u128::from(NANOS) / u128::from(hz)) as u64;
                let got = scale(counts, mult, shift);
                assert!(got.abs_diff(exact) <= 1, "{hz} Hz, {counts} counts: {got} against {exact}");
            }
            // Never smaller for more counts.
            let mut previous = 0;
            for step in 0..2000u64 {
                let counts = step.saturating_mul(hz / 997 + 1).min(top);
                let got = scale(counts, mult, shift);
                assert!(got >= previous, "{hz} Hz: back at {counts}");
                previous = got;
            }
        }
        assert_eq!(factor(0), (0, 0));
        // 3 GHz: a third of a nanosecond a count.
        assert_eq!(scale(3_000_000_000, FACTOR.0, FACTOR.1), NANOS);
    }

    /// A timer set by `counts_for` is due by its time, and not a count
    /// sooner.
    #[test]
    fn counts_for_is_the_first_count_due() {
        for hz in [1, 24_000_000, 1_193_182, 3_071_999_000, 5_000_000_000] {
            let (mult, shift) = factor(hz);
            for ns in [1, 2, 333, 1_000, 999_999_999, NANOS, 3_600 * NANOS, 86_400 * NANOS * 365] {
                let counts = counts_for(ns, mult, shift);
                assert!(scale(counts, mult, shift) >= ns, "{hz} Hz, {ns} ns");
                assert!(counts == 0 || scale(counts - 1, mult, shift) < ns, "{hz} Hz, {ns} ns: not the first");
            }
        }
        assert_eq!(counts_for(0, 5, 3), 0);
        assert_eq!(counts_for(5, 0, 0), u64::MAX, "no rate: never");
        // Past what 64 bits of counts reach: never.
        let (mult, shift) = factor(1);
        assert_eq!(counts_for(u64::MAX, mult, shift), u64::MAX);
    }

    #[test]
    fn the_time_of_day_takes_a_slew_in_at_its_rate() {
        assert_eq!(LINE.realtime(42), LINE.epoch + 42);
        let slewing = Line { slew_total: 1_000_000, slew_start: 10 * NANOS, ..LINE };
        // Before it began: nothing taken.
        assert_eq!(slewing.realtime(5 * NANOS), LINE.epoch + 5 * NANOS);
        // One second in: 500 us of it.
        assert_eq!(slewing.realtime(11 * NANOS), LINE.epoch + 11 * NANOS + 500_000);
        // Ten seconds in: all of it, and no more.
        assert_eq!(slewing.realtime(20 * NANOS), LINE.epoch + 20 * NANOS + 1_000_000);
        let back = Line { slew_total: -1_000_000, ..slewing };
        assert_eq!(back.realtime(11 * NANOS), LINE.epoch + 11 * NANOS - 500_000);
        // Never below 1970, never past the end.
        assert_eq!(day(0, -5, 0, 0), 0);
        assert_eq!(day(u64::MAX, 0, 0, 5), u64::MAX);
        assert_eq!(slew_taken(i64::MIN, u64::MAX), -9_223_372_036_854_775, "no overflow at the extremes");
        assert_eq!(slew_taken(0, u64::MAX), 0);
        assert_eq!(Page::default().words[SEQ].load(Ordering::Relaxed), 0);
    }
}
