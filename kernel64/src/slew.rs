//! Slewing the time of day (K156, ntp-slew-1): a small correction from
//! network time is not jumped to but taken in slowly - the clock runs at
//! most RATE_PPM fast or slow until it is in - so REALTIME never goes
//! back and never leaps under a running program (a build's timestamps, a
//! log's order, a timeout of one second). A correction over STEP_MAX
//! is stepped: taken in slowly it would leave the clock wrong for too
//! long (128 ms at 500 ppm is 256 s), as ntpd and Linux's `adjtime` do.
//! Host-tested; the kernel's `clock` keeps the state.

/// The most the clock is made fast or slow while slewing: 500 parts per
/// million, as Linux's `adjtime` (half a millisecond a second). The time
/// page's (abi::timepage, spawn-fast-1), whose readers take a slew in as
/// the kernel does.
pub const RATE_PPM: u64 = abi::timepage::SLEW_RATE_PPM;

/// The largest correction slewed; larger ones are stepped (ntpd's
/// step threshold).
pub const STEP_MAX_NS: u64 = 128_000_000;

/// How a correction of `offset_ns` is taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Step,
    Slew,
}

pub fn how(offset_ns: i64) -> How {
    if offset_ns.unsigned_abs() <= STEP_MAX_NS { How::Slew } else { How::Step }
}

/// How much of a slew of `total_ns` is taken in `elapsed_ns` after it
/// began: RATE_PPM of the time gone by, never past `total_ns`, with its
/// sign. Never decreasing in `elapsed_ns`, so the clock it is added to
/// (MONOTONIC, which goes up a nanosecond a nanosecond) goes up too:
/// at worst 1 - 500e-6 of a nanosecond a nanosecond.
/// The time page's sum (abi::timepage, spawn-fast-1): one for both, so
/// a program's reading and the kernel's agree.
pub fn taken(total_ns: i64, elapsed_ns: u64) -> i64 {
    abi::timepage::slew_taken(total_ns, elapsed_ns)
}

/// How long a slew of `total_ns` takes, in nanoseconds.
pub fn duration_ns(total_ns: i64) -> u64 {
    (u128::from(total_ns.unsigned_abs()) * 1_000_000).div_ceil(u128::from(RATE_PPM)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_corrections_are_slewed_large_ones_stepped() {
        assert_eq!(how(0), How::Slew);
        assert_eq!(how(128_000_000), How::Slew);
        assert_eq!(how(-128_000_000), How::Slew);
        assert_eq!(how(128_000_001), How::Step);
        assert_eq!(how(-5_000_000_000), How::Step);
        assert_eq!(how(i64::MIN), How::Step, "no overflow at the extreme");
    }

    #[test]
    fn a_slew_goes_at_500_ppm_and_stops_at_its_total() {
        assert_eq!(taken(10_000_000, 0), 0);
        assert_eq!(taken(10_000_000, 1_000_000_000), 500_000, "half a millisecond a second");
        assert_eq!(taken(-10_000_000, 1_000_000_000), -500_000);
        assert_eq!(taken(10_000_000, 20_000_000_000), 10_000_000, "in after 20 s");
        assert_eq!(taken(10_000_000, u64::MAX), 10_000_000, "and stays there");
        assert_eq!(taken(-10_000_000, u64::MAX), -10_000_000);
        assert_eq!(duration_ns(10_000_000), 20_000_000_000);
        assert_eq!(duration_ns(-128_000_000), 256_000_000_000);
        assert_eq!(duration_ns(1), 2_000, "rounded up: the last nanosecond is in");
        assert_eq!(taken(1, duration_ns(1)), 1);
    }

    #[test]
    fn the_slewed_clock_never_goes_back() {
        // MONOTONIC + taken(...) at a run of times, for both signs: each
        // reading no earlier than the one before.
        for total in [-128_000_000i64, -1, 1, 77_777_777, 128_000_000] {
            let mut last = 0i128;
            for step in 0..20_000u64 {
                let mono = step * 13_337_421; // ~267 s in all, past the longest slew
                let now = i128::from(mono) + i128::from(taken(total, mono));
                assert!(now >= last, "went back at {mono} ns, slewing {total}");
                last = now;
            }
            assert_eq!(taken(total, 20_000 * 13_337_421), total, "all of {total} taken in");
        }
    }
}
