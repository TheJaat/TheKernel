//! The CPUs' speeds (K157, pss-2): the table of P-states that the power
//! service hands the kernel (`call::PERF_STATES`), checked against what
//! the CPU says it can do and kept where the scheduler reads it without
//! a lock. As with the idle states (`idle`), ACPI stays in the power
//! service: the kernel sees no `_PSS`, only this small table, and never
//! writes a value that is not in it.
//!
//! Which speed a CPU runs at, chosen from its load, and the write to
//! IA32_PERF_CTL are the scheduler's (Track A's half of the design, in
//! pss-1's journal): this module takes the table, refuses what the CPU
//! cannot do, publishes it, and keeps the time each CPU spent at each
//! speed.

use abi::perf::{ENTRIES_MAX, ENTRY_BYTES, LATENCY_MAX_US};
use core::sync::atomic::{fence, AtomicU64, Ordering};

/// The choice of each CPU's speed from its load (Track A's half).
pub mod governor;
pub use governor::{capped, choose, Change, Policy, GOVERNOR};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub mhz: u32,
    /// IA32_PERF_CTL's value: the ratio in bits 15:8.
    pub control: u32,
    pub latency_us: u32,
    pub power_mw: u32,
}

impl Entry {
    pub fn ratio(&self) -> u32 {
        (self.control >> 8) & 0xFF
    }
}

/// What the CPU says it can do: CPUID and, where those allow it to be
/// read, MSR_PLATFORM_INFO (0xCE).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub intel: bool,
    /// Leaf 1, ECX bit 7: Enhanced SpeedStep (IA32_PERF_CTL).
    pub eist: bool,
    /// Leaf 1, ECX bit 31: writes to the MSR would be the hypervisor's
    /// to ignore or trap.
    pub hypervisor: bool,
    /// The CPU chooses its own speed (HWP, on through power-2's
    /// preference): IA32_PERF_CTL is not obeyed.
    pub hwp: bool,
    /// MSR_PLATFORM_INFO bits 47:40: the slowest ratio.
    pub ratio_min: u32,
    /// ... bits 15:8: the fastest without turbo.
    pub ratio_max: u32,
}

pub const IA32_PERF_CTL: u32 = 0x199;
pub const MSR_PLATFORM_INFO: u32 = 0xCE;
pub const IA32_HWP_CAPABILITIES: u32 = 0x771;

/// MSR_PLATFORM_INFO's two ratios: (slowest, fastest without turbo).
pub fn platform_ratios(platform_info: u64) -> (u32, u32) {
    (((platform_info >> 40) & 0xFF) as u32, ((platform_info >> 8) & 0xFF) as u32)
}

/// Why a table was refused: the entry (from 0), and what was wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a whole number of entries, or more than ENTRIES_MAX.
    Size,
    /// Not Intel, no EIST, or under a hypervisor: nothing to write to.
    NotThisCpu,
    /// `limit` is not an entry.
    Limit,
    /// A frequency not below the one before.
    Order(usize),
    /// A transition slower than LATENCY_MAX_US.
    Latency(usize),
    /// A control value past 16 bits: more than a ratio.
    Control(usize),
    /// A ratio outside MSR_PLATFORM_INFO's range (or 0).
    Ratio(usize),
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Refusal::Size => write!(f, "not a whole number of entries, or more than {ENTRIES_MAX}"),
            Refusal::NotThisCpu => write!(f, "this CPU's speed is not set through IA32_PERF_CTL here (not Intel's EIST, or a virtual machine)"),
            Refusal::Limit => write!(f, "the limit is not an entry"),
            Refusal::Order(n) => write!(f, "entry {n}: not slower than the one before"),
            Refusal::Latency(n) => write!(f, "entry {n}: a transition over {LATENCY_MAX_US} us"),
            Refusal::Control(n) => write!(f, "entry {n}: a control value past 16 bits"),
            Refusal::Ratio(n) => write!(f, "entry {n}: a ratio outside what the CPU says it runs at"),
        }
    }
}

/// The table's bytes as entries: (entries, how many).
pub fn parse(bytes: &[u8]) -> Result<([Entry; ENTRIES_MAX], usize), Refusal> {
    if bytes.len() % ENTRY_BYTES != 0 || bytes.len() / ENTRY_BYTES > ENTRIES_MAX {
        return Err(Refusal::Size);
    }
    let word = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let mut entries = [Entry::default(); ENTRIES_MAX];
    let n = bytes.len() / ENTRY_BYTES;
    for (e, b) in entries.iter_mut().zip(bytes.chunks_exact(ENTRY_BYTES)) {
        *e = Entry { mhz: word(b, 0), control: word(b, 4), latency_us: word(b, 8), power_mw: word(b, 12) };
    }
    Ok((entries, n))
}

/// Whether the CPU can take `entries` with `limit`: every refusal is
/// the whole table's. An empty table is always taken (no table). The
/// first entry may ask for turbo - a ratio over the non-turbo maximum
/// - when it is ACPI's "1 MHz over the next" turbo entry.
pub fn check(entries: &[Entry], limit: usize, features: &Features) -> Result<(), Refusal> {
    if entries.len() > ENTRIES_MAX {
        return Err(Refusal::Size);
    }
    if entries.is_empty() {
        return Ok(());
    }
    if !features.intel || !features.eist || features.hypervisor {
        return Err(Refusal::NotThisCpu);
    }
    if limit >= entries.len() {
        return Err(Refusal::Limit);
    }
    for (n, e) in entries.iter().enumerate() {
        if n > 0 && e.mhz >= entries[n - 1].mhz {
            return Err(Refusal::Order(n));
        }
        if e.latency_us > LATENCY_MAX_US {
            return Err(Refusal::Latency(n));
        }
        if e.control > 0xFFFF {
            return Err(Refusal::Control(n));
        }
        let turbo = n == 0 && entries.len() > 1 && e.mhz == entries[1].mhz + 1 && e.ratio() > features.ratio_max;
        if e.ratio() == 0 || e.ratio() < features.ratio_min || (e.ratio() > features.ratio_max && !turbo) {
            return Err(Refusal::Ratio(n));
        }
    }
    Ok(())
}

/// IA32_HWP_REQUEST with its maximum performance (bits 15:8) set to
/// `ratio`, kept inside the capabilities' range (IA32_HWP_CAPABILITIES:
/// highest in bits 7:0, lowest in 31:24) and never under the request's
/// own minimum (bits 7:0), the rest as the CPU had it.
pub fn with_hwp_max(request: u64, capabilities: u64, ratio: u32) -> u64 {
    let highest = (capabilities & 0xFF) as u32;
    let lowest = ((capabilities >> 24) & 0xFF) as u32;
    let minimum = (request & 0xFF) as u32;
    let max = ratio.min(highest).max(lowest).max(minimum);
    (request & !(0xFF << 8)) | (u64::from(max) << 8)
}

/// IA32_HWP_REQUEST with its minimum performance (bits 7:0) set to
/// `ratio` (K157, k157-cpu-power-1: the policy's floor), kept inside the
/// capabilities' range (0 is the CPU's lowest) and never over `ceiling`
/// - the maximum the same write sets, or (0) the request's own - so the
/// thermal cap and `_PPC` win over a floor. The rest as the CPU had it.
pub fn with_hwp_min(request: u64, capabilities: u64, ratio: u32, ceiling: u32) -> u64 {
    let highest = (capabilities & 0xFF) as u32;
    let lowest = ((capabilities >> 24) & 0xFF) as u32;
    let ceiling = if ceiling != 0 { ceiling } else { ((request >> 8) & 0xFF) as u32 };
    let min = ratio.max(lowest).min(highest).min(ceiling.max(lowest));
    (request & !0xFF) | u64::from(min)
}

/// HWP's maximum ratio under the speed cap (energy-cap-1): `ppc` is
/// `_PPC`'s ratio (0: none handed over), `highest` the CPU's highest
/// (IA32_HWP_CAPABILITIES' bits 7:0), `percent` the cap (1..=100, 100
/// none). Capped: `percent` of the highest - rounded down, at or under
/// the cap - and never over `_PPC`'s; the CPU's lowest is kept by
/// `with_hwp_max`. Not capped: `_PPC`'s, or 0 (the maximum left as the
/// firmware set it) unless a cap was applied before (`capped_before`):
/// then the highest, so that lifting the cap gives the speed back.
pub fn hwp_ceiling(highest: u32, ppc: u32, percent: u32, capped_before: bool) -> u32 {
    if percent >= 100 {
        return if ppc != 0 {
            ppc
        } else if capped_before {
            highest
        } else {
            0
        };
    }
    if highest == 0 {
        // No highest known: nothing to take a share of - _PPC's alone.
        return ppc;
    }
    let cap = (highest * percent / 100).max(1);
    if ppc != 0 { cap.min(ppc) } else { cap }
}

/// The table, published for the scheduler: a sequence count, the limit
/// and the entries' words, every one an atomic - the seqlock of
/// `idle::Published`. `try_read` never waits on a writer: the scheduler
/// keeps its last speed and tries at its next choice.
pub struct Published {
    sequence: AtomicU64,
    count: AtomicU64,
    limit: AtomicU64,
    /// Each entry as two words: mhz | control << 32, latency | power << 32.
    words: [AtomicU64; 2 * ENTRIES_MAX],
}

impl Published {
    pub const fn new() -> Published {
        Published { sequence: AtomicU64::new(0), count: AtomicU64::new(0), limit: AtomicU64::new(0), words: [const { AtomicU64::new(0) }; 2 * ENTRIES_MAX] }
    }

    /// Replaces the table and its limit (checked before: `check`).
    /// Writers take turns on the count itself.
    pub fn publish(&self, entries: &[Entry], limit: usize) {
        let entries = &entries[..entries.len().min(ENTRIES_MAX)];
        let mut seen = self.sequence.load(Ordering::Relaxed);
        loop {
            if seen % 2 == 1 {
                core::hint::spin_loop();
                seen = self.sequence.load(Ordering::Relaxed);
                continue;
            }
            match self.sequence.compare_exchange_weak(seen, seen + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => seen = now,
            }
        }
        fence(Ordering::Release);
        for (n, e) in entries.iter().enumerate() {
            self.words[2 * n].store(u64::from(e.mhz) | u64::from(e.control) << 32, Ordering::Relaxed);
            self.words[2 * n + 1].store(u64::from(e.latency_us) | u64::from(e.power_mw) << 32, Ordering::Relaxed);
        }
        self.count.store(entries.len() as u64, Ordering::Relaxed);
        self.limit.store(limit as u64, Ordering::Relaxed);
        self.sequence.store(seen + 2, Ordering::Release);
    }

    /// The table as it is - (entries, how many, limit) - or None while
    /// it is being written. How many 0: no table, leave the speed be.
    pub fn try_read(&self) -> Option<([Entry; ENTRIES_MAX], usize, usize)> {
        let before = self.sequence.load(Ordering::Acquire);
        if before % 2 == 1 {
            return None;
        }
        let count = (self.count.load(Ordering::Relaxed) as usize).min(ENTRIES_MAX);
        let limit = (self.limit.load(Ordering::Relaxed) as usize).min(count.saturating_sub(1));
        let mut entries = [Entry::default(); ENTRIES_MAX];
        for (n, e) in entries.iter_mut().enumerate().take(count) {
            let (a, b) = (self.words[2 * n].load(Ordering::Relaxed), self.words[2 * n + 1].load(Ordering::Relaxed));
            *e = Entry { mhz: a as u32, control: (a >> 32) as u32, latency_us: b as u32, power_mw: (b >> 32) as u32 };
        }
        fence(Ordering::Acquire);
        (self.sequence.load(Ordering::Relaxed) == before).then_some((entries, count, limit))
    }

    /// How many times it was published: a reader that keeps a copy
    /// knows from this whether to read again.
    pub fn version(&self) -> u64 {
        self.sequence.load(Ordering::Acquire) / 2
    }
}

impl Default for Published {
    fn default() -> Self {
        Published::new()
    }
}

/// The table every CPU's speed is chosen from.
pub static TABLE: Published = Published::new();

/// The time each CPU spent at each entry of the table, for ENERGY_INFO
/// (as `idle`'s counters): the scheduler calls `switched` when it writes
/// a new speed (and with `NONE` when it stops choosing); the time at the
/// old one is added. Only the CPU itself writes its row.
pub struct Residency<const CPUS: usize> {
    /// The entry the CPU runs at (NONE: not chosen by the kernel), and
    /// since when (ns).
    current: [AtomicU64; CPUS],
    since: [AtomicU64; CPUS],
    ns: [[AtomicU64; ENTRIES_MAX]; CPUS],
    changes: [AtomicU64; CPUS],
}

pub const NONE: usize = usize::MAX;

impl<const CPUS: usize> Residency<CPUS> {
    pub const fn new() -> Self {
        Residency {
            current: [const { AtomicU64::new(u64::MAX) }; CPUS],
            since: [const { AtomicU64::new(0) }; CPUS],
            ns: [const { [const { AtomicU64::new(0) }; ENTRIES_MAX] }; CPUS],
            changes: [const { AtomicU64::new(0) }; CPUS],
        }
    }

    /// CPU `cpu` now runs at entry `index` (or NONE), at `now` ns.
    pub fn switched(&self, cpu: usize, index: usize, now: u64) {
        if cpu >= CPUS {
            return;
        }
        let old = self.current[cpu].load(Ordering::Relaxed) as usize;
        if old < ENTRIES_MAX {
            let spent = now.saturating_sub(self.since[cpu].load(Ordering::Relaxed));
            self.ns[cpu][old].fetch_add(spent, Ordering::Relaxed);
        }
        self.current[cpu].store(if index < ENTRIES_MAX { index as u64 } else { u64::MAX }, Ordering::Relaxed);
        self.since[cpu].store(now, Ordering::Relaxed);
        self.changes[cpu].fetch_add(1, Ordering::Relaxed);
    }

    /// CPU `cpu`'s time at each entry up to `now` (the current one's
    /// time so far included), and how many changes.
    pub fn read(&self, cpu: usize, now: u64) -> ([u64; ENTRIES_MAX], u64) {
        let mut times = [0u64; ENTRIES_MAX];
        if cpu >= CPUS {
            return (times, 0);
        }
        for (t, n) in times.iter_mut().zip(&self.ns[cpu]) {
            *t = n.load(Ordering::Relaxed);
        }
        let current = self.current[cpu].load(Ordering::Relaxed) as usize;
        if current < ENTRIES_MAX {
            times[current] += now.saturating_sub(self.since[cpu].load(Ordering::Relaxed));
        }
        (times, self.changes[cpu].load(Ordering::Relaxed))
    }

    /// Every count back to nothing, as for a new table: its entries are
    /// other speeds.
    pub fn clear(&self, now: u64) {
        for cpu in 0..CPUS {
            for n in &self.ns[cpu] {
                n.store(0, Ordering::Relaxed);
            }
            self.since[cpu].store(now, Ordering::Relaxed);
        }
    }
}

impl<const CPUS: usize> Default for Residency<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Every CPU's time at each speed.
pub static RESIDENCY: Residency<{ crate::smp::MAX_CPUS }> = Residency::new();

/// ENERGY_INFO's speeds part (K247, small-power-1): abi::energy's
/// SPEEDS_HEADER words for the table in force (`table`: entries and how
/// many; None while power writes one - said as no table), then
/// SPEEDS_PER_CPU words for each of the first `room` of `cpus` CPUs:
/// `times(cpu)` gives its nanoseconds at each entry and its changes
/// (`Residency::read`), said in microseconds.
pub fn speeds_words(table: Option<([Entry; ENTRIES_MAX], usize)>, cpus: usize, room: usize, times: impl Fn(usize) -> ([u64; ENTRIES_MAX], u64)) -> alloc::vec::Vec<u64> {
    use abi::energy::{SPEEDS_HEADER, SPEEDS_PER_CPU, SPEEDS_VERSION};
    let reported = cpus.min(room);
    let (entries, count) = table.unwrap_or(([Entry::default(); ENTRIES_MAX], 0));
    let count = count.min(ENTRIES_MAX);
    let mut words = alloc::vec::Vec::with_capacity(SPEEDS_HEADER + SPEEDS_PER_CPU * reported);
    words.extend([SPEEDS_VERSION, count as u64, reported as u64]);
    for (n, e) in entries.iter().enumerate() {
        let e = if n < count { *e } else { Entry::default() };
        words.extend([u64::from(e.mhz), u64::from(e.power_mw)]);
    }
    for cpu in 0..reported {
        let (ns, changes) = times(cpu);
        words.push(changes);
        // No time is counted at an entry past the table: a new table
        // clears the counts (`Residency::clear`).
        words.extend(ns.iter().enumerate().map(|(n, &t)| if n < count { t / 1000 } else { 0 }));
    }
    words
}

/// One line for the kernel's log: `2401 MHz (turbo) .. 800 MHz, 8 states, limit 2000 MHz`.
pub fn describe(entries: &[Entry], limit: usize, features: &Features) -> alloc::string::String {
    match (entries.first(), entries.last()) {
        (Some(first), Some(last)) => {
            let turbo = if first.ratio() > features.ratio_max { " (turbo)" } else { "" };
            let limit = entries.get(limit).map_or(0, |e| e.mhz);
            alloc::format!("{} MHz{turbo} .. {} MHz, {} states, the fastest allowed {limit} MHz", first.mhz, last.mhz, entries.len())
        }
        _ => alloc::string::String::from("no table: the speed is left as the firmware set it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKYLAKE: Features = Features { intel: true, eist: true, hypervisor: false, hwp: false, ratio_min: 8, ratio_max: 26 };

    fn e(mhz: u32, ratio: u32) -> Entry {
        Entry { mhz, control: ratio << 8, latency_us: 10, power_mw: 0 }
    }

    #[test]
    fn the_cap_lowers_hwps_maximum() {
        // No cap, never capped: _PPC's, or left as it is (0).
        assert_eq!(hwp_ceiling(40, 30, 100, false), 30);
        assert_eq!(hwp_ceiling(40, 0, 100, false), 0);
        // A cap lifted: _PPC's again, or the highest back.
        assert_eq!(hwp_ceiling(40, 30, 100, true), 30);
        assert_eq!(hwp_ceiling(40, 0, 100, true), 40);
        // Capped: a share of the highest, rounded down.
        assert_eq!(hwp_ceiling(40, 0, 50, true), 20);
        assert_eq!(hwp_ceiling(45, 0, 33, true), 14);
        // Never over _PPC's.
        assert_eq!(hwp_ceiling(40, 15, 50, true), 15);
        assert_eq!(hwp_ceiling(40, 25, 50, true), 20);
        // Never 0 (which would mean "left as it is"): at least 1, and
        // with_hwp_max keeps the CPU's lowest.
        assert_eq!(hwp_ceiling(40, 0, 1, true), 1);
        // No highest known: _PPC's alone, never a guess.
        assert_eq!(hwp_ceiling(0, 0, 50, true), 0);
        assert_eq!(hwp_ceiling(0, 12, 50, true), 12);
        assert_eq!(with_hwp_max(0x0808, 0x0800_0028, 1) >> 8 & 0xFF, 8);
    }

    fn table() -> [Entry; 4] {
        [e(2601, 34), e(2600, 26), e(1800, 18), e(800, 8)]
    }

    #[test]
    fn a_firmware_table_is_taken_turbo_first() {
        assert_eq!(check(&table(), 0, &SKYLAKE), Ok(()));
        assert_eq!(check(&table(), 3, &SKYLAKE), Ok(()));
        assert_eq!(check(&[], 0, &Features::default()), Ok(()), "no table is always taken");
        assert_eq!(describe(&table(), 1, &SKYLAKE), "2601 MHz (turbo) .. 800 MHz, 4 states, the fastest allowed 2600 MHz");
    }

    #[test]
    fn every_refusal() {
        let t = table();
        assert_eq!(check(&t, 4, &SKYLAKE), Err(Refusal::Limit));
        for cpu in [Features { hypervisor: true, ..SKYLAKE }, Features { eist: false, ..SKYLAKE }, Features { intel: false, ..SKYLAKE }] {
            assert_eq!(check(&t, 0, &cpu), Err(Refusal::NotThisCpu));
        }
        let mut bad = t;
        bad[2].mhz = 2600;
        assert_eq!(check(&bad, 0, &SKYLAKE), Err(Refusal::Order(2)));
        let mut bad = t;
        bad[3].latency_us = LATENCY_MAX_US + 1;
        assert_eq!(check(&bad, 0, &SKYLAKE), Err(Refusal::Latency(3)));
        let mut bad = t;
        bad[1].control = 0x1_1A00;
        assert_eq!(check(&bad, 0, &SKYLAKE), Err(Refusal::Control(1)));
        // Under the slowest, over the fastest (not the turbo entry), 0.
        for (n, ratio) in [(3, 7), (2, 27), (3, 0)] {
            let mut bad = t;
            bad[n].control = ratio << 8;
            assert_eq!(check(&bad, 0, &SKYLAKE), Err(Refusal::Ratio(n)));
        }
        // A turbo ratio without ACPI's "1 MHz over" is a ratio too far.
        let mut bad = t;
        bad[0].mhz = 3400;
        assert_eq!(check(&bad, 0, &SKYLAKE), Err(Refusal::Ratio(0)));
        assert_eq!(parse(&[0; 15]).err(), Some(Refusal::Size));
        assert_eq!(parse(&[0; 17 * ENTRY_BYTES]).err(), Some(Refusal::Size));
    }

    #[test]
    fn bytes_become_entries() {
        let mut bytes = alloc::vec::Vec::new();
        for (mhz, control, latency, power) in [(2600u32, 0x1A00u32, 10u32, 15000u32), (800, 0x0800, 10, 4000)] {
            for w in [mhz, control, latency, power] {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
        }
        let (entries, n) = parse(&bytes).unwrap();
        assert_eq!(n, 2);
        assert_eq!(entries[0], Entry { mhz: 2600, control: 0x1A00, latency_us: 10, power_mw: 15000 });
        assert_eq!(entries[1].ratio(), 8);
        assert_eq!(platform_ratios(0x0000_0800_0000_1A00), (8, 26));
    }

    #[test]
    fn hwp_maximum_kept_inside_the_cpus_range() {
        // Capabilities: highest 40, lowest 8; request minimum 10, max 40, EPP 0x80.
        let caps = 0x0800_1A28;
        let request = 0x8000_280A;
        assert_eq!(with_hwp_max(request, caps, 26), 0x8000_1A0A);
        assert_eq!(with_hwp_max(request, caps, 99), 0x8000_280A, "never over the highest");
        assert_eq!(with_hwp_max(request, caps, 4), 0x8000_0A0A, "never under the request's minimum");
    }

    #[test]
    fn hwp_minimum_under_the_maximum_and_inside_the_range() {
        // Capabilities: highest 40, lowest 8; request minimum 10, max 40, EPP 0x80.
        let caps = 0x0800_1A28;
        let request = 0x8000_280A;
        assert_eq!(with_hwp_min(request, caps, 20, 0), 0x8000_2814, "the floor's ratio");
        assert_eq!(with_hwp_min(request, caps, 0, 0), 0x8000_2808, "no floor: the CPU's lowest");
        assert_eq!(with_hwp_min(request, caps, 30, 26), 0x8000_281A, "never over the maximum this write sets (a cap wins)");
        assert_eq!(with_hwp_min(0x8000_100A, caps, 30, 0), 0x8000_1010, "never over the request's own maximum");
        assert_eq!(with_hwp_min(request, caps, 99, 0), 0x8000_2828, "never over the highest");
        assert_eq!(with_hwp_min(request, caps, 30, 4), 0x8000_2808, "a ceiling under the lowest: the lowest");
        // Then the maximum, as set_hwp does: the minimum stays under it.
        let both = with_hwp_max(with_hwp_min(request, caps, 30, 26), caps, 26);
        assert_eq!(both, 0x8000_1A1A);
    }

    #[test]
    fn the_scheduler_reads_without_waiting() {
        let p = Published::new();
        assert_eq!(p.try_read().map(|(_, n, _)| n), Some(0), "no table at first");
        p.publish(&table(), 1);
        let (entries, n, limit) = p.try_read().unwrap();
        assert_eq!((n, limit, entries[3].mhz), (4, 1, 800));
        assert_eq!(p.version(), 1);
        // A writer in the middle: the reader is told, never kept.
        p.sequence.fetch_add(1, Ordering::Relaxed);
        assert!(p.try_read().is_none());
        p.sequence.fetch_add(1, Ordering::Relaxed);
        p.publish(&[], 0);
        assert_eq!(p.try_read().map(|(_, n, l)| (n, l)), Some((0, 0)));
    }

    #[test]
    fn the_speeds_part_of_energy_info() {
        use abi::energy::{SPEEDS_HEADER, SPEEDS_PER_CPU, SPEEDS_VERSION};
        let mut entries = [Entry::default(); ENTRIES_MAX];
        entries[0] = Entry { mhz: 2400, control: 24 << 8, latency_us: 10, power_mw: 15_000 };
        entries[1] = Entry { mhz: 800, control: 8 << 8, latency_us: 10, power_mw: 4_000 };
        // A stale entry past the count is never said.
        entries[2] = Entry { mhz: 600, control: 6 << 8, latency_us: 10, power_mw: 1 };
        let times = |cpu: usize| {
            let mut ns = [0u64; ENTRIES_MAX];
            ns[0] = 2_000_999 * (cpu as u64 + 1);
            ns[1] = 7_000_000;
            ns[2] = 5_000_000;
            (ns, 3 + cpu as u64)
        };
        let w = speeds_words(Some((entries, 2)), 3, 2, times);
        assert_eq!(w.len(), SPEEDS_HEADER + 2 * SPEEDS_PER_CPU);
        assert_eq!(&w[..7], &[SPEEDS_VERSION, 2, 2, 2400, 15_000, 800, 4_000]);
        assert!(w[7..SPEEDS_HEADER].iter().all(|&x| x == 0));
        let cpu1 = &w[SPEEDS_HEADER + SPEEDS_PER_CPU..];
        assert_eq!(&cpu1[..4], &[4, 4_001, 7_000, 0]);
        // No table (or one being written): nothing at any entry.
        let w = speeds_words(None, 1, 8, times);
        assert_eq!(&w[..3], &[SPEEDS_VERSION, 0, 1]);
        assert!(w[SPEEDS_HEADER + 1..].iter().all(|&x| x == 0));
    }

    #[test]
    fn time_at_each_speed() {
        let r: Residency<2> = Residency::new();
        r.switched(1, 2, 1_000);
        r.switched(1, 0, 4_000);
        let (times, changes) = r.read(1, 10_000);
        assert_eq!((times[2], times[0], changes), (3_000, 6_000, 2));
        r.switched(1, NONE, 11_000);
        assert_eq!(r.read(1, 50_000).0[0], 7_000, "not counted once the kernel stops choosing");
        assert_eq!(r.read(0, 50_000), ([0; ENTRIES_MAX], 0));
        r.switched(5, 0, 0); // past the CPUs: ignored
        r.clear(60_000);
        assert_eq!(r.read(1, 70_000).0, [0; ENTRIES_MAX]);
    }
}
