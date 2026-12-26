//! Device interrupts moved off a PC CPU going offline, and home again
//! (K256, k256-offline-1): the plan, apart from the hardware.
//!
//! A CPU switched off on the PC is in INIT's wait for a SIPI: a message
//! sent to it then is lost. So before it goes, every device interrupt
//! that names it is pointed at a CPU still online - in the IOMMU's
//! remapping entries where remapping is on (VT-d's or AMD-Vi's: the
//! kernel's tables), else in the MSI and MSI-X entries the kernel itself
//! wrote into the devices (devices.rs writes every message; no driver
//! does). What was already on its way to it, pending in its local
//! APIC's IRR, is sent on to the new CPU (`pending`). When it comes
//! back, the interrupts whose home it is go home.
//!
//! Every interrupt has a home: the CPU its message was made for (K79:
//! MSI-X entry n on CPU n, round the CPUs). Where it goes is a function
//! of its home and of the CPUs online alone (`target`), so a message
//! made while a CPU is offline names the same CPU a move would have
//! given it, and a second CPU going offline or one coming back moves
//! only what must move (`plan`).

use alloc::vec::Vec;

use crate::smp::CpuSet;

/// Where a device interrupt whose home is CPU `home` goes while the CPUs
/// in `online` take interrupts: its home, if online; else one of them,
/// the (home mod how many)th in order - so the interrupts of an offline
/// CPU spread over the others, not all onto CPU 0, and the answer is
/// the same for the same set. CPU 0 never goes offline (it keeps the
/// time), so the set is never empty; if it were, 0.
pub fn target(home: usize, online: &CpuSet) -> usize {
    if online.contains(home) {
        return home;
    }
    let count = online.len();
    if count == 0 {
        return 0;
    }
    online.iter().nth(home % count).unwrap_or(0)
}

/// A device interrupt where the kernel keeps it - an MSI or MSI-X entry
/// of a device, or an IOMMU's remapping entry: its vector, and the
/// (xAPIC) id of the CPU it names now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub vector: u8,
    pub apic: u8,
}

/// The moves: for each interrupt found whose vector is a device line's
/// (`home_of` says its home; None for any other vector, which is left
/// as it is), the APIC id it must name now, where that is not the one
/// it names. Each as (its index in `found`, the new APIC id). A target
/// with no APIC id known (`apic_of` None) is not moved.
pub fn plan(found: &[Found], home_of: impl Fn(u8) -> Option<usize>, online: &CpuSet, apic_of: impl Fn(usize) -> Option<u8>) -> Vec<(usize, u8)> {
    found
        .iter()
        .enumerate()
        .filter_map(|(index, found)| {
            let home = home_of(found.vector)?;
            let want = apic_of(target(home, online))?;
            (want != found.apic).then_some((index, want))
        })
        .collect()
}

/// An MSI address in the compatibility format (0xFEEx_xxxx, bit 4
/// clear): the CPU it names, bits 19:12 (physical destination). None
/// for a remappable one (it names an IOMMU entry, not a CPU) or one
/// outside the window.
pub fn msi_destination(address: u64) -> Option<u8> {
    (address & 0xFFF0_0000 == 0xFEE0_0000 && address >> 32 == 0 && address & 1 << 4 == 0).then_some((address >> 12) as u8)
}

/// The same address naming the CPU whose APIC id is `apic` instead:
/// only the destination changes (the vector is in the data, and the
/// same on every CPU). None where `msi_destination` is None.
pub fn msi_with_destination(address: u64, apic: u8) -> Option<u64> {
    msi_destination(address)?;
    Some(address & !0xF_F000 | u64::from(apic) << 12)
}

/// VT-d's interrupt remapping entry, its low 64 bits (the high ones say
/// the source and stay): present (bit 0), the vector (23:16), the
/// destination (xAPIC: bits 47:40).
pub mod vtd {
    pub fn present(low: u64) -> bool {
        low & 1 != 0
    }
    pub fn vector(low: u64) -> u8 {
        (low >> 16) as u8
    }
    pub fn destination(low: u64) -> u8 {
        (low >> 40) as u8
    }
    /// The same entry to `apic`: one 64-bit word, written in one store,
    /// so the unit never reads half of it.
    pub fn with_destination(low: u64, apic: u8) -> u64 {
        low & !(0xFFFF_FFFF << 32) | u64::from(apic) << 40
    }
}

/// AMD-Vi's interrupt remapping entry (32 bits): RemapEn (bit 0), the
/// destination (15:8), the vector (23:16).
pub mod amd {
    pub fn present(entry: u32) -> bool {
        entry & 1 != 0
    }
    pub fn vector(entry: u32) -> u8 {
        (entry >> 16) as u8
    }
    pub fn destination(entry: u32) -> u8 {
        (entry >> 8) as u8
    }
    pub fn with_destination(entry: u32, apic: u8) -> u32 {
        entry & !0xFF00 | u32::from(apic) << 8
    }
}

/// What the CPU going off does with each vector pending in its local
/// APIC (its IRR, read with interrupts masked, the last thing before it
/// stops): a device line's is sent on to the CPU its interrupt goes to
/// now; a TLB request is answered there and then (its asker may be
/// waiting); anything else - a poke to choose again, its own timer -
/// means nothing once it is off, and is let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    SendOn { vector: u8, apic: u8 },
    Answer,
    LetGo(u8),
}

/// The vectors set in an IRR (eight 32-bit words, vector v at word
/// v / 32, bit v % 32), lowest first.
pub fn set_vectors(irr: &[u32; 8]) -> Vec<u8> {
    (0..=255u8).filter(|&v| irr[usize::from(v / 32)] & 1 << (v % 32) != 0).collect()
}

/// For each vector pending: what to do (`Pending`). `home_of` as for
/// `plan`; `tlb` is the TLB request's vector. A device line whose
/// target has no APIC id known is let go - never seen: a CPU that took
/// interrupts has one.
pub fn pending(irr: &[u32; 8], home_of: impl Fn(u8) -> Option<usize>, tlb: u8, online: &CpuSet, apic_of: impl Fn(usize) -> Option<u8>) -> Vec<Pending> {
    set_vectors(irr)
        .into_iter()
        .map(|vector| {
            if vector == tlb {
                return Pending::Answer;
            }
            match home_of(vector).and_then(|home| apic_of(target(home, online))) {
                Some(apic) => Pending::SendOn { vector, apic },
                None => Pending::LetGo(vector),
            }
        })
        .collect()
}

/// I/O APIC redirection entries (low, high) that would deliver to the
/// CPU whose APIC id is `apic`: routed (a vector set), in the old format
/// (not remappable: bit 16 of the high half clear), naming it - masked
/// ones too, since a line masked now is unmasked when its driver waits
/// again. How many. (The kernel routes every wired line to the boot
/// CPU, which never leaves; one found here keeps a CPU from being
/// switched off rather than lose its interrupt.)
pub fn io_apic_entries_naming(entries: &[(u32, u32)], apic: u8) -> usize {
    entries.iter().filter(|&&(low, high)| low & 0xFF != 0 && high & 1 << 16 == 0 && (high >> 24) as u8 == apic).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(cpus: &[usize]) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for &cpu in cpus {
            set.insert(cpu);
        }
        set
    }

    #[test]
    fn an_interrupt_goes_home_when_online_and_spreads_when_not() {
        let all = set(&[0, 1, 2, 3]);
        for home in 0..4 {
            assert_eq!(target(home, &all), home);
        }
        // CPU 1 off: its interrupts go to one of 0, 2, 3 - and the
        // others stay home.
        let without_1 = set(&[0, 2, 3]);
        assert_eq!(target(1, &without_1), 2, "the (1 mod 3)th online CPU");
        assert_eq!(target(0, &without_1), 0);
        assert_eq!(target(3, &without_1), 3);
        // Several offline: spread, never onto an offline one.
        let only_0_and_3 = set(&[0, 3]);
        for home in 0..8 {
            let at = target(home, &only_0_and_3);
            assert!(only_0_and_3.contains(at), "home {home} sent to offline CPU {at}");
        }
        assert_ne!(target(1, &only_0_and_3), target(2, &only_0_and_3), "two offline CPUs' interrupts all on one");
        // A home past the CPUs there are (an MSI-X entry number round
        // the CPUs is never that, but the plan must not care).
        assert_eq!(target(9, &set(&[0, 1])), 1);
        assert_eq!(target(5, &CpuSet::EMPTY), 0);
    }

    /// APIC ids unlike the kernel's numbers, as on a real machine.
    fn apic_of(cpu: usize) -> Option<u8> {
        [Some(0), Some(2), Some(4), Some(6)].get(cpu).copied().flatten()
    }
    /// Vectors 0x30.. are device lines; line n's home is n mod 4.
    fn home_of(vector: u8) -> Option<usize> {
        (0x30..0x60).contains(&vector).then(|| usize::from(vector - 0x30) % 4)
    }

    #[test]
    fn the_plan_moves_every_interrupt_naming_the_leaving_cpu_and_nothing_else() {
        // Lines 0..8, each at its home's APIC id.
        let found: Vec<Found> = (0..8u8).map(|n| Found { vector: 0x30 + n, apic: apic_of(usize::from(n) % 4).unwrap() }).collect();
        assert!(plan(&found, home_of, &set(&[0, 1, 2, 3]), apic_of).is_empty(), "nothing moves with every CPU online");
        let moves = plan(&found, home_of, &set(&[0, 2, 3]), apic_of);
        // Lines 1 and 5 (home CPU 1, APIC 2) go to CPU 2 (APIC 4).
        assert_eq!(moves, [(1, 4), (5, 4)]);
        // After the move, nothing names APIC 2.
        let mut after = found.clone();
        for &(index, apic) in &moves {
            after[index].apic = apic;
        }
        assert!(after.iter().all(|f| f.apic != 2));
        assert!(plan(&after, home_of, &set(&[0, 2, 3]), apic_of).is_empty(), "moved twice");
        // Back: they go home, and only they.
        assert_eq!(plan(&after, home_of, &set(&[0, 1, 2, 3]), apic_of), [(1, 2), (5, 2)]);
    }

    #[test]
    fn a_second_cpu_going_moves_what_it_was_lent_too() {
        let found: Vec<Found> = (0..8u8).map(|n| Found { vector: 0x30 + n, apic: apic_of(usize::from(n) % 4).unwrap() }).collect();
        let mut now = found.clone();
        for (index, apic) in plan(&now, home_of, &set(&[0, 2, 3]), apic_of) {
            now[index].apic = apic;
        }
        // CPU 2 goes too: its own lines (2, 6) and CPU 1's it held.
        let online = set(&[0, 3]);
        for (index, apic) in plan(&now, home_of, &online, apic_of) {
            now[index].apic = apic;
        }
        assert!(now.iter().all(|f| f.apic == 0 || f.apic == 6), "an interrupt names an offline CPU: {now:?}");
    }

    #[test]
    fn vectors_that_are_no_device_line_are_left_where_they_are() {
        // The IOMMU's own fault vector, an I/O APIC input's entry for
        // the keyboard - not device lines: never moved by the plan.
        let found = [Found { vector: 0xE0, apic: 2 }, Found { vector: 0x21, apic: 2 }, Found { vector: 0x31, apic: 2 }];
        assert_eq!(plan(&found, home_of, &set(&[0, 2, 3]), apic_of), [(2, 4)]);
    }

    #[test]
    fn a_target_without_an_apic_id_is_not_moved_to() {
        let found = [Found { vector: 0x31, apic: 2 }];
        assert!(plan(&found, home_of, &set(&[0, 2]), |cpu| if cpu == 2 { None } else { apic_of(cpu) }).is_empty());
    }

    #[test]
    fn msi_addresses_change_their_destination_only() {
        let (address, _) = crate::pci::msi_message(2, 0x31);
        assert_eq!(msi_destination(address), Some(2));
        let moved = msi_with_destination(address, 5).unwrap();
        assert_eq!(moved, crate::pci::msi_message(5, 0x31).0, "the old destination cleared");
        assert_eq!(msi_destination(moved), Some(5));
        // Bits outside the destination kept (redirection hint, mode).
        assert_eq!(msi_with_destination(0xFEE0_200C, 0xFF), Some(0xFEEF_F00C));
        // A remappable message names an IOMMU entry: not a CPU's.
        let (remapped, _) = crate::vtd::remapped_message(5);
        assert_eq!(msi_destination(remapped), None);
        assert_eq!(msi_with_destination(remapped, 6), None);
        assert_eq!(msi_destination(0x1_FEE0_2000), None, "above 4 GiB");
        assert_eq!(msi_destination(0xFED0_2000), None, "outside the window");
    }

    #[test]
    fn remapping_entries_change_their_destination_only() {
        let [low, high] = crate::vtd::interrupt_entry(2, 0x31, false, crate::pci::Source::Exact(0x18));
        assert!(vtd::present(low));
        assert_eq!((vtd::vector(low), vtd::destination(low)), (0x31, 2));
        let moved = vtd::with_destination(low, 6);
        assert_eq!([moved, high], crate::vtd::interrupt_entry(6, 0x31, false, crate::pci::Source::Exact(0x18)));
        let level = crate::vtd::interrupt_entry(2, 0x40, true, crate::pci::Source::Exact(0x18))[0];
        assert_eq!(vtd::with_destination(level, 4), crate::vtd::interrupt_entry(4, 0x40, true, crate::pci::Source::Exact(0x18))[0]);

        let entry = crate::amdvi::interrupt_entry(2, 0x31);
        assert!(amd::present(entry));
        assert_eq!((amd::vector(entry), amd::destination(entry)), (0x31, 2));
        assert_eq!(amd::with_destination(entry, 6), crate::amdvi::interrupt_entry(6, 0x31));
        assert!(!amd::present(0));
    }

    #[test]
    fn what_is_pending_on_the_leaving_cpu_is_sent_on_answered_or_let_go() {
        let mut irr = [0u32; 8];
        for v in [0x31u8, 0x35, 0x3A, 0xF0, 0xF1, 0xEF] {
            irr[usize::from(v / 32)] |= 1 << (v % 32);
        }
        assert_eq!(set_vectors(&irr), [0x31, 0x35, 0x3A, 0xEF, 0xF0, 0xF1]);
        let online = set(&[0, 2, 3]);
        let what = pending(&irr, home_of, 0xF1, &online, apic_of);
        assert_eq!(
            what,
            [
                // Line 1 (home 1, offline) to CPU 2; line 5 too; line 10
                // (home 2) home.
                Pending::SendOn { vector: 0x31, apic: 4 },
                Pending::SendOn { vector: 0x35, apic: 4 },
                Pending::SendOn { vector: 0x3A, apic: 4 },
                Pending::LetGo(0xEF),
                Pending::LetGo(0xF0),
                Pending::Answer,
            ]
        );
        // Every device line pending is sent on: none dropped.
        let sent = what.iter().filter(|p| matches!(p, Pending::SendOn { .. })).count();
        assert_eq!(sent, set_vectors(&irr).iter().filter(|&&v| home_of(v).is_some()).count());
        assert!(pending(&[0; 8], home_of, 0xF1, &online, apic_of).is_empty());
    }

    #[test]
    fn io_apic_entries_naming_a_cpu_are_counted_masked_or_not() {
        let entries = [
            (0x0001_0000, 0),               // never routed: the mask bit only
            (0x31, 2 << 24),                // to APIC 2
            (0x0001_0032, 2 << 24),         // to APIC 2, masked
            (0x33, 0),                      // to APIC 0
            (0x34, 1 << 16 | 2 << 24),      // remappable format: names an entry
        ];
        assert_eq!(io_apic_entries_naming(&entries, 2), 2);
        assert_eq!(io_apic_entries_naming(&entries, 0), 1);
        assert_eq!(io_apic_entries_naming(&entries, 6), 0);
    }
}
