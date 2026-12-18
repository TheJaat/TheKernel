//! The CPU's energy counters (K247) on LoongArch: none, as on AArch64
//! (arch/aarch64/energy.rs) - no architectural counter, and QEMU's
//! `virt` has no meter. Written at night-b12's merge: `energies` (power-2)
//! calls these on every CPU the kernel is built for, and the LoongArch
//! port (batch 7) came in after power-2 was written.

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

/// Never asked for: no P-state table is taken here (perf-loop-1; added
/// at night-b14's merge, as AArch64's).
pub fn set_perf_ctl(_control: u32) {}
