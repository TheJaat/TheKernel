//! The CPU's energy counters (K247) on AArch64: none read yet. Arm has
//! no architectural energy counter; a board's are its power-management
//! firmware's (SCMI's power and sensor protocols, or the SoC's own
//! meters), each a driver of its own, and QEMU's `virt` has none.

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

/// Never asked for: no table is taken on AArch64 (CPPC is not read).
pub fn set_perf_ctl(_control: u32) {}
