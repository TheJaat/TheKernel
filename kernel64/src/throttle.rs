//! The CPUs' throttling states (K157's T-states, tstates-apply-1): the
//! table the power service hands the kernel (`call::THROTTLE_STATES`,
//! from the firmware's `_TSS`), checked against what the CPU says it
//! can do, and the one state allowed written to IA32_CLOCK_MODULATION
//! (MSR 0x19A) by every CPU at its tick (`energies`).
//!
//! On-demand clock modulation runs the core's clock for only part of
//! the time (its duty cycle) at the same voltage: little saved, but the
//! firmware's last brake when a thermal zone is too hot and the P-states
//! are at their slowest. As with the P-states (`perf`), ACPI stays in
//! the power service: the kernel sees only this small table and never
//! writes a value that is not in it - and checks each against the duty
//! cycle its entry says, so a table cannot slow a CPU more than it
//! claims to.
//!
//! The MSR (Intel SDM vol 3, 15.8.3): bit 4 enables modulation; the
//! duty cycle is bits 3:1 in eighths, or with the extended duty cycle
//! (CPUID leaf 6, EAX bit 5) bits 3:0 in sixteenths. 0, or bit 4 clear,
//! is the full clock. The MSR is there where CPUID leaf 1's EDX bit 22
//! ("ACPI": thermal monitor and software controlled clock) says so; no
//! hypervisor passes it through to a guest, so under one the table is
//! refused (as `perf`'s is).

use abi::throttle::{CONTROL_ENABLE, ENTRIES_MAX, ENTRY_BYTES, LATENCY_MAX_US};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const IA32_CLOCK_MODULATION: u32 = 0x19A;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The share of the clock the CPU runs, 1-100.
    pub percent: u32,
    /// IA32_CLOCK_MODULATION's value for it (`_TSS`'s control).
    pub control: u32,
    pub latency_us: u32,
    pub power_mw: u32,
}

/// What the CPU says it can do (CPUID).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub intel: bool,
    /// Leaf 1, EDX bit 22: IA32_CLOCK_MODULATION is there.
    pub clock_modulation: bool,
    /// Leaf 6, EAX bit 5: the extended (4-bit) duty cycle.
    pub extended: bool,
    /// Leaf 1, ECX bit 31.
    pub hypervisor: bool,
}

/// Why a table was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a whole number of entries, or more than ENTRIES_MAX.
    Size,
    /// Not Intel, no clock modulation, or under a hypervisor.
    NotThisCpu,
    /// `limit` is not an entry.
    Limit,
    /// The first entry is not the full clock (100 %, modulation off).
    First,
    /// A share of 0, or not below the one before.
    Order(usize),
    /// A transition slower than LATENCY_MAX_US.
    Latency(usize),
    /// Bits outside the MSR's five, a duty cycle of 0 with modulation
    /// on, bit 0 without the extended duty cycle, or modulation on for
    /// a state below 100 % missing.
    Control(usize),
    /// The duty cycle written is not the share the entry says (more
    /// than half a step from it).
    Duty(usize),
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Refusal::Size => write!(f, "not a whole number of entries, or more than {ENTRIES_MAX}"),
            Refusal::NotThisCpu => write!(f, "this CPU's clock is not modulated through IA32_CLOCK_MODULATION here (not Intel's, no clock modulation, or a virtual machine)"),
            Refusal::Limit => write!(f, "the limit is not an entry"),
            Refusal::First => write!(f, "the first entry is not the full clock (100 %, modulation off)"),
            Refusal::Order(n) => write!(f, "entry {n}: a share of 0 %, or not below the one before"),
            Refusal::Latency(n) => write!(f, "entry {n}: a transition over {LATENCY_MAX_US} us"),
            Refusal::Control(n) => write!(f, "entry {n}: not a clock modulation value this CPU takes"),
            Refusal::Duty(n) => write!(f, "entry {n}: its duty cycle is not the share it says"),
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
        *e = Entry { percent: word(b, 0), control: word(b, 4), latency_us: word(b, 8), power_mw: word(b, 12) };
    }
    Ok((entries, n))
}

/// The share of the clock `control` runs the CPU at, in hundredths of
/// a percent (100 % = 10_000): None for a value this CPU does not take.
pub fn duty(control: u32, extended: bool) -> Option<u32> {
    if control & !0x1F != 0 {
        return None;
    }
    if control & CONTROL_ENABLE == 0 {
        // Off: the duty bits mean nothing, but only 0 is written.
        return (control == 0).then_some(10_000);
    }
    let (steps, of) = if extended { (control & 0xF, 16) } else if control & 1 != 0 { return None } else { ((control >> 1) & 7, 8) };
    if steps == 0 {
        // "Reserved" duty with modulation on.
        return None;
    }
    Some(steps * 10_000 / of)
}

/// Whether the CPU can take `entries` with `limit`: every refusal is
/// the whole table's. An empty table is always taken: modulation off.
pub fn check(entries: &[Entry], limit: usize, features: &Features) -> Result<(), Refusal> {
    if entries.len() > ENTRIES_MAX {
        return Err(Refusal::Size);
    }
    if entries.is_empty() {
        return Ok(());
    }
    if !features.intel || !features.clock_modulation || features.hypervisor {
        return Err(Refusal::NotThisCpu);
    }
    if limit >= entries.len() {
        return Err(Refusal::Limit);
    }
    if entries[0].percent != 100 || entries[0].control != 0 {
        return Err(Refusal::First);
    }
    // Half a step of the duty cycle, in hundredths of a percent.
    let half = if features.extended { 10_000 / 32 } else { 10_000 / 16 };
    for (n, e) in entries.iter().enumerate() {
        // The first is 100 (above), so none can be over it.
        if e.percent == 0 || (n > 0 && e.percent >= entries[n - 1].percent) {
            return Err(Refusal::Order(n));
        }
        if e.latency_us > LATENCY_MAX_US {
            return Err(Refusal::Latency(n));
        }
        let Some(d) = duty(e.control, features.extended) else { return Err(Refusal::Control(n)) };
        if n > 0 && e.control & CONTROL_ENABLE == 0 {
            return Err(Refusal::Control(n));
        }
        if d.abs_diff(e.percent * 100) > half {
            return Err(Refusal::Duty(n));
        }
    }
    Ok(())
}

pub fn describe(entries: &[Entry], limit: usize) -> alloc::string::String {
    use core::fmt::Write;
    let mut s = alloc::string::String::new();
    for (n, e) in entries.iter().enumerate() {
        let _ = write!(s, "{}{} %", if n == 0 { "" } else { ", " }, e.percent);
    }
    match entries.get(limit) {
        Some(e) if limit > 0 => {
            let _ = write!(s, "; the clock modulated to {} % (state {limit}, IA32_CLOCK_MODULATION {:#04x})", e.percent, e.control);
        }
        _ => {
            let _ = write!(s, "; the full clock (state 0)");
        }
    }
    s
}

/// The value every CPU writes, and how many times it was set: each CPU
/// writes it when its own count is behind (as `energies`' profile).
pub struct Applied {
    value: AtomicU32,
    set: AtomicU64,
    /// Whether a table was ever taken: until then the MSR is left as
    /// the firmware set it (and never written on a CPU without it).
    given: core::sync::atomic::AtomicBool,
}

impl Applied {
    pub const fn new() -> Applied {
        Applied { value: AtomicU32::new(0), set: AtomicU64::new(0), given: core::sync::atomic::AtomicBool::new(false) }
    }

    /// `control` for every CPU (a checked table's entry; 0: full clock).
    pub fn set(&self, control: u32) {
        self.value.store(control, Ordering::Relaxed);
        self.given.store(true, Ordering::Relaxed);
        self.set.fetch_add(1, Ordering::Release);
    }

    /// For a CPU that applied count `applied`: the value to write and
    /// the count it then has, or None if it is up to date (or no table
    /// was ever taken).
    pub fn due(&self, applied: u64) -> Option<(u32, u64)> {
        let set = self.set.load(Ordering::Acquire);
        if set == applied || !self.given.load(Ordering::Relaxed) {
            return None;
        }
        Some((self.value.load(Ordering::Relaxed), set))
    }

    pub fn value(&self) -> Option<u32> {
        self.given.load(Ordering::Relaxed).then(|| self.value.load(Ordering::Relaxed))
    }
}

impl Default for Applied {
    fn default() -> Self {
        Self::new()
    }
}

/// The value in force.
pub static APPLIED: Applied = Applied::new();

#[cfg(test)]
mod tests {
    use super::*;

    const CORE: Features = Features { intel: true, clock_modulation: true, extended: false, hypervisor: false };

    fn e(percent: u32, control: u32) -> Entry {
        Entry { percent, control, latency_us: 0, power_mw: 0 }
    }

    /// A laptop's `_TSS`: eighths, 100 % down to 12.5 % (12 in ACPI's
    /// whole percents).
    fn eighths() -> [Entry; 8] {
        [e(100, 0), e(87, 0x1E), e(75, 0x1C), e(62, 0x1A), e(50, 0x18), e(37, 0x16), e(25, 0x14), e(12, 0x12)]
    }

    #[test]
    fn a_firmware_table_in_eighths_is_taken() {
        assert_eq!(check(&eighths(), 0, &CORE), Ok(()));
        assert_eq!(check(&eighths(), 7, &CORE), Ok(()));
        assert_eq!(check(&eighths(), 8, &CORE), Err(Refusal::Limit));
        // The extended duty cycle takes eighths written as sixteenths too.
        let sixteenths = [e(100, 0), e(93, 0x1F), e(50, 0x18), e(6, 0x11)];
        assert_eq!(check(&sixteenths, 3, &Features { extended: true, ..CORE }), Ok(()));
        assert_eq!(check(&sixteenths, 3, &CORE), Err(Refusal::Control(1)), "bit 0 without the extended duty cycle");
        assert_eq!(check(&[], 0, &Features::default()), Ok(()), "no table: always");
    }

    #[test]
    fn every_refusal() {
        for cpu in [Features { hypervisor: true, ..CORE }, Features { clock_modulation: false, ..CORE }, Features { intel: false, ..CORE }] {
            assert_eq!(check(&eighths(), 0, &cpu), Err(Refusal::NotThisCpu));
        }
        let with = |n: usize, entry: Entry| {
            let mut t = eighths();
            t[n] = entry;
            check(&t, 0, &CORE)
        };
        assert_eq!(with(0, e(99, 0)), Err(Refusal::First));
        assert_eq!(with(0, e(100, 0x10)), Err(Refusal::First), "the full clock is modulation off");
        assert_eq!(with(2, e(87, 0x1C)), Err(Refusal::Order(2)), "not below the one before");
        assert_eq!(with(7, e(0, 0x12)), Err(Refusal::Order(7)));
        assert_eq!(with(3, e(62, 0x3A)), Err(Refusal::Control(3)), "a bit past the five");
        assert_eq!(with(3, e(62, 0x10)), Err(Refusal::Control(3)), "a duty of 0 with modulation on");
        assert_eq!(with(3, e(62, 0x0A)), Err(Refusal::Control(3)), "modulation off below 100 %");
        assert_eq!(with(3, e(62, 0x1B)), Err(Refusal::Control(3)), "bit 0 without the extended duty cycle");
        assert_eq!(with(3, e(62, 0)), Err(Refusal::Control(3)), "the full clock's value below 100 %");
        // 0x14 is 25 %: a table saying 62 % for it slows more than said.
        assert_eq!(with(3, e(62, 0x14)), Err(Refusal::Duty(3)));
        assert_eq!(with(1, Entry { latency_us: LATENCY_MAX_US + 1, ..e(87, 0x1E) }), Err(Refusal::Latency(1)));
        assert_eq!(with(1, Entry { latency_us: LATENCY_MAX_US, ..e(87, 0x1E) }), Ok(()));
        assert_eq!(check(&[e(100, 0); ENTRIES_MAX + 1], 0, &CORE), Err(Refusal::Size));
    }

    #[test]
    fn the_duty_cycle_is_read_as_the_cpu_runs_it() {
        assert_eq!(duty(0, false), Some(10_000));
        assert_eq!(duty(0x08, false), None, "duty bits without enable: only 0 is written");
        assert_eq!(duty(0x18, false), Some(5_000));
        assert_eq!(duty(0x12, false), Some(1_250));
        assert_eq!(duty(0x11, true), Some(625));
        assert_eq!(duty(0x1F, true), Some(9_375));
        assert_eq!(duty(0x1E, false), Some(8_750));
        assert_eq!(duty(0x20, true), None);
        // Half a step, at its edge: 12.5 % +- 6.25 %.
        assert_eq!(check(&[e(100, 0), e(18, 0x12)], 1, &CORE), Ok(()));
        assert_eq!(check(&[e(100, 0), e(19, 0x12)], 1, &CORE), Err(Refusal::Duty(1)));
        assert_eq!(check(&[e(100, 0), e(9, 0x11)], 1, &Features { extended: true, ..CORE }), Ok(()));
        assert_eq!(check(&[e(100, 0), e(10, 0x11)], 1, &Features { extended: true, ..CORE }), Err(Refusal::Duty(1)));
    }

    #[test]
    fn bytes_become_entries() {
        let mut bytes = [0u8; 2 * ENTRY_BYTES];
        bytes[..4].copy_from_slice(&100u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&50u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&0x18u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&5u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&900u32.to_le_bytes());
        let (entries, n) = parse(&bytes).unwrap();
        assert_eq!(n, 2);
        assert_eq!(entries[1], Entry { percent: 50, control: 0x18, latency_us: 5, power_mw: 900 });
        assert_eq!(parse(&bytes[..17]), Err(Refusal::Size));
        assert_eq!(parse(&[0u8; (ENTRIES_MAX + 1) * ENTRY_BYTES]), Err(Refusal::Size));
    }

    #[test]
    fn each_cpu_writes_each_value_once_and_none_before_a_table() {
        let applied = Applied::new();
        assert_eq!(applied.due(0), None, "no table yet: the MSR left alone");
        assert_eq!(applied.due(u64::MAX), None, "nor after a wake, before any table");
        assert_eq!(applied.value(), None);
        applied.set(0x18);
        let (value, count) = applied.due(0).unwrap();
        assert_eq!(value, 0x18);
        assert_eq!(applied.due(count), None);
        // An S3 wake's "apply again" (u64::MAX): written again.
        assert_eq!(applied.due(u64::MAX), Some((0x18, count)));
        applied.set(0);
        assert_eq!(applied.due(count), Some((0, count + 1)));
        assert_eq!(applied.value(), Some(0));
    }

    #[test]
    fn what_is_said() {
        assert_eq!(describe(&eighths()[..3], 0), "100 %, 87 %, 75 %; the full clock (state 0)");
        assert_eq!(describe(&eighths()[..3], 2), "100 %, 87 %, 75 %; the clock modulated to 75 % (state 2, IA32_CLOCK_MODULATION 0x1c)");
    }
}
