//! The CPU's thermal sensors (K243) on LoongArch: none read, as on AArch64
//! (arch/aarch64/thermal.rs) - QEMU's `virt` has no thermal zones and
//! no sensor. Written at night-b12's merge, for `thermals` (power-2).

#[derive(Clone, Copy, Default)]
pub struct Sensors {
    pub core: bool,
    pub package: bool,
    pub tj_max: u8,
}

pub fn sensors() -> Sensors {
    Sensors::default()
}

pub fn core_status() -> u64 {
    0
}

pub fn package_status() -> u64 {
    0
}
