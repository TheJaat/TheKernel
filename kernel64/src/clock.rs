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

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch;
// Nanoseconds from counts by abi::timepage's multiply and shift
// (spawn-fast-1's second round), on every CPU: it was x * 10^9 / hz,
// in u128 on 64-bit CPUs and from u64 pieces on 32-bit ones (K175,
// k175-4), whose u128 division is a long routine. A multiply has no
// such routine on 64-bit CPUs, and a short one on 32-bit ones; only
// setting a timer (`counter_at`) still divides.

const NANOS: u64 = 1_000_000_000;

/// The counter when time started: when `start` was called.
static START: AtomicU64 = AtomicU64::new(0);
/// The counter's rate, 0 until `start`.
static HZ: AtomicU64 = AtomicU64::new(0);
/// `abi::timepage::factor(HZ)`, set before HZ (spawn-fast-1's second
/// round): nanoseconds are counted by a multiply and a shift - the time
/// page's sum, so a program's reading and the kernel's agree - not a
/// 128-bit division at every reading.
static MULT: AtomicU64 = AtomicU64::new(0);
static SHIFT: AtomicU64 = AtomicU64::new(0);
/// The time of day at the start, in nanoseconds since 1970 - from the
/// real-time clock, or 0 if there was none, which makes the "date"
/// the time since boot in January 1970, as it was before.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// A slew under way (K156, ntp-slew-1, `kernel64::slew`): SLEW_TOTAL
/// nanoseconds (an i64's bits) taken in slowly from MONOTONIC's
/// SLEW_START on. EPOCH, SLEW_TOTAL and SLEW_START change together,
/// under TIME_SEQ - a sequence lock: odd while one is changing them, a
/// reader reads again if it changed while it read - so a reading never
/// mixes an old start with a new total, which could put the clock back.
static SLEW_TOTAL: AtomicU64 = AtomicU64::new(0);
static SLEW_START: AtomicU64 = AtomicU64::new(0);
static TIME_SEQ: AtomicU64 = AtomicU64::new(0);

/// EPOCH, SLEW_TOTAL and SLEW_START changed together by `change` (given
/// MONOTONIC now and the time of day now, slew and all), alone: other
/// changers wait, and interrupts are off meanwhile, so no reader on this
/// CPU waits for a change that cannot end.
fn change_time(change: impl FnOnce(u64, u64) -> (u64, i64, u64)) {
    let were_enabled = arch::disable_interrupts();
    let seq = loop {
        let seq = TIME_SEQ.load(Ordering::Relaxed);
        if seq % 2 == 0 && TIME_SEQ.compare_exchange(seq, seq + 1, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            break seq;
        }
        core::hint::spin_loop();
    };
    core::sync::atomic::fence(Ordering::Release);
    let mono = monotonic();
    let (epoch, total, start) = (EPOCH.load(Ordering::Relaxed), SLEW_TOTAL.load(Ordering::Relaxed) as i64, SLEW_START.load(Ordering::Relaxed));
    let (epoch, total, start) = change(mono, day(epoch, total, start, mono));
    EPOCH.store(epoch, Ordering::Relaxed);
    SLEW_TOTAL.store(total as u64, Ordering::Relaxed);
    SLEW_START.store(start, Ordering::Relaxed);
    TIME_SEQ.store(seq + 2, Ordering::Release);
    // Programs' readings follow (spawn-fast-1): after TIME_SEQ is even
    // again, which `page_line` waits for, and before interrupts are let
    // in - preempted between the two, programs would read the old line
    // for as long as this thread waited, and a slew replaced by one the
    // other way (the new line meets the old one only at this instant)
    // would put their time of day back by the rates' difference over
    // that wait (review of spawn-fast-1).
    crate::timepage::publish();
    arch::restore_interrupts(were_enabled);
}

/// The time of day at MONOTONIC `mono`, from the three: the time page's
/// sum (abi::timepage, spawn-fast-1), so a program's reading there and
/// CLOCK's agree.
fn day(epoch: u64, total: i64, start: u64, mono: u64) -> u64 {
    abi::timepage::day(epoch, total, start, mono)
}

/// Starts the clock: now is 0 since boot, and `rtc` - seconds since
/// 1970, if the machine's real-time clock said - is the time of day.
/// Called once on the boot CPU, just before its timer interrupts
/// start: the ticks count from here.
pub fn start(rtc: Option<u64>) {
    START.store(arch::clock(), Ordering::Relaxed);
    if let Some(seconds) = rtc {
        EPOCH.store(seconds * NANOS, Ordering::Relaxed);
    }
    let hz = arch::clock_hz();
    let (mult, shift) = abi::timepage::factor(hz);
    MULT.store(mult, Ordering::Relaxed);
    SHIFT.store(shift, Ordering::Relaxed);
    HZ.store(hz, Ordering::Release);
    crate::timepage::publish();
}

pub fn started() -> bool {
    HZ.load(Ordering::Acquire) != 0
}

/// The counter's rate as refined after boot (tsc-2), once: from then on
/// time is `REBASED_NS` at counter `REBASED_AT`, counted on at
/// `REFINED_HZ`. Set once, before `REFINED` says so (Release); a reader
/// that sees `REFINED` (Acquire) sees all three. No lock, so an
/// interrupt or NMI that reads the clock while the rate changes never
/// waits: it reads the old rate or the new one, and both give the same
/// time at the moment of the change.
static REFINED: AtomicBool = AtomicBool::new(false);
static REFINED_HZ: AtomicU64 = AtomicU64::new(0);
static REFINED_MULT: AtomicU64 = AtomicU64::new(0);
static REFINED_SHIFT: AtomicU64 = AtomicU64::new(0);
static REBASED_AT: AtomicU64 = AtomicU64::new(0);
static REBASED_NS: AtomicU64 = AtomicU64::new(0);

/// The clock's line at the moment.
#[derive(Clone, Copy)]
struct Line {
    /// The counter where it starts, and the nanoseconds there.
    at: u64,
    ns: u64,
    /// The rate, and `abi::timepage::factor` of it.
    hz: u64,
    mult: u64,
    shift: u64,
}

impl Line {
    /// The nanoseconds `counts` past `at` make.
    fn scale(&self, counts: u64) -> u64 {
        abi::timepage::scale(counts, self.mult, self.shift)
    }
}

fn line() -> Line {
    if REFINED.load(Ordering::Acquire) {
        Line {
            at: REBASED_AT.load(Ordering::Relaxed),
            ns: REBASED_NS.load(Ordering::Relaxed),
            hz: REFINED_HZ.load(Ordering::Relaxed),
            mult: REFINED_MULT.load(Ordering::Relaxed),
            shift: REFINED_SHIFT.load(Ordering::Relaxed),
        }
    } else {
        let hz = HZ.load(Ordering::Acquire);
        Line { at: START.load(Ordering::Relaxed), ns: 0, hz, mult: MULT.load(Ordering::Relaxed), shift: SHIFT.load(Ordering::Relaxed) }
    }
}

/// Sets the refined line's rate and its factor - before REFINED says so,
/// or, on a resume, with the only CPU's interrupts off.
fn set_refined_rate(hz: u64) {
    let (mult, shift) = abi::timepage::factor(hz);
    REFINED_HZ.store(hz, Ordering::Relaxed);
    REFINED_MULT.store(mult, Ordering::Relaxed);
    REFINED_SHIFT.store(shift, Ordering::Relaxed);
}

/// Nanoseconds since `start`; 0 before it.
/// After a resume (K245, power-4): the counter under the clock is the
/// new boot's, so the clock is set to go on from `ns`, where it was when
/// the snapshot was made - sleeps and deadlines keep their meaning.
/// The clock is moved by the rebased line, whether the rate was refined
/// or not: from `START`, "now less the snapshot's time" goes below zero
/// on a new boot younger than the snapshot - it wrapped, the clock read
/// 0 until the counter caught up, the tick count (which only rises)
/// seemed stopped, and every sleeper, fs's too, stood still; and with
/// the rate refined, the clock reads the rebased line, so moving `START`
/// alone did nothing (hibernate-user64, k245-user-1: made at 104 s,
/// resumed by a boot of about 60 s; hibernate64 made its image at 9 s,
/// so it never saw this). Called with interrupts off, on the only CPU.
pub fn resume_at(ns: u64) {
    let hz = line().hz;
    REBASED_AT.store(arch::clock(), Ordering::Relaxed);
    REBASED_NS.store(ns, Ordering::Relaxed);
    set_refined_rate(hz);
    REFINED.store(true, Ordering::Release);
    // The time page's line too (spawn-fast-1): a program's reading begun
    // before the snapshot starts over (abi::timepage's read rule).
    crate::timepage::publish();
}

pub fn monotonic() -> u64 {
    let line = line();
    if line.hz == 0 {
        return 0;
    }
    // Never behind the line's start: a CPU whose counter read a little
    // before the rebase (another CPU's counter, or a read begun before
    // it) gets the rebase's time, not a wrapped one.
    let counted = arch::clock().saturating_sub(line.at);
    // A 64 x 64 multiply into 128 bits, and a shift: the time page's
    // sum (abi::timepage::scale), to a nanosecond of counted * 10^9 / hz.
    line.ns.wrapping_add(line.scale(counted))
}

/// The counter's value at `ns` nanoseconds since `start`: what a timer is
/// set to, to interrupt then. u64::MAX before the clock starts - no time
/// can be reached yet.
pub fn counter_at(ns: u64) -> u64 {
    let line = line();
    if line.hz == 0 {
        return u64::MAX;
    }
    // The first count `monotonic` reads as `ns` or later.
    line.at.saturating_add(abi::timepage::counts_for(ns.saturating_sub(line.ns), line.mult, line.shift))
}

/// The counter's rate, better known now than at boot (tsc-2): time goes
/// on from this moment at `hz`, with no jump - only its pace changes.
/// Once; false (and nothing changed) if it was done already or the clock
/// has not started.
pub fn refine_rate(hz: u64) -> bool {
    if !started() || hz == 0 || REFINED.load(Ordering::Acquire) {
        return false;
    }
    let were_enabled = arch::disable_interrupts();
    let at = arch::clock();
    let old = line();
    let ns = old.ns.wrapping_add(old.scale(at.saturating_sub(old.at)));
    REBASED_AT.store(at, Ordering::Relaxed);
    REBASED_NS.store(ns, Ordering::Relaxed);
    set_refined_rate(hz);
    REFINED.store(true, Ordering::Release);
    arch::restore_interrupts(were_enabled);
    crate::timepage::publish();
    true
}

/// The time of day, in nanoseconds since 1 January 1970 UTC.
/// The time of day is `nanoseconds` since 1970 from now on (K156):
/// MONOTONIC goes on as it was; REALTIME jumps.
pub fn set_realtime(nanoseconds: u64) {
    // Any slew under way ends: the time is this now.
    change_time(|mono, _| (nanoseconds.saturating_sub(mono), 0, mono));
}

/// The time of day moved by `offset_ns` (K156, ntp-slew-1): slewed when
/// small (`kernel64::slew::how`), so it never goes back, else stepped.
/// A slew under way is replaced: the offset was measured against the
/// clock as it is now, slew and all. Returns how it was taken in.
pub fn adjust_realtime(offset_ns: i64) -> kernel64::slew::How {
    let how = kernel64::slew::how(offset_ns);
    change_time(|mono, now| {
        // Now as it reads at this instant is the new slew's start; the
        // rest of the old one is not taken (the offset includes it).
        let epoch = now.saturating_sub(mono);
        match how {
            kernel64::slew::How::Slew => (epoch, offset_ns, mono),
            kernel64::slew::How::Step => (now.saturating_add_signed(offset_ns).saturating_sub(mono), 0, mono),
        }
    });
    how
}

/// The clock's line and the time of day's three, as the time page holds
/// them (spawn-fast-1, abi::timepage), `counter` the way programs read
/// the counter: EPOCH and the slew read while nothing changed them.
/// Unlike `realtime`, never given up on: what it reads goes on to every
/// program, so a torn one must never be taken. It cannot wait for ever:
/// it is called (timepage::publish) only from threads and the resume,
/// never from an interrupt that may have stopped a change on its own
/// CPU, and a change on another ends without waiting for it.
pub fn page_line(counter: u64) -> abi::timepage::Line {
    let Line { at, ns, hz, mult, shift } = line();
    let (epoch, slew_total, slew_start) = loop {
        let seq = TIME_SEQ.load(Ordering::Acquire);
        let three = (EPOCH.load(Ordering::Relaxed), SLEW_TOTAL.load(Ordering::Relaxed) as i64, SLEW_START.load(Ordering::Relaxed));
        core::sync::atomic::fence(Ordering::Acquire);
        if seq % 2 == 0 && TIME_SEQ.load(Ordering::Relaxed) == seq {
            break three;
        }
        core::hint::spin_loop();
    };
    abi::timepage::Line { counter, at, ns, hz, epoch, slew_total, slew_start, mult, shift }
}

pub fn realtime() -> u64 {
    // A reading taken while nothing changed the three. Bounded: a reader
    // that interrupted a change on its own CPU (an NMI's log line) would
    // wait for ever - after many tries it takes what it read.
    let mut tries = 0u32;
    loop {
        let seq = TIME_SEQ.load(Ordering::Acquire);
        let (epoch, total, start) = (EPOCH.load(Ordering::Relaxed), SLEW_TOTAL.load(Ordering::Relaxed) as i64, SLEW_START.load(Ordering::Relaxed));
        core::sync::atomic::fence(Ordering::Acquire);
        let same = seq % 2 == 0 && TIME_SEQ.load(Ordering::Relaxed) == seq;
        tries += 1;
        if same || tries > 10_000 {
            return day(epoch, total, start, monotonic());
        }
        core::hint::spin_loop();
    }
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
