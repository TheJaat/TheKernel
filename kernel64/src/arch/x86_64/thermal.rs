//! The CPU's thermal sensors (K243), x86's: which there are (CPUID leaf
//! 6), TjMax, and the status MSRs read on the CPU that calls. The
//! decoding is `kernel64::thermal`'s, tested on the host.

use crate::irqlock::IrqLock;
use core::arch::x86_64::__cpuid;
use kernel64::pci::{Address, ConfigSpace};
use kernel64::thermal;

/// What this machine has.
#[derive(Clone, Copy, Default)]
pub struct Sensors {
    /// AMD's sensor (m7-power-1, K243), where the CPU and the bridge it
    /// is read through are AMD's: where, the range bit's meaning, and
    /// the brand's Tctl offset. `core` and `package` are then false.
    pub amd: Option<(thermal::AmdSensor, u8)>,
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
    let amd_vendor = (leaf0.ebx, leaf0.edx, leaf0.ecx) == (u32::from_le_bytes(*b"Auth"), u32::from_le_bytes(*b"enti"), u32::from_le_bytes(*b"cAMD"))
        || (leaf0.ebx, leaf0.edx, leaf0.ecx) == (u32::from_le_bytes(*b"Hygo"), u32::from_le_bytes(*b"nGen"), u32::from_le_bytes(*b"uine"));
    if amd_vendor && leaf0.eax >= 1 {
        return amd_sensors();
    }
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
    Sensors { core, package, tj_max, amd: None }
}

/// The PCI functions AMD's registers are read through.
const ROOT: Address = Address { bus: 0, device: 0, function: 0 };
const NORTHBRIDGE: Address = Address { bus: 0, device: 0x18, function: 3 };

/// The SMN index/data pair is two accesses: kept together.
static SMN: IrqLock<()> = IrqLock::new(());

/// AMD's sensor (m7-power-1, K243): the family's register, read only
/// where the function it is read through is AMD's - KVM and QEMU give
/// an AMD CPU on Intel's q35 or i440FX, whose 00:00.0 offset 0x60 is
/// another register (q35's PCIEXBAR), and no 00:18.3. TjMax is AMD's
/// limit for the family (`thermal::amd_limit`).
fn amd_sensors() -> Sensors {
    let (family, model) = thermal::family_model(__cpuid(1).eax);
    let limit = thermal::amd_limit(family);
    let none = Sensors { tj_max: limit, ..Sensors::default() };
    let Some(sensor) = thermal::amd_sensor(family, model) else { return none };
    let through = match sensor {
        thermal::AmdSensor::Northbridge => NORTHBRIDGE,
        thermal::AmdSensor::Smn { .. } => ROOT,
    };
    if (super::pci::Ports.read32(through, 0) & 0xFFFF) as u16 != thermal::AMD_VENDOR {
        return none;
    }
    let offset = thermal::tctl_offset(family, core::str::from_utf8(&brand()).unwrap_or("").trim_end_matches('\0'));
    Sensors { amd: Some((sensor, offset)), tj_max: limit, ..Sensors::default() }
}

/// CPUID's brand string (leaves 0x80000002-4), or zeroes.
fn brand() -> [u8; 48] {
    let mut out = [0u8; 48];
    if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
        for (n, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let r = __cpuid(leaf);
            for (i, word) in [r.eax, r.ebx, r.ecx, r.edx].iter().enumerate() {
                out[n * 16 + i * 4..n * 16 + i * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
    }
    out
}

/// AMD's register's value (`thermal::amd_celsius` decodes it). Only
/// where `sensors().amd` said it.
pub fn amd_value(sensor: thermal::AmdSensor) -> u32 {
    let mut ports = super::pci::Ports;
    match sensor {
        thermal::AmdSensor::Northbridge => ports.read32(NORTHBRIDGE, thermal::AMD_NB_REPORTED_TEMP),
        thermal::AmdSensor::Smn { address, .. } => {
            let _pair = SMN.lock();
            ports.write32(ROOT, thermal::AMD_SMN_INDEX, address);
            ports.read32(ROOT, thermal::AMD_SMN_DATA)
        }
    }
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
