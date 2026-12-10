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
//! an interrupt. Without interrupt remapping it passes as before, and a
//! device can raise any vector on any CPU. With it (the unit's IR, set
//! up by iommu.rs when it has it), a message names only an entry in the
//! unit's interrupt remapping table, and the entry says the vector, the
//! CPU, and the one requester that may use it - so a device can raise
//! its own interrupts and no others. The I/O APIC's inputs go through
//! the same table.

use alloc::vec::Vec;

use crate::acpi::{AcpiError, Table};
pub use crate::pci::Source;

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
    /// The functions it was given by name, as (bus, device, function):
    /// the scope's first hop only (a device behind a bridge is named by
    /// a path; only the first step is read).
    pub scope: Vec<(u8, u8, u8)>,
    /// The I/O APICs whose interrupts it remaps: (I/O APIC id, the
    /// requester id their messages carry) - a scope of type 3. Interrupt
    /// remapping checks each entry's requester, so an I/O APIC not
    /// named here cannot be given entries.
    pub io_apics: Vec<(u8, u16)>,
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
    /// The firmware says the platform supports interrupt remapping
    /// (flags bit 0, INTR_REMAP).
    pub remaps_interrupts: bool,
}

impl Dmar {
    pub fn parse(table: &Table) -> Result<Dmar, AcpiError> {
        let body = table.body();
        if body.len() < 12 {
            return Err(AcpiError::BadLength(table.address));
        }
        let mut dmar = Dmar { address_bits: body[0] + 1, units: Vec::new(), reserved: Vec::new(), remaps_interrupts: body[1] & 1 != 0 };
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
                (0, 16..) => dmar.units.push(Unit {
                    registers: u64_at(entry, 8),
                    segment: u16_at(entry, 6),
                    all: entry[4] & 1 != 0,
                    scope: scopes(&entry[16..]).collect(),
                    io_apics: io_apic_scopes(&entry[16..]),
                }),
                // RMRR: segment (6), base (8), limit (16), scopes (24).
                (1, 24..) => {
                    let (base, limit) = (u64_at(entry, 8), u64_at(entry, 16));
                    for (bus, device, function) in scopes(&entry[24..]) {
                        dmar.reserved.push((bus, device, function, base, limit));
                    }
                }
                _ => {} // ATSR, RHSA, ANDD, SATC: not needed
            }
            rest = &rest[length..];
        }
        Ok(dmar)
    }

    /// The unit that translates function (bus, device, function) on
    /// segment 0: one that names it, else the one that takes all.
    pub fn unit_for(&self, bus: u8, device: u8, function: u8) -> Option<&Unit> {
        let named = self.units.iter().find(|u| u.segment == 0 && u.scope.contains(&(bus, device, function)));
        named.or_else(|| self.units.iter().find(|u| u.segment == 0 && u.all))
    }
}

/// The I/O APICs in a list of device scopes (type 3): the enumeration
/// id is the I/O APIC's id; its requester id the scope's start bus and
/// its one (device, function) step.
fn io_apic_scopes(mut bytes: &[u8]) -> Vec<(u8, u16)> {
    let mut found = Vec::new();
    while bytes.len() >= 6 {
        let length = usize::from(bytes[1]);
        if length < 6 || length > bytes.len() {
            break;
        }
        if bytes[0] == 3 && length >= 8 {
            let source = u16::from(bytes[5]) << 8 | u16::from(bytes[6] & 0x1F) << 3 | u16::from(bytes[7] & 7);
            found.push((bytes[4], source));
        }
        bytes = &bytes[length..];
    }
    found
}

/// A list of device scopes: type (1), length (1), reserved (2),
/// enumeration id (1), start bus (1), then (device, function) pairs.
/// Each as its first hop: (start bus, device, function).
fn scopes(mut bytes: &[u8]) -> impl Iterator<Item = (u8, u8, u8)> {
    let mut found = Vec::new();
    while bytes.len() >= 6 {
        let length = usize::from(bytes[1]);
        if length < 6 || length > bytes.len() {
            break;
        }
        // 1: an endpoint, 2: a bridge and all below it (its own id is
        // the one DMA from behind a PCI bridge carries).
        if matches!(bytes[0], 1 | 2) && length >= 8 {
            found.push((bytes[5], bytes[6], bytes[7]));
        }
        bytes = &bytes[length..];
    }
    found.into_iter()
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
    /// Queued invalidation (needed for interrupt remapping: the
    /// interrupt entry cache can be invalidated only through the
    /// queue): its head, tail and address; the remapping table's.
    pub const QUEUE_HEAD: usize = 0x80;
    pub const QUEUE_TAIL: usize = 0x88;
    pub const QUEUE_ADDRESS: usize = 0x90;
    pub const INTERRUPT_TABLE: usize = 0xB8;
    pub const FAULT_CONTROL: usize = 0x38;

    /// GCMD/GSTS bits: translation on; the root table's address taken;
    /// write buffers flushed.
    pub const TRANSLATION: u32 = 1 << 31;
    pub const ROOT_POINTER: u32 = 1 << 30;
    pub const WRITE_BUFFER: u32 = 1 << 27;
    /// GCMD/GSTS: queued invalidation on; interrupt remapping on; the
    /// remapping table's pointer taken (one-shot); compatibility-format
    /// interrupts let through (never set here: with it clear, an old-
    /// style message is blocked and reported).
    pub const QUEUED: u32 = 1 << 26;
    pub const INTERRUPT_REMAPPING: u32 = 1 << 25;
    pub const INTERRUPT_POINTER: u32 = 1 << 24;
    pub const COMPATIBILITY: u32 = 1 << 23;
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
    /// ECAP: queued invalidation (QI), interrupt remapping (IR).
    pub const fn queued(ecap: u64) -> bool {
        ecap & (1 << 1) != 0
    }
    pub const fn remaps_interrupts(ecap: u64) -> bool {
        ecap & (1 << 3) != 0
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

/// What a device may do to memory mapped for it (K80). Said in the
/// last level's entry: VT-d grants a device the access every level on
/// the way allows, so a leaf without the write bit refuses its writes
/// however the tables above it are marked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    /// The device reads it only: memory a driver may only read (a
    /// client's data to be written to a disk). Its writes are refused
    /// and reported as faults.
    Read,
    Both,
}

/// Where second-level tables are, for `map_page` and `leaf`: the
/// kernel's frames, or a test's.
pub trait Tables {
    fn read(&self, table: u64, index: usize) -> u64;
    fn write(&mut self, table: u64, index: usize, value: u64);
    /// A new table page, zeroed: its address. None: no memory.
    fn new_table(&mut self) -> Option<u64>;
}

/// Maps the 4 KiB page at `virt` in the device's addresses to
/// `physical`, in the tables under `top` (`levels` deep), giving the
/// device `access`. Tables on the way are made as needed; false if one
/// could not be.
pub fn map_page(tables: &mut impl Tables, top: u64, levels: u32, virt: u64, physical: u64, access: Access) -> bool {
    let mut table = top;
    for level in (2..=levels).rev() {
        let at = index(virt, level);
        let value = tables.read(table, at);
        table = if value & 3 != 0 {
            value & ENTRY_ADDRESS
        } else {
            let Some(next) = tables.new_table() else { return false };
            tables.write(table, at, table_entry(next, true));
            next
        };
    }
    tables.write(table, index(virt, 1), table_entry(physical, access == Access::Both));
    true
}

/// The last level's entry for `virt`, if the tables on the way are
/// there (0 in it: not mapped).
pub fn leaf(tables: &impl Tables, top: u64, levels: u32, virt: u64) -> Option<u64> {
    let mut table = top;
    for level in (2..=levels).rev() {
        let value = tables.read(table, index(virt, level));
        if value & 3 == 0 {
            return None;
        }
        table = value & ENTRY_ADDRESS;
    }
    Some(tables.read(table, index(virt, 1)))
}

/// Interrupt remapping. The table: 2^(S+1) entries of 16 bytes; 256 here
/// (one 4 KiB page; TheTaaJ's 48 device lines and a few I/O APIC inputs
/// need far fewer).
pub const INTERRUPT_ENTRIES_LOG2: u32 = 8;

/// IRTA: the table's address and size (S), xAPIC destinations (EIME 0).
pub const fn interrupt_table(address: u64) -> u64 {
    (address & ENTRY_ADDRESS) | (INTERRUPT_ENTRIES_LOG2 - 1) as u64
}

/// An interrupt remapping table entry (128 bits): present, remapped
/// (not posted), fixed delivery to the CPU whose local APIC id is
/// `apic` (physical, xAPIC: DST bits 15:8), `vector`, edge or `level`
/// triggered - and only from `source`: one requester id (SVT 01, SQ 00:
/// all 16 bits compared), or a function behind a bridge to conventional
/// PCI, whose messages carry an alias - any requester on its buses (SVT
/// 10: SID's bits 15:8 the first bus, 7:0 the last). A message from
/// another device naming this entry is refused (fault 0x26).
pub const fn interrupt_entry(apic: u8, vector: u8, level: bool, source: Source) -> [u64; 2] {
    let low = 1 | (level as u64) << 4 | (vector as u64) << 16 | (apic as u64) << 40;
    let high = match source {
        Source::Exact(requester) => requester as u64 | 1 << 18,
        Source::Buses { first, last } => (first as u64) << 8 | last as u64 | 2 << 18,
    };
    [low, high]
}

/// A remappable MSI (address, data) naming entry `index`: the format
/// bit (4), the index's bits 14:0 at 19:5 and bit 15 at 2; no subhandle
/// (SHV 0), so the data is 0.
pub const fn remapped_message(index: u16) -> (u64, u32) {
    let index = index as u64;
    (0xFEE0_0000 | (index & 0x7FFF) << 5 | 1 << 4 | (index >> 15) << 2, 0)
}

/// An I/O APIC redirection entry in the remappable format: (low, high)
/// 32-bit halves. Format bit 48; the index's bits 14:0 at 63:49 and bit
/// 15 at 11; the vector kept in 7:0 (the I/O APIC matches its EOI to a
/// level-triggered input by it), polarity, trigger and mask as before.
pub const fn remapped_redirection(index: u16, vector: u8, active_low: bool, level: bool, masked: bool) -> (u32, u32) {
    let low = vector as u32 | (active_low as u32) << 13 | (level as u32) << 15 | (masked as u32) << 16 | ((index as u32) >> 15) << 11;
    let high = 1 << 16 | ((index as u32) & 0x7FFF) << 17;
    (low, high)
}

/// Queued invalidation's descriptors (128 bits each).
pub mod queue {
    /// Every context entry (global, G = 01).
    pub const fn context_all() -> [u64; 2] {
        [0x1 | 1 << 4, 0]
    }
    /// Every translation (global, G = 01), writes and reads drained.
    pub const fn iotlb_all() -> [u64; 2] {
        [0x2 | 1 << 4 | 1 << 6 | 1 << 7, 0]
    }
    /// Every cached interrupt entry (global: G 0).
    pub const fn interrupt_entries() -> [u64; 2] {
        [0x4, 0]
    }
    /// Done: write `data` to `status` (4-byte aligned) when every
    /// descriptor before this one is (SW).
    pub const fn wait(status: u64, data: u32) -> [u64; 2] {
        [0x5 | 1 << 5 | (data as u64) << 32, status & !3]
    }
    /// The queue: one 4 KiB page, 256 descriptors (QS 0, 128-bit ones).
    pub const ENTRIES: u32 = 256;
    /// IQT: where the next descriptor goes, in bytes.
    pub const fn tail(index: u32) -> u64 {
        ((index % ENTRIES) as u64) << 4
    }
}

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
    /// An interrupt-remapping fault (reasons 0x20 to 0x2F): the index of
    /// the entry the message asked for (FI bits 63:48). None for a DMA
    /// fault.
    pub interrupt: Option<u16>,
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
            interrupt: matches!((high >> 32) & 0xFF, 0x20..=0x2F).then_some((low >> 48) as u16),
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
            0x20 => "an interrupt entry past the table",
            0x21 => "an interrupt entry not present",
            0x22 => "a bad interrupt entry",
            0x23 => "the interrupt table not reachable",
            0x24 => "a bad remappable message",
            0x25 => "a compatibility-format interrupt, blocked",
            0x26 => "an interrupt entry for another source",
            0x27 => "a bad posted-interrupt entry",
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
        assert_eq!(dmar.units, alloc::vec![Unit { registers: 0xFED9_0000, segment: 0, all: true, scope: Vec::new(), io_apics: Vec::new() }]);
        assert!(dmar.remaps_interrupts, "flags bit 0");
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

    #[test]
    fn qemus_unit_with_interrupt_remapping_names_its_io_apic() {
        // QEMU's with intremap=on: the unit's scope names I/O APIC 0 as
        // requester ff:00.0 (its pseudo bus and devfn).
        let mut body = alloc::vec![47u8, 1];
        body.extend_from_slice(&[0; 10]);
        let mut unit = alloc::vec![0u8, 0, 24, 0, 1, 0, 0, 0];
        unit.extend_from_slice(&0xFED9_0000u64.to_le_bytes());
        unit.extend_from_slice(&[3, 8, 0, 0, 0, 0xFF, 0, 0]);
        body.extend_from_slice(&unit);
        let dmar = Dmar::parse(&table(&body)).unwrap();
        assert_eq!(dmar.units[0].io_apics, alloc::vec![(0, 0xFF00)]);
        assert!(dmar.units[0].scope.is_empty(), "an I/O APIC is not a PCI function");
        // Without the flag: the firmware does not offer it.
        body[1] = 0;
        assert!(!Dmar::parse(&table(&body)).unwrap().remaps_interrupts);
    }

    #[test]
    fn an_interrupt_entry_names_its_cpu_vector_and_one_source() {
        let [low, high] = interrupt_entry(3, 0x41, false, Source::Exact(0x0018));
        assert_eq!(low & 1, 1, "present");
        assert_eq!(low & 1 << 15, 0, "remapped, not posted");
        assert_eq!((low >> 2) & 1, 0, "physical destination");
        assert_eq!((low >> 4) & 1, 0, "edge");
        assert_eq!((low >> 5) & 7, 0, "fixed delivery");
        assert_eq!((low >> 16) & 0xFF, 0x41);
        assert_eq!((low >> 40) & 0xFF, 3, "xAPIC id in DST 15:8");
        assert_eq!(high & 0xFFFF, 0x0018, "the requester");
        assert_eq!((high >> 16) & 3, 0, "SQ: all 16 bits compared");
        assert_eq!((high >> 18) & 3, 1, "SVT: verify the requester");
        let [level, _] = interrupt_entry(0, 0x31, true, Source::Exact(0xFF00));
        assert_eq!((level >> 4) & 1, 1, "level");
        // Behind a bridge to conventional PCI: buses 2 to 3, SVT 10.
        let [_, buses] = interrupt_entry(0, 0x31, false, Source::Buses { first: 2, last: 3 });
        assert_eq!(buses & 0xFFFF, 0x0203, "SID: first bus, last bus");
        assert_eq!((buses >> 18) & 3, 2, "SVT: verify the bus");
        assert_eq!(interrupt_table(0x1234_5000), 0x1234_5000 | 7, "256 entries: S = 7");
    }

    #[test]
    fn remappable_messages_and_redirections_carry_the_index() {
        assert_eq!(remapped_message(0), (0xFEE0_0010, 0));
        assert_eq!(remapped_message(5), (0xFEE0_0000 | 5 << 5 | 1 << 4, 0));
        assert_eq!(remapped_message(0x8001), (0xFEE0_0000 | 1 << 5 | 1 << 4 | 1 << 2, 0), "bit 15 at 2");
        let (low, high) = remapped_redirection(9, 0x21, true, true, true);
        assert_eq!(low & 0xFF, 0x21);
        assert_eq!(low & (1 << 13 | 1 << 15 | 1 << 16), 1 << 13 | 1 << 15 | 1 << 16);
        assert_eq!(high, 1 << 16 | 9 << 17, "format bit 48; index 14:0 at 63:49");
        assert_eq!(remapped_redirection(0x8000, 0x21, false, false, false).0 & 1 << 11, 1 << 11, "index bit 15 at 11");
    }

    #[test]
    fn queued_invalidation_descriptors() {
        assert_eq!(queue::context_all(), [0x11, 0]);
        assert_eq!(queue::iotlb_all(), [0xD2, 0]);
        assert_eq!(queue::interrupt_entries(), [0x4, 0]);
        assert_eq!(queue::wait(0x2000_0040, 7), [0x25 | 7 << 32, 0x2000_0040]);
        assert_eq!(queue::tail(1), 0x10);
        assert_eq!(queue::tail(256), 0, "the queue wraps");
        assert!(reg::queued(1 << 1) && reg::remaps_interrupts(1 << 3));
        assert!(!reg::remaps_interrupts(1 << 1));
    }

    #[test]
    fn an_interrupt_remapping_fault_says_its_entry() {
        // Reason 0x26 (another source's entry), index 4, from 00:03.0.
        let fault = Fault::from_words(4 << 48, 1 << 63 | 0x26 << 32 | 0x0018).unwrap();
        assert_eq!(fault.interrupt, Some(4));
        assert_eq!((fault.bus, fault.device, fault.function), (0, 3, 0));
        assert_eq!(fault.why(), "an interrupt entry for another source");
        let blocked = Fault::from_words(0, 1 << 63 | 0x25 << 32 | 0x0018).unwrap();
        assert_eq!(blocked.why(), "a compatibility-format interrupt, blocked");
        // A DMA fault has none.
        assert_eq!(Fault::from_words(0x1000, 1 << 63 | 0x05 << 32).unwrap().interrupt, None);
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

    /// Tables in a map: (table, index) to entry; new tables numbered
    /// from 0x10_0000 up, a page apart.
    #[derive(Default)]
    struct Memory {
        entries: std::collections::BTreeMap<(u64, usize), u64>,
        next: u64,
    }

    impl Tables for Memory {
        fn read(&self, table: u64, index: usize) -> u64 {
            self.entries.get(&(table, index)).copied().unwrap_or(0)
        }
        fn write(&mut self, table: u64, index: usize, value: u64) {
            self.entries.insert((table, index), value);
        }
        fn new_table(&mut self) -> Option<u64> {
            self.next += 0x1000;
            Some(0x10_0000 + self.next)
        }
    }

    #[test]
    fn a_read_only_mapping_has_no_write_bit_and_a_read_write_one_has_both() {
        let mut tables = Memory::default();
        let top = 0x1000;
        for levels in [3, 4] {
            let (reads, both) = (0x100_0000 + u64::from(levels) * 0x10_0000, 0x100_1000 + u64::from(levels) * 0x10_0000);
            assert!(map_page(&mut tables, top, levels, reads, 0x5000_0000, Access::Read));
            assert!(map_page(&mut tables, top, levels, both, 0x5000_1000, Access::Both));
            // The leaf: present and readable (bit 0) for both; writable
            // (bit 1) only for Both. The address is the page's.
            let read_leaf = leaf(&tables, top, levels, reads).unwrap();
            let both_leaf = leaf(&tables, top, levels, both).unwrap();
            assert_eq!(read_leaf & 3, 1, "a read-only mapping: read, not write");
            assert_eq!(both_leaf & 3, 3, "a read-write mapping: both");
            assert_eq!(read_leaf & ENTRY_ADDRESS, 0x5000_0000);
            assert_eq!(both_leaf & ENTRY_ADDRESS, 0x5000_1000);
            // Mapped again the other way: the bit follows.
            assert!(map_page(&mut tables, top, levels, reads, 0x5000_0000, Access::Both));
            assert_eq!(leaf(&tables, top, levels, reads).unwrap() & 3, 3);
            assert!(map_page(&mut tables, top, levels, reads, 0x5000_0000, Access::Read));
            assert_eq!(leaf(&tables, top, levels, reads).unwrap() & 3, 1);
        }
        // Nothing mapped there: no tables on the way, or an empty leaf.
        assert_eq!(leaf(&tables, top, 4, 0x7000_0000_0000), None);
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
        assert_eq!(fault, Fault { address: 0x10_0000, reason: 5, bus: 0, device: 4, function: 0, write: true, interrupt: None });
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
