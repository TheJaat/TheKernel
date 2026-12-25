//! The timer on ARMv7-A (K175, k175-armv7-1): the generic timer's
//! virtual counter and compare value (CNTVCT, CNTV_CVAL, CNTV_CTL), the
//! same timer as AArch64's, reached through cp15 instead of system
//! registers. Its interrupt is private to each CPU (PPI 27 on QEMU's
//! `virt`, as the tree says). The ticking - a tick every 1/HZ, late ones
//! counted, no ticks while idle - is AArch64's and RISC-V's, with the
//! same shared arithmetic (kernel64::gic).

use core::arch::asm;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static INTERRUPT: AtomicU32 = AtomicU32::new(0);

/// The virtual counter, now (CNTVCT, a 64-bit read). The isb keeps it
/// from being read early.
pub fn counter() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: reading the counter changes nothing.
    unsafe { asm!("isb", "mrrc p15, 1, {}, {}, c14", out(reg) low, out(reg) high, options(nomem, nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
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

/// The timer's interrupt number (a PPI).
pub fn interrupt() -> u32 {
    INTERRUPT.load(Ordering::Relaxed)
}

/// CNTFRQ: what the firmware (or QEMU) set as the counter's rate.
fn read_frequency() -> u64 {
    let value: u32;
    // SAFETY: reading a register.
    unsafe { asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) value, options(nomem, nostack, preserves_flags)) };
    u64::from(value)
}

/// Starts the timer interrupting `HZ` times a second; returns the rate.
///
/// # Safety
/// Once, on the boot CPU, after the GIC, interrupts masked.
pub unsafe fn init(interrupt: u32) -> u64 {
    let frequency = read_frequency();
    let interval = tick_interval(frequency, HZ)
        .unwrap_or_else(|| panic!("CNTFRQ says the timer runs at {frequency} Hz: cannot make {HZ} ticks a second of that"));
    FREQUENCY.store(frequency, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    INTERRUPT.store(interrupt, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    unsafe { start_here() };
    frequency
}

/// This CPU's ticks, and its timer's interrupt let in at the GIC.
///
/// # Safety
/// After `init`; on this CPU, once, interrupts masked.
pub unsafe fn start_here() {
    let first = counter() + INTERVAL.load(Ordering::Relaxed);
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
    // SAFETY: CNTV_CTL: enabled, not masked.
    unsafe { asm!("mcr p15, 0, {}, c14, c3, 1", "isb", in(reg) 1u32, options(nostack, preserves_flags)) };
    super::gic::enable(interrupt());
}

/// The timer interrupts when the counter reaches `at` (CNTV_CVAL).
fn set_compare(at: u64) {
    // SAFETY: this CPU's compare register.
    unsafe { asm!("mcrr p15, 3, {}, {}, c14", "isb", in(reg) at as u32, in(reg) (at >> 32) as u32, options(nostack, preserves_flags)) };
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
