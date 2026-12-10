//! How fast the TSC and the local APIC timer run (tsc-1): the numbers
//! the x86_64 clock is built on, decoded and computed here so that the
//! host can test them; the CPUID and port accesses are the kernel's
//! (`arch::x86_64::apic`).
//!
//! The rate is taken, in this order, from:
//!
//! 1. **A hypervisor that states it** (leaf 0x4000_0010: VMware; KVM
//!    and QEMU with `-cpu ...,+invtsc` or `tsc-frequency=`) -
//!    `hypervisor::timing`, both the TSC and the APIC timer's clock.
//! 2. **CPUID leaf 0x15** (Intel, Skylake on): the TSC as a ratio of the
//!    core crystal, and the crystal's frequency (or leaf 0x16's base
//!    frequency, which is the TSC's on the parts that leave the crystal
//!    out) - `cpuid_15`. The APIC timer is then measured against the
//!    TSC, which is exact whatever the PIT does (`bus_from_windows`).
//! 3. **The PIT**, measured well (`from_windows`).
//!
//! Why the PIT alone was not enough (TheJat-WSL's soak-1 found it): it
//! was one window of 10 ms, and under KVM such a window always comes
//! out long. A port access to the PIT is an exit to the hypervisor, and
//! a vCPU the host does not run for a while sees the countdown end late.
//! Across 358 boots the TSC was measured 270 ppm too fast at best, 1416
//! in the median and 10.8% at worst, and the guest's clock drifted by
//! exactly that. Now:
//! - several windows of two lengths;
//! - of each length the shortest - a delay only ever makes a window
//!   longer;
//! - the rate from the difference between the lengths, which cancels
//!   the time every window loses the same way (starting the count,
//!   reading its end through port 0x61).

/// The PIT's input clock: the same on every PC since 1981.
pub const PIT_HZ: u64 = 1_193_182;

/// Where the rate came from, for the boot log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Hypervisor,
    /// KVM's kvmclock page: the scale it turns the TSC into time with (tsc-2).
    KvmClock,
    Cpuid15,
    Pit,
}

impl Source {
    pub fn describe(self) -> &'static str {
        match self {
            Source::Hypervisor => "stated by the hypervisor (CPUID 0x4000_0010)",
            Source::KvmClock => "stated by KVM (kvmclock's scale), the APIC timer measured against the TSC",
            Source::Cpuid15 => "stated by the CPU (CPUID 0x15), the APIC timer measured against the TSC",
            Source::Pit => "measured against the PIT (the shortest of several windows of two lengths)",
        }
    }
}

/// One measuring window: how many PIT input clocks it lasted, and how
/// far the TSC and the APIC timer counted meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub pit_clocks: u64,
    pub tsc: u64,
    pub apic: u64,
}

/// The PIT clocks a window of mode 0 with this initial count lasts: its
/// output goes high one clock after the count reaches 0.
pub fn pit_clocks(count: u16) -> u64 {
    u64::from(count) + 1
}

/// The window of `windows` that came out shortest by the TSC: the one a
/// delay hurt least.
fn shortest(windows: &[Window]) -> Option<Window> {
    windows.iter().copied().min_by_key(|w| w.tsc)
}

/// (APIC timer ticks a second, TSC cycles a second) from short and long
/// windows: the shortest of each, and the rates from the difference -
/// what the extra PIT clocks of the long one were worth. None if a list
/// is empty or the long windows were not longer.
pub fn from_windows(short: &[Window], long: &[Window]) -> Option<(u64, u64)> {
    let (s, l) = (shortest(short)?, shortest(long)?);
    let clocks = l.pit_clocks.checked_sub(s.pit_clocks).filter(|&c| c > 0)?;
    let tsc = l.tsc.checked_sub(s.tsc).filter(|&t| t > 0)?;
    let apic = l.apic.saturating_sub(s.apic);
    let rate = |count: u64| (u128::from(count) * u128::from(PIT_HZ) / u128::from(clocks)) as u64;
    Some((rate(apic), rate(tsc)))
}

/// The APIC timer's rate from a TSC rate that is known: in the longest
/// window, how many timer ticks there were for its TSC cycles. Both run
/// on the host's clocks, so a delay changes both alike.
pub fn bus_from_windows(tsc_hz: u64, windows: &[Window]) -> Option<u64> {
    let w = windows.iter().copied().max_by_key(|w| w.tsc).filter(|w| w.tsc > 0)?;
    Some((u128::from(w.apic) * u128::from(tsc_hz) / u128::from(w.tsc)) as u64)
}

/// The TSC's frequency from CPUID leaf 0x15 (EAX the denominator, EBX
/// the numerator of TSC / crystal, ECX the crystal in Hz) and leaf
/// 0x16's EAX (the base frequency in MHz, or 0) - as Linux's
/// `native_calibrate_tsc`: with no crystal stated, the base frequency
/// is the TSC's. None when the leaf does not say (zeros), or says
/// something outside 10 MHz - 100 GHz.
pub fn cpuid_15(eax: u32, ebx: u32, ecx: u32, leaf16_eax: u32) -> Option<u64> {
    if eax == 0 || ebx == 0 {
        return None;
    }
    let hz = if ecx != 0 {
        u64::from(ecx) * u64::from(ebx) / u64::from(eax)
    } else if leaf16_eax & 0xFFFF != 0 {
        u64::from(leaf16_eax & 0xFFFF) * 1_000_000
    } else {
        return None;
    };
    (10_000_000..100_000_000_000).contains(&hz).then_some(hz)
}

/// How far `measured` is from `true_hz`, in parts per million.
pub fn ppm(measured: u64, true_hz: u64) -> i64 {
    ((i128::from(measured) - i128::from(true_hz)) * 1_000_000 / i128::from(true_hz.max(1))) as i64
}

/// A second's edge on the CMOS clock, as the TSC saw it (tsc-2): the
/// seconds register changed after `low` (the start of the last read that
/// still gave the old second) and before `high` (the end of the read that
/// gave the new one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub low: u64,
    pub high: u64,
}

/// The TSC's rate from two edges of the CMOS clock's seconds, `seconds`
/// apart, with how sure it is: (Hz, the most it can be off, in ppm).
/// The edges are taken at the middle of their windows; each can be
/// off by half its window.
pub fn from_edges(a: Edge, b: Edge, seconds: u64) -> Option<(u64, u64)> {
    if seconds == 0 || a.high < a.low || b.high < b.low || b.low <= a.high {
        return None;
    }
    let middle = |e: Edge| e.low + (e.high - e.low) / 2;
    let counted = middle(b) - middle(a);
    let hz = counted / seconds;
    let slack = (a.high - a.low) / 2 + (b.high - b.low) / 2;
    let ppm = (u128::from(slack) * 1_000_000 / u128::from(counted.max(1))) as u64 + 1;
    Some((hz, ppm))
}

/// How many whole seconds of a `hz` counter lie between two edges: the
/// nearest whole number, so a rate a few percent off still counts the
/// seconds right.
pub fn seconds_between(a: Edge, b: Edge, hz: u64) -> u64 {
    let counted = b.low.saturating_sub(a.low);
    (counted + hz / 2) / hz.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window of `ms` on a 2918.4 MHz TSC and a 62.5 MHz timer (KVM's
    /// 1 GHz APIC bus, divided by 16), that lost `fixed_us` to the PIT's
    /// port accesses and `delay_us` to the host not running the vCPU.
    fn window(ms: u64, fixed_us: u64, delay_us: u64) -> Window {
        let count = (PIT_HZ * ms / 1000) as u16;
        let clocks = pit_clocks(count);
        let ns = clocks * 1_000_000_000 / PIT_HZ + (fixed_us + delay_us) * 1000;
        Window { pit_clocks: clocks, tsc: ns * 2_918_400_000 / 1_000_000_000, apic: ns * 62_500_000 / 1_000_000_000 }
    }

    #[test]
    fn the_old_single_window_was_high_as_soak_1_found() {
        // One 10 ms window, 3 us lost to the ports: ~300 ppm high - the
        // best boots soak-1 saw; with 14 us of delay, its median.
        let w = window(10, 3, 0);
        let one = w.tsc * PIT_HZ / w.pit_clocks;
        assert!((250..350).contains(&ppm(one, 2_918_400_000)), "{}", ppm(one, 2_918_400_000));
        let w = window(10, 3, 11);
        assert!(ppm(w.tsc * PIT_HZ / w.pit_clocks, 2_918_400_000) > 1000);
    }

    #[test]
    fn the_shortest_and_the_difference_take_the_delays_and_the_fixed_cost_out() {
        // Three of each, two of them delayed (one by 1 ms: a loaded host).
        let short = [window(5, 3, 40), window(5, 3, 0), window(5, 3, 1000)];
        let long = [window(25, 3, 7), window(25, 3, 0), window(25, 3, 300)];
        let (bus, tsc) = from_windows(&short, &long).unwrap();
        assert!(ppm(tsc, 2_918_400_000).abs() <= 1, "{} ppm", ppm(tsc, 2_918_400_000));
        assert!(ppm(bus, 62_500_000).abs() <= 1, "{} ppm", ppm(bus, 62_500_000));
        // Every window delayed a little: still far better than before.
        let short = [window(5, 3, 2), window(5, 3, 4)];
        let long = [window(25, 3, 3), window(25, 3, 5)];
        let (_, tsc) = from_windows(&short, &long).unwrap();
        assert!(ppm(tsc, 2_918_400_000).abs() < 60, "{} ppm", ppm(tsc, 2_918_400_000));
        // Nothing to work with.
        assert_eq!(from_windows(&[], &long), None);
        assert_eq!(from_windows(&long, &short), None, "the long ones must be longer");
    }

    #[test]
    fn the_apic_timer_is_measured_against_a_known_tsc() {
        let windows = [window(25, 3, 500), window(25, 3, 0)];
        let bus = bus_from_windows(2_918_400_000, &windows).unwrap();
        assert!(ppm(bus, 62_500_000).abs() <= 1, "{}", ppm(bus, 62_500_000));
        assert_eq!(bus_from_windows(2_918_400_000, &[]), None);
    }

    #[test]
    fn cpuid_15_is_read_as_intel_says() {
        // Raptor Lake: a 38.4 MHz crystal, TSC/crystal = 76/1 = 2918.4 MHz.
        assert_eq!(cpuid_15(1, 76, 38_400_000, 2400), Some(2_918_400_000));
        // Skylake client: no crystal stated (0); leaf 0x16 says 2600 MHz.
        assert_eq!(cpuid_15(2, 216, 0, 2600), Some(2_600_000_000));
        // Not stated at all, or nonsense.
        assert_eq!(cpuid_15(0, 0, 0, 0), None);
        assert_eq!(cpuid_15(2, 216, 0, 0), None);
        assert_eq!(cpuid_15(1, 1, 1000, 0), None, "a 1 kHz TSC");
        assert_eq!(Source::Pit.describe().starts_with("measured"), true);
    }
    #[test]
    fn rate_from_cmos_edges() {
        // 2918.4 MHz; edges 4 s apart, each seen through a 3 us window.
        let hz = 2_918_400_000u64;
        let a = Edge { low: 1_000_000, high: 1_000_000 + 3 * 2918 };
        let b = Edge { low: a.low + 4 * hz, high: a.high + 4 * hz };
        assert_eq!(seconds_between(a, b, hz + hz / 50), 4);
        let (got, ppm) = from_edges(a, b, 4).unwrap();
        assert_eq!(got, hz);
        assert!(ppm <= 2, "{ppm}");
        // A late second edge, by 40 us in a 100 us window: 10 ppm off, and it says up to 13.
        let late = Edge { low: b.low - 10 * 2918, high: b.low + 90 * 2918 };
        let (got, ppm) = from_edges(a, late, 4).unwrap();
        assert!(ppm >= ppm_of(got, hz).unsigned_abs(), "{got} {ppm}");
        assert_eq!(from_edges(b, a, 4), None);
        assert_eq!(from_edges(a, b, 0), None);
    }

    fn ppm_of(a: u64, b: u64) -> i64 {
        ppm(a, b)
    }
}
