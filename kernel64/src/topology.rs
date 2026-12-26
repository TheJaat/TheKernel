//! What the scheduler is told about where CPUs sit (K255, K256): which
//! share a core, which share memory (a NUMA node), and which are
//! performance or efficiency cores. Read from what each architecture
//! gives - CPUID on x86, `MPIDR_EL1` on AArch64, ACPI's SRAT - with no
//! hardware touched here, so that all of it is tested on the host.

use alloc::vec::Vec;

/// A CPU's core, from its `MPIDR_EL1` (AArch64), and whether the
/// register says the lowest affinity level is hardware threads (its MT
/// bit). With MT, threads differ only in Aff0, so the core is the
/// affinity above it; without, each CPU is a core of its own and the
/// whole affinity names it.
pub fn mpidr_core(mpidr: u64) -> (u64, bool) {
    const MT: u64 = 1 << 24;
    let affinity = (mpidr & 0xFF_FFFF) | ((mpidr >> 32) & 0xFF) << 24;
    if mpidr & MT != 0 {
        (affinity >> 8, true)
    } else {
        (affinity, false)
    }
}

/// A core's kind, from CPUID leaf 0x1A's EAX bits 31:24 on a hybrid x86
/// CPU (CPUID 7's EDX bit 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreKind {
    /// A performance core ("Core").
    Performance,
    /// An efficiency core ("Atom").
    Efficiency,
    /// Not a hybrid CPU, or a kind not known.
    Unknown,
}

pub fn core_kind(leaf_1a_eax: u32) -> CoreKind {
    match leaf_1a_eax >> 24 {
        0x40 => CoreKind::Performance,
        0x20 => CoreKind::Efficiency,
        _ => CoreKind::Unknown,
    }
}

/// Where a thread that wants to finish soon should go first on a hybrid
/// CPU: performance cores, then efficiency ones (the placement policy;
/// a policy hook may later prefer efficiency cores for background work).
/// The CPUs in the order to try, given each one's kind.
pub fn performance_first(kinds: &[CoreKind]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..kinds.len()).collect();
    order.sort_by_key(|&cpu| match kinds[cpu] {
        CoreKind::Performance => 0,
        CoreKind::Unknown => 1,
        CoreKind::Efficiency => 2,
    });
    order
}

/// The big cores' capacity on a machine whose device tree gives each
/// CPU's `capacity-dmips-mhz` (K255 on AArch64): the largest, when the
/// CPUs are not all equal. None when they are, when there is no CPU,
/// or when any CPU leaves the property out - Linux then treats every
/// CPU as equal (1024, "partial information"), and so does this: a
/// tree that names some CPUs only cannot say which are the big ones.
pub fn big_capacity(capacities: &[Option<u32>]) -> Option<u32> {
    let mut known = capacities.iter().copied();
    let first = known.next()??;
    let mut big = first;
    let mut equal = true;
    for capacity in known {
        let capacity = capacity?;
        big = big.max(capacity);
        equal &= capacity == first;
    }
    (!equal).then_some(big)
}

/// A CPU's tier on a machine whose cores run at more than one speed
/// (K255): two tiers on Intel's hybrid CPUs and on big.LITTLE, three on
/// many phone chips (one or two "prime" cores, a few "mid" ones, and
/// "little" ones). What someone waits for goes to the fastest tier
/// first, background work to the slowest (`sched`'s `offer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tier {
    /// The fastest cores (a performance core, a big or prime core).
    Prime = 0,
    /// Between the fastest and the slowest.
    Mid = 1,
    /// The slowest, most efficient cores (an efficiency core, a little
    /// core).
    Little = 2,
}

impl Tier {
    /// The tier numbered `n` (`Tier as u8`); anything else is Prime, as
    /// a kind not known counts as a performance core.
    pub fn from_u8(n: u8) -> Tier {
        match n {
            1 => Tier::Mid,
            2 => Tier::Little,
            _ => Tier::Prime,
        }
    }
}

/// Each CPU's tier, from a rank per CPU in which bigger is faster: the
/// device tree's `capacity-dmips-mhz`, or the MADT GICC's efficiency
/// class (bigger is less efficient, so faster). The largest rank is
/// Prime, the smallest Little, any rank between them Mid - so two
/// ranks give Prime and Little (the two kinds as before), three or more
/// give all three tiers. None when every CPU ranks the same, when there
/// is no CPU, or when any CPU's rank is not known (Linux then treats
/// every CPU as equal, "partial information", and so does this).
pub fn tiers(ranks: &[Option<u32>]) -> Option<Vec<Tier>> {
    let known: Vec<u32> = ranks.iter().copied().collect::<Option<Vec<u32>>>()?;
    let top = *known.iter().max()?;
    let bottom = *known.iter().min()?;
    if top == bottom {
        return None;
    }
    Some(
        known
            .iter()
            .map(|&rank| {
                if rank == top {
                    Tier::Prime
                } else if rank == bottom {
                    Tier::Little
                } else {
                    Tier::Mid
                }
            })
            .collect(),
    )
}

/// Each started CPU's tier (K255 on AArch64). `listed` names the CPUs
/// the firmware describes (the device tree's `reg`, or the MADT GICC's
/// MPIDR) and `ranks` gives each one's rank as `tiers` takes it;
/// `started` is each started CPU's MPIDR, by the kernel's number for
/// it - the kernel numbers CPUs in the order they answered, not the
/// firmware's, so each is found in the list by its name, as
/// `psci::plan` named it. A started CPU the list does not name is a
/// Prime core, as an unknown kind counts as a performance core on x86.
/// None when the firmware says nothing of tiers (`tiers`).
pub fn tiers_of_started(listed: &[u64], ranks: &[Option<u32>], started: &[u64]) -> Option<Vec<Tier>> {
    let tiers = tiers(ranks)?;
    Some(
        started
            .iter()
            .map(|&mpidr| {
                let name = crate::psci::name(mpidr);
                listed.iter().position(|&id| crate::psci::name(id) == name).and_then(|place| tiers.get(place).copied()).unwrap_or(Tier::Prime)
            })
            .collect(),
    )
}

/// Which started CPUs are efficiency cores, by the device tree's
/// capacities: those below the biggest (the two kinds `tiers_of_started`
/// refines into three tiers). None when the tree says nothing of kinds.
pub fn efficiency_by_capacity(listed: &[u64], capacities: &[Option<u32>], started: &[u64]) -> Option<Vec<bool>> {
    big_capacity(capacities)?;
    Some(tiers_of_started(listed, capacities, started)?.into_iter().map(|tier| tier != Tier::Prime).collect())
}

/// One GICC entry of ACPI's MADT (ACPI 6.0 and later, type 0x0B): a
/// CPU's MPIDR and its Processor Power Efficiency Class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gicc {
    pub mpidr: u64,
    /// Lower is more efficient (ACPI 6.5, 5.2.12.14: "efficiency class
    /// 0 should be treated as more efficient than efficiency class 1").
    /// None in an ACPI 5.1 entry (76 bytes), which has no such byte.
    pub class: Option<u8>,
    /// Enabled, or online-capable (flags bits 0 and 3).
    pub usable: bool,
}

/// The GICC entries of a MADT (the whole table, its 36-byte header
/// included): the AArch64 CPUs ACPI describes. An entry cut short ends
/// the list; a table too short to have entries gives none.
pub fn gicc_entries(madt: &[u8]) -> Vec<Gicc> {
    let mut found = Vec::new();
    // The header (36), the GIC's address (4) and the flags (4).
    let Some(mut entries) = madt.get(44..) else { return found };
    while entries.len() >= 2 {
        let (kind, length) = (entries[0], entries[1] as usize);
        if length < 2 || length > entries.len() {
            break;
        }
        let entry = &entries[..length];
        // GICC: flags at 12, MPIDR at 68, the efficiency class at 76.
        if kind == 0x0B && length >= 76 {
            let flags = u32::from_le_bytes(entry[12..16].try_into().unwrap());
            found.push(Gicc {
                mpidr: u64::from_le_bytes(entry[68..76].try_into().unwrap()),
                class: (length >= 77).then(|| entry[76]),
                usable: flags & 0b1001 != 0,
            });
        }
        entries = &entries[length..];
    }
    found
}

/// The usable GICC entries as `tiers_of_started` takes them: their
/// MPIDRs, and each efficiency class as a rank (a bigger class is less
/// efficient: faster).
pub fn gicc_ranks(entries: &[Gicc]) -> (Vec<u64>, Vec<Option<u32>>) {
    entries.iter().filter(|entry| entry.usable).map(|entry| (entry.mpidr, entry.class.map(u32::from))).unzip()
}

/// What ACPI's SRAT says: each processor's proximity domain (its NUMA
/// node), and each memory range's.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Srat {
    /// (local APIC or x2APIC id, or GICC's ACPI processor UID; domain)
    pub processors: Vec<(u32, u32)>,
    /// (base, length, domain)
    pub memory: Vec<(u64, u64, u32)>,
    /// The reading ended early: an entry too short, or one, or the
    /// table, cut short - what follows is not known (platform-dev-1's
    /// fourth review: memory there is not known to be memory).
    pub cut: bool,
}

impl Srat {
    /// From a SRAT's bytes, its 36-byte header included. Entries that
    /// are not enabled are left out; ones too short end the reading.
    pub fn parse(table: &[u8]) -> Option<Srat> {
        const FIRST: usize = 36 + 12;
        if table.len() < FIRST || &table[..4] != b"SRAT" {
            return None;
        }
        let said = u32::from_le_bytes(table[4..8].try_into().ok()?) as usize;
        let length = said.min(table.len());
        let u32_at = |at: usize| u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]]);
        let u64_at = |at: usize| u64::from(u32_at(at)) | u64::from(u32_at(at + 4)) << 32;
        let mut srat = Srat { cut: said > table.len(), ..Srat::default() };
        let mut at = FIRST;
        while at + 2 <= length {
            let (kind, size) = (table[at], usize::from(table[at + 1]));
            if size < 2 || at + size > length {
                srat.cut = true;
                break;
            }
            match (kind, size) {
                // Processor local APIC affinity.
                (0, 16..) if u32_at(at + 4) & 1 != 0 => {
                    let domain = u32::from(table[at + 2]) | (u32_at(at + 8) & 0xFFFF_FF00);
                    srat.processors.push((u32::from(table[at + 3]), domain));
                }
                // Memory affinity.
                (1, 40..) if u32_at(at + 28) & 1 != 0 => {
                    srat.memory.push((u64_at(at + 8), u64_at(at + 16), u32_at(at + 2)));
                }
                // Processor x2APIC affinity.
                (2, 24..) if u32_at(at + 12) & 1 != 0 => {
                    srat.processors.push((u32_at(at + 8), u32_at(at + 4)));
                }
                // GICC affinity (AArch64).
                (3, 18..) if u32_at(at + 10) & 1 != 0 => {
                    srat.processors.push((u32_at(at + 6), u32_at(at + 2)));
                }
                _ => {}
            }
            at += size;
        }
        Some(srat)
    }

    /// The domain of the processor with this id: None if the table does
    /// not name it.
    pub fn domain_of(&self, id: u32) -> Option<u32> {
        self.processors.iter().find(|&&(named, _)| named == id).map(|&(_, domain)| domain)
    }

    /// How many domains it names.
    pub fn domains(&self) -> usize {
        self.domain_list().len()
    }

    /// The domains it names, each once, in increasing order.
    pub fn domain_list(&self) -> Vec<u32> {
        let mut seen: Vec<u32> = self.processors.iter().map(|&(_, d)| d).chain(self.memory.iter().map(|&(_, _, d)| d)).collect();
        seen.sort_unstable();
        seen.dedup();
        seen
    }

    /// The domains with processors, each once, in increasing order: the
    /// ones a thread can run on (slit-balance-2). A domain of memory
    /// only is left out.
    pub fn cpu_domain_list(&self) -> Vec<u32> {
        let mut seen: Vec<u32> = self.processors.iter().map(|&(_, d)| d).collect();
        seen.sort_unstable();
        seen.dedup();
        seen
    }
}

/// What ACPI's SLIT says (K256, slit-1; ACPI 6.5 section 5.2.17): the
/// relative distance between every two "system localities". A locality
/// is a SRAT proximity domain - row `i` is domain `i` - and the domain
/// is the node number the scheduler is told (`Srat::domain_of`, used
/// as is by `smp::numa`), so a node's row is its domain's: no other
/// mapping is needed. 10 is a node's distance to itself; 20 means
/// memory twice as far; 255 means not reachable.
#[derive(Debug, PartialEq, Eq)]
pub struct Slit {
    localities: usize,
    /// Row by row, `localities` squared bytes.
    distances: Vec<u8>,
}

impl Slit {
    /// A node's distance to itself, as the specification fixes it.
    pub const LOCAL: u8 = 10;
    /// A node that cannot be reached from the other.
    pub const UNREACHABLE: u8 = 255;
    /// More localities than this is no real machine's table: refused, so
    /// that a corrupt count cannot ask for gigabytes (N squared bytes).
    const MOST: u64 = 1024;

    /// From a SLIT's bytes, its 36-byte header included. None - the
    /// table is not used, and the order of nodes stays the scheduler's
    /// old one - if it is short, has another signature, a bad checksum,
    /// a length that is not 44 + N * N, no locality, or distances the
    /// specification forbids: a diagonal other than 10, or another
    /// distance of 10 or less (0-9 are reserved; Linux refuses the same
    /// tables, `slit_valid`). A table half right is worse than none: it
    /// would send threads far from their memory.
    pub fn parse(table: &[u8]) -> Option<Slit> {
        const FIRST: usize = 36 + 8;
        if table.len() < FIRST || &table[..4] != b"SLIT" {
            return None;
        }
        let length = u32::from_le_bytes(table[4..8].try_into().ok()?) as usize;
        if length < FIRST || length > table.len() {
            return None;
        }
        let table = &table[..length];
        if table.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) != 0 {
            return None;
        }
        let count = u64::from_le_bytes(table[36..44].try_into().ok()?);
        if count == 0 || count > Self::MOST || FIRST as u64 + count * count != length as u64 {
            return None;
        }
        let localities = count as usize;
        let distances = table[FIRST..].to_vec();
        for from in 0..localities {
            for to in 0..localities {
                let distance = distances[from * localities + to];
                if (from == to) != (distance == Self::LOCAL) || distance < Self::LOCAL {
                    return None;
                }
            }
        }
        Some(Slit { localities, distances })
    }

    /// Nodes a device tree's distance map may name: 0 to 63. A map
    /// naming a higher node is refused.
    const TREE_MOST: u32 = 64;

    /// From a device tree's `distance-matrix` (Linux's binding
    /// `numa-distance-map-v1`, K256 on AArch64): (from, to, distance)
    /// triples. N is one more than the highest node named. A pair given
    /// one way only is the same both ways; a pair not given at all is 20
    /// (Linux's REMOTE_DISTANCE), a node's own distance 10. None - the
    /// map is not used - for an empty map, a node past 63, a distance
    /// past 255, a node's own distance other than 10, another 10 or
    /// less, or a pair given twice with two distances: as the SLIT's
    /// checks, a map half right is worse than none.
    pub fn from_tree(triples: &[(u32, u32, u32)]) -> Option<Slit> {
        let highest = triples.iter().map(|&(from, to, _)| from.max(to)).max()?;
        if highest >= Self::TREE_MOST {
            return None;
        }
        let localities = highest as usize + 1;
        // 0: nothing yet. `given`: said by a triple itself, not only
        // copied from the other way.
        let mut distances = alloc::vec![0u8; localities * localities];
        let mut given = alloc::vec![false; localities * localities];
        for &(from, to, distance) in triples {
            let distance = u8::try_from(distance).ok()?;
            if (from == to) != (distance == Self::LOCAL) || distance < Self::LOCAL {
                return None;
            }
            let (here, back) = (from as usize * localities + to as usize, to as usize * localities + from as usize);
            // Said before with another distance: the map contradicts itself.
            if given[here] && distances[here] != distance {
                return None;
            }
            distances[here] = distance;
            given[here] = true;
            if !given[back] {
                distances[back] = distance;
            }
        }
        for from in 0..localities {
            for to in 0..localities {
                let slot = &mut distances[from * localities + to];
                if *slot == 0 {
                    *slot = if from == to { Self::LOCAL } else { 20 };
                }
            }
        }
        Some(Slit { localities, distances })
    }

    /// How many localities (nodes) its matrix has: N, of N by N.
    pub fn localities(&self) -> usize {
        self.localities
    }

    /// The distance from node `from` to node `to`: None if the table has
    /// no such node.
    pub fn distance(&self, from: u32, to: u32) -> Option<u8> {
        let (from, to) = (from as usize, to as usize);
        (from < self.localities && to < self.localities).then(|| self.distances[from * self.localities + to])
    }

    /// The other nodes of `nodes` (the SRAT's), nearest to `from` first;
    /// equally near ones in `nodes`' order. Left out: `from` itself, the
    /// ones not reachable, and any the table does not name - a thread
    /// reaches those only with "the rest", as it would without a SLIT.
    pub fn nearest_first(&self, from: u32, nodes: &[u32]) -> Vec<u32> {
        let mut near: Vec<(u8, u32)> = nodes
            .iter()
            .filter(|&&to| to != from)
            .filter_map(|&to| self.distance(from, to).map(|d| (d, to)))
            .filter(|&(d, _)| d != Self::UNREACHABLE)
            .collect();
        // Stable: ties keep `nodes`' order.
        near.sort_by_key(|&(d, _)| d);
        near.into_iter().map(|(_, to)| to).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_mpidr_with_threads_names_its_core_above_aff0() {
        // MT set: Aff0 is the thread, so 0x0100_0100 and 0x0100_0101
        // are one core (Aff1 = 1), 0x0100_0200 another.
        let (a, smt) = mpidr_core(0x8100_0100);
        assert!(smt);
        assert_eq!(a, mpidr_core(0x8100_0101).0);
        assert_ne!(a, mpidr_core(0x8100_0200).0);
        // No MT: each CPU is a core.
        assert_eq!(mpidr_core(0x8000_0001), (1, false));
        assert_ne!(mpidr_core(0x8000_0001).0, mpidr_core(0x8000_0000).0);
        // Aff3 counts too.
        assert_ne!(mpidr_core(0x1_8100_0100).0, a);
    }

    #[test]
    fn hybrid_kinds_and_their_order() {
        assert_eq!(core_kind(0x4000_0001), CoreKind::Performance);
        assert_eq!(core_kind(0x2000_0001), CoreKind::Efficiency);
        assert_eq!(core_kind(0), CoreKind::Unknown);
        use CoreKind::*;
        assert_eq!(performance_first(&[Efficiency, Performance, Efficiency, Performance]), alloc::vec![1, 3, 0, 2]);
        // Not hybrid: the order is the CPUs' own.
        assert_eq!(performance_first(&[Unknown; 3]), alloc::vec![0, 1, 2]);
    }

    #[test]
    fn ranks_make_two_or_three_tiers() {
        use Tier::*;
        // Two ranks: the two kinds as before.
        assert_eq!(tiers(&[Some(446), Some(1024), Some(446)]), Some(alloc::vec![Little, Prime, Little]));
        // Three (a phone's 1 + 3 + 4): prime, mid and little.
        let phone = [Some(1024), Some(870), Some(870), Some(870), Some(380), Some(380), Some(380), Some(380)];
        assert_eq!(tiers(&phone), Some(alloc::vec![Prime, Mid, Mid, Mid, Little, Little, Little, Little]));
        // Four ranks: every one between the ends is a mid core.
        assert_eq!(tiers(&[Some(4), Some(3), Some(2), Some(1)]), Some(alloc::vec![Prime, Mid, Mid, Little]));
        // Equal, partial, or empty: nothing said.
        assert_eq!(tiers(&[Some(7), Some(7)]), None);
        assert_eq!(tiers(&[Some(1), None, Some(3)]), None);
        assert_eq!(tiers(&[]), None);
        assert_eq!(Tier::from_u8(Mid as u8), Mid);
        assert_eq!(Tier::from_u8(Little as u8), Little);
        assert_eq!(Tier::from_u8(9), Prime);
    }

    /// A MADT with a GICC entry per (MPIDR, class, flags), as QEMU's
    /// `virt` writes them (80 bytes each), or 76 for ACPI 5.1's.
    fn madt_with_giccs(cpus: &[(u64, u8, u32)], length: u8) -> Vec<u8> {
        let mut table = alloc::vec![0u8; 44];
        table[..4].copy_from_slice(b"APIC");
        for &(mpidr, class, flags) in cpus {
            let mut entry = alloc::vec![0u8; length as usize];
            entry[0] = 0x0B;
            entry[1] = length;
            entry[12..16].copy_from_slice(&flags.to_le_bytes());
            entry[68..76].copy_from_slice(&mpidr.to_le_bytes());
            if length > 76 {
                entry[76] = class;
            }
            table.extend_from_slice(&entry);
        }
        // A GICD entry after them, which is not a CPU.
        table.extend_from_slice(&[0x0C, 24]);
        table.extend_from_slice(&[0; 22]);
        let length = table.len() as u32;
        table[4..8].copy_from_slice(&length.to_le_bytes());
        table
    }

    #[test]
    fn a_madt_s_gicc_classes_give_each_started_cpu_its_tier() {
        use Tier::*;
        // Class 2 the prime core (least efficient), 1 the mid, 0 the
        // little ones; one CPU disabled and not online-capable.
        let madt = madt_with_giccs(&[(0x0, 0, 1), (0x1, 0, 1), (0x100, 1, 1), (0x101, 1, 8), (0x200, 2, 1), (0x300, 2, 0)], 80);
        let entries = gicc_entries(&madt);
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[3], Gicc { mpidr: 0x101, class: Some(1), usable: true });
        assert!(!entries[5].usable);
        let (listed, ranks) = gicc_ranks(&entries);
        assert_eq!(listed, [0x0, 0x1, 0x100, 0x101, 0x200]);
        // Booted on the prime core (bit 31 as the register reads it),
        // the others in the order they answered.
        let started = [0x8000_0200, 0x101, 0x0, 0x100, 0x1];
        assert_eq!(tiers_of_started(&listed, &ranks, &started), Some(alloc::vec![Prime, Mid, Little, Mid, Little]));
        // A started CPU the MADT does not list: a prime core.
        assert_eq!(tiers_of_started(&listed, &ranks, &[0x1, 0x7]), Some(alloc::vec![Little, Prime]));
        // QEMU's: every class 0 - nothing said.
        let uniform = madt_with_giccs(&[(0, 0, 1), (1, 0, 1), (2, 0, 1), (3, 0, 1)], 80);
        let (listed, ranks) = gicc_ranks(&gicc_entries(&uniform));
        assert_eq!(tiers_of_started(&listed, &ranks, &listed), None);
        // ACPI 5.1's entries have no class: nothing said.
        let old = madt_with_giccs(&[(0, 0, 1), (1, 1, 1)], 76);
        let entries = gicc_entries(&old);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].class, None);
        let (listed, ranks) = gicc_ranks(&entries);
        assert_eq!(tiers_of_started(&listed, &ranks, &listed), None);
    }

    #[test]
    fn a_cut_or_short_madt_gives_what_is_whole() {
        let mut madt = madt_with_giccs(&[(0, 0, 1), (1, 1, 1)], 80);
        // The second entry cut in half: only the first.
        madt.truncate(44 + 80 + 40);
        assert_eq!(gicc_entries(&madt).len(), 1);
        assert_eq!(gicc_entries(&madt[..20]), []);
        // An entry claiming length 0 ends the walk.
        let mut zero = madt_with_giccs(&[(0, 0, 1)], 80);
        zero[44 + 1] = 0;
        assert_eq!(gicc_entries(&zero), []);
    }

    /// A SRAT as QEMU writes it for `-numa node,cpus=0-1 -numa node,cpus=2-3`.
    fn srat() -> Vec<u8> {
        let mut table = alloc::vec![0u8; 48];
        table[..4].copy_from_slice(b"SRAT");
        for (apic, domain) in [(0u8, 0u8), (1, 0), (2, 1), (3, 1)] {
            let mut entry = [0u8; 16];
            entry[0] = 0;
            entry[1] = 16;
            entry[2] = domain;
            entry[3] = apic;
            entry[4] = 1;
            table.extend_from_slice(&entry);
        }
        for (base, length, domain, enabled) in [(0u64, 0x8000_0000u64, 0u32, 1u8), (0x8000_0000, 0x8000_0000, 1, 1), (0, 0, 0, 0)] {
            let mut entry = [0u8; 40];
            entry[0] = 1;
            entry[1] = 40;
            entry[2..6].copy_from_slice(&domain.to_le_bytes());
            entry[8..16].copy_from_slice(&base.to_le_bytes());
            entry[16..24].copy_from_slice(&length.to_le_bytes());
            entry[28] = enabled;
            table.extend_from_slice(&entry);
        }
        // An x2APIC entry and a disabled processor.
        let mut x2 = [0u8; 24];
        x2[0] = 2;
        x2[1] = 24;
        x2[4..8].copy_from_slice(&2u32.to_le_bytes());
        x2[8..12].copy_from_slice(&300u32.to_le_bytes());
        x2[12] = 1;
        table.extend_from_slice(&x2);
        table.extend_from_slice(&[0, 16, 5, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let length = table.len() as u32;
        table[4..8].copy_from_slice(&length.to_le_bytes());
        table
    }

    #[test]
    fn a_srat_gives_each_cpu_and_range_its_node() {
        let srat = Srat::parse(&srat()).unwrap();
        assert_eq!(srat.processors, alloc::vec![(0, 0), (1, 0), (2, 1), (3, 1), (300, 2)]);
        assert_eq!(srat.memory, alloc::vec![(0, 0x8000_0000, 0), (0x8000_0000, 0x8000_0000, 1)]);
        assert_eq!(srat.domain_of(2), Some(1));
        assert_eq!(srat.domain_of(9), None);
        assert_eq!(srat.domains(), 3);
        assert_eq!(srat.cpu_domain_list(), alloc::vec![0, 1, 2]);
        // A domain of memory only (slit-balance-2): a node, but not one
        // with CPUs.
        let mut srat = srat;
        srat.memory.push((0x1_0000_0000, 0x4000_0000, 7));
        assert_eq!(srat.domain_list(), alloc::vec![0, 1, 2, 7]);
        assert_eq!(srat.cpu_domain_list(), alloc::vec![0, 1, 2]);
    }

    /// A SLIT of `n` localities with these distances (row by row), its
    /// length and checksum right.
    fn slit_table(n: u64, distances: &[u8]) -> Vec<u8> {
        let mut table = alloc::vec![0u8; 44];
        table[..4].copy_from_slice(b"SLIT");
        table[8] = 1;
        table[36..44].copy_from_slice(&n.to_le_bytes());
        table.extend_from_slice(distances);
        let length = table.len() as u32;
        table[4..8].copy_from_slice(&length.to_le_bytes());
        seal(&mut table);
        table
    }

    /// Sets the checksum byte (9) so that the whole table sums to 0.
    fn seal(table: &mut [u8]) {
        table[9] = 0;
        let sum = table.iter().fold(0u8, |sum, &b| sum.wrapping_add(b));
        table[9] = 0u8.wrapping_sub(sum);
    }

    /// Four nodes in a ring: each 20 from its two neighbours, 30 from the
    /// one across.
    const RING: [u8; 16] = [10, 20, 30, 20, 20, 10, 20, 30, 30, 20, 10, 20, 20, 30, 20, 10];

    #[test]
    fn a_good_slit_gives_its_distances() {
        let slit = Slit::parse(&slit_table(4, &RING)).unwrap();
        assert_eq!(slit.localities(), 4);
        assert_eq!(slit.distance(0, 2), Some(30));
        assert_eq!(slit.distance(3, 0), Some(20));
        assert_eq!(slit.distance(1, 1), Some(10));
        assert_eq!(slit.distance(4, 0), None);
        // One node: only its own distance.
        let one = Slit::parse(&slit_table(1, &[10])).unwrap();
        assert_eq!(one.localities(), 1);
        assert_eq!(one.nearest_first(0, &[0]), alloc::vec![]);
        // A table given in a longer buffer is read to its own length.
        let mut longer = slit_table(1, &[10]);
        longer.extend_from_slice(&[0xAA; 8]);
        assert_eq!(Slit::parse(&longer), Some(one));
    }

    #[test]
    fn a_device_trees_distance_map_is_read_as_a_slit() {
        // QEMU's ring of four, every pair both ways.
        let mut triples = alloc::vec::Vec::new();
        for from in 0..4u32 {
            for to in 0..4u32 {
                triples.push((from, to, u32::from(RING[(from * 4 + to) as usize])));
            }
        }
        assert_eq!(Slit::from_tree(&triples), Slit::parse(&slit_table(4, &RING)));
        // One way only (the binding's example), the other way the same.
        let half: alloc::vec::Vec<(u32, u32, u32)> = triples.iter().copied().filter(|&(from, to, _)| from <= to).collect();
        let slit = Slit::from_tree(&half).unwrap();
        assert_eq!(slit, Slit::parse(&slit_table(4, &RING)).unwrap());
        assert_eq!(slit.nearest_first(0, &[0, 1, 2, 3]), alloc::vec![1, 3, 2]);
        // Pairs and diagonals not given: 20 and 10.
        let sparse = Slit::from_tree(&[(0, 2, 40)]).unwrap();
        assert_eq!(sparse.localities(), 3);
        assert_eq!((sparse.distance(2, 0), sparse.distance(0, 1), sparse.distance(1, 1)), (Some(40), Some(20), Some(10)));
        // Asymmetric, both given: each its own.
        let both = Slit::from_tree(&[(0, 1, 20), (1, 0, 30)]).unwrap();
        assert_eq!((both.distance(0, 1), both.distance(1, 0)), (Some(20), Some(30)));
        // Refused: empty, a node past 63, a distance past 255, an own
        // distance not 10, another of 10 or less, a pair given twice.
        assert_eq!(Slit::from_tree(&[]), None);
        assert_eq!(Slit::from_tree(&[(0, 64, 20)]), None);
        assert!(Slit::from_tree(&[(0, 63, 20)]).is_some());
        assert_eq!(Slit::from_tree(&[(0, 1, 256)]), None);
        assert_eq!(Slit::from_tree(&[(1, 1, 20)]), None);
        assert_eq!(Slit::from_tree(&[(0, 1, 10)]), None);
        assert_eq!(Slit::from_tree(&[(0, 1, 9)]), None);
        assert_eq!(Slit::from_tree(&[(0, 1, 20), (0, 1, 30)]), None);
        assert!(Slit::from_tree(&[(0, 1, 20), (0, 1, 20)]).is_some(), "the same twice is no contradiction");
    }

    #[test]
    fn a_bad_slit_is_refused() {
        // Checksum.
        let mut table = slit_table(4, &RING);
        table[9] = table[9].wrapping_add(1);
        assert_eq!(Slit::parse(&table), None);
        // Size: N says 4 (16 bytes), 15 are there - or 17.
        assert_eq!(Slit::parse(&slit_table(4, &RING[..15])), None);
        let mut more = RING.to_vec();
        more.push(20);
        assert_eq!(Slit::parse(&slit_table(4, &more)), None);
        // A length field past the buffer, and a count that would
        // overflow N * N.
        let mut table = slit_table(4, &RING);
        table[4..8].copy_from_slice(&(44u32 + 17).to_le_bytes());
        seal(&mut table);
        assert_eq!(Slit::parse(&table), None);
        assert_eq!(Slit::parse(&slit_table(1 << 32, &RING)), None);
        // No localities.
        assert_eq!(Slit::parse(&slit_table(0, &[])), None);
        // Diagonal not 10.
        let mut bad = RING;
        bad[5] = 11;
        assert_eq!(Slit::parse(&slit_table(4, &bad)), None);
        assert_eq!(Slit::parse(&slit_table(1, &[20])), None);
        // Another distance reserved (below 10) or local (10).
        let mut bad = RING;
        bad[1] = 9;
        assert_eq!(Slit::parse(&slit_table(4, &bad)), None);
        bad[1] = 10;
        assert_eq!(Slit::parse(&slit_table(4, &bad)), None);
        // Short, or another table.
        assert_eq!(Slit::parse(b"SLIT"), None);
        let mut table = slit_table(1, &[10]);
        table[..4].copy_from_slice(b"SRAT");
        seal(&mut table);
        assert_eq!(Slit::parse(&table), None);
    }

    #[test]
    fn on_a_ring_the_nearest_nodes_come_first() {
        let slit = Slit::parse(&slit_table(4, &RING)).unwrap();
        let nodes = [0, 1, 2, 3];
        assert_eq!(slit.nearest_first(0, &nodes), alloc::vec![1, 3, 2]);
        assert_eq!(slit.nearest_first(1, &nodes), alloc::vec![0, 2, 3]);
        assert_eq!(slit.nearest_first(2, &nodes), alloc::vec![1, 3, 0]);
        // Only the SRAT's nodes; one the SLIT does not name is left out.
        assert_eq!(slit.nearest_first(0, &[0, 2, 3, 7]), alloc::vec![3, 2]);
        // An unreachable node is left out.
        let mut far = RING;
        far[2] = 255;
        assert_eq!(Slit::parse(&slit_table(4, &far)).unwrap().nearest_first(0, &nodes), alloc::vec![1, 3]);
    }

    #[test]
    fn a_short_or_wrong_table_is_no_srat_and_a_cut_entry_ends_it() {
        assert_eq!(Srat::parse(b"SRAT"), None);
        let mut table = srat();
        table[..4].copy_from_slice(b"APIC");
        assert_eq!(Srat::parse(&table), None);
        let mut table = srat();
        // Its length cut in the middle of the third processor.
        table[4..8].copy_from_slice(&(48u32 + 16 * 2 + 8).to_le_bytes());
        let cut = Srat::parse(&table).unwrap();
        assert_eq!(cut.processors.len(), 2);
        assert!(cut.cut, "said to be cut");
        assert!(!Srat::parse(&srat()).unwrap().cut);
        // A table shorter than its header says (ending where an entry
        // does), and an entry of size 0.
        let mut table = srat();
        table.truncate(48 + 16);
        assert!(Srat::parse(&table).unwrap().cut);
        let mut table = srat();
        table[49] = 0;
        assert!(Srat::parse(&table).unwrap().cut);
    }
}
