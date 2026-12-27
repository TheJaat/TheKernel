//! The CPU's energy counters (K247) and its speed preference (K246),
//! x86's: what CPUID says, and the MSRs read and written on the CPU
//! that calls. The decoding is `kernel64::energy`'s, tested on the host.

use core::arch::x86_64::__cpuid;
use kernel64::energy::{self, Cpuid, Source};

/// What CPUID says about this machine (every CPU of it says the same).
pub fn cpuid() -> Cpuid {
    let leaf0 = __cpuid(0);
    let vendor = (leaf0.ebx, leaf0.edx, leaf0.ecx);
    let word = |s: &[u8; 4]| u32::from_le_bytes(*s);
    let intel = vendor == (word(b"Genu"), word(b"ineI"), word(b"ntel"));
    let amd = vendor == (word(b"Auth"), word(b"enti"), word(b"cAMD"));
    let leaf1 = __cpuid(1);
    let (family, model) = Cpuid::from_leaf1(leaf1.eax);
    let leaf6_eax = if leaf0.eax >= 6 { __cpuid(6).eax } else { 0 };
    let ext_power = if __cpuid(0x8000_0000).eax >= 0x8000_0007 { __cpuid(0x8000_0007).edx } else { 0 };
    Cpuid { intel, amd, family, model, hypervisor: leaf1.ecx & (1 << 31) != 0, ext_power, leaf6_eax }
}

/// What the idle states may use (K157, idle-states-1): MONITOR/MWAIT
/// (leaf 1), the mwait sub-states per C-state and the masked-interrupt
/// break (leaf 5), ARAT (leaf 6)
/// and an invariant TSC (0x8000_0007). Checked by kernel64::idle.
pub fn idle_features() -> kernel64::idle::Features {
    let most = __cpuid(0).eax;
    let leaf1 = __cpuid(1);
    let leaf5 = if most >= 5 { Some(__cpuid(5)) } else { None };
    let substates = leaf5.map_or(0, |l| l.edx);
    // ECX bits 0 and 1: MWAIT's extensions listed, and an interrupt ends
    // it while masked - what `mwait_masked` (ECX = 1) relies on.
    let break_on_interrupt = leaf5.is_some_and(|l| l.ecx & 3 == 3);
    let arat = most >= 6 && __cpuid(6).eax & (1 << 2) != 0;
    let invariant_tsc = __cpuid(0x8000_0000).eax >= 0x8000_0007 && __cpuid(0x8000_0007).edx & (1 << 8) != 0;
    kernel64::idle::Features { monitor: leaf1.ecx & (1 << 3) != 0, substates, arat, invariant_tsc, break_on_interrupt }
}

/// The unit MSR, and the package's and the cores' counters, of
/// `source` (not None). Only where `energy::source` said so.
pub fn read(source: Source) -> (u64, u64, u64) {
    let (unit, package, cores) = match source {
        Source::Intel => (energy::MSR_RAPL_POWER_UNIT, energy::MSR_PKG_ENERGY_STATUS, energy::MSR_PP0_ENERGY_STATUS),
        Source::Amd => (energy::AMD_RAPL_POWER_UNIT, energy::AMD_PKG_ENERGY_STATUS, energy::AMD_CORE_ENERGY_STATUS),
        Source::None(_) => return (0, 0, 0),
    };
    // SAFETY: CPUID said these MSRs are there (`energy::source`), and
    // no hypervisor is between.
    unsafe { (super::mmu::read_msr(unit), super::mmu::read_msr(package), super::mmu::read_msr(cores)) }
}

/// What the speeds may use (K157, pss-2): Intel, EIST, a hypervisor
/// (leaf 1), and MSR_PLATFORM_INFO's ratios - read only on an Intel
/// CPU with EIST and no hypervisor (elsewhere it may not be there, and
/// reading it would fault). `hwp`: energies' finding.
pub fn perf_features(hwp: bool) -> kernel64::perf::Features {
    let cpu = cpuid();
    let eist = __cpuid(1).ecx & (1 << 7) != 0;
    let (ratio_min, ratio_max) = if cpu.intel && eist && !cpu.hypervisor {
        // SAFETY: an Intel CPU with EIST, no hypervisor: the MSR is
        // there (every Intel CPU with EIST since the Core 2).
        kernel64::perf::platform_ratios(unsafe { super::mmu::read_msr(kernel64::perf::MSR_PLATFORM_INFO) })
    } else {
        (0, 0)
    };
    kernel64::perf::Features { intel: cpu.intel, eist, hypervisor: cpu.hypervisor, hwp, ratio_min, ratio_max }
}

/// This CPU's speed (K157's P-states): `control`, an entry of the table
/// power handed over (perf::TABLE, checked against this CPU), into
/// IA32_PERF_CTL's low 16 bits. The rest of the MSR (bit 32, turbo's
/// disengage) is kept as the firmware left it, as Linux's acpi-cpufreq
/// does. Only where perf::TABLE has a table: Intel, EIST, no
/// hypervisor, no HWP.
pub fn set_perf_ctl(control: u32) {
    let msr = kernel64::perf::IA32_PERF_CTL;
    // SAFETY: the table was taken only where the MSR is there (above);
    // its values were checked against MSR_PLATFORM_INFO's ratios.
    unsafe { super::mmu::write_msr(msr, (super::mmu::read_msr(msr) & !0xFFFF) | u64::from(control & 0xFFFF)) }
}

/// This CPU's highest HWP ratio (IA32_HWP_CAPABILITIES' bits 7:0):
/// what the speed cap (energy-cap-1) takes its share of. Only where
/// `energy::hwp` said so (the MSR is there only then).
pub fn hwp_highest() -> u32 {
    // SAFETY: CPUID leaf 6 said HWP is there; the caller checks.
    (unsafe { super::mmu::read_msr(kernel64::perf::IA32_HWP_CAPABILITIES) } & 0xFF) as u32
}

/// This CPU's HWP request: the preference `epp`, and the maximum
/// performance in `max`'s bits 7:0 (a ratio; 0: left as it is) - with
/// kernel64::cpupower::HWP_SET_MIN, the minimum in its bits 15:8 too
/// (k157-cpu-power-1). HWP turned on first if it is off. Only where
/// `energy::hwp` said so.
pub fn set_hwp(epp: u8, max: u32) {
    // SAFETY: CPUID leaf 6 said HWP and EPP are there.
    unsafe {
        if super::mmu::read_msr(energy::IA32_PM_ENABLE) & 1 == 0 {
            super::mmu::write_msr(energy::IA32_PM_ENABLE, 1);
        }
        let mut request = energy::with_epp(super::mmu::read_msr(energy::IA32_HWP_REQUEST), epp);
        // `max`'s word (kernel64::cpupower::hwp_word, k157-cpu-power-1):
        // the maximum in bits 7:0 (0 leaves it); with HWP_SET_MIN, the
        // policy's floor in bits 15:8 - written first, never over the
        // maximum this write sets, so a cap wins over a floor.
        let (ratio, min) = (max & 0xFF, (max >> 8) & 0xFF);
        let capabilities = super::mmu::read_msr(kernel64::perf::IA32_HWP_CAPABILITIES);
        if max & kernel64::cpupower::HWP_SET_MIN != 0 {
            request = kernel64::perf::with_hwp_min(request, capabilities, min, ratio);
        }
        if ratio != 0 {
            request = kernel64::perf::with_hwp_max(request, capabilities, ratio);
        }
        super::mmu::write_msr(energy::IA32_HWP_REQUEST, request);
    }
}

/// What the throttling states may use (K157, tstates-apply-1): Intel,
/// on-demand clock modulation (leaf 1, EDX bit 22), its extended duty
/// cycle (leaf 6, EAX bit 5), a hypervisor (leaf 1). Checked by
/// kernel64::throttle.
pub fn throttle_features() -> kernel64::throttle::Features {
    let cpu = cpuid();
    let leaf1 = __cpuid(1);
    kernel64::throttle::Features { intel: cpu.intel, clock_modulation: leaf1.edx & (1 << 22) != 0, extended: cpu.leaf6_eax & (1 << 5) != 0, hypervisor: cpu.hypervisor }
}

/// This CPU's clock modulation (K157's T-states): `control`, a checked
/// entry of the table power handed over (throttle::APPLIED), into
/// IA32_CLOCK_MODULATION's low five bits; the rest of the MSR is kept.
/// Only once a table was taken: Intel, clock modulation, no hypervisor.
pub fn set_clock_modulation(control: u32) {
    let msr = kernel64::throttle::IA32_CLOCK_MODULATION;
    // SAFETY: a table was taken only where CPUID says the MSR is there
    // and no hypervisor is between (kernel64::throttle::check); its
    // values were checked against the duty cycles the CPU takes.
    unsafe { super::mmu::write_msr(msr, (super::mmu::read_msr(msr) & !0x1F) | u64::from(control & 0x1F)) }
}
