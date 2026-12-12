//! The CPU's thermal sensors (K243) on AArch64: none read yet. A real
//! board says where its sensors are in the device tree's thermal zones
//! (`thermal-zones`, each with a sensor's phandle and its trip points),
//! and each sensor is a device of its own (a SoC's TSENS, an SCMI
//! sensor) - a driver each. QEMU's `virt` machine has no thermal zones
//! and no sensor, so there is nothing here to read or test yet.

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
