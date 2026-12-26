//! The timer: the timebase and each CPU's decrementer. The timebase
//! counts at the rate the firmware says (/cpus's timebase-frequency, 512
//! MHz on QEMU), the same on every CPU, and is read with `mftb`; the
//! decrementer counts down at the same rate and raises an interrupt
//! (vector 0x900) while its top bit is set, if MSR[EE] lets it in.
//! "While": the condition stays until the decrementer is written again,
//! which every interrupt here does. It holds 31 bits of time (4.19 s at
//! 512 MHz): a wake-up further off is a wake-up at most that far, which
//! comes, finds nothing due, and sets the next.
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is s390x's
//! (timer.rs there), with the same shared arithmetic (kernel64::gic),
//! the decrementer set from the absolute time each wants.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::ppc64::decrementer_for;
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The timebase, now.
pub fn counter() -> u64 {
    let value: u64;
    // SAFETY: reads the timebase.
    unsafe { asm!("mftb {}", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

pub fn frequency() -> u64 {
    FREQUENCY.load(Ordering::Relaxed)
}

pub fn milliseconds_since(earlier: u64) -> u64 {
    milliseconds(counter().wrapping_sub(earlier), frequency())
}

pub fn interrupts_taken() -> &'static AtomicU64 {
    &TAKEN
}

/// The decrementer far off: no interrupt for 4 s, before any is wanted.
pub fn quiet() {
    set_decrementer(0x7FFF_FFFF);
}

/// Starts the timer interrupting `HZ` times a second, the timebase
/// counting `hz` times a second. False if that makes no ticks.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init(hz: u64) -> bool {
    let Some(interval) = tick_interval(hz, HZ) else { return false };
    FREQUENCY.store(hz, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    let first = counter() + interval;
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
    true
}

/// A started CPU's decrementer (k171-3), ticking from now on, as the
/// boot CPU's from `init`.
///
/// # Safety
/// Once per started CPU, on it, with interrupts masked, after `init`.
pub unsafe fn start_here() {
    let first = counter() + INTERVAL.load(Ordering::Relaxed);
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
}

/// Whether this CPU's decrementer comes due - its top bit set, an
/// interrupt wanted - within `ticks` ticks from now: spun for, with
/// interrupts off, so it stays due for the idle loop to take. A started
/// CPU's proof that `start_here` armed it (a decrementer left as
/// `quiet` set it is 4 s off).
pub fn comes_due(ticks: u64) -> bool {
    let start = counter();
    let limit = INTERVAL.load(Ordering::Relaxed).saturating_mul(ticks);
    while counter().wrapping_sub(start) < limit {
        let value: u64;
        // SAFETY: reads this CPU's decrementer.
        unsafe { asm!("mfdec {}", out(reg) value, options(nomem, nostack, preserves_flags)) };
        if (value as u32 as i32) < 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn set_decrementer(value: u32) {
    // SAFETY: this CPU's own decrementer.
    unsafe { asm!("mtdec {}", in(reg) u64::from(value), options(nomem, nostack, preserves_flags)) };
}

/// The decrementer interrupts once the timebase passes `at` (at once if
/// it has), or as far off as it can for `NO_TICK`.
fn set_compare(at: u64) {
    set_decrementer(decrementer_for(at.saturating_sub(counter())));
}

pub fn on_interrupt() {
    let cpu = super::cpu();
    let (passed, next) = after_interrupt(NEXT_TICK[cpu].load(Ordering::Relaxed), counter(), INTERVAL.load(Ordering::Relaxed));
    NEXT_TICK[cpu].store(next, Ordering::Relaxed);
    ARMED[cpu].store(next, Ordering::Relaxed);
    set_compare(next);
    TAKEN.fetch_add(1, Ordering::Relaxed);
    if passed == 0 {
        crate::interrupts::timer_early();
    }
    for _ in 0..passed {
        crate::interrupts::timer_tick();
    }
}

const NO_TICK: u64 = u64::MAX;

pub fn stop_ticks() {
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(NO_TICK, Ordering::Relaxed);
    ARMED[cpu].store(NO_TICK, Ordering::Relaxed);
    set_compare(NO_TICK);
}

pub fn resume_ticks() {
    let cpu = super::cpu();
    if NEXT_TICK[cpu].load(Ordering::Relaxed) != NO_TICK {
        return;
    }
    let next = counter() + INTERVAL.load(Ordering::Relaxed);
    NEXT_TICK[cpu].store(next, Ordering::Relaxed);
    if next < ARMED[cpu].load(Ordering::Relaxed) {
        ARMED[cpu].store(next, Ordering::Relaxed);
        set_compare(next);
    }
}

pub fn wake_by(at: u64) {
    let cpu = super::cpu();
    if at < ARMED[cpu].load(Ordering::Relaxed) {
        ARMED[cpu].store(at, Ordering::Relaxed);
        set_compare(at);
    }
}
