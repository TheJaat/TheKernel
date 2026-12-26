//! The CPU's thermal sensors (K243) on SPARC64: none read, as on AArch64
//! (arch/aarch64/thermal.rs) - QEMU's sun4u has no thermal zones and
//! no sensor. The same answers as LoongArch's, for `thermals` (power-2).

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
