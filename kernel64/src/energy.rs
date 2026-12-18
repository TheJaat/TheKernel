//! Measuring power (K247) and the power profile's CPU side (K246):
//! what the CPU's energy counters say, decoded, and which CPUs have
//! them - no machine in it, tested on the host. The kernel's side,
//! reading the MSRs once a second, is `energies` (and the arch's
//! `energy`).
//!
//! **RAPL** (Running Average Power Limit): Intel's CPUs since Sandy
//! Bridge, and AMD's since Zen, count the energy they use in MSRs -
//! the whole package's, and the cores' (Intel's "PP0"; AMD's per core)
//! - in units the CPU says in a unit MSR (bits 12:8: the energy unit is
//! 1/2^n joules, 2^-14 J = 61 µJ on most Intel CPUs, 2^-16 on AMD's).
//! Each counter is 32 bits and wraps: at a package's 100 W, in about
//! 43 minutes at 2^-16 J, so it is read once a second and the
//! differences added up.
//!
//! **Where there is none:** Intel says no CPUID bit for RAPL - it is
//! known by the CPU's model (`intel_has_rapl`, the list Linux's
//! `intel_rapl` driver keeps); AMD says it in CPUID 0x80000007 EDX
//! bit 14. An MSR that is not there faults, so none is read unless one
//! of those says it is. Under a hypervisor (CPUID leaf 1 ECX bit 31)
//! nothing is read either: QEMU's emulated CPUs have no such MSR (a
//! fault), and KVM answers Intel's with zeros (it lets a guest read
//! them, for Windows, and counts nothing) - so a virtual machine's
//! answer is "no counters: a virtual machine", said, not a fault and
//! not a 0 W reading.
//!
//! **HWP** (Intel's hardware P-states, Skylake on; CPUID leaf 6 EAX
//! bit 7, its energy/performance preference bit 10): the CPU chooses
//! its own speed, guided by an "energy-performance preference" from 0
//! (performance) to 255 (energy) in IA32_HWP_REQUEST. The power
//! profile (K246) sets that preference - the one CPU speed policy a
//! kernel can give without a frequency table (ACPI's `_PSS`: K157).

/// MSR numbers.
pub const MSR_RAPL_POWER_UNIT: u32 = 0x606;
pub const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
pub const MSR_PP0_ENERGY_STATUS: u32 = 0x639;
pub const AMD_RAPL_POWER_UNIT: u32 = 0xc001_0299;
pub const AMD_CORE_ENERGY_STATUS: u32 = 0xc001_029a;
pub const AMD_PKG_ENERGY_STATUS: u32 = 0xc001_029b;
pub const IA32_PM_ENABLE: u32 = 0x770;
pub const IA32_HWP_REQUEST: u32 = 0x774;

/// Whose counters these are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    None(Absent),
    Intel,
    Amd,
}

/// Why there are no counters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Absent {
    /// A hypervisor: QEMU, KVM, VMware - none worth reading.
    VirtualMachine,
    /// A CPU without RAPL (before Sandy Bridge or Zen, or not known).
    NotThisCpu,
    /// Not x86.
    NotX86,
}

/// What CPUID says, for `source`.
#[derive(Clone, Copy, Default, Debug)]
pub struct Cpuid {
    pub intel: bool,
    pub amd: bool,
    pub family: u32,
    pub model: u32,
    /// Leaf 1 ECX bit 31.
    pub hypervisor: bool,
    /// Leaf 0x80000007 EDX (0 where the leaf is not there).
    pub ext_power: u32,
    /// Leaf 6 EAX (0 where the leaf is not there).
    pub leaf6_eax: u32,
}

impl Cpuid {
    /// Family and model as Intel and AMD count them: the extended
    /// family added for family 15, the extended model for families 6
    /// and 15.
    pub fn from_leaf1(eax: u32) -> (u32, u32) {
        let base_family = (eax >> 8) & 0xf;
        let family = if base_family == 0xf { base_family + ((eax >> 20) & 0xff) } else { base_family };
        let model = if base_family == 6 || base_family == 0xf { ((eax >> 4) & 0xf) | ((eax >> 12) & 0xf0) } else { (eax >> 4) & 0xf };
        (family, model)
    }
}

/// Intel's family-6 models with the package and PP0 energy counters
/// (Linux's `intel_rapl_common.c`, `rapl_ids`; the Atoms without PP0
/// left out).
const INTEL_RAPL_MODELS: &[u32] = &[
    0x2a, 0x2d, 0x3a, 0x3e, // Sandy Bridge, Ivy Bridge (and their servers)
    0x3c, 0x3f, 0x45, 0x46, // Haswell
    0x3d, 0x47, 0x4f, 0x56, // Broadwell
    0x4e, 0x5e, 0x55, // Skylake
    0x8e, 0x9e, 0xa5, 0xa6, // Kaby Lake, Coffee Lake, Comet Lake
    0x66, 0x7d, 0x7e, 0x6a, 0x6c, // Cannon Lake, Ice Lake
    0x8c, 0x8d, 0xa7, // Tiger Lake, Rocket Lake
    0x97, 0x9a, 0xb7, 0xba, 0xbf, // Alder Lake, Raptor Lake
    0xaa, 0xac, 0xbd, 0xc5, 0xc6, // Meteor Lake, Lunar Lake, Arrow Lake
    0x8f, 0xcf, // Sapphire Rapids, Emerald Rapids
    0x5c, 0x7a, 0x86, 0x96, 0x9c, // Goldmont, Goldmont Plus, Tremont
];

pub fn intel_has_rapl(family: u32, model: u32) -> bool {
    family == 6 && INTEL_RAPL_MODELS.contains(&model)
}

/// Which counters to read, if any.
pub fn source(c: &Cpuid) -> Source {
    if c.hypervisor {
        Source::None(Absent::VirtualMachine)
    } else if c.intel && intel_has_rapl(c.family, c.model) {
        Source::Intel
    } else if c.amd && c.ext_power & (1 << 14) != 0 {
        Source::Amd
    } else {
        Source::None(Absent::NotThisCpu)
    }
}

/// The energy unit from the unit MSR: n, for 1/2^n J (bits 12:8). None
/// for a unit MSR of 0 (a hypervisor's) or a unit no CPU has.
pub fn energy_shift(unit_msr: u64) -> Option<u32> {
    let shift = ((unit_msr >> 8) & 0x1f) as u32;
    (unit_msr != 0 && (8..=24).contains(&shift)).then_some(shift)
}

/// A 32-bit counter read now and then, its wraps undone, kept in
/// microjoules.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Counter {
    last: Option<u32>,
    /// Energy units since the first reading (fractions kept: the
    /// microjoules are worked out from the whole).
    units: u64,
}

impl Counter {
    pub const fn new() -> Counter {
        Counter { last: None, units: 0 }
    }

    /// A reading of the MSR (its low 32 bits count); returns the units
    /// since the last reading. One wrap at most between two readings -
    /// they are a second apart, a wrap is minutes.
    pub fn see(&mut self, msr: u64) -> u64 {
        let now = msr as u32;
        let delta = match self.last {
            Some(last) => u64::from(now.wrapping_sub(last)),
            None => 0,
        };
        self.last = Some(now);
        self.units += delta;
        delta
    }

    pub fn microjoules(&self, shift: u32) -> u64 {
        to_microjoules(self.units, shift)
    }
}

/// Energy units of 1/2^shift J as microjoules.
pub fn to_microjoules(units: u64, shift: u32) -> u64 {
    ((u128::from(units) * 1_000_000) >> shift) as u64
}

/// Milliwatts from microjoules over nanoseconds.
pub fn milliwatts(microjoules: u64, nanoseconds: u64) -> u64 {
    if nanoseconds == 0 {
        return 0;
    }
    (u128::from(microjoules) * 1_000_000 / u128::from(nanoseconds)) as u64
}

/// The power profiles (K246), as the kernel keeps them: what
/// abi::energy::PROFILE_* number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Saver,
    Balanced,
    Performance,
}

impl Profile {
    pub fn from_number(n: u64) -> Option<Profile> {
        match n {
            0 => Some(Profile::Saver),
            1 => Some(Profile::Balanced),
            2 => Some(Profile::Performance),
            _ => None,
        }
    }

    pub fn number(self) -> u64 {
        match self {
            Profile::Saver => 0,
            Profile::Balanced => 1,
            Profile::Performance => 2,
        }
    }

    /// HWP's energy-performance preference for it: Linux's
    /// `power`/`balance_power`-ish 0xC0, the default 0x80, and 0.
    pub fn epp(self) -> u8 {
        match self {
            Profile::Saver => 0xc0,
            Profile::Balanced => 0x80,
            Profile::Performance => 0x00,
        }
    }
}

/// Whether the CPU chooses its own speed (HWP) and takes a preference
/// (EPP): leaf 6 EAX bits 7 and 10.
pub fn hwp(leaf6_eax: u32) -> bool {
    leaf6_eax & (1 << 7) != 0 && leaf6_eax & (1 << 10) != 0
}

/// IA32_HWP_REQUEST with the preference (bits 31:24) set to `epp`, the
/// rest as the CPU had it.
pub fn with_epp(request: u64, epp: u8) -> u64 {
    (request & !(0xff << 24)) | (u64::from(epp) << 24)
}

/// The profile in force (thermal-1): the saver while a thermal zone
/// asks for passive cooling; under `auto`, the saver on battery and
/// balanced otherwise (mains, or not known); else the one chosen.
pub fn effective(chosen: u64, auto: bool, on_battery: Option<bool>, slowed: bool) -> u64 {
    if slowed || (auto && on_battery == Some(true)) {
        abi::energy::PROFILE_SAVER
    } else if auto {
        abi::energy::PROFILE_BALANCED
    } else {
        chosen
    }
}

/// Whether the scheduler packs woken threads onto cores already awake
/// (K257, energy-pack-1; `Scheduler::set_energy_saving`): under the
/// saver profile in force - chosen, on battery under `auto`, or held
/// there by passive cooling - so that idle cores stay asleep. Otherwise
/// spread, the default: each woken thread on a core of its own.
pub fn packs(profile: u64) -> bool {
    profile == abi::energy::PROFILE_SAVER
}

#[cfg(test)]
mod tests {
    use super::*;

    /// K257: packing follows the profile in force, whatever made it so.
    #[test]
    fn woken_threads_are_packed_only_under_the_saver_profile() {
        use abi::energy::*;
        assert!(packs(effective(PROFILE_BALANCED, true, Some(true), false)), "on battery, auto");
        assert!(!packs(effective(PROFILE_BALANCED, true, Some(false), false)), "on mains, auto");
        assert!(!packs(effective(PROFILE_BALANCED, true, None, false)), "source not known: spread");
        assert!(packs(effective(PROFILE_PERFORMANCE, false, Some(false), true)), "passive cooling");
        assert!(packs(effective(PROFILE_SAVER, false, None, false)), "chosen");
        assert!(!packs(effective(PROFILE_PERFORMANCE, false, Some(true), false)), "performance chosen, on battery");
    }

    fn cpu(intel: bool, family: u32, model: u32) -> Cpuid {
        Cpuid { intel, amd: !intel, family, model, ..Cpuid::default() }
    }

    #[test]
    fn which_cpus_have_counters() {
        assert_eq!(source(&cpu(true, 6, 0x9e)), Source::Intel, "Coffee Lake");
        assert_eq!(source(&cpu(true, 6, 0xba)), Source::Intel, "Raptor Lake");
        assert_eq!(source(&cpu(true, 6, 0x1a)), Source::None(Absent::NotThisCpu), "Nehalem: none");
        assert_eq!(source(&cpu(true, 15, 0x2a)), Source::None(Absent::NotThisCpu), "a Pentium 4 is not family 6");
        let mut zen = cpu(false, 0x17, 0x71);
        assert_eq!(source(&zen), Source::None(Absent::NotThisCpu), "AMD: only with the CPUID bit");
        zen.ext_power = 1 << 14;
        assert_eq!(source(&zen), Source::Amd);
        // KVM's `-cpu host` on a Raptor Lake: the model is there, and so
        // is the hypervisor bit.
        let mut guest = cpu(true, 6, 0xba);
        guest.hypervisor = true;
        assert_eq!(source(&guest), Source::None(Absent::VirtualMachine));
    }

    #[test]
    fn family_and_model_come_with_their_extensions() {
        // Coffee Lake: family 6, model 0x9E (ext. model 9, model 0xE).
        assert_eq!(Cpuid::from_leaf1(0x0009_06ea), (6, 0x9e));
        // Zen 2: base family 0xF + extended 8 = 0x17, model 0x71.
        assert_eq!(Cpuid::from_leaf1(0x0087_0f10), (0x17, 0x71));
        // QEMU's qemu64: family 15, model 107 (6 << 4 | 0xB).
        assert_eq!(Cpuid::from_leaf1(0x0006_0fb1), (15, 0x6b));
    }

    #[test]
    fn the_energy_unit_is_bits_12_to_8() {
        // A Skylake's unit MSR: 0x000A0E03 - energy unit 14 (61 µJ).
        assert_eq!(energy_shift(0x000a_0e03), Some(14));
        // AMD's: 0x000A1003 - 16.
        assert_eq!(energy_shift(0x000a_1003), Some(16));
        assert_eq!(energy_shift(0), None, "KVM's zeros");
        assert_eq!(energy_shift(0x0000_0103), None, "a unit no CPU has");
    }

    #[test]
    fn a_counter_adds_its_differences_across_a_wrap() {
        let mut c = Counter::new();
        assert_eq!(c.see(0xffff_f000), 0, "the first reading only starts it");
        assert_eq!(c.see(0xffff_ff00), 0xf00);
        // Wrapped: 0x100 to the top, then 0x200.
        assert_eq!(c.see(0x1_0000_0200), 0x300, "the high half is not the counter's");
        assert_eq!(c.units, 0x1200);
        // 2^14 units at 2^-14 J: one joule.
        let mut j = Counter::new();
        j.see(0);
        j.see(1 << 14);
        assert_eq!(j.microjoules(14), 1_000_000);
        assert_eq!(to_microjoules(1, 14), 61, "61.03 µJ, rounded down");
        assert_eq!(milliwatts(15_000_000, 1_000_000_000), 15_000, "15 J in a second is 15 W");
        assert_eq!(milliwatts(5, 0), 0);
    }

    #[test]
    fn profiles_and_their_preferences() {
        for n in 0..3 {
            assert_eq!(Profile::from_number(n).unwrap().number(), n);
        }
        assert_eq!(Profile::from_number(3), None);
        assert!(Profile::Saver.epp() > Profile::Balanced.epp() && Profile::Balanced.epp() > Profile::Performance.epp());
        assert!(hwp(1 << 7 | 1 << 10) && !hwp(1 << 7) && !hwp(0));
        // Min 1, max 0x2A, desired 0, EPP 0x80: only the EPP byte changes.
        assert_eq!(with_epp(0x8000_2a01, 0xc0), 0xc000_2a01);
        assert_eq!(with_epp(0xffff_ffff_ffff_ffff, 0), 0xffff_ffff_00ff_ffff);
    }

    #[test]
    fn the_profile_in_force() {
        use abi::energy::{PROFILE_BALANCED as B, PROFILE_PERFORMANCE as P, PROFILE_SAVER as S};
        assert_eq!(effective(P, false, Some(true), false), P, "chosen: the source does not matter");
        assert_eq!(effective(P, true, Some(true), false), S);
        assert_eq!(effective(P, true, Some(false), false), B);
        assert_eq!(effective(P, true, None, false), B);
        assert_eq!(effective(P, false, None, true), S, "hot: the saver, whatever is chosen");
        assert_eq!(effective(B, true, Some(false), true), S);
    }

}
