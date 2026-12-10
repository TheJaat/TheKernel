//! Time, kept by the CPU's counter.
//!
//! Every CPU TheTaaJ runs on has a counter that goes up at a fixed
//! rate whatever the CPU is doing: x86's time-stamp counter (at
//! `platform::tsc_hz`), AArch64's generic timer (at CNTFRQ). Before
//! this module the kernel's time was the number of timer interrupts
//! it had seen; but an interrupt can come late, and two that come late
//! enough arrive as one - in a virtual machine whose host is busy, they
//! do - and every one missed made the system's second longer. The
//! counter does not miss: "now" is read from it, and the tick count
//! (`interrupts::ticks`, what sleepers wait for) is worked out from it
//! at each interrupt, so a late interrupt catches up instead of
//! falling behind.
//!
//! The time of day is the real-time clock's reading at boot (rtc.rs),
//! plus the counter's time since then.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch;

const NANOS: u64 = 1_000_000_000;

/// The counter when time started: when `start` was called.
static START: AtomicU64 = AtomicU64::new(0);
/// The counter's rate, 0 until `start`.
static HZ: AtomicU64 = AtomicU64::new(0);
/// The time of day at the start, in nanoseconds since 1970 - from the
/// real-time clock, or 0 if there was none, which makes the "date"
/// the time since boot in January 1970, as it was before.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// Starts the clock: now is 0 since boot, and `rtc` - seconds since
/// 1970, if the machine's real-time clock said - is the time of day.
/// Called once on the boot CPU, just before its timer interrupts
/// start: the ticks count from here.
pub fn start(rtc: Option<u64>) {
    START.store(arch::clock(), Ordering::Relaxed);
    if let Some(seconds) = rtc {
        EPOCH.store(seconds * NANOS, Ordering::Relaxed);
    }
    HZ.store(arch::clock_hz(), Ordering::Release);
}

pub fn started() -> bool {
    HZ.load(Ordering::Acquire) != 0
}

/// Nanoseconds since `start`; 0 before it.
/// After a resume (K245, power-4): the counter under the clock is the
/// new boot's, so the clock is set to go on from `ns`, where it was when
/// the snapshot was made - sleeps and deadlines keep their meaning.
pub fn resume_at(ns: u64) {
    let hz = HZ.load(Ordering::Acquire);
    let counted = (u128::from(ns) * u128::from(hz) / u128::from(NANOS)) as u64;
    START.store(arch::clock().wrapping_sub(counted), Ordering::Relaxed);
}

pub fn monotonic() -> u64 {
    let hz = HZ.load(Ordering::Acquire);
    if hz == 0 {
        return 0;
    }
    let counted = arch::clock().wrapping_sub(START.load(Ordering::Relaxed));
    // In 128 bits: counted * 10^9 overflows 64 after 18 seconds of a
    // 1 GHz counter.
    (u128::from(counted) * u128::from(NANOS) / u128::from(hz)) as u64
}

/// The counter's value at `ns` nanoseconds since `start`: what a timer is
/// set to, to interrupt then. u64::MAX before the clock starts - no time
/// can be reached yet.
pub fn counter_at(ns: u64) -> u64 {
    let hz = HZ.load(Ordering::Acquire);
    if hz == 0 {
        return u64::MAX;
    }
    let steps = u128::from(ns) * u128::from(hz) / u128::from(NANOS);
    START.load(Ordering::Relaxed).saturating_add(u64::try_from(steps).unwrap_or(u64::MAX))
}

/// The time of day, in nanoseconds since 1 January 1970 UTC.
/// The time of day is `nanoseconds` since 1970 from now on (K156):
/// MONOTONIC goes on as it was; REALTIME jumps.
pub fn set_realtime(nanoseconds: u64) {
    EPOCH.store(nanoseconds.saturating_sub(monotonic()), Ordering::Relaxed);
}

pub fn realtime() -> u64 {
    EPOCH.load(Ordering::Relaxed) + monotonic()
}

/// The ticks (interrupts::HZ a second) the counter has counted since
/// `start`: what the tick count should be now.
pub fn ticks() -> u64 {
    monotonic() / (NANOS / crate::interrupts::HZ)
}

/// The CLOCK system call: nanoseconds on clock `which` (abi::clock).
pub fn read(which: u64) -> Result<u64, abi::Error> {
    match which {
        abi::clock::MONOTONIC => Ok(monotonic()),
        abi::clock::REALTIME => Ok(realtime()),
        abi::clock::PROCESS_CPU => crate::threads::process_cpu_ns().ok_or(abi::Error::InvalidArgument),
        _ => Err(abi::Error::InvalidArgument),
    }
}
