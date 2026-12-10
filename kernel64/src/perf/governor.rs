//! Which speed each CPU runs at (K157's P-states, step 2: the
//! scheduler's half). The table is `perf::TABLE` (power hands it over,
//! the parent module checks it); this module chooses an entry of it
//! from the CPU's load, and says when the choice changed - the caller
//! writes IA32_PERF_CTL, on the CPU itself.
//!
//! - **Load** is the CPU's busy time (`Governor::busy`, added at every
//!   switch and tick by `threads::charge`, the idle thread's time left
//!   out) over the wall time of a window. Time, not ticks: under K72 an
//!   idle CPU has no ticks, so a sample taken at its ticks would read
//!   almost always busy.
//! - **The rule** (`choose`) is Linux's schedutil, in its form for a
//!   load that is not scaled by speed: the target is 1.25 x the speed
//!   the CPU ran at x its busy share, and the slowest entry at least as
//!   fast is taken. Measured at the fastest speed instead, a CPU fully
//!   busy at its slowest would be judged to need only 1.25 x the
//!   slowest, and would climb one step a window.
//! - **At most one choice per window**: 10 ms, or 1000 x the table's
//!   longest transition latency if longer, but never more than 100 ms
//!   (`window_ns`).
//! - **The boost**: when the scheduler chooses an interactive thread
//!   (abi::sched::INTERACTIVE or more important) on a CPU that was
//!   idling, the CPU goes to the fastest entry allowed for one window,
//!   so that a key press is never handled at the speed of an idle
//!   machine while the rule catches up.
//! - **Never waiting**: the table is read with `try_read`; while power
//!   writes a new one, nothing changes until the next look.
//!
//! Only the CPU itself touches its own row, with interrupts off (at its
//! tick, or in `schedule`); the atomics are for the readers (tests,
//! ENERGY_INFO) and to keep it all safe code.

use super::{Entry, NONE};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// How the speed is chosen: the power profile's (abi::energy::PROFILE_*,
/// K246), so `profile` and thermal-1's passive cooling (which holds
/// saver) need no call of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Always the fastest entry allowed.
    Performance,
    /// The rule.
    Balanced,
    /// The rule, never faster than the middle of the allowed entries.
    Saver,
}

impl Policy {
    pub fn from_profile(profile: u64) -> Policy {
        match profile {
            abi::energy::PROFILE_PERFORMANCE => Policy::Performance,
            abi::energy::PROFILE_SAVER => Policy::Saver,
            _ => Policy::Balanced,
        }
    }
}

/// A busy share's scale: FULL is busy all the time.
pub const FULL: u64 = 1024;
pub const WINDOW_MIN_NS: u64 = 10_000_000;
pub const WINDOW_MAX_NS: u64 = 100_000_000;

/// `busy` of `wall` nanoseconds, out of FULL. Nothing over no time.
pub fn share(busy: u64, wall: u64) -> u64 {
    if wall == 0 {
        return 0;
    }
    (u128::from(busy) * u128::from(FULL) / u128::from(wall)).min(u128::from(FULL)) as u64
}

/// The window: 1000 x the longest transition latency (a change costs
/// at most a thousandth of it), at least 10 ms, at most 100 ms.
pub fn window_ns(entries: &[Entry]) -> u64 {
    let longest_us = entries.iter().map(|e| u64::from(e.latency_us)).max().unwrap_or(0);
    // 1000 x the latency in microseconds is the latency in milliseconds.
    longest_us.saturating_mul(1_000_000).clamp(WINDOW_MIN_NS, WINDOW_MAX_NS)
}

/// The fastest entry `policy` lets the CPU run at: `limit` (_PPC), or
/// for saver the middle of `[limit, last]` (rounded towards the slower).
fn fastest(entries: &[Entry], limit: usize, policy: Policy) -> usize {
    let last = entries.len() - 1;
    let limit = limit.min(last);
    match policy {
        Policy::Saver => (limit + last).div_ceil(2),
        Policy::Performance | Policy::Balanced => limit,
    }
}

/// The entry to run at: `busy` (out of FULL) was the share of the last
/// window the CPU worked, at entry `current` (NONE, or one past the
/// table: not known - taken as `limit`, where firmware leaves a CPU).
/// Entries are fastest first; the answer is in `[limit, last]`. NONE
/// for no table.
pub fn choose(busy: u64, current: usize, entries: &[Entry], limit: usize, policy: Policy) -> usize {
    if entries.is_empty() {
        return NONE;
    }
    let top = fastest(entries, limit, policy);
    if policy == Policy::Performance {
        return top;
    }
    let ran_at = entries.get(current).unwrap_or(&entries[limit.min(entries.len() - 1)]).mhz;
    // 1.25 x the speed it ran at x its busy share.
    let target = u64::from(ran_at) * busy.min(FULL) * 5 / (4 * FULL);
    // The slowest at least as fast, else the fastest allowed.
    (top..entries.len()).rev().find(|&n| u64::from(entries[n].mhz) >= target).unwrap_or(top)
}

/// What a CPU's speed is to become.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Entry `index`: write `control` to IA32_PERF_CTL.
    To { index: usize, control: u32 },
    /// Which entry the CPU runs at is not known any more - the table
    /// was taken away, or a new one came - so nothing is written and
    /// the speed stays as it is until the next choice (if any).
    Stop,
}

/// The table as `TABLE::try_read` gives it, and its version.
pub type Reading = ([Entry; abi::perf::ENTRIES_MAX], usize, usize, u64);

/// One CPU's row.
struct Cpu {
    /// Busy nanoseconds since boot: the idle thread's time not counted.
    busy: AtomicU64,
    /// The entry last written (NONE: none yet, or of an older table).
    written: AtomicU64,
    /// The version of the table `written` is an entry of.
    version: AtomicU64,
    /// This window: when it began, `busy` then, and how long it is.
    start: AtomicU64,
    busy_at_start: AtomicU64,
    window: AtomicU64,
    /// No choice by the rule before this (the boost holds).
    boosted_until: AtomicU64,
    /// The scheduler chose an interactive thread here, out of idle:
    /// taken by the next `decide`.
    boost: AtomicBool,
}

pub struct Governor<const CPUS: usize> {
    cpus: [Cpu; CPUS],
}

impl<const CPUS: usize> Governor<CPUS> {
    pub const fn new() -> Self {
        Governor {
            cpus: [const {
                Cpu {
                    busy: AtomicU64::new(0),
                    written: AtomicU64::new(NONE as u64),
                    version: AtomicU64::new(u64::MAX),
                    start: AtomicU64::new(0),
                    busy_at_start: AtomicU64::new(0),
                    window: AtomicU64::new(WINDOW_MIN_NS),
                    boosted_until: AtomicU64::new(0),
                    boost: AtomicBool::new(false),
                }
            }; CPUS],
        }
    }

    /// `cpu` worked `ns` more (threads::charge, not for the idle thread).
    pub fn busy(&self, cpu: usize, ns: u64) {
        if let Some(c) = self.cpus.get(cpu) {
            c.busy.fetch_add(ns, Relaxed);
        }
    }

    /// `cpu`'s busy nanoseconds since boot.
    pub fn busy_ns(&self, cpu: usize) -> u64 {
        self.cpus.get(cpu).map_or(0, |c| c.busy.load(Relaxed))
    }

    /// The scheduler chose an interactive thread on `cpu`, which was
    /// idling: its next `decide` goes to the fastest allowed.
    pub fn boost(&self, cpu: usize) {
        if let Some(c) = self.cpus.get(cpu) {
            c.boost.store(true, Relaxed);
        }
    }

    /// The entry `cpu` was last set to (NONE: not set by the kernel).
    pub fn written(&self, cpu: usize) -> usize {
        self.cpus.get(cpu).map_or(NONE, |c| c.written.load(Relaxed) as usize)
    }

    /// Whether `decide` could change anything at `now`: a boost asked
    /// for, or the window over. Cheap - a few loads - so that a tick or
    /// a switch out of idle reads the table only when it is needed.
    pub fn due(&self, cpu: usize, now: u64) -> bool {
        let Some(c) = self.cpus.get(cpu) else { return false };
        c.boost.load(Relaxed)
            || (now >= c.boosted_until.load(Relaxed) && now.saturating_sub(c.start.load(Relaxed)) >= c.window.load(Relaxed))
    }

    /// `cpu`'s choice at `now` (ns), the table being `table` (None: it
    /// is being written - no change) and the profile `policy`. Some
    /// when the speed is to change; the caller writes it, on `cpu`.
    pub fn decide(&self, cpu: usize, now: u64, table: Option<Reading>, policy: Policy) -> Option<Change> {
        let c = self.cpus.get(cpu)?;
        let (entries, count, limit, version) = table?;
        let busy = c.busy.load(Relaxed);
        let boost = c.boost.swap(false, Relaxed);
        let entries = &entries[..count.min(entries.len())];
        if version != c.version.load(Relaxed) {
            // A new table (or the first): its entries are other speeds,
            // so the old index means nothing. A fresh window begins.
            c.version.store(version, Relaxed);
            c.window.store(window_ns(entries), Relaxed);
            c.start.store(now, Relaxed);
            c.busy_at_start.store(busy, Relaxed);
            c.boosted_until.store(0, Relaxed);
            let was = c.written.swap(NONE as u64, Relaxed) as usize;
            if entries.is_empty() || !boost {
                // Nothing to go by yet. A CPU now past a lower limit
                // drops to it at the end of this window - as Linux,
                // within one. Which entry it runs at is not known until
                // then (Stop: its residency counts none).
                return (was != NONE).then_some(Change::Stop);
            }
        }
        if entries.is_empty() {
            return None;
        }
        let window = c.window.load(Relaxed);
        let written = c.written.load(Relaxed) as usize;
        let index = if boost {
            c.boosted_until.store(now + window, Relaxed);
            fastest(entries, limit, policy)
        } else {
            let start = c.start.load(Relaxed);
            if now < c.boosted_until.load(Relaxed) || now.saturating_sub(start) < window {
                return None;
            }
            choose(share(busy - c.busy_at_start.load(Relaxed), now - start), written, entries, limit, policy)
        };
        c.start.store(now, Relaxed);
        c.busy_at_start.store(busy, Relaxed);
        if index == written {
            return None;
        }
        c.written.store(index as u64, Relaxed);
        Some(Change::To { index, control: entries[index].control })
    }
}

impl<const CPUS: usize> Default for Governor<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Every CPU's.
pub static GOVERNOR: Governor<{ crate::smp::MAX_CPUS }> = Governor::new();

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn e(mhz: u32, ratio: u32, latency_us: u32) -> Entry {
        Entry { mhz, control: ratio << 8, latency_us, power_mw: 0 }
    }

    /// Turbo, then 2600 down to 800, as a Skylake laptop's _PSS.
    fn table() -> [Entry; 5] {
        [e(2601, 34, 10), e(2600, 26, 10), e(2000, 20, 10), e(1400, 14, 10), e(800, 8, 10)]
    }

    fn reading(entries: &[Entry], limit: usize, version: u64) -> Option<Reading> {
        let mut all = [Entry::default(); abi::perf::ENTRIES_MAX];
        all[..entries.len()].copy_from_slice(entries);
        Some((all, entries.len(), limit, version))
    }

    #[test]
    fn the_target_is_a_quarter_over_what_was_used_at_the_speed_it_ran() {
        let t = table();
        // Idle: the slowest.
        assert_eq!(choose(0, 1, &t, 0, Policy::Balanced), 4);
        // Fully busy at 800 MHz: 1000 wanted - 1400, one step up only
        // because 1.25 x 800 is all that is known to be needed.
        assert_eq!(choose(FULL, 4, &t, 0, Policy::Balanced), 3);
        // Half busy at 2600: 1625 wanted, so 2000.
        assert_eq!(choose(FULL / 2, 1, &t, 0, Policy::Balanced), 2);
        // Fully busy at 2600: 3250 wanted, more than any: the fastest.
        assert_eq!(choose(FULL, 1, &t, 0, Policy::Balanced), 0);
        // Busy 80% (819/1024) at turbo: 2600 wanted - turbo is left;
        // 81%: 2632, more than any - turbo stays.
        assert_eq!(choose(FULL * 80 / 100, 0, &t, 0, Policy::Balanced), 1);
        assert_eq!(choose(FULL * 81 / 100, 0, &t, 0, Policy::Balanced), 0);
        // Not known (NONE, or past the table): taken as the limit.
        assert_eq!(choose(FULL / 2, NONE, &t, 1, Policy::Balanced), 2);
        assert_eq!(choose(FULL / 2, 99, &t, 1, Policy::Balanced), 2);
        // More than FULL counts as FULL.
        assert_eq!(choose(FULL * 3, 1, &t, 0, Policy::Balanced), 0);
    }

    #[test]
    fn the_limit_and_the_policies_bound_the_choice() {
        let t = table();
        // _PPC 2: never faster than 2000.
        assert_eq!(choose(FULL, 2, &t, 2, Policy::Balanced), 2);
        assert_eq!(choose(0, 2, &t, 2, Policy::Balanced), 4);
        // A limit past the end is the last.
        assert_eq!(choose(FULL, 4, &t, 9, Policy::Balanced), 4);
        // Performance: always the fastest allowed.
        assert_eq!(choose(0, 4, &t, 0, Policy::Performance), 0);
        assert_eq!(choose(0, 4, &t, 1, Policy::Performance), 1);
        // Saver: never past the middle of [limit, last].
        assert_eq!(choose(FULL, 1, &t, 0, Policy::Saver), 2);
        assert_eq!(choose(FULL, 1, &t, 1, Policy::Saver), 3);
        assert_eq!(choose(0, 1, &t, 0, Policy::Saver), 4);
        // Two entries: saver keeps the slower; one: that one.
        assert_eq!(choose(FULL, 0, &t[3..], 0, Policy::Saver), 1);
        assert_eq!(choose(FULL, 0, &t[4..], 0, Policy::Saver), 0);
        // No table: nothing to choose.
        assert_eq!(choose(FULL, 0, &[], 0, Policy::Balanced), NONE);
        assert_eq!(Policy::from_profile(abi::energy::PROFILE_SAVER), Policy::Saver);
        assert_eq!(Policy::from_profile(abi::energy::PROFILE_PERFORMANCE), Policy::Performance);
        assert_eq!(Policy::from_profile(abi::energy::PROFILE_BALANCED), Policy::Balanced);
        assert_eq!(Policy::from_profile(abi::energy::PROFILE_AUTO), Policy::Balanced);
    }

    #[test]
    fn the_window_is_ten_to_a_hundred_milliseconds() {
        assert_eq!(window_ns(&table()), 10 * MS, "10 us latency: 10 ms, not 10");
        assert_eq!(window_ns(&[e(2000, 20, 40)]), 40 * MS);
        assert_eq!(window_ns(&[e(2000, 20, abi::perf::LATENCY_MAX_US)]), 100 * MS, "10 ms latency: capped");
        assert_eq!(window_ns(&[]), 10 * MS);
        assert_eq!(share(5, 10), FULL / 2);
        assert_eq!(share(20, 10), FULL);
        assert_eq!(share(5, 0), 0);
        assert_eq!(share(u64::MAX, u64::MAX), FULL);
    }

    #[test]
    fn one_change_per_window_and_only_when_it_changes() {
        let g: Governor<2> = Governor::new();
        let t = table();
        let at = |ms: u64| 1000 * MS + ms * MS;
        // The first look takes the table and begins a window.
        assert_eq!(g.decide(0, at(0), reading(&t, 0, 1), Policy::Balanced), None);
        assert!(!g.due(0, at(5)));
        // Idle for 10 ms: the slowest.
        assert!(g.due(0, at(10)));
        assert_eq!(g.decide(0, at(10), reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        // Idle again: already there, no write.
        assert_eq!(g.decide(0, at(20), reading(&t, 0, 1), Policy::Balanced), None);
        // Busy all of the next 10 ms at 800: 1400 (one step: 1.25 x 800).
        g.busy(0, 10 * MS);
        assert_eq!(g.decide(0, at(25), reading(&t, 0, 1), Policy::Balanced), None, "within the window");
        assert_eq!(g.decide(0, at(30), reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 3, control: 14 << 8 }));
        // Then 2000, 2600, turbo.
        for (ms, index) in [(40, 2), (50, 1), (60, 0)] {
            g.busy(0, 10 * MS);
            assert_eq!(g.decide(0, at(ms), reading(&t, 0, 1), Policy::Balanced).map(|c| match c {
                Change::To { index, .. } => index,
                Change::Stop => NONE,
            }), Some(index));
        }
        // CPU 1 is its own: nothing seen yet.
        assert_eq!(g.written(1), NONE);
        assert_eq!(g.busy_ns(0), 40 * MS);
        assert_eq!(g.busy_ns(1), 0);
    }

    #[test]
    fn a_table_being_written_changes_nothing() {
        let g: Governor<1> = Governor::new();
        let t = table();
        assert_eq!(g.decide(0, 0, reading(&t, 0, 1), Policy::Balanced), None);
        assert_eq!(g.decide(0, 20 * MS, None, Policy::Balanced), None);
        // The window was not used up by the failed read: the next look
        // still chooses.
        assert_eq!(g.decide(0, 21 * MS, reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
    }

    #[test]
    fn the_boost_goes_to_the_fastest_allowed_for_one_window() {
        let g: Governor<1> = Governor::new();
        let t = table();
        g.decide(0, 0, reading(&t, 1, 1), Policy::Balanced);
        assert_eq!(g.decide(0, 10 * MS, reading(&t, 1, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        // An interactive thread chosen out of idle, 2 ms into a window:
        // at once, and to the limit (_PPC 1), not to turbo.
        g.boost(0);
        assert!(g.due(0, 12 * MS));
        assert_eq!(g.decide(0, 12 * MS, reading(&t, 1, 1), Policy::Balanced), Some(Change::To { index: 1, control: 26 << 8 }));
        // Held for the window, however idle.
        assert!(!g.due(0, 21 * MS));
        assert_eq!(g.decide(0, 21 * MS, reading(&t, 1, 1), Policy::Balanced), None);
        // Then the rule again: 1 ms of 10 busy at 2600 - 325 MHz wanted.
        g.busy(0, MS);
        assert_eq!(g.decide(0, 22 * MS, reading(&t, 1, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        // Saver's boost is to saver's fastest.
        g.boost(0);
        assert_eq!(g.decide(0, 23 * MS, reading(&t, 1, 1), Policy::Saver), Some(Change::To { index: 3, control: 14 << 8 }));
    }

    #[test]
    fn a_new_table_starts_again_and_none_stops() {
        let g: Governor<1> = Governor::new();
        let t = table();
        g.decide(0, 0, reading(&t, 0, 1), Policy::Balanced);
        g.busy(0, 10 * MS);
        assert_eq!(g.decide(0, 10 * MS, reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 0, control: 34 << 8 }));
        // Notify 0x80: _PPC now 2. A fresh window, the entry not known;
        // then never past 2000.
        assert_eq!(g.decide(0, 11 * MS, reading(&t, 2, 2), Policy::Balanced), Some(Change::Stop));
        assert_eq!(g.written(0), NONE);
        g.busy(0, 10 * MS);
        assert_eq!(g.decide(0, 21 * MS, reading(&t, 2, 2), Policy::Balanced), Some(Change::To { index: 2, control: 20 << 8 }));
        // A boost with a new table acts at once.
        g.boost(0);
        assert_eq!(g.decide(0, 22 * MS, reading(&t, 0, 3), Policy::Balanced), Some(Change::To { index: 0, control: 34 << 8 }));
        // The table taken away: stop, once.
        assert_eq!(g.decide(0, 40 * MS, reading(&[], 0, 4), Policy::Balanced), Some(Change::Stop));
        assert_eq!(g.decide(0, 80 * MS, reading(&[], 0, 4), Policy::Balanced), None);
        assert_eq!(g.decide(0, 90 * MS, reading(&[], 0, 5), Policy::Balanced), None, "nothing was set: nothing to stop");
    }
}
