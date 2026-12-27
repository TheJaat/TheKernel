//! The CPUs' power policy's levers (K157, k157-cpu-power-1): what the
//! cpupower service - the only holder of the kernel's cpu-power handle
//! (call::CPU_POWER) - sets, and the idle loop, the governor and HWP read
//! without a lock.
//!
//! The mechanism stays in the kernel (entering an idle state, choosing a
//! speed from each window's load, writing HWP's request); user space
//! decides the limits it works inside:
//! - the longest exit latency an idle CPU may take (`idle_limit_us`),
//!   which replaces idle-loop-1's constant 200 us - the default still;
//! - each CPU's speed floor and ceiling in percent of its fastest, and
//!   its EPP (`speed`).
//!
//! The thermal cap (energies, the power service's) stays a ceiling over
//! all of it: a floor never lifts it (`floor_count` works under the
//! capped limit), and HWP's minimum is never set over its maximum.

use crate::perf::Entry;
use abi::cpu_power::{EPP_GIVEN, IDLE_LIMIT_DEFAULT_US};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

/// One CPU's speed limits: `min`..=`max` percent of its fastest, and
/// HWP's energy-performance preference (None: the profile's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Speed {
    pub min: u8,
    pub max: u8,
    pub epp: Option<u8>,
}

/// No limits: the speed as the governor or the CPU chooses it.
pub const UNLIMITED: Speed = Speed { min: 0, max: 100, epp: None };

impl Speed {
    /// As abi::cpu_power::SPEED's value.
    pub const fn value(self) -> u64 {
        abi::cpu_power::speed(self.min, self.max, self.epp)
    }
}

/// SPEED's value read (abi::cpu_power::SPEED): None for any bit past
/// the fields, `min` over `max`, `max` 0, or either over 100.
pub fn parse_speed(value: u64) -> Option<Speed> {
    if value & !(0xFFFF | 0xFF << 16 | EPP_GIVEN) != 0 {
        return None;
    }
    let min = (value & 0xFF) as u8;
    let max = (value >> 8 & 0xFF) as u8;
    if max == 0 || max > 100 || min > max {
        return None;
    }
    let epp = if value & EPP_GIVEN != 0 {
        Some((value >> 16 & 0xFF) as u8)
    } else if value >> 16 & 0xFF != 0 {
        // An EPP's bits without its flag: a mistake, not guessed at.
        return None;
    } else {
        None
    };
    Some(Speed { min, max, epp })
}

/// How many entries of a P-state table (fastest first) the governor may
/// use under a floor of `min_percent` of the fastest: up to the slowest
/// entry at least that fast. Never fewer than `limit` + 1 (the fastest
/// allowed - `_PPC`, under the thermal cap and the ceiling): a floor
/// never lifts a cap. 0 (no floor): the whole table.
pub fn floor_count(entries: &[Entry], limit: usize, min_percent: u32) -> usize {
    let Some(first) = entries.first() else { return 0 };
    if min_percent == 0 {
        return entries.len();
    }
    let last = entries.len() - 1;
    let want = u64::from(first.mhz) * u64::from(min_percent.min(100));
    let slowest = (0..entries.len()).rev().find(|&n| u64::from(entries[n].mhz) * 100 >= want).unwrap_or(0);
    slowest.max(limit.min(last)) + 1
}

/// HWP's minimum ratio for a floor of `percent` of the CPU's highest
/// ratio (IA32_HWP_CAPABILITIES' bits 7:0), rounded down; the CPU's
/// lowest is kept by `perf::with_hwp_min`.
pub fn hwp_min_ratio(highest: u32, percent: u32) -> u32 {
    highest * percent.min(100) / 100
}

/// The bit of `arch::energy::set_hwp`'s ratio word that says its bits
/// 15:8 are a minimum to write (a floor was set at some time - with no
/// floor ever, HWP's minimum is left as the firmware set it).
pub const HWP_SET_MIN: u32 = 1 << 16;

/// `set_hwp`'s ratio word: the maximum (`max`, 0 leaves it) in bits 7:0,
/// and, when `set_min`, the minimum in bits 15:8 with HWP_SET_MIN.
pub fn hwp_word(max: u32, min: u32, set_min: bool) -> u32 {
    (max & 0xFF) | if set_min { HWP_SET_MIN | (min & 0xFF) << 8 } else { 0 }
}

/// The levers, for `CPUS` CPUs: one idle limit, one speed row a CPU.
pub struct Limits<const CPUS: usize> {
    idle_limit_us: AtomicU32,
    /// Each CPU's Speed as SPEED's value.
    rows: [AtomicU64; CPUS],
    /// How many times a row changed: HWP's requests written again.
    changes: AtomicU64,
    /// A floor was set at some time (HWP's minimum written from then on,
    /// so that lifting it puts the CPU's lowest back).
    floored: AtomicBool,
}

impl<const CPUS: usize> Limits<CPUS> {
    pub const fn new() -> Self {
        Limits {
            idle_limit_us: AtomicU32::new(IDLE_LIMIT_DEFAULT_US as u32),
            rows: [const { AtomicU64::new(UNLIMITED.value()) }; CPUS],
            changes: AtomicU64::new(0),
            floored: AtomicBool::new(false),
        }
    }

    /// The longest exit latency an idle CPU may take (idle::choose's cap).
    pub fn idle_limit_us(&self) -> u32 {
        self.idle_limit_us.load(Relaxed)
    }

    /// IDLE_LIMIT: false past abi::idle::LATENCY_MAX_US.
    pub fn set_idle_limit(&self, us: u64) -> bool {
        if us > u64::from(abi::idle::LATENCY_MAX_US) {
            return false;
        }
        self.idle_limit_us.store(us as u32, Relaxed);
        true
    }

    /// `cpu`'s limits; none past the last CPU.
    pub fn speed(&self, cpu: usize) -> Speed {
        self.rows.get(cpu).and_then(|r| parse_speed(r.load(Relaxed))).unwrap_or(UNLIMITED)
    }

    /// SPEED for `cpu` (None: every CPU): false for a CPU past the last.
    /// True when anything changed.
    pub fn set_speed(&self, cpu: Option<usize>, speed: Speed) -> Result<bool, ()> {
        let rows = match cpu {
            Some(n) => self.rows.get(n..=n).ok_or(())?,
            None => &self.rows[..],
        };
        if speed.min > 0 {
            self.floored.store(true, Relaxed);
        }
        let mut changed = false;
        for row in rows {
            changed |= row.swap(speed.value(), Relaxed) != speed.value();
        }
        if changed {
            self.changes.fetch_add(1, Relaxed);
        }
        Ok(changed)
    }

    /// Whether a floor was ever set.
    pub fn floored(&self) -> bool {
        self.floored.load(Relaxed)
    }

    /// How many times a row changed.
    pub fn changes(&self) -> u64 {
        self.changes.load(Relaxed)
    }
}

impl<const CPUS: usize> Default for Limits<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Every CPU's.
pub static LIMITS: Limits<{ crate::smp::MAX_CPUS }> = Limits::new();

#[cfg(test)]
mod tests {
    use super::*;

    fn table(mhz: &[u32]) -> alloc::vec::Vec<Entry> {
        mhz.iter().map(|&m| Entry { mhz: m, control: m / 100 << 8, latency_us: 10, power_mw: 0 }).collect()
    }

    #[test]
    fn a_speed_value_is_read_whole_or_refused() {
        assert_eq!(parse_speed(UNLIMITED.value()), Some(UNLIMITED));
        let s = Speed { min: 50, max: 100, epp: Some(0) };
        assert_eq!(parse_speed(s.value()), Some(s), "EPP 0 given is not the profile's");
        let s = Speed { min: 0, max: 60, epp: Some(255) };
        assert_eq!(parse_speed(s.value()), Some(s));
        assert_eq!(parse_speed(abi::cpu_power::speed(0, 0, None)), None, "a ceiling of 0 stops the CPU");
        assert_eq!(parse_speed(abi::cpu_power::speed(0, 101, None)), None);
        assert_eq!(parse_speed(abi::cpu_power::speed(61, 60, None)), None, "a floor over the ceiling");
        assert_eq!(parse_speed(abi::cpu_power::speed(100, 100, None)), Some(Speed { min: 100, max: 100, epp: None }));
        assert_eq!(parse_speed(UNLIMITED.value() | 1 << 25), None, "a bit past the fields");
        assert_eq!(parse_speed(UNLIMITED.value() | 0x80 << 16), None, "an EPP without its flag");
    }

    #[test]
    fn the_floor_keeps_the_fast_entries_and_never_lifts_a_cap() {
        let t = table(&[3001, 3000, 2400, 1800, 1200, 800]);
        assert_eq!(floor_count(&t, 0, 0), 6, "no floor: the whole table");
        assert_eq!(floor_count(&t, 0, 50), 4, "1800 MHz is the slowest at least 1500.5");
        assert_eq!(floor_count(&t, 0, 59), 4, "1800 * 100 >= 3001 * 59");
        assert_eq!(floor_count(&t, 0, 60), 3, "1800 * 100 < 3001 * 60: of the fastest, turbo's entry included");
        assert_eq!(floor_count(&t, 0, 61), 3, "1800 is under 61 %: 2400 the slowest");
        assert_eq!(floor_count(&t, 0, 100), 1, "100 %: the fastest alone");
        assert_eq!(floor_count(&t, 3, 100), 4, "a cap at 1800 MHz holds over a floor of 100 %");
        assert_eq!(floor_count(&t, 9, 50), 6, "a limit past the table is its last");
        assert_eq!(floor_count(&t, 0, 200), 1, "over 100 % is 100 %");
        assert_eq!(floor_count(&[], 0, 50), 0, "no table");
    }

    #[test]
    fn hwp_words_and_minimum() {
        assert_eq!(hwp_min_ratio(40, 50), 20);
        assert_eq!(hwp_min_ratio(40, 0), 0);
        assert_eq!(hwp_min_ratio(45, 33), 14, "rounded down");
        assert_eq!(hwp_min_ratio(40, 150), 40, "over 100 % is the highest");
        assert_eq!(hwp_word(30, 0, false), 30, "no floor ever: the minimum is left");
        assert_eq!(hwp_word(30, 20, true), 30 | HWP_SET_MIN | 20 << 8);
        assert_eq!(hwp_word(0, 0, true), HWP_SET_MIN, "a floor lifted: the minimum written (as the lowest)");
    }

    #[test]
    fn the_rows_and_the_idle_limit() {
        let l: Limits<4> = Limits::new();
        assert_eq!(l.idle_limit_us(), 200, "idle-loop-1's constant is the default");
        assert!(l.set_idle_limit(0) && l.idle_limit_us() == 0, "0: halt only");
        assert!(l.set_idle_limit(10_000));
        assert!(!l.set_idle_limit(10_001) && l.idle_limit_us() == 10_000, "past LATENCY_MAX_US refused, unchanged");
        assert_eq!(l.speed(2), UNLIMITED);
        assert_eq!(l.set_speed(None, Speed { min: 0, max: 60, epp: None }), Ok(true));
        assert!(!l.floored(), "a ceiling alone is no floor: HWP's minimum stays the firmware's");
        assert_eq!(l.set_speed(None, UNLIMITED), Ok(true));
        assert_eq!(l.changes(), 2);
        let fast = Speed { min: 50, max: 100, epp: Some(0) };
        assert_eq!(l.set_speed(Some(2), fast), Ok(true));
        assert_eq!((l.speed(1), l.speed(2)), (UNLIMITED, fast), "one CPU's row only");
        assert!(l.floored());
        assert_eq!(l.set_speed(Some(2), fast), Ok(false), "the same again: no change");
        assert_eq!(l.changes(), 3);
        assert_eq!(l.set_speed(Some(4), fast), Err(()), "past the last CPU");
        assert_eq!(l.set_speed(None, UNLIMITED), Ok(true));
        assert!((0..4).all(|n| l.speed(n) == UNLIMITED), "every CPU");
        assert!(l.floored(), "a floor once set stays known, so HWP's minimum is put back");
        assert_eq!(l.speed(99), UNLIMITED, "past the last CPU: none");
    }
}
