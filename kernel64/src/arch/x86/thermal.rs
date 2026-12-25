//! The CPU's thermal sensors (K243) on i686: none read yet (x86_64's
//! MSRs, k175-5b-2). As LoongArch's until then.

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
