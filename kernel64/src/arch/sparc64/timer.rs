//! The timer on SPARC64 (K173): the CPU's %tick counter and TICK_CMPR
//! (ASR 23). %tick counts the CPU's cycles; when its low 63 bits equal
//! TICK_CMPR's, SOFTINT's TICK_INT is set, which is interrupt level 14
//! (trap 0x4E), until cleared through CLEAR_SOFTINT (ASR 21).
//!
//! The rate is the CPU node's `clock-frequency` (OpenBIOS's device tree,
//! read at boot through the client interface: 100 MHz on QEMU's sun4u).
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is the other
//! CPUs' (timer.rs there), with the same shared arithmetic
//! (kernel64::gic).

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::sparc64::{compare_after, tick_count, SOFTINT_TICK};

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: AtomicU64 = AtomicU64::new(0);
static ARMED: AtomicU64 = AtomicU64::new(0);

/// The counter, now: %tick's 63 bits.
pub fn counter() -> u64 {
    let tick: u64;
    // SAFETY: reading %tick changes nothing.
    unsafe { asm!("rd %tick, {}", out(reg) tick, options(nomem, nostack, preserves_flags)) };
    tick_count(tick)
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

/// Starts the timer interrupting `HZ` times a second, %tick running at
/// `frequency`, and lets level 14 in (PIL 0).
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init(frequency: u64) {
    let interval = tick_interval(frequency, HZ)
        .unwrap_or_else(|| panic!("%tick runs at {frequency} Hz: cannot make {HZ} ticks a second of that"));
    FREQUENCY.store(frequency, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    let first = counter() + interval;
    NEXT_TICK.store(first, Ordering::Relaxed);
    ARMED.store(first, Ordering::Relaxed);
    set_compare(first);
    // SAFETY: every level let in; PSTATE.IE still decides.
    unsafe { asm!("wrpr %g0, 0, %pil", options(nomem, nostack, preserves_flags)) };
}

/// The timer interrupts when the counter reaches `at` (soon, if it
/// has), or - for `NO_TICK` - not at all (INT_DIS: %tick has 63 bits,
/// years of them, so nothing is lost by not waking).
fn set_compare(at: u64) {
    let value = if at == NO_TICK {
        kernel64::sparc64::TICK_INT_DIS
    } else {
        let now = counter();
        compare_after(now, at.saturating_sub(now))
    };
    // SAFETY: this CPU's own timer.
    unsafe { asm!("wr {}, 0, %asr23", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

/// The tick compare's interrupt: TICK_INT cleared, the next tick set.
pub fn on_interrupt() {
    // SAFETY: clears the tick's pending bit only.
    unsafe { asm!("wr %g0, {}, %asr21", const SOFTINT_TICK, options(nomem, nostack, preserves_flags)) };
    let (passed, next) = after_interrupt(NEXT_TICK.load(Ordering::Relaxed), counter(), INTERVAL.load(Ordering::Relaxed));
    NEXT_TICK.store(next, Ordering::Relaxed);
    ARMED.store(next, Ordering::Relaxed);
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

/// No tick interrupt any more, none pending: before the firmware runs
/// again (smp.rs's `system_power`), which would take one with its own
/// trap table.
pub fn silence() {
    // SAFETY: this CPU's own timer, and SOFTINT's pending bits cleared.
    unsafe {
        asm!(
            "wr {off}, 0, %asr23",
            "wr {all}, 0, %asr21",
            off = in(reg) kernel64::sparc64::TICK_INT_DIS,
            all = in(reg) 0x1_FFFFu64,
            options(nomem, nostack, preserves_flags),
        )
    };
}

pub fn stop_ticks() {
    NEXT_TICK.store(NO_TICK, Ordering::Relaxed);
    ARMED.store(NO_TICK, Ordering::Relaxed);
    set_compare(NO_TICK);
}

pub fn resume_ticks() {
    if NEXT_TICK.load(Ordering::Relaxed) != NO_TICK {
        return;
    }
    let next = counter() + INTERVAL.load(Ordering::Relaxed);
    NEXT_TICK.store(next, Ordering::Relaxed);
    if next < ARMED.load(Ordering::Relaxed) {
        ARMED.store(next, Ordering::Relaxed);
        set_compare(next);
    }
}

pub fn wake_by(at: u64) {
    if at < ARMED.load(Ordering::Relaxed) {
        ARMED.store(at, Ordering::Relaxed);
        set_compare(at);
    }
}
