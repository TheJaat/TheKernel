//! The timer: CP0's Count and Compare, one pair per CPU. Count goes up
//! at a fixed rate (half the core's clock on most cores); when it equals
//! Compare, the timer interrupt (IP7, Cause.TI) is raised, and stays
//! until Compare is written again. Both are 32 bits, so the kernel's
//! 64-bit counter is Count extended (`kernel64::mips64::extend_count`),
//! read at least once each tick - and while no tick is wanted, Compare
//! is still set half a turn ahead, so that a long idle cannot lose a
//! wrap.
//!
//! No register says Count's rate: it is measured at boot against Malta's
//! i8254, or loongson3-virt's Goldfish clock (`rate_from_cpu`), 50 ms.
//!
//! The ticking itself - a tick every 1/HZ, late ones counted, a
//! sleeper's time sooner, no ticks while idle (K24, K72) - is AArch64's,
//! RISC-V's and LoongArch's (timer.rs there), with the same shared
//! arithmetic (kernel64::gic).

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::gic::{after_interrupt, milliseconds, tick_interval};
use kernel64::mips64::{compare_after, compare_passed, count_hz, extend_count, interrupt, status, ISA_IO, PIT_CHANNEL0, PIT_COMMAND, UNCACHED_WINDOW};
use kernel64::smp::MAX_CPUS;

use crate::interrupts::HZ;

static TAKEN: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
static NEXT_TICK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static ARMED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Each CPU's last 64-bit counter value.
static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

fn count() -> u32 {
    let value: u64;
    // SAFETY: reading Count changes nothing.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $9", ".set pop", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as u32
}

/// The counter, now: Count extended to 64 bits.
pub fn counter() -> u64 {
    let were_enabled = super::disable_interrupts();
    let last = &LAST[super::cpu()];
    let now = extend_count(last.load(Ordering::Relaxed), count());
    last.store(now, Ordering::Relaxed);
    super::restore_interrupts(were_enabled);
    now
}

/// An i8254 port, through Malta's ISA window (uncached).
fn pit(port: u64) -> *mut u8 {
    (UNCACHED_WINDOW + ISA_IO + port) as *mut u8
}

/// Channel 0's count now (latched, then read low and high).
fn pit_count() -> u16 {
    // SAFETY: the i8254's command and channel 0 ports.
    unsafe {
        pit(PIT_COMMAND).write_volatile(0x00);
        let low = pit(PIT_CHANNEL0).read_volatile();
        let high = pit(PIT_CHANNEL0).read_volatile();
        u16::from(low) | u16::from(high) << 8
    }
}

/// Count's rate, measured: on Malta against its i8254 - channel 0
/// counting down from 65535 (mode 2, which reloads), Count read as 59659
/// of its ticks pass, 50 ms; on loongson3-virt (k173-8), which has no
/// i8254, against the Goldfish clock's nanoseconds, 50 ms of them.
pub fn rate_from_cpu() -> u64 {
    if super::loongson::on() {
        return super::loongson::count_rate(count);
    }
    const PIT_TICKS: u64 = 59_659;
    let were_enabled = super::disable_interrupts();
    // SAFETY: channel 0, low then high byte, mode 2, binary; the count
    // 0 (65536). Nothing else drives the i8254 here.
    unsafe {
        pit(PIT_COMMAND).write_volatile(0x34);
        pit(PIT_CHANNEL0).write_volatile(0);
        pit(PIT_CHANNEL0).write_volatile(0);
    }
    let mut previous = pit_count();
    let start = count();
    let mut passed = 0u64;
    let mut reads = 0u64;
    while passed < PIT_TICKS && reads < 100_000_000 {
        let now = pit_count();
        passed += u64::from(previous.wrapping_sub(now));
        previous = now;
        reads += 1;
    }
    let counted = u64::from(count().wrapping_sub(start));
    super::restore_interrupts(were_enabled);
    if passed < PIT_TICKS {
        return 0;
    }
    count_hz(counted, passed)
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

/// Starts the timer interrupting `HZ` times a second, Count running at
/// `frequency`.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked.
pub unsafe fn init(frequency: u64) {
    let interval = tick_interval(frequency, HZ)
        .unwrap_or_else(|| panic!("Count runs at {frequency} Hz: cannot make {HZ} ticks a second of that"));
    FREQUENCY.store(frequency, Ordering::Relaxed);
    INTERVAL.store(interval, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    unsafe { start_here() };
}

/// Starts this CPU's ticks and lets its timer interrupt in (Status.IM7);
/// Status.IE still decides whether any is taken.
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
    unsafe { super::let_in(interrupt::TIMER << status::IM_SHIFT) };
}

/// The timer interrupts when the counter reaches `at` (soon, if it has),
/// or - for `NO_TICK` - half a turn of Count from now, so that the
/// counter is still read before Count wraps. Writing Compare clears a
/// pending interrupt.
///
/// If Count has already passed the value written - the CPU was held
/// between the read and the write - the interrupt would wait a whole
/// turn of Count (10.7 s at 400 MHz), so it is written again, nearer
/// (k173-8: QEMU runs loongson3-virt's CPUs one at a time, and a CPU
/// can be held for another's whole slice; CPU 0 then went 10.7 s
/// without a tick, and the threads' preemption check failed).
fn set_compare(at: u64) {
    let now = counter();
    let mut ticks = if at == NO_TICK { u64::MAX } else { at.saturating_sub(now) };
    let mut base = now;
    loop {
        let compare = compare_after(base, ticks);
        // SAFETY: this CPU's own timer.
        unsafe { asm!(".set push", ".set noat", "mtc0 {}, $11", "ehb", ".set pop", in(reg) compare as u64, options(nomem, nostack, preserves_flags)) };
        if !compare_passed(compare, count()) {
            return;
        }
        // Passed: due now - as soon as can be.
        MISSED.fetch_add(1, Ordering::Relaxed);
        base = counter();
        ticks = 0;
    }
}

/// Compares written again because Count had passed them (`set_compare`).
pub static MISSED: AtomicU64 = AtomicU64::new(0);

pub fn on_interrupt() {
    let cpu = super::cpu();
    // With no tick wanted (NO_TICK), nothing has passed, and Compare is
    // set half a turn ahead again: the counter's keeping.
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
