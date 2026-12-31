//! The timer: LoongArch's constant timer, one per CPU. It counts down
//! from the value written to TCFG at the stable counter's rate (the
//! same counter `rdtime.d` reads), raises the timer interrupt (ESTAT.IS
//! bit 11) at zero, and stops there (TCFG.Periodic left 0). The
//! interrupt stays pending until TICLR's bit 0 is written.
//!
//! The rate is not in the device tree: the CPU says it (CPUCFG words 4
//! and 5; `kernel64::loongarch64::counter_hz`).
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is AArch64's
//! and RISC-V's (timer.rs there), with the same shared arithmetic
//! (kernel64::gic). Only `set_compare` differs: a count down from now,
//! not an absolute time.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::loongarch64::{counter_hz, csr, interrupt, timer_once};
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The stable counter, now.
pub fn counter() -> u64 {
    let value: u64;
    // SAFETY: reading the counter changes nothing. (rdtime.d's second
    // register gets the counter's id: thrown away.)
    unsafe { asm!("rdtime.d {}, $zero", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// One word of the CPU's configuration (`cpucfg`).
fn cpucfg(word: u64) -> u64 {
    let value: u64;
    // SAFETY: reading the CPU's description changes nothing.
    unsafe { asm!("cpucfg {}, {}", out(reg) value, in(reg) word, options(nomem, nostack, preserves_flags)) };
    value
}

/// The counter's rate, as the CPU gives it.
pub fn rate_from_cpu() -> u64 {
    counter_hz(cpucfg(4), cpucfg(5))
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

/// Starts the timer interrupting `HZ` times a second, the counter
/// running at `frequency`.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init(frequency: u64) {
    let interval = tick_interval(frequency, HZ)
        .unwrap_or_else(|| panic!("the CPU says its counter runs at {frequency} Hz: cannot make {HZ} ticks a second of that"));
    FREQUENCY.store(frequency, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    unsafe { start_here() };
}

/// Starts this CPU's ticks and lets its timer interrupt in (ECFG.LIE
/// bit 11); CRMD.IE still decides whether any is taken.
///
/// # Safety
/// After `init`; on this CPU, once, interrupts masked.
pub unsafe fn start_here() {
    let first = counter() + INTERVAL.load(Ordering::Relaxed);
    let cpu = super::cpu();
    NEXT_TICK[cpu].store(first, Ordering::Relaxed);
    ARMED[cpu].store(first, Ordering::Relaxed);
    set_compare(first);
    // SAFETY: only lets the timer's line in.
    unsafe {
        asm!(
            // Named registers (k170-loong-1): `csrxchg` with rj = $r0 or
            // $r1 is another instruction (csrrd, csrwr), and a `reg`
            // operand may be given $ra.
            "csrxchg $t0, $t0, {ecfg}",
            inout("$t0") interrupt::TIMER => _,
            ecfg = const csr::ECFG,
            options(nomem, nostack),
        )
    };
}

/// The timer interrupts when the counter reaches `at` (at once if it
/// has), or never for `NO_TICK`. Clears a pending interrupt first: the
/// line is "the count reached zero", which stays until cleared.
fn set_compare(at: u64) {
    let config = if at == NO_TICK { 0 } else { timer_once(at.saturating_sub(counter())) };
    // SAFETY: this CPU's own timer.
    unsafe {
        asm!(
            "csrwr {one}, {ticlr}",
            "csrwr {config}, {tcfg}",
            one = inout(reg) 1u64 => _,
            config = inout(reg) config => _,
            ticlr = const csr::TICLR,
            tcfg = const csr::TCFG,
            options(nomem, nostack),
        )
    };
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
