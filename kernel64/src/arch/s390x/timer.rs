//! The timer: the TOD clock and each CPU's clock comparator. The TOD
//! clock steps 4096 times a microsecond (bit 51 is the microsecond),
//! the same on every CPU; the clock comparator raises an external
//! interruption (code 0x1004) while the clock is past it, if control
//! register 0's clock-comparator subclass bit lets it in. "While": the
//! condition stays until the comparator is set later, which every
//! interruption here does.
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is AArch64's
//! and RISC-V's (timer.rs there), with the same shared arithmetic
//! (kernel64::gic): the comparator is an absolute time, as theirs.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::s390x::{cr0, CLOCK_HZ};
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The TOD clock, now (`stckf`: fast, not unique across CPUs - a
/// counter, which is all the kernel asks).
pub fn counter() -> u64 {
    let mut value = 0u64;
    // SAFETY: stores the clock in `value`.
    unsafe { asm!("stckf 0({})", in(reg_addr) &raw mut value, options(nostack)) };
    value
}

pub fn frequency() -> u64 {
    CLOCK_HZ
}

pub fn milliseconds_since(earlier: u64) -> u64 {
    milliseconds(counter().wrapping_sub(earlier), CLOCK_HZ)
}

pub fn interrupts_taken() -> &'static AtomicU64 {
    &TAKEN
}

/// Starts the timer interrupting `HZ` times a second.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init() {
    let interval = tick_interval(CLOCK_HZ, HZ).expect("the TOD clock's rate makes ticks");
    INTERVAL.store(interval, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    unsafe { start_here() };
}

/// Starts this CPU's ticks and lets its clock comparator in (control
/// register 0); the PSW's external bit still decides whether any is
/// taken.
///
/// # Safety
/// After `init`; on this CPU, once, interrupts masked.
pub unsafe fn start_here() {
    let first = counter() + INTERVAL.load(Ordering::Relaxed);
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
    super::control_set(0, cr0::CLOCK_COMPARATOR);
}

/// The comparator interrupts once the clock passes `at` (at once if it
/// has), or never for `NO_TICK`.
fn set_compare(at: u64) {
    // SAFETY: this CPU's own comparator, from `at`'s place.
    unsafe { asm!("sckc 0({})", in(reg_addr) &raw const at, options(nostack)) };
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
