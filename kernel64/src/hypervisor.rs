//! What a hypervisor says about the machine it pretends to be.
//!
//! A CPU running under a hypervisor sets CPUID leaf 1's ECX bit 31
//! ("hypervisor present"), and answers leaves from 0x4000_0000 with
//! the hypervisor's own information: leaf 0x4000_0000 gives the highest
//! such leaf (EAX) and a 12-byte name (EBX, ECX, EDX) - "VMwareVMware",
//! "KVMKVMKVM\0\0\0", "Microsoft Hv", "TCGTCGTCGTCG".
//!
//! Each hypervisor numbers the leaves after that its own way. VMware's
//! 0x4000_0010 is "timing information": the TSC's frequency (EAX) and
//! the local APIC timer's input clock (EBX), in kHz. KVM and QEMU give
//! the same leaf when asked to (`-cpu ...,vmware-cpuid-freq=on`).
//!
//! This module only decodes; the CPUID instruction itself is the
//! kernel's (`arch::x86_64::apic::stated_frequencies`), so the decoding
//! can be tested on the host with the answers real hypervisors give.

/// The leaf with the frequencies.
pub const TIMING_LEAF: u32 = 0x4000_0010;

/// CPUID leaf 1, ECX: running under a hypervisor.
pub const HYPERVISOR_PRESENT: u32 = 1 << 31;

/// The hypervisors known to mean "timing information" by leaf
/// 0x4000_0010.
const TIMING_VENDORS: [&[u8; 12]; 3] = [b"VMwareVMware", b"KVMKVMKVM\0\0\0", b"TCGTCGTCGTCG"];

/// One CPUID answer: EAX, EBX, ECX, EDX.
#[derive(Clone, Copy, Debug)]
pub struct Answer {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// The hypervisor's name, from leaf 0x4000_0000's answer.
pub fn vendor(top: Answer) -> [u8; 12] {
    let mut name = [0u8; 12];
    name[0..4].copy_from_slice(&top.ebx.to_le_bytes());
    name[4..8].copy_from_slice(&top.ecx.to_le_bytes());
    name[8..12].copy_from_slice(&top.edx.to_le_bytes());
    name
}

/// Whether to ask leaf 0x4000_0010 at all: a hypervisor is there, it
/// is one that means timing by it, and it has that many leaves.
/// `leaf1_ecx` is leaf 1's ECX, `top` leaf 0x4000_0000's answer.
pub fn has_timing(leaf1_ecx: u32, top: Answer) -> bool {
    leaf1_ecx & HYPERVISOR_PRESENT != 0 && top.eax >= TIMING_LEAF && TIMING_VENDORS.contains(&&vendor(top))
}

/// (TSC Hz, APIC timer input clock Hz) from leaf 0x4000_0010's answer,
/// or None when they make no sense: a leaf of zeros (KVM without the
/// option), a TSC outside 10 MHz - 100 GHz, an APIC clock under 1 MHz
/// or not slower than the TSC.
pub fn timing(answer: Answer) -> Option<(u64, u64)> {
    let (tsc_khz, bus_khz) = (u64::from(answer.eax), u64::from(answer.ebx));
    let sane = (10_000..100_000_000).contains(&tsc_khz) && bus_khz >= 1_000 && bus_khz < tsc_khz;
    sane.then_some((tsc_khz * 1000, bus_khz * 1000))
}

/// KVM's own leaf of features (tsc-2): EAX bit 3 says the guest may
/// register a pvclock page through `MSR_KVM_SYSTEM_TIME_NEW` ("kvmclock",
/// `KVM_FEATURE_CLOCKSOURCE2`). KVM fills the page with the scale it uses
/// itself to turn the TSC into nanoseconds - from the host's own
/// knowledge of the TSC's rate, to the kHz - so the rate read off it is
/// the one the host keeps time by, not one measured through VM exits.
pub const KVM_FEATURES_LEAF: u32 = 0x4000_0001;
pub const KVM_FEATURE_CLOCKSOURCE2: u32 = 1 << 3;
pub const MSR_KVM_SYSTEM_TIME_NEW: u32 = 0x4b56_4d01;
/// The page's flags: the TSC is stable (the same rate and count on every
/// vCPU), so one CPU's scale is everybody's.
pub const PVCLOCK_TSC_STABLE: u8 = 1 << 0;
pub const KVM_VENDOR: &[u8; 12] = b"KVMKVMKVM\0\0\0";

/// KVM's paravirtual end of interrupt (K252, sched-28), EAX bit 6 of
/// its leaf of features. Each vCPU may give KVM a zeroed 4-byte word
/// (`MSR_KVM_PV_EOI_EN`: its physical address, bit 0 to enable). When
/// KVM injects an interrupt whose end needs no write to the APIC, it
/// sets the word's bit 0; the interrupt's end then clears the bit - in
/// one instruction, as KVM may change it at any instruction boundary -
/// instead of writing the APIC's EOI register, a VM exit (3.6 µs on
/// this PC's nested KVM: every interrupt paid it). Writing the APIC
/// anyway is always correct (KVM's documentation, msr.rst).
pub const KVM_FEATURE_PV_EOI: u32 = 1 << 6;
pub const MSR_KVM_PV_EOI_EN: u32 = 0x4b56_4d04;

/// Whether KVM offers its paravirtual end of interrupt: a hypervisor
/// present, it is KVM, and its leaf of features has the bit.
pub fn has_pv_eoi(leaf1_ecx: u32, top: Answer, features: Answer) -> bool {
    leaf1_ecx & HYPERVISOR_PRESENT != 0 && &vendor(top) == KVM_VENDOR && top.eax >= KVM_FEATURES_LEAF && features.eax & KVM_FEATURE_PV_EOI != 0
}

/// Whether the hypervisor is KVM (K252, k252-wake-1): a hypervisor
/// present, and its name KVM's. Under KVM a halted vCPU is woken by the
/// host - a VM exit for whoever sends the interrupt and a wake-up of the
/// vCPU's thread, 30-47 us on this PC's nested KVM - so an idle CPU may
/// poll a while before it halts (`kvm_dedicated` says when). TCG names
/// itself apart ("TCGTCGTCGTCG") and is left out: its vCPUs share the
/// host's CPUs with the emulation, and a spinning one only slows the
/// others.
pub fn is_kvm(leaf1_ecx: u32, top: Answer) -> bool {
    leaf1_ecx & HYPERVISOR_PRESENT != 0 && &vendor(top) == KVM_VENDOR
}

/// KVM's hint that each vCPU has a host CPU of its own (K252,
/// k252-wake-1): EDX bit 0 of its leaf of features, KVM_HINTS_REALTIME
/// (QEMU's `kvm-hint-dedicated=on`, or `-overcommit cpu-pm=on`). Only
/// then is a guest's poll before the halt worth it - Linux's guest
/// haltpoll asks for the same hint. On a host whose CPUs are shared, a
/// vCPU that spins competes with the host's other work, and may wait for
/// the host's scheduler when its wake-up comes, where a halted vCPU is
/// woken at once.
pub const KVM_HINTS_REALTIME: u32 = 1 << 0;

/// Whether KVM says each vCPU has a host CPU of its own: KVM, and its
/// leaf of features has the hint.
pub fn kvm_dedicated(leaf1_ecx: u32, top: Answer, features: Answer) -> bool {
    is_kvm(leaf1_ecx, top) && top.eax >= KVM_FEATURES_LEAF && features.edx & KVM_HINTS_REALTIME != 0
}

/// Whether KVM offers kvmclock: a hypervisor present, it is KVM, and its
/// leaf of features has the new clock source.
pub fn has_kvmclock(leaf1_ecx: u32, top: Answer, features: Answer) -> bool {
    leaf1_ecx & HYPERVISOR_PRESENT != 0
        && &vendor(top) == KVM_VENDOR
        && top.eax >= KVM_FEATURES_LEAF
        && features.eax & KVM_FEATURE_CLOCKSOURCE2 != 0
}

/// The TSC's rate from a pvclock page's scale: nanoseconds are
/// `((tsc << shift) * mul) >> 32` (a right shift when `shift` is
/// negative), so the TSC counts `10^9 * 2^32 / mul` per second, shifted
/// the other way. Linux's `pvclock_tsc_khz` does the same in kHz. None
/// for a scale that gives no sane rate (10 MHz to 100 GHz).
pub fn pvclock_tsc_hz(mul: u32, shift: i8) -> Option<u64> {
    if mul == 0 || !(-31..=31).contains(&shift) {
        return None;
    }
    let mut hz = (1_000_000_000u128 << 32) / u128::from(mul);
    if shift < 0 {
        hz <<= -shift;
    } else {
        hz >>= shift;
    }
    let hz = u64::try_from(hz).ok()?;
    (10_000_000..100_000_000_000).contains(&hz).then_some(hz)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &[u8; 12], highest: u32) -> Answer {
        let word = |n: usize| u32::from_le_bytes([name[n], name[n + 1], name[n + 2], name[n + 3]]);
        Answer { eax: highest, ebx: word(0), ecx: word(4), edx: word(8) }
    }

    #[test]
    fn vmware_is_believed() {
        // VMware Workstation on a 3.07 GHz host: highest leaf
        // 0x4000_0010, the bus clock VMware always states, 65 MHz.
        let top = named(b"VMwareVMware", 0x4000_0010);
        assert_eq!(&vendor(top), b"VMwareVMware");
        assert!(has_timing(HYPERVISOR_PRESENT, top));
        let leaf = Answer { eax: 3_075_000, ebx: 65_000, ecx: 0, edx: 0 };
        assert_eq!(timing(leaf), Some((3_075_000_000, 65_000_000)));
    }

    #[test]
    fn others_are_not_asked() {
        // No hypervisor bit; Hyper-V (its 0x4000_0010 means something
        // else); a VMware too old to have the leaf; KVM is fine.
        assert!(!has_timing(0, named(b"VMwareVMware", 0x4000_0010)));
        assert!(!has_timing(HYPERVISOR_PRESENT, named(b"Microsoft Hv", 0x4000_0010)));
        assert!(!has_timing(HYPERVISOR_PRESENT, named(b"VMwareVMware", 0x4000_0001)));
        assert!(has_timing(HYPERVISOR_PRESENT, named(b"KVMKVMKVM\0\0\0", 0x4000_0010)));
    }

    #[test]
    fn nonsense_is_refused() {
        let leaf = |eax, ebx| Answer { eax, ebx, ecx: 0, edx: 0 };
        assert_eq!(timing(leaf(0, 0)), None); // KVM without vmware-cpuid-freq
        assert_eq!(timing(leaf(5_000, 1_000)), None); // a 5 MHz TSC
        assert_eq!(timing(leaf(3_000_000, 500)), None); // a 0.5 MHz bus
        assert_eq!(timing(leaf(3_000_000, 3_000_000)), None); // bus = TSC
        assert_eq!(timing(leaf(2_000_000, 1_000_000)), Some((2_000_000_000, 1_000_000_000)));
    }
    #[test]
    fn kvm_only_by_its_name_with_the_hypervisor_bit() {
        assert!(is_kvm(HYPERVISOR_PRESENT, named(b"KVMKVMKVM\0\0\0", 0x4000_0001)));
        assert!(!is_kvm(0, named(b"KVMKVMKVM\0\0\0", 0x4000_0001)), "no hypervisor bit");
        assert!(!is_kvm(HYPERVISOR_PRESENT, named(b"TCGTCGTCGTCG", 0x4000_0001)), "QEMU's emulator");
        assert!(!is_kvm(HYPERVISOR_PRESENT, named(b"VMwareVMware", 0x4000_0010)));
        assert!(!is_kvm(HYPERVISOR_PRESENT, named(b"Microsoft Hv", 0x4000_000b)));
    }

    #[test]
    fn dedicated_vcpus_only_by_kvms_hint() {
        let kvm = named(b"KVMKVMKVM\0\0\0", 0x4000_0001);
        let hint = Answer { eax: 0, ebx: 0, ecx: 0, edx: KVM_HINTS_REALTIME };
        let none = Answer { eax: 0x7fff, ebx: 0, ecx: 0, edx: 0 };
        assert!(kvm_dedicated(HYPERVISOR_PRESENT, kvm, hint));
        assert!(!kvm_dedicated(HYPERVISOR_PRESENT, kvm, none), "KVM without the hint: shared host CPUs");
        assert!(!kvm_dedicated(HYPERVISOR_PRESENT, named(b"KVMKVMKVM\0\0\0", 0x4000_0000), hint), "no leaf of features");
        assert!(!kvm_dedicated(HYPERVISOR_PRESENT, named(b"TCGTCGTCGTCG", 0x4000_0001), hint), "another hypervisor's same bit");
        assert!(!kvm_dedicated(0, kvm, hint), "no hypervisor bit");
    }

    #[test]
    fn kvm_pv_eoi_only_where_kvm_offers_it() {
        let features = |eax| Answer { eax, ebx: 0, ecx: 0, edx: 0 };
        let kvm = named(KVM_VENDOR, KVM_FEATURES_LEAF);
        // A KVM offering kvmclock (bits 0, 3), PV EOI (6) and others.
        assert!(has_pv_eoi(HYPERVISOR_PRESENT, kvm, features(0x0100_7efb)));
        assert!(!has_pv_eoi(HYPERVISOR_PRESENT, kvm, features(0x0100_7efb & !KVM_FEATURE_PV_EOI)));
        // No hypervisor bit; another hypervisor with the same bit set;
        // a KVM without its leaf of features.
        assert!(!has_pv_eoi(0, kvm, features(KVM_FEATURE_PV_EOI)));
        assert!(!has_pv_eoi(HYPERVISOR_PRESENT, named(b"Microsoft Hv", KVM_FEATURES_LEAF), features(KVM_FEATURE_PV_EOI)));
        assert!(!has_pv_eoi(HYPERVISOR_PRESENT, named(KVM_VENDOR, 0x4000_0000), features(KVM_FEATURE_PV_EOI)));
    }

    #[test]
    fn kvmclock_rate() {
        // This PC's host: 2918.4 MHz, which KVM scales with shift -1 and
        // mul = 2^32 * 10^9 / (2918.4 MHz / 2) (Linux's kvm_get_time_scale).
        let mul = ((1_000_000_000u128 << 32) / 1_459_200_000) as u32;
        let hz = pvclock_tsc_hz(mul, -1).unwrap();
        assert!(hz.abs_diff(2_918_400_000) < 10, "{hz}");
        // A slow TSC: 800 MHz scaled up, shift +1.
        let mul = ((1_000_000_000u128 << 32) / 1_600_000_000) as u32;
        assert!(pvclock_tsc_hz(mul, 1).unwrap().abs_diff(800_000_000) < 10);
        assert_eq!(pvclock_tsc_hz(0, 0), None);
        assert_eq!(pvclock_tsc_hz(1, 0), None); // 4e18 Hz: not a clock
        // Offered only by KVM, and only with the feature bit.
        let top = named(b"KVMKVMKVM\0\0\0", 0x4000_0001);
        let yes = Answer { eax: KVM_FEATURE_CLOCKSOURCE2, ebx: 0, ecx: 0, edx: 0 };
        let no = Answer { eax: 0, ..yes };
        assert!(has_kvmclock(HYPERVISOR_PRESENT, top, yes));
        assert!(!has_kvmclock(HYPERVISOR_PRESENT, top, no));
        assert!(!has_kvmclock(0, top, yes));
        assert!(!has_kvmclock(HYPERVISOR_PRESENT, named(b"VMwareVMware", 0x4000_0010), yes));
    }
}
