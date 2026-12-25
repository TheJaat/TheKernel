//! The clock and the timer on i686. The counter is the TSC (`rdtsc`
//! works the same in 32-bit mode); its rate - measured against the PIT
//! or read from CPUID, as x86_64's tscrate does - and the ticks are
//! k175-5b's. Until then the rate is 0, which callers read as "no
//! clock", and asking for a tick stops with a k175-5b panic.

use core::arch::asm;

use super::k175_5b;

/// The time-stamp counter.
pub fn counter() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: rdtsc only reads the counter into edx:eax.
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
}

/// The counter's rate: not measured yet.
pub fn frequency() -> u64 {
    0
}

pub fn wake_by(_at: u64) {
    k175_5b!("the timer's interrupt")
}

pub fn stop_ticks() {}

pub fn resume_ticks() {}
