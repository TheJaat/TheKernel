//! The CPU's energy counters (K247) on i686: none read yet - x86_64's
//! RAPL MSRs are the same in 32-bit mode, and come with the PC drivers
//! (k175-5b-2). As LoongArch's until then.

use kernel64::energy::{Cpuid, Source};

pub fn cpuid() -> Cpuid {
    Cpuid::default()
}

/// Never asked for: `source` is always None here (see `energies`).
pub fn read(_source: Source) -> (u64, u64, u64) {
    (0, 0, 0)
}

pub fn set_hwp(_epp: u8, _max: u32) {}

pub fn hwp_highest() -> u32 {
    0
}

pub fn set_perf_ctl(_control: u32) {}
