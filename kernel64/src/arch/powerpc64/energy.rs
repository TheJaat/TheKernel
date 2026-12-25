//! The CPU's energy counters (K247) on PowerPC64: none, as on AArch64 - no
//! architectural counter the kernel reads, and QEMU has no meter.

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
