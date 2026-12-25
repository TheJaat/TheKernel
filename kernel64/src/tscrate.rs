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
/// far the TSC and the APIC timer counted meanwhile. And (tsc-3) how
/// long its start and its end took by the TSC: the start from just
/// before the gate was raised to just after the APIC timer was started,
/// the end the time between the last look at the PIT's output that saw
/// it low and the one that saw it high; and `usual`, the shortest time
/// between two looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub pit_clocks: u64,
    pub tsc: u64,
    pub apic: u64,
    pub start_gap: u64,
    pub end_gap: u64,
    pub usual: u64,
    /// The longest time between two looks anywhere in the window.
    pub longest: u64,
}

/// How many usual looks a start (a port write and the APIC timer's
/// start: two or three exits under a hypervisor) may take, and an end
/// (one look), before the window counts as one the vCPU was stopped in.
pub const START_LOOKS: u64 = 8;
pub const END_LOOKS: u64 = 4;
/// How many usual looks any one gap inside the window may be. Measured
/// under KVM with every host CPU busy (tsc-3): windows the vCPU was
/// stopped in the middle of came out up to 36% long - KVM's PIT, as QEMU
/// reads it for port 0x61, did not count on while the vCPU stood - so a
/// stop anywhere spoils a window, not only at its ends. A quiet host's
/// own interrupts cost a look or two; a stop by the host's scheduler is
/// a millisecond or more.
pub const ANY_LOOKS: u64 = 16;

impl Window {
    /// Whether nothing came between at the start or the end (tsc-3). A
    /// vCPU the host stops in the middle of a window costs nothing - the
    /// PIT and the TSC both go on in real time - but stopped at its
    /// start or its end, the window is that much too long. And the host
    /// stops a vCPU most often exactly there: at an exit, which every
    /// port access is.
    pub fn clean(&self) -> bool {
        let usual = self.usual.max(1);
        self.start_gap <= START_LOOKS * usual && self.end_gap <= END_LOOKS * usual && self.longest <= ANY_LOOKS * usual
    }
}

/// The clean windows of `windows`, copied into `room`; all of them if
/// none is clean (a machine whose every look is slow is still measured).
pub fn keep_clean<'a>(windows: &[Window], room: &'a mut [Window]) -> &'a [Window] {
    let mut n = 0;
    for w in windows.iter().filter(|w| w.clean()) {
        room[n] = *w;
        n += 1;
    }
    if n == 0 {
        n = windows.len();
        room[..n].copy_from_slice(windows);
    }
    &room[..n]
}

/// How far apart the windows' rates are, in ppm of the fastest: TSC
/// cycles per PIT clock, the slowest against the fastest. 0 for one.
pub fn spread_ppm(windows: &[Window]) -> u64 {
    let per = |w: &Window| u128::from(w.tsc) * 1_000_000_000 / u128::from(w.pit_clocks.max(1));
    let (Some(low), Some(high)) = (windows.iter().map(per).min(), windows.iter().map(per).max()) else {
        return 0;
    };
    ((high - low) * 1_000_000 / low.max(1)) as u64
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

/// How closely the window a length's rate is taken from must agree with
/// another of its length (small-libc-clock-1), in ppm of what the long
/// windows add to the short (`from_agreeing`): 250 of 20 ms is 5 us.
pub const AGREE_PPM: u64 = 250;

/// The lowest window of `windows` (by the TSC) with another within
/// `tolerance` TSC cycles above it, and how far that other one is: the
/// bottom of the tightest cluster at the bottom. A window the vCPU was
/// stopped in only comes out longer, and by a different amount each
/// time - two that agree were most likely both left alone. None for
/// fewer than two, or no two that close.
fn agreeing(windows: &[Window], tolerance: u64) -> Option<(Window, u64)> {
    let mut best: Option<(Window, u64)> = None;
    for (i, w) in windows.iter().enumerate() {
        // The nearest window at or above this one (not itself).
        let above = windows
            .iter()
            .enumerate()
            .filter(|&(j, o)| j != i && o.tsc >= w.tsc)
            .map(|(_, o)| o.tsc - w.tsc)
            .min();
        if let Some(gap) = above.filter(|&gap| gap <= tolerance) {
            if best.map_or(true, |(b, _)| w.tsc < b.tsc) {
                best = Some((*w, gap));
            }
        }
    }
    best
}

/// `from_windows`, from windows confirmed by a second of their length
/// (small-libc-clock-1): of each length the lowest window another
/// agrees with to AGREE_PPM of the difference between the lengths. And
/// how closely they agreed, in ppm of that difference: the two gaps
/// added. With the shortest alone a host that stopped the vCPU a little
/// in every window still gave a rate off by what the delays differed:
/// +1673 ppm at a host load of 16, the kept windows 9640 ppm apart.
/// None when either length has no two that agree - more windows are
/// then taken (`apic::calibrate`) - or the long ones were not longer.
pub fn from_agreeing(short: &[Window], long: &[Window]) -> Option<(u64, u64, u64)> {
    let difference = shortest(long)?.tsc.checked_sub(shortest(short)?.tsc).filter(|&d| d > 0)?;
    let tolerance = (u128::from(difference) * u128::from(AGREE_PPM) / 1_000_000) as u64;
    let (s, short_gap) = agreeing(short, tolerance)?;
    let (l, long_gap) = agreeing(long, tolerance)?;
    let (bus, tsc) = from_windows(&[s], &[l])?;
    let agreed = (u128::from(short_gap + long_gap) * 1_000_000 / u128::from(difference)) as u64;
    Some((bus, tsc, agreed))
}

/// The APIC timer's rate from a TSC rate that is known: in the longest
/// window, how many timer ticks there were for its TSC cycles. Both run
/// on the host's clocks, so a delay changes both alike.
pub fn bus_from_windows(tsc_hz: u64, windows: &[Window]) -> Option<u64> {
    let w = windows.iter().copied().max_by_key(|w| w.tsc).filter(|w| w.tsc > 0)?;
    Some((u128::from(w.apic) * u128::from(tsc_hz) / u128::from(w.tsc)) as u64)
}

/// Of windows timed by the TSC alone (K259's quick boot, `apic::
/// calibrate` with no PIT), the one whose edges were seen most tightly -
/// the smallest start and end gaps, so the least chance that the vCPU
/// was stopped between a counter's read and its neighbour's. None if no
/// window counted at all.
pub fn cleanest(windows: &[Window]) -> Option<Window> {
    windows.iter().copied().filter(|w| w.tsc > 0 && w.apic > 0).min_by_key(|w| w.start_gap.saturating_add(w.end_gap))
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
    /// K259: of TSC-timed windows, the one with the tightest edges;
    /// windows that did not count are passed over.
    #[test]
    fn the_cleanest_window_has_the_smallest_edges() {
        let w = |tsc, apic, start_gap, end_gap| Window { pit_clocks: 0, tsc, apic, start_gap, end_gap, usual: 0, longest: 0 };
        let windows = [w(1000, 50, 40, 40), w(1001, 51, 5, 7), w(0, 0, 0, 0), w(999, 49, 9, 9)];
        assert_eq!(cleanest(&windows), Some(windows[1]));
        assert_eq!(cleanest(&[w(0, 0, 0, 0)]), None);
        assert_eq!(cleanest(&[]), None);
        // And the bus rate from it, as from a PIT-timed window.
        assert_eq!(bus_from_windows(3_000_000_000, &[windows[1]]), Some(51 * 3_000_000_000 / 1001));
    }

    use super::*;

    /// A window of `ms` on a 2918.4 MHz TSC and a 62.5 MHz timer (KVM's
    /// 1 GHz APIC bus, divided by 16), that lost `fixed_us` to the PIT's
    /// port accesses and `delay_us` to the host not running the vCPU.
    fn window(ms: u64, fixed_us: u64, delay_us: u64) -> Window {
        let count = (PIT_HZ * ms / 1000) as u16;
        let clocks = pit_clocks(count);
        let ns = clocks * 1_000_000_000 / PIT_HZ + (fixed_us + delay_us) * 1000;
        Window {
            pit_clocks: clocks,
            tsc: ns * 2_918_400_000 / 1_000_000_000,
            apic: ns * 62_500_000 / 1_000_000_000,
            start_gap: 6000,
            end_gap: 3000,
            usual: 3000,
            longest: 4000,
        }
    }

    #[test]
    fn windows_stopped_at_an_end_are_set_aside() {
        let good = window(25, 3, 0);
        assert!(good.clean());
        // Stopped for 1.7 ms after the gate rose: what made a boot under a
        // CPU hog 8.6% off (tsc-3).
        let stopped = Window { tsc: good.tsc + 1_700 * 2918, start_gap: 6000 + 1_700 * 2918, ..good };
        assert!(!stopped.clean());
        let late = Window { end_gap: 20 * 2918, ..good };
        let stood = Window { longest: 1_000 * 2918, ..good };
        assert!(!stood.clean());
        assert!(!late.clean());
        let mut room = [good; 4];
        assert_eq!(keep_clean(&[stopped, good, late], &mut room), &[good]);
        // None clean: all kept.
        assert_eq!(keep_clean(&[stopped, late], &mut room).len(), 2);
        // The spread: 1 us in 25 ms is 40 ppm.
        let slower = Window { tsc: good.tsc + 2918, ..good };
        let spread = spread_ppm(&[good, slower]);
        assert!((39..=41).contains(&spread), "{spread}");
        assert_eq!(spread_ppm(&[good]), 0);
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
    fn a_rate_is_taken_only_from_windows_another_agrees_with() {
        let true_hz = 2_918_400_000;
        // The boot that failed (small-libc-clock-1): every window delayed
        // a little, the long ones' shortest by 33 us more than the short
        // ones' - the shortest alone is +1650 ppm off.
        let short = [window(5, 3, 2), window(5, 3, 30), window(5, 3, 50)];
        let long = [window(25, 3, 35), window(25, 3, 90), window(25, 3, 240)];
        let (_, tsc) = from_windows(&short, &long).unwrap();
        assert!(ppm(tsc, true_hz) > 1500, "{}", ppm(tsc, true_hz));
        assert_eq!(from_agreeing(&short, &long), None, "nothing agrees: measure again");
        // Measured again: two long windows left alone agree, and so do two
        // short ones; the delayed ones above them are passed over.
        let short = [window(5, 3, 2), window(5, 3, 30), window(5, 3, 50), window(5, 3, 0), window(5, 3, 400)];
        let long = [window(25, 3, 35), window(25, 3, 90), window(25, 3, 240), window(25, 3, 1), window(25, 3, 3)];
        let (bus, tsc, agreed) = from_agreeing(&short, &long).unwrap();
        assert!(ppm(tsc, true_hz).abs() <= 60, "{}", ppm(tsc, true_hz));
        assert!(ppm(bus, 62_500_000).abs() <= 60, "{}", ppm(bus, 62_500_000));
        // 2 us and 2 us of a 20 ms difference: 200 ppm.
        assert!((195..=205).contains(&agreed), "{agreed}");
        // A low window alone (no other near it) is passed over for the
        // pair above it - the bottom of the tightest cluster.
        let short = [window(5, 3, 0), window(5, 3, 1)];
        let lone = Window { tsc: window(25, 3, 0).tsc - 30 * 2918, ..window(25, 3, 0) };
        let long = [lone, window(25, 3, 0), window(25, 3, 2)];
        let (_, tsc, _) = from_agreeing(&short, &long).unwrap();
        assert!(ppm(tsc, true_hz).abs() <= 60, "{}", ppm(tsc, true_hz));
        // Two pairs that agree, one delayed 300 us: the lower is taken.
        let long = [window(25, 3, 300), window(25, 3, 0), window(25, 3, 302), window(25, 3, 2)];
        let (_, tsc, _) = from_agreeing(&short, &long).unwrap();
        assert!(ppm(tsc, true_hz).abs() <= 60, "{}", ppm(tsc, true_hz));
        // Two that are equal agree (a gap of 0); one window agrees with
        // nothing; the tolerance is AGREE_PPM of the difference: 5 us
        // passes, 6 us does not.
        let (_, _, agreed) = from_agreeing(&[window(5, 3, 0); 2], &[window(25, 3, 0); 2]).unwrap();
        assert_eq!(agreed, 0);
        assert_eq!(from_agreeing(&[window(5, 3, 0)], &[window(25, 3, 0); 2]), None);
        assert_eq!(from_agreeing(&[window(5, 3, 0); 2], &[window(25, 3, 0)]), None);
        assert!(from_agreeing(&[window(5, 3, 0), window(5, 3, 4)], &[window(25, 3, 0); 2]).is_some());
        assert_eq!(from_agreeing(&[window(5, 3, 0), window(5, 3, 6)], &[window(25, 3, 0); 2]), None);
        assert_eq!(from_agreeing(&[window(25, 3, 0); 2], &[window(5, 3, 0); 2]), None, "the long ones must be longer");
        assert_eq!(from_agreeing(&[], &[]), None);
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
