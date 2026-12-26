//! The CPU's thermal sensors (K243) on ARMv7-A: none read, as on AArch64
//! (arch/aarch64/thermal.rs) - QEMU's `virt` has no thermal zones and
//! no sensor (k175-armv7-1, as RISC-V's).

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
