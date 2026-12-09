//! The CPU's thermal sensors (K243), x86's: which there are (CPUID leaf
//! 6), TjMax, and the status MSRs read on the CPU that calls. The
//! decoding is `kernel64::thermal`'s, tested on the host.

use core::arch::x86_64::__cpuid;
use kernel64::thermal;

/// What this machine has.
#[derive(Clone, Copy, Default)]
pub struct Sensors {
    /// A digital thermal sensor in each core (IA32_THERM_STATUS).
    pub core: bool,
    /// One for the package (IA32_PACKAGE_THERM_STATUS).
    pub package: bool,
    pub tj_max: u8,
}

/// The sensors, from CPUID. Intel's only: leaf 6's bit 0 is the same on
/// AMD's CPUs, but their temperature is not in these MSRs. Reading an
/// MSR that is not there faults, so none is read that CPUID does not
/// promise - MSR_TEMPERATURE_TARGET only on family 6 from Nehalem
/// (model 0x1A) on, where Intel has always had it. QEMU's CPUs and
/// KVM's (`-cpu host` too) say no sensor: nothing is read there.
pub fn sensors() -> Sensors {
    let leaf0 = __cpuid(0);
    let intel = (leaf0.ebx, leaf0.edx, leaf0.ecx) == (u32::from_le_bytes(*b"Genu"), u32::from_le_bytes(*b"ineI"), u32::from_le_bytes(*b"ntel"));
    if !intel || leaf0.eax < 6 {
        return Sensors { tj_max: thermal::TJ_MAX_DEFAULT, ..Sensors::default() };
    }
    // Leaf 6 is within the maximum leaf, just checked.
    let (core, package) = thermal::sensors(__cpuid(6).eax);
    let leaf1 = __cpuid(1).eax;
    let family = (leaf1 >> 8) & 0xf;
    let model = ((leaf1 >> 4) & 0xf) | ((leaf1 >> 12) & 0xf0);
    let tj_max = if core && family == 6 && model >= 0x1a {
        // SAFETY: present on every family 6 CPU from model 0x1A on.
        thermal::tj_max(unsafe { super::mmu::read_msr(thermal::MSR_TEMPERATURE_TARGET) })
    } else {
        thermal::TJ_MAX_DEFAULT
    };
    Sensors { core, package, tj_max }
}

/// This CPU's core's status MSR. Only where `sensors().core`.
pub fn core_status() -> u64 {
    // SAFETY: called only where CPUID said the sensor is there.
    unsafe { super::mmu::read_msr(thermal::IA32_THERM_STATUS) }
}

/// The package's status MSR. Only where `sensors().package`.
pub fn package_status() -> u64 {
    // SAFETY: called only where CPUID said the sensor is there.
    unsafe { super::mmu::read_msr(thermal::IA32_PACKAGE_THERM_STATUS) }
}
