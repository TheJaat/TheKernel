//! The timer: every RISC-V hart has a counter, `time`, running at the
//! rate the tree gives (`timebase-frequency`, 10 MHz on QEMU's `virt`),
//! and a compare value; when `time` reaches it, the timer interrupt is
//! raised - this hart's own.
//!
//! Where the compare value lives depends on the CPU. With the Sstc
//! extension it is a supervisor register, `stimecmp`, written directly.
//! Without, it is machine mode's, and the firmware sets it (`sbi::
//! set_timer`, a trap per change). The kernel asks the tree which.
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is AArch64's
//! (timer.rs there), with the same shared arithmetic (kernel64::gic).

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::riscv64::interrupt;
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
/// Whether `stimecmp` is there (Sstc), or the firmware must be asked.
static SSTC: AtomicBool = AtomicBool::new(false);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The counter, now (`rdtime`: the `time` register, 0xC01).
pub fn counter() -> u64 {
    let value: u64;
    // SAFETY: reading the counter changes nothing.
    unsafe { asm!("csrr {}, 0xc01", out(reg) value, options(nomem, nostack, preserves_flags)) };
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

/// Whether the compare value is the CPU's own (Sstc).
pub fn sstc() -> bool {
    SSTC.load(Ordering::Relaxed)
}

/// Starts the timer interrupting `HZ` times a second, the counter
/// running at `frequency`.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init(frequency: u64, sstc: bool) {
    let interval = tick_interval(frequency, HZ)
        .unwrap_or_else(|| panic!("the tree says the timer runs at {frequency} Hz: cannot make {HZ} ticks a second of that"));
    FREQUENCY.store(frequency, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    SSTC.store(sstc, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    unsafe { start_here() };
}

/// Starts this hart's ticks and lets its timer interrupt in.
///
/// # Safety
/// After `init`; on this CPU, once, interrupts masked.
pub unsafe fn start_here() {
    let first = counter() + INTERVAL.load(Ordering::Relaxed);
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
    // SAFETY: only lets the timer's interrupt in; sstatus.SIE still
    // decides whether any is taken.
    unsafe { asm!("csrs sie, {}", in(reg) interrupt::TIMER, options(nomem, nostack)) };
}

/// The timer interrupts when the counter reaches `at`, and stops asking
/// once the compare value is in the future again.
fn set_compare(at: u64) {
    if SSTC.load(Ordering::Relaxed) {
        // SAFETY: this hart's own compare register (stimecmp, 0x14D).
        unsafe { asm!("csrw 0x14d, {}", in(reg) at, options(nomem, nostack)) };
    } else {
        super::sbi::set_timer(at);
    }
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
