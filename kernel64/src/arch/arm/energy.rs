//! The CPU's energy counters (K247) on ARMv7-A: none, as on AArch64
//! (arch/aarch64/energy.rs) - no architectural counter, and QEMU's
//! `virt` has no meter (k175-armv7-1, as RISC-V's).

use kernel64::energy::{Cpuid, Source};

pub fn cpuid() -> Cpuid {
    Cpuid::default()
}

/// Never asked for: `source` is always None here (see `energies`).
pub fn read(_source: Source) -> (u64, u64, u64) {
    (0, 0, 0)
}

pub fn set_hwp(_epp: u8, _max: u32) {}

/// No HWP here (energy-cap-1's share is of nothing).
pub fn hwp_highest() -> u32 {
    0
}

/// Never asked for: no P-state table is taken here (perf-loop-1).
pub fn set_perf_ctl(_control: u32) {}
