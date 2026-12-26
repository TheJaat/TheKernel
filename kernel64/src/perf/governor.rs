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
//!   machine while the rule catches up. Not for a thread that comes
//!   back out of idle within BOOST_GUARD_NS of its last time
//!   (`Recent`): a periodic waker - the mixer and the audio driver, every
//!   few milliseconds - would otherwise hold the CPU at full speed while
//!   sound plays, defeating saver on battery. Such a thread keeps its
//!   priority; only its first wake-up in a quiet spell boosts.
//! - **Shared speed** (m7-power-1, K157's `_PSD`): where the firmware
//!   says the CPUs' speeds are coordinated by software (SW_ALL, SW_ANY
//!   domains), power hands the table over for abi::perf::SHARED and
//!   `set_shared` is on: each CPU still works out its own choice
//!   (`wanted`), but runs at the fastest any CPU of the same table
//!   wants - one request for the whole machine, which keeps every
//!   domain together whatever its CPUs (Linux's policy per domain is
//!   the same rule, narrower; the processor-to-CPU match that would
//!   narrow it is a later step). A CPU moves to a faster neighbour's
//!   choice at its own next window, as within one window.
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

/// A thread chosen out of idle again within this of its last time does
/// not boost: it wakes periodically, and its work is light. 100 ms, the
/// longest window: a person's key presses in a quiet spell are further
/// apart, a sound period (5-50 ms) is closer.
pub const BOOST_GUARD_NS: u64 = WINDOW_MAX_NS;

/// When each thread was last chosen out of idle, by a few slots of
/// (thread, time) - a thread's number picks its slot. Two threads that
/// share one overwrite each other: the worst is a boost too many, never
/// a missed rule.
pub struct Recent<const SLOTS: usize> {
    thread: [AtomicU64; SLOTS],
    at: [AtomicU64; SLOTS],
}

impl<const SLOTS: usize> Recent<SLOTS> {
    pub const fn new() -> Self {
        Recent { thread: [const { AtomicU64::new(u64::MAX) }; SLOTS], at: [const { AtomicU64::new(0) }; SLOTS] }
    }

    /// `thread` was chosen out of idle at `now`: whether it may boost -
    /// not if it was last chosen so within BOOST_GUARD_NS. Each time
    /// counts, so a thread that keeps waking within the guard never
    /// boosts again until it is quiet for a whole guard.
    pub fn may_boost(&self, thread: u64, now: u64) -> bool {
        let slot = (thread % SLOTS as u64) as usize;
        let before = self.at[slot].swap(now, Relaxed);
        let same = self.thread[slot].swap(thread, Relaxed) == thread;
        !(same && now.saturating_sub(before) < BOOST_GUARD_NS)
    }
}

impl<const SLOTS: usize> Default for Recent<SLOTS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Every thread's, for the boost.
pub static RECENT: Recent<64> = Recent::new();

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

/// The limit under the speed cap (energy-cap-1): the fastest entry at
/// or under `percent` of the table's fastest speed, never faster than
/// `limit` (_PPC). As Linux's ACPI passive cooling caps cpufreq's
/// maximum at a share of the table's fastest (turbo's entry, where the
/// table has one); none that slow - the slowest. 100 (or more): the
/// limit as it is. The answer is in `[limit, last]`, so `choose` and
/// the boost stay under it.
pub fn capped(entries: &[Entry], limit: usize, percent: u32) -> usize {
    let Some(first) = entries.first() else { return limit };
    let last = entries.len() - 1;
    let limit = limit.min(last);
    if percent >= 100 {
        return limit;
    }
    let most = u64::from(first.mhz) * u64::from(percent);
    (limit..entries.len()).find(|&n| u64::from(entries[n].mhz) * 100 <= most).unwrap_or(last)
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

/// One CPU's row, on lines of its own (k252-wake-2): 72 bytes, each
/// CPU's shared lines with its neighbours', and `busy`, added to at
/// every switch, made the next CPU's switch miss.
#[repr(align(64))]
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
    /// The scheduler chose an interactive thread here, out of idle: its
    /// number + 1 (0: none), until `take_asked` judges it (the scheduler
    /// has no clock).
    asked: AtomicU64,
    /// The boost, judged: taken by the next `decide`.
    boost: AtomicBool,
    /// Its own last choice (NONE: none of this table yet) - what the
    /// shared speed is the fastest of.
    wanted: AtomicU64,
}

pub struct Governor<const CPUS: usize> {
    cpus: [Cpu; CPUS],
    /// One speed for every CPU (abi::perf::SHARED).
    shared: AtomicBool,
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
                    asked: AtomicU64::new(0),
                    boost: AtomicBool::new(false),
                    wanted: AtomicU64::new(NONE as u64),
                }
            }; CPUS],
            shared: AtomicBool::new(false),
        }
    }

    /// Every CPU at the fastest any wants (abi::perf::SHARED: a
    /// software-coordinated `_PSD`), or each at its own (false). Set
    /// before the table it goes with is published.
    pub fn set_shared(&self, shared: bool) {
        self.shared.store(shared, Relaxed);
    }

    pub fn shared(&self) -> bool {
        self.shared.load(Relaxed)
    }

    /// The fastest entry (the lowest index) any CPU of table `version`
    /// wants, `own` counted. Entries are fastest first.
    fn fastest_wanted(&self, version: u64, own: usize) -> usize {
        self.cpus
            .iter()
            .filter(|c| c.version.load(Relaxed) == version)
            .map(|c| c.wanted.load(Relaxed) as usize)
            .fold(own, usize::min)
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

    /// The scheduler chose interactive thread `thread` on `cpu`, which
    /// was idling, at `now`: its next `decide` goes to the fastest
    /// allowed - unless the thread wakes periodically (`recent`).
    pub fn boost<const SLOTS: usize>(&self, cpu: usize, thread: u64, now: u64, recent: &Recent<SLOTS>) {
        if let Some(c) = self.cpus.get(cpu) {
            if recent.may_boost(thread, now) {
                c.boost.store(true, Relaxed);
            }
        }
    }

    /// The scheduler chose interactive thread `thread` on `cpu`, which
    /// was idling: judged (`boost`) by the next `take_asked`.
    pub fn ask_boost(&self, cpu: usize, thread: u64) {
        if let Some(c) = self.cpus.get(cpu) {
            c.asked.store(thread.wrapping_add(1), Relaxed);
        }
    }

    /// Judges a boost `ask_boost` left, at `now`.
    pub fn take_asked<const SLOTS: usize>(&self, cpu: usize, now: u64, recent: &Recent<SLOTS>) {
        if let Some(c) = self.cpus.get(cpu) {
            let asked = c.asked.swap(0, Relaxed);
            if asked != 0 {
                self.boost(cpu, asked - 1, now, recent);
            }
        }
    }

    /// The entry `cpu` was last set to (NONE: not set by the kernel).
    pub fn written(&self, cpu: usize) -> usize {
        self.cpus.get(cpu).map_or(NONE, |c| c.written.load(Relaxed) as usize)
    }

    /// `cpu`'s speed register was reset behind the governor's back - an
    /// S3 wake resets every CPU's IA32_PERF_CTL (s3-perf-1, K18) - so the
    /// entry last written is no longer what it runs at. Taken as not
    /// written: `decide` writes only a change, and without this the CPU
    /// would stay at whatever speed the wake left it until the load
    /// happened to move the choice - on a quiet machine, never. The
    /// window and the table are kept; its next end writes the choice,
    /// whatever it is. True if an entry had been written (the caller's
    /// residency then counts none until then).
    pub fn forget(&self, cpu: usize) -> bool {
        self.cpus.get(cpu).is_some_and(|c| c.written.swap(NONE as u64, Relaxed) != NONE as u64)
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
            c.wanted.store(NONE as u64, Relaxed);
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
        // Shared (abi::perf::SHARED): this CPU's own choice kept, and
        // the fastest of every CPU's run.
        let index = if self.shared.load(Relaxed) {
            c.wanted.store(index as u64, Relaxed);
            self.fastest_wanted(version, index)
        } else {
            index
        };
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

    /// k252-wake-2: each CPU's row starts a cache line, and no two share
    /// one - every switch adds to its CPU's `busy`.
    #[test]
    fn each_cpus_row_is_on_lines_of_its_own() {
        assert_eq!(core::mem::align_of::<Cpu>(), 64);
        assert_eq!(core::mem::size_of::<Cpu>() % 64, 0);
    }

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
    fn the_cap_lowers_the_limit_to_a_share_of_the_fastest() {
        let t = table();
        // No cap: the limit as it is (past the end: the last).
        assert_eq!(capped(&t, 0, 100), 0);
        assert_eq!(capped(&t, 2, 100), 2);
        assert_eq!(capped(&t, 9, 100), 4);
        assert_eq!(capped(&t, 1, 250), 1);
        // 99% of 2601 is 2574.99: turbo and 2600 are over it - 2000.
        assert_eq!(capped(&t, 0, 99), 2);
        // 77% is 2002.77: 2000 is under it.
        assert_eq!(capped(&t, 0, 77), 2);
        // 76% is 1976.76: 1400.
        assert_eq!(capped(&t, 0, 76), 3);
        // 800 is 30.76% of 2601: under a 31% cap, so allowed.
        assert_eq!(capped(&t, 0, 31), 4);
        // Under the slowest: the slowest (the cap cannot stop the CPU).
        assert_eq!(capped(&t, 0, 1), 4);
        // The cap never raises a lower _PPC limit.
        assert_eq!(capped(&t, 3, 99), 3);
        // No table: the limit as given.
        assert_eq!(capped(&[], 2, 50), 2);
        // The governor stays under it: fully busy at 800 with a 76% cap
        // climbs to 1400 and no further; performance takes the cap.
        let limit = capped(&t, 0, 76);
        assert_eq!(choose(FULL, 3, &t, limit, Policy::Balanced), 3);
        assert_eq!(choose(0, 4, &t, limit, Policy::Performance), 3);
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

    /// m7-power-1 (K157's `_PSD`): shared, every CPU runs at the fastest
    /// any CPU of the table wants; each moves at its own window; a new
    /// table forgets the old choices; not shared, each its own.
    #[test]
    fn a_shared_speed_is_the_fastest_any_cpu_wants() {
        let g: Governor<3> = Governor::new();
        g.set_shared(true);
        assert!(g.shared());
        let t = table();
        let at = |ms: u64| 1000 * MS + ms * MS;
        let index = |c: Option<Change>| c.map(|c| match c {
            Change::To { index, .. } => index,
            Change::Stop => NONE,
        });
        for cpu in 0..2 {
            assert_eq!(g.decide(cpu, at(0), reading(&t, 0, 1), Policy::Balanced), None);
        }
        // Both idle: the slowest.
        assert_eq!(index(g.decide(0, at(10), reading(&t, 0, 1), Policy::Balanced)), Some(4));
        assert_eq!(index(g.decide(1, at(10), reading(&t, 0, 1), Policy::Balanced)), Some(4));
        // CPU 1 fully busy at 800: it wants 1400 (3); CPU 0, idle, wants
        // the slowest, but runs at 1400 too - at its own next window.
        g.busy(1, 10 * MS);
        assert_eq!(index(g.decide(1, at(20), reading(&t, 0, 1), Policy::Balanced)), Some(3));
        assert_eq!(index(g.decide(0, at(20), reading(&t, 0, 1), Policy::Balanced)), Some(3), "the fastest wanted, not its own");
        // CPU 2 never took this table: not counted (a CPU that is off).
        assert_eq!(g.written(2), NONE);
        // CPU 1 idle again: both back to the slowest, each at its window.
        assert_eq!(index(g.decide(1, at(30), reading(&t, 0, 1), Policy::Balanced)), Some(4));
        assert_eq!(index(g.decide(0, at(30), reading(&t, 0, 1), Policy::Balanced)), Some(4));
        // A new table: the old choices forgotten - CPU 1's 3 of table 1
        // does not count for table 2.
        g.busy(1, 10 * MS);
        assert_eq!(index(g.decide(1, at(40), reading(&t, 0, 1), Policy::Balanced)), Some(3));
        assert_eq!(g.decide(0, at(41), reading(&t, 0, 2), Policy::Balanced), Some(Change::Stop));
        // CPU 1 takes table 2 too: its version is 2 now, its old choice
        // forgotten with it.
        assert_eq!(g.decide(1, at(42), reading(&t, 0, 2), Policy::Balanced), Some(Change::Stop));
        assert_eq!(index(g.decide(0, at(51), reading(&t, 0, 2), Policy::Balanced)), Some(4), "CPU 1's choice was of the old table");
        // Not shared: each its own again.
        g.set_shared(false);
        // Half busy at an unknown speed (taken as the limit, 2601; CPU 1
        // stopped at 42): 1625 wanted - 2000 (2).
        g.busy(1, 5 * MS);
        assert_eq!(index(g.decide(1, at(52), reading(&t, 0, 2), Policy::Balanced)), Some(2));
        assert_eq!(g.decide(0, at(62), reading(&t, 0, 2), Policy::Balanced), None, "idle: stays at the slowest");
    }

    #[test]
    fn a_speed_reset_behind_its_back_is_written_again() {
        // s3-perf-1: an S3 wake resets IA32_PERF_CTL; the governor must
        // not take its last write as still in force.
        let g: Governor<2> = Governor::new();
        let t = table();
        let at = |ms: u64| 1000 * MS + ms * MS;
        assert_eq!(g.decide(0, at(0), reading(&t, 0, 1), Policy::Balanced), None);
        assert_eq!(g.decide(0, at(10), reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        // Idle again: the slowest, already written - nothing.
        assert_eq!(g.decide(0, at(20), reading(&t, 0, 1), Policy::Balanced), None);
        // The wake: the register reset. The same choice is written again.
        assert!(g.forget(0), "an entry had been written");
        assert_eq!(g.written(0), NONE);
        assert_eq!(g.decide(0, at(25), reading(&t, 0, 1), Policy::Balanced), None, "within the window: as before");
        assert_eq!(g.decide(0, at(30), reading(&t, 0, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        assert_eq!(g.decide(0, at(40), reading(&t, 0, 1), Policy::Balanced), None, "then only changes, as before");
        // A CPU the governor never set: nothing to forget; a CPU past the
        // end: nothing.
        assert!(!g.forget(1));
        assert!(!g.forget(7));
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
        g.boost(0, 7, 0, &Recent::<4>::new());
        assert!(g.due(0, 12 * MS));
        assert_eq!(g.decide(0, 12 * MS, reading(&t, 1, 1), Policy::Balanced), Some(Change::To { index: 1, control: 26 << 8 }));
        // Held for the window, however idle.
        assert!(!g.due(0, 21 * MS));
        assert_eq!(g.decide(0, 21 * MS, reading(&t, 1, 1), Policy::Balanced), None);
        // Then the rule again: 1 ms of 10 busy at 2600 - 325 MHz wanted.
        g.busy(0, MS);
        assert_eq!(g.decide(0, 22 * MS, reading(&t, 1, 1), Policy::Balanced), Some(Change::To { index: 4, control: 8 << 8 }));
        // Saver's boost is to saver's fastest.
        g.boost(0, 7, 0, &Recent::<4>::new());
        assert_eq!(g.decide(0, 23 * MS, reading(&t, 1, 1), Policy::Saver), Some(Change::To { index: 3, control: 14 << 8 }));
    }

    #[test]
    fn a_periodic_waker_never_holds_the_boost() {
        let g: Governor<1> = Governor::new();
        let recent: Recent<64> = Recent::new();
        let t = table();
        let mut writes = 0;
        let mut boosts = 0;
        let mut fast_ms = 0;
        // The mixer, at INTERACTIVE, woken every 10 ms for a second on an
        // otherwise idle CPU, 0.5 ms of work each time.
        for period in 0..100u64 {
            let now = 1000 * MS + period * 10 * MS;
            g.boost(0, 42, now, &recent);
            if g.due(0, now) {
                boosts += u64::from(period > 0 && g.cpus[0].boost.load(Relaxed));
                if g.decide(0, now, reading(&t, 0, 1), Policy::Saver).is_some() {
                    writes += 1;
                }
            }
            g.busy(0, MS / 2);
            fast_ms += u64::from(g.written(0) < 4) * 10;
        }
        assert_eq!(boosts, 0, "only the first wake-up boosts");
        assert!(writes <= 3, "a boost, then down to the slowest: {writes} writes");
        assert!(fast_ms <= 20, "{fast_ms} ms of the second away from the slowest");
        // A sound period of 50 ms is inside the guard too.
        assert!(recent.may_boost(43, 0));
        assert!(!recent.may_boost(43, 50 * MS));
        assert!(!recent.may_boost(43, 100 * MS), "each wake-up restarts the guard");
        // A key press after a quiet spell boosts; the same thread again at
        // once does not; another thread is its own.
        assert!(recent.may_boost(43, 250 * MS));
        assert!(!recent.may_boost(43, 260 * MS));
        assert!(recent.may_boost(44, 260 * MS));
        // Two threads in one slot: a boost too many, never one too few.
        assert!(recent.may_boost(42 + 64, 261 * MS));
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
        g.boost(0, 7, 0, &Recent::<4>::new());
        assert_eq!(g.decide(0, 22 * MS, reading(&t, 0, 3), Policy::Balanced), Some(Change::To { index: 0, control: 34 << 8 }));
        // The table taken away: stop, once.
        assert_eq!(g.decide(0, 40 * MS, reading(&[], 0, 4), Policy::Balanced), Some(Change::Stop));
        assert_eq!(g.decide(0, 80 * MS, reading(&[], 0, 4), Policy::Balanced), None);
        assert_eq!(g.decide(0, 90 * MS, reading(&[], 0, 5), Policy::Balanced), None, "nothing was set: nothing to stop");
    }
}
