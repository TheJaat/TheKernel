//! Intel VT-d, the PC's IOMMU (K27): what the kernel's `iommu` module
//! needs that is not a register access - the ACPI table that says where
//! the remapping hardware is (DMAR), the layout of its tables, and where
//! in a device's own addresses a mapping can go. All of it tested on the
//! host.
//!
//! What the hardware does: every DMA a PCI function makes carries its
//! bus, device and function (the "requester id"). With translation on,
//! the remapping unit looks that up - a root table of 256 entries, one
//! per bus, each pointing to a context table of 256, one per device and
//! function - and finds the function's own page tables ("second-level",
//! the same shape as the CPU's 4-level ones). The address the device
//! wrote is translated through them, as a program's through the CPU's:
//! a page that is not there, or not writable, and the DMA is refused and
//! a fault recorded. A function with no context entry can reach nothing.
//!
//! Message-signalled interrupts are not DMA: a write to 0xFEEx_xxxx is
//! an interrupt, and without interrupt remapping (not used here) it
//! passes as before.

use alloc::vec::Vec;

use crate::acpi::{AcpiError, Table};

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// One remapping unit (DRHD): where its registers are, and which
/// functions it translates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub registers: u64,
    pub segment: u16,
    /// Every function on the segment not named by another unit's scope
    /// (INCLUDE_PCI_ALL) - the usual case, and QEMU's.
    pub all: bool,
    /// The functions it was given by name, as (bus, device, function).
    /// A device behind a bridge is named by a path from its start bus;
    /// until `Dmar::resolve` has followed the bridges, only one-step
    /// paths are here.
    pub scope: Vec<(u8, u8, u8)>,
    /// Buses it takes whole (first, last): those below a bridge its
    /// scope names as a bridge - every function on them DMAs through it.
    /// Filled by `Dmar::resolve`.
    pub below: Vec<(u8, u8)>,
    /// Its scope as the table says it, paths and all.
    pub paths: Vec<Path>,
}

/// A device scope's path: from bus `bus`, (device, function) steps, each
/// but the last a bridge to the next bus. `bridge`: the scope names the
/// bridge and everything below it, not one endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub bridge: bool,
    pub bus: u8,
    pub hops: Vec<(u8, u8)>,
}

impl Path {
    /// The function it names, with `buses(bus, device, function)`
    /// giving a bridge's secondary and subordinate bus numbers (config
    /// space 0x19, 0x1A) - None if that function is not a bridge.
    pub fn resolve(&self, buses: &mut impl FnMut(u8, u8, u8) -> Option<(u8, u8)>) -> Option<(u8, u8, u8)> {
        let (last, before) = self.hops.split_last()?;
        let mut bus = self.bus;
        for &(device, function) in before {
            bus = buses(bus, device, function)?.0;
        }
        Some((bus, last.0, last.1))
    }
}

/// The DMAR table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dmar {
    /// Bits of address a device can make, the host's (HAW + 1).
    pub address_bits: u8,
    pub units: Vec<Unit>,
    /// Memory the firmware's own DMA uses (RMRR: a USB controller's
    /// legacy emulation, say), as (bus, device, function, start, end
    /// inclusive): to be mapped for those functions, one to one.
    pub reserved: Vec<(u8, u8, u8, u64, u64)>,
    /// The RMRRs as the table says them: (path, start, end inclusive).
    pub reserved_paths: Vec<(Path, u64, u64)>,
}

impl Dmar {
    pub fn parse(table: &Table) -> Result<Dmar, AcpiError> {
        let body = table.body();
        if body.len() < 12 {
            return Err(AcpiError::BadLength(table.address));
        }
        let mut dmar = Dmar { address_bits: body[0] + 1, units: Vec::new(), reserved: Vec::new(), reserved_paths: Vec::new() };
        // Width, flags, ten reserved bytes; then the structures: a type
        // (u16), a length (u16), the rest.
        let mut rest = &body[12..];
        while rest.len() >= 4 {
            let (kind, length) = (u16_at(rest, 0), usize::from(u16_at(rest, 2)));
            if length < 4 || length > rest.len() {
                return Err(AcpiError::BadLength(table.address));
            }
            let entry = &rest[..length];
            match (kind, length) {
                // DRHD: flags (4), size (5), segment (6), registers (8).
                (0, 16..) => {
                    let paths = scopes(&entry[16..]);
                    dmar.units.push(Unit {
                        registers: u64_at(entry, 8),
                        segment: u16_at(entry, 6),
                        all: entry[4] & 1 != 0,
                        scope: paths.iter().filter_map(one_step).collect(),
                        below: Vec::new(),
                        paths,
                    })
                }
                // RMRR: segment (6), base (8), limit (16), scopes (24).
                (1, 24..) => {
                    let (base, limit) = (u64_at(entry, 8), u64_at(entry, 16));
                    for path in scopes(&entry[24..]) {
                        if let Some((bus, device, function)) = one_step(&path) {
                            dmar.reserved.push((bus, device, function, base, limit));
                        }
                        dmar.reserved_paths.push((path, base, limit));
                    }
                }
                _ => {} // ATSR, RHSA, ANDD, SATC: not needed
            }
            rest = &rest[length..];
        }
        Ok(dmar)
    }

    /// The unit that translates function (bus, device, function) on
    /// segment 0: one that names it (or the bus below a bridge it names),
    /// else the one that takes all.
    pub fn unit_for(&self, bus: u8, device: u8, function: u8) -> Option<&Unit> {
        let named = self.units.iter().find(|u| u.segment == 0 && u.names(bus, device, function));
        named.or_else(|| self.units.iter().find(|u| u.segment == 0 && u.all))
    }

    /// Follows every scope's path through its bridges (`buses`, as
    /// `Path::resolve` takes it): the units' scopes and the RMRRs then
    /// name the functions themselves, a device behind a root port too,
    /// and a bridge named as one gives its unit the buses below it.
    /// Without this, a path of more than one step is left out rather
    /// than read as its first step - which is the root port, a different
    /// function: its unit would claim the wrong device, an RMRR would be
    /// mapped for the wrong one.
    pub fn resolve(&mut self, mut buses: impl FnMut(u8, u8, u8) -> Option<(u8, u8)>) {
        for unit in &mut self.units {
            unit.scope.clear();
            unit.below.clear();
            for path in &unit.paths {
                let Some(at) = path.resolve(&mut buses) else { continue };
                unit.scope.push(at);
                if path.bridge {
                    if let Some(range) = buses(at.0, at.1, at.2) {
                        unit.below.push(range);
                    }
                }
            }
        }
        self.reserved = self
            .reserved_paths
            .iter()
            .filter_map(|(path, start, end)| path.resolve(&mut buses).map(|(b, d, f)| (b, d, f, *start, *end)))
            .collect();
    }
}

impl Unit {
    /// Whether its scope names the function, or the bus it is on.
    pub fn names(&self, bus: u8, device: u8, function: u8) -> bool {
        self.scope.contains(&(bus, device, function)) || self.below.iter().any(|&(first, last)| (first..=last).contains(&bus))
    }
}

/// A one-step path's function, as it can be read without the bridges.
fn one_step(path: &Path) -> Option<(u8, u8, u8)> {
    match path.hops[..] {
        [(device, function)] => Some((path.bus, device, function)),
        _ => None,
    }
}

/// A list of device scopes: type (1), length (1), reserved (2),
/// enumeration id (1), start bus (1), then (device, function) pairs.
fn scopes(mut bytes: &[u8]) -> Vec<Path> {
    let mut found = Vec::new();
    while bytes.len() >= 6 {
        let length = usize::from(bytes[1]);
        if length < 6 || length > bytes.len() {
            break;
        }
        // 1: an endpoint, 2: a bridge and all below it (its own id is
        // the one DMA from behind a PCI bridge carries).
        if matches!(bytes[0], 1 | 2) && length >= 8 {
            let hops = bytes[6..length].chunks_exact(2).map(|pair| (pair[0], pair[1])).collect();
            found.push(Path { bridge: bytes[0] == 2, bus: bytes[5], hops });
        }
        bytes = &bytes[length..];
    }
    found
}

/// The registers (offsets into a unit's 4 KiB), and their bits.
pub mod reg {
    pub const VERSION: usize = 0x00;
    pub const CAPABILITY: usize = 0x08;
    pub const EXTENDED: usize = 0x10;
    pub const COMMAND: usize = 0x18;
    pub const STATUS: usize = 0x1C;
    pub const ROOT_TABLE: usize = 0x20;
    pub const CONTEXT_COMMAND: usize = 0x28;
    pub const FAULT_STATUS: usize = 0x34;
    pub const FAULT_CONTROL: usize = 0x38;

    /// GCMD/GSTS bits: translation on; the root table's address taken;
    /// write buffers flushed.
    pub const TRANSLATION: u32 = 1 << 31;
    pub const ROOT_POINTER: u32 = 1 << 30;
    pub const WRITE_BUFFER: u32 = 1 << 27;
    /// The status bits that are settings, to be written back with any
    /// command (the specification's own advice: GSTS & 0x96FF_FFFF):
    /// the one-shot ones - root pointer, write-buffer flush, and the
    /// interrupt-remapping pointer and fault-log - left out.
    pub const fn command_from(status: u32, bit: u32) -> u32 {
        (status & 0x96FF_FFFF) | bit
    }

    /// CCMD: invalidate the context cache, all of it.
    pub const CONTEXT_INVALIDATE_ALL: u64 = 1 << 63 | 1 << 61;
    /// IOTLB register (at the extended capability's offset + 8):
    /// invalidate every translation, waiting for writes to drain.
    pub const IOTLB_INVALIDATE_ALL: u64 = 1 << 63 | 1 << 60 | 1 << 49 | 1 << 48;
    pub const IOTLB_BUSY: u64 = 1 << 63;

    /// FSTS: a fault is recorded (primary pending), the fault log
    /// overflowed; the index of the first in bits 15:8.
    pub const FAULT_PENDING: u32 = 1 << 1;
    pub const FAULT_OVERFLOW: u32 = 1 << 0;

    /// What the capability register says.
    pub const fn domains(cap: u64) -> u32 {
        1 << (4 + 2 * (cap & 7)) // ND: 2^(4 + 2n) domains
    }
    /// SAGAW: the page-table depths it walks (bit 1: 3 levels, 39-bit
    /// addresses; bit 2: 4 levels, 48-bit).
    pub const fn walks(cap: u64, levels: u32) -> bool {
        (cap >> 8) & (1 << (levels - 2)) != 0
    }
    /// It must be told to flush its write buffers (RWBF).
    pub const fn needs_write_buffer_flush(cap: u64) -> bool {
        cap & (1 << 4) != 0
    }
    /// Where its fault records are (FRO, in 16-byte units), and how
    /// many (NFR + 1).
    pub const fn fault_records(cap: u64) -> (usize, usize) {
        ((((cap >> 24) & 0x3FF) * 16) as usize, (((cap >> 40) & 0xFF) + 1) as usize)
    }
    /// Where the IOTLB registers are (IRO, in 16-byte units): the
    /// invalidate-address one, then the command at + 8.
    pub const fn iotlb(ecap: u64) -> usize {
        (((ecap >> 8) & 0x3FF) * 16) as usize
    }
    /// It walks with the CPU's caches in view (C): page tables written
    /// need no flush to memory first.
    pub const fn coherent(ecap: u64) -> bool {
        ecap & 1 != 0
    }
}

/// A root-table entry: present, and the context table's address.
pub const fn root_entry(context_table: u64) -> [u64; 2] {
    [context_table | 1, 0]
}

/// A context entry: present, translated through second-level tables at
/// `tables` (TT 00), `levels` deep, as domain `domain`.
pub const fn context_entry(tables: u64, levels: u32, domain: u16) -> [u64; 2] {
    let width = (levels - 2) as u64; // AW: 1 = 39 bits, 2 = 48 bits
    [tables | 1, width | (domain as u64) << 8]
}

/// A second-level entry: readable, writable (a leaf or a table both).
pub const fn table_entry(address: u64, write: bool) -> u64 {
    address | 1 | if write { 2 } else { 0 }
}

pub const ENTRY_ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// The index into a level's table (level 1 = the last, 4 KiB pages).
pub const fn index(address: u64, level: u32) -> usize {
    ((address >> (12 + 9 * (level - 1))) & 0x1FF) as usize
}

/// A fault record (128 bits) as read: the faulting page, the reason,
/// the requester, and whether it was a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub address: u64,
    pub reason: u8,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub write: bool,
}

impl Fault {
    /// None if the record is not marked as one (F, bit 127).
    pub fn from_words(low: u64, high: u64) -> Option<Fault> {
        if high >> 63 == 0 {
            return None;
        }
        let source = (high & 0xFFFF) as u16;
        Some(Fault {
            address: low & !0xFFF,
            reason: ((high >> 32) & 0xFF) as u8,
            bus: (source >> 8) as u8,
            device: ((source >> 3) & 0x1F) as u8,
            function: (source & 7) as u8,
            // T (bit 126): 0 is a write, 1 a read.
            write: (high >> 62) & 1 == 0,
        })
    }

    /// The reason, said (the specification's table of fault reasons).
    pub fn why(&self) -> &'static str {
        match self.reason {
            0x01 => "no root entry",
            0x02 => "no context entry",
            0x03 | 0x0B => "a bad context entry",
            0x04 => "past the address width",
            0x05 => "not writable",
            0x06 => "not readable",
            0x07 => "a missing page table",
            _ => "a fault",
        }
    }
}

/// Where a device's own addresses for programs' memory go (K80): free
/// runs, of pages, in a window. Taken first-fit, below the limit the
/// device can reach; given back and merged.
pub struct Window {
    /// Free runs: (start, end), sorted, not touching.
    free: Vec<(u64, u64)>,
}

impl Window {
    pub fn new(start: u64, end: u64) -> Window {
        Window { free: alloc::vec![(start, end)] }
    }

    /// `pages` pages at an address whose end is at most `limit`; None
    /// if no run that long fits.
    pub fn take(&mut self, pages: u64, limit: u64) -> Option<u64> {
        let bytes = pages.checked_mul(4096)?;
        let n = self.free.iter().position(|&(start, end)| end.min(limit).saturating_sub(start) >= bytes)?;
        let (start, end) = self.free[n];
        if start + bytes == end {
            self.free.remove(n);
        } else {
            self.free[n].0 = start + bytes;
        }
        Some(start)
    }

    /// Gives back what `take` gave.
    pub fn give(&mut self, start: u64, pages: u64) {
        let end = start + pages * 4096;
        let n = self.free.partition_point(|&(s, _)| s < start);
        self.free.insert(n, (start, end));
        if n + 1 < self.free.len() && self.free[n + 1].0 == end {
            self.free[n].1 = self.free[n + 1].1;
            self.free.remove(n + 1);
        }
        if n > 0 && self.free[n - 1].1 == start {
            self.free[n - 1].1 = self.free[n].1;
            self.free.remove(n);
        }
    }

    /// Takes [start, end) out of the free runs, whatever part of it is
    /// in them: memory mapped one to one (a device's own DMA memory) is
    /// never given out again.
    pub fn remove(&mut self, start: u64, end: u64) {
        let mut kept = Vec::with_capacity(self.free.len() + 1);
        for &(s, e) in &self.free {
            if e <= start || s >= end {
                kept.push((s, e));
                continue;
            }
            if s < start {
                kept.push((s, start));
            }
            if e > end {
                kept.push((end, e));
            }
        }
        self.free = kept;
    }

    pub fn free_bytes(&self) -> u64 {
        self.free.iter().map(|&(s, e)| e - s).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(body: &[u8]) -> Table {
        let mut bytes = alloc::vec![0u8; 36];
        bytes[0..4].copy_from_slice(b"DMAR");
        bytes.extend_from_slice(body);
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        Table { address: 0x1000, bytes }
    }

    /// QEMU's (`-device intel-iommu` on a q35): one unit for all, at
    /// 0xFED90000, a 48-bit host width.
    fn qemu() -> Vec<u8> {
        let mut body = alloc::vec![47u8, 1];
        body.extend_from_slice(&[0; 10]);
        let mut unit = alloc::vec![0u8, 0, 16, 0, 1, 0, 0, 0];
        unit.extend_from_slice(&0xFED9_0000u64.to_le_bytes());
        body.extend_from_slice(&unit);
        body
    }

    #[test]
    fn qemus_table_has_one_unit_for_every_function() {
        let dmar = Dmar::parse(&table(&qemu())).unwrap();
        assert_eq!(dmar.address_bits, 48);
        assert_eq!(dmar.units, alloc::vec![Unit { registers: 0xFED9_0000, segment: 0, all: true, scope: Vec::new(), below: Vec::new(), paths: Vec::new() }]);
        assert_eq!(dmar.unit_for(0, 3, 0).unwrap().registers, 0xFED9_0000);
    }

    #[test]
    fn a_unit_naming_a_device_takes_it_and_reserved_memory_is_read() {
        let mut body = qemu();
        // A second unit, for 00:02.0 only (graphics, as on real PCs).
        let mut unit = alloc::vec![0u8, 0, 24, 0, 0, 0, 0, 0];
        unit.extend_from_slice(&0xFED9_1000u64.to_le_bytes());
        unit.extend_from_slice(&[1, 8, 0, 0, 0, 0, 2, 0]);
        body.extend_from_slice(&unit);
        // An RMRR for 00:14.0, 0x7000_0000..=0x7000_FFFF.
        let mut rmrr = alloc::vec![1u8, 0, 32, 0, 0, 0, 0, 0];
        rmrr.extend_from_slice(&0x7000_0000u64.to_le_bytes());
        rmrr.extend_from_slice(&0x7000_FFFFu64.to_le_bytes());
        rmrr.extend_from_slice(&[1, 8, 0, 0, 0, 0, 0x14, 0]);
        body.extend_from_slice(&rmrr);
        let dmar = Dmar::parse(&table(&body)).unwrap();
        assert_eq!(dmar.unit_for(0, 2, 0).unwrap().registers, 0xFED9_1000);
        assert_eq!(dmar.unit_for(0, 3, 0).unwrap().registers, 0xFED9_0000);
        assert_eq!(dmar.reserved, alloc::vec![(0, 0x14, 0, 0x7000_0000, 0x7000_FFFF)]);
    }

    /// A laptop's DMAR, as Intel's of the Skylake to Raptor Lake years
    /// lay it out: a unit for the graphics alone (00:02.0, no
    /// INCLUDE_PCI_ALL) and one for the rest; RMRRs for the USB
    /// controller's legacy emulation (00:14.0) and the graphics' stolen
    /// memory (00:02.0, 64 MiB); and, as on machines with a Thunderbolt
    /// controller, an RMRR for a device behind a root port (00:1C.0 ->
    /// bus 2, 00.0), and a unit naming a bridge (00:1D.0) as a bridge.
    fn laptop() -> Vec<u8> {
        let mut body = alloc::vec![38u8, 1];
        body.extend_from_slice(&[0; 10]);
        let scope = |kind: u8, bus: u8, hops: &[(u8, u8)]| {
            let mut s = alloc::vec![kind, (6 + 2 * hops.len()) as u8, 0, 0, 0, bus];
            for &(d, f) in hops {
                s.extend_from_slice(&[d, f]);
            }
            s
        };
        let structure = |kind: u16, head: &[u8], scopes: &[Vec<u8>]| {
            let mut e = kind.to_le_bytes().to_vec();
            e.extend_from_slice(&[0, 0]);
            e.extend_from_slice(head);
            for s in scopes {
                e.extend_from_slice(s);
            }
            let length = (e.len() as u16).to_le_bytes();
            e[2] = length[0];
            e[3] = length[1];
            e
        };
        // DRHD: flags, size, segment (4 bytes), registers (8).
        let drhd = |flags: u8, registers: u64, scopes: &[Vec<u8>]| {
            let mut head = alloc::vec![flags, 0, 0, 0];
            head.extend_from_slice(&registers.to_le_bytes());
            structure(0, &head, scopes)
        };
        let rmrr = |base: u64, limit: u64, scopes: &[Vec<u8>]| {
            let mut head = alloc::vec![0u8; 4];
            head.extend_from_slice(&base.to_le_bytes());
            head.extend_from_slice(&limit.to_le_bytes());
            structure(1, &head, scopes)
        };
        body.extend_from_slice(&drhd(0, 0xFED9_0000, &[scope(1, 0, &[(2, 0)])]));
        body.extend_from_slice(&drhd(0, 0xFED9_2000, &[scope(2, 0, &[(0x1D, 0)])]));
        body.extend_from_slice(&drhd(1, 0xFED9_1000, &[scope(3, 0, &[(0x1E, 7)])]));
        body.extend_from_slice(&rmrr(0x7C00_0000, 0x7C01_FFFF, &[scope(1, 0, &[(0x14, 0)])]));
        body.extend_from_slice(&rmrr(0x7800_0000, 0x7BFF_FFFF, &[scope(1, 0, &[(2, 0)])]));
        body.extend_from_slice(&rmrr(0x7E00_0000, 0x7E00_0FFF, &[scope(1, 0, &[(0x1C, 0), (0, 0)])]));
        body
    }

    #[test]
    fn a_laptops_units_and_rmrrs_through_bridges() {
        let mut dmar = Dmar::parse(&table(&laptop())).unwrap();
        assert_eq!(dmar.address_bits, 39);
        // Before the bridges are followed: the two-step RMRR is left
        // out, never read as its first step (the root port).
        assert_eq!(dmar.reserved, alloc::vec![(0, 0x14, 0, 0x7C00_0000, 0x7C01_FFFF), (0, 2, 0, 0x7800_0000, 0x7BFF_FFFF)]);
        assert!(!dmar.reserved.iter().any(|r| (r.0, r.1, r.2) == (0, 0x1C, 0)));
        // Root port 00:1C.0 leads to bus 2; 00:1D.0 to buses 3-5.
        dmar.resolve(|bus, device, function| match (bus, device, function) {
            (0, 0x1C, 0) => Some((2, 2)),
            (0, 0x1D, 0) => Some((3, 5)),
            _ => None,
        });
        assert_eq!(dmar.reserved[2], (2, 0, 0, 0x7E00_0000, 0x7E00_0FFF));
        // The graphics to its own unit, with its stolen memory reserved.
        assert_eq!(dmar.unit_for(0, 2, 0).unwrap().registers, 0xFED9_0000);
        assert!(dmar.reserved.contains(&(0, 2, 0, 0x7800_0000, 0x7BFF_FFFF)));
        // Everything below 00:1D.0 to the unit that names the bridge.
        assert_eq!(dmar.unit_for(4, 0, 0).unwrap().registers, 0xFED9_2000);
        assert_eq!(dmar.unit_for(0, 0x1D, 0).unwrap().registers, 0xFED9_2000);
        // The rest, the device behind 00:1C.0 too, to the catch-all unit.
        assert_eq!(dmar.unit_for(2, 0, 0).unwrap().registers, 0xFED9_1000);
        assert_eq!(dmar.unit_for(0, 0x14, 0).unwrap().registers, 0xFED9_1000);
        // A path through something that is not a bridge goes nowhere.
        let lost = Path { bridge: false, bus: 0, hops: alloc::vec![(0x1F, 0), (0, 0)] };
        assert_eq!(lost.resolve(&mut |_, _, _| None), None);
    }

    #[test]
    fn a_structure_longer_than_the_table_is_refused() {
        let mut body = qemu();
        body[14] = 200; // the unit's length
        assert_eq!(Dmar::parse(&table(&body)), Err(AcpiError::BadLength(0x1000)));
        let mut body = qemu();
        body[14] = 2; // shorter than its own header
        assert_eq!(Dmar::parse(&table(&body)), Err(AcpiError::BadLength(0x1000)));
    }

    #[test]
    fn entries_and_indexes() {
        assert_eq!(root_entry(0x5000), [0x5001, 0]);
        assert_eq!(context_entry(0x6000, 4, 3), [0x6001, 2 | 3 << 8]);
        assert_eq!(context_entry(0x6000, 3, 1), [0x6001, 1 | 1 << 8]);
        assert_eq!(table_entry(0x7000, true), 0x7003);
        assert_eq!(table_entry(0x7000, false), 0x7001);
        let address = 0x0000_1234_5678_9000u64;
        assert_eq!(index(address, 1), (address >> 12) as usize & 0x1FF);
        assert_eq!(index(address, 4), (address >> 39) as usize & 0x1FF);
        assert_eq!(reg::command_from(reg::TRANSLATION | reg::ROOT_POINTER, reg::WRITE_BUFFER), reg::TRANSLATION | reg::WRITE_BUFFER);
    }

    #[test]
    fn capabilities_read_as_qemus() {
        // QEMU 10's CAP for aw-bits=48: ND 2 (256 domains), SAGAW 3 and
        // 4 levels, FRO 0x22, NFR 0.
        let cap: u64 = 2 | 0b0110 << 8 | 0x22 << 24 | 0x2F << 16;
        assert_eq!(reg::domains(cap), 256);
        assert!(reg::walks(cap, 4) && reg::walks(cap, 3));
        assert_eq!(reg::fault_records(cap), (0x220, 1));
        assert!(!reg::needs_write_buffer_flush(cap));
        assert_eq!(reg::iotlb(0xF0 << 8), 0xF00);
    }

    #[test]
    fn fault_records_are_read() {
        assert_eq!(Fault::from_words(0x1234_5000, 0), None);
        // A write by 00:04.0 to a page mapped read-only (reason 5).
        let high = 1u64 << 63 | 0x05u64 << 32 | (4 << 3);
        let fault = Fault::from_words(0x10_0abc, high).unwrap();
        assert_eq!(fault, Fault { address: 0x10_0000, reason: 5, bus: 0, device: 4, function: 0, write: true });
        assert_eq!(fault.why(), "not writable");
        let read = Fault::from_words(0, 1 << 63 | 1 << 62 | 0x0101).unwrap();
        assert!(!read.write);
        assert_eq!((read.bus, read.device, read.function), (1, 0, 1));
    }

    #[test]
    fn a_window_takes_below_a_limit_gives_back_and_merges() {
        let mut window = Window::new(0x10_0000, 0x1000_0000);
        assert_eq!(window.take(2, u64::MAX), Some(0x10_0000));
        assert_eq!(window.take(1, u64::MAX), Some(0x10_2000));
        assert_eq!(window.take(0x1_0000, u64::MAX), None, "more than the window");
        assert_eq!(window.take(1, 0x10_3000), None, "nothing free below the limit");
        window.give(0x10_0000, 2);
        assert_eq!(window.take(1, 0x10_3000), Some(0x10_0000));
        window.give(0x10_0000, 1);
        window.give(0x10_2000, 1);
        assert_eq!(window.free_bytes(), 0x1000_0000 - 0x10_0000, "all merged back");
        assert_eq!(window.take(0xFF00, u64::MAX), Some(0x10_0000), "one run again");
    }

    #[test]
    fn memory_mapped_one_to_one_is_never_given_out() {
        let mut window = Window::new(0x10_0000, 0x20_0000);
        window.remove(0x10_0000, 0x18_0000);
        window.remove(0x1A_0000, 0x1B_0000);
        assert_eq!(window.take(1, u64::MAX), Some(0x18_0000));
        assert_eq!(window.take(0x20, u64::MAX), Some(0x1B_0000), "32 pages: only past the hole");
        window.remove(0, u64::MAX);
        assert_eq!(window.free_bytes(), 0);
    }
}
