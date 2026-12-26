//! AMD-Vi, the IOMMU of AMD's PCs (K221): what the kernel's `iommu`
//! module needs that is not a register access - the ACPI table that says
//! where the units are (IVRS), the device table's entries, the commands
//! and the event log's records. All of it tested on the host.
//!
//! What the hardware does: every DMA carries its requester's 16-bit
//! device ID (bus, device, function). The unit looks it up in one flat
//! device table - 65536 entries of 32 bytes, 2 MiB - and finds the
//! device's page tables (iotables::Format::Amd) and its domain. Where
//! Intel's unit is told about changes through registers, this one reads
//! commands from a ring in memory, and writes what it refused into
//! another (the event log).
//!
//! An entry that is valid, with translation valid, mode 0 ("no
//! translation") and neither read nor write allowed, lets the device
//! reach nothing at all: every function the kernel has not handed out
//! gets one, so that a device nobody drives is confined too.

use alloc::vec::Vec;

use crate::acpi::{AcpiError, Table};

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// A requester's device ID: bus, device, function as one number.
pub const fn device_id(bus: u8, device: u8, function: u8) -> u16 {
    (bus as u16) << 8 | (device as u16) << 3 | function as u16
}

/// One unit (IVHD): where its registers are, and which device IDs it
/// translates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub registers: u64,
    pub segment: u16,
    /// The unit's own device ID (it is a PCI function itself).
    pub id: u16,
    /// The device IDs it was given, as inclusive ranges ("select all"
    /// is 0..=0xFFFF).
    pub ranges: Vec<(u16, u16)>,
    /// The I/O APICs whose messages pass through it (IVHD special
    /// entries, 0x48, variety 1): (I/O APIC id, the device ID its
    /// messages carry). Interrupt remapping looks an I/O APIC's entries
    /// up by that ID, so one not named here cannot be given any.
    pub io_apics: Vec<(u8, u16)>,
}

/// The IVRS table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ivrs {
    /// Bits of address a device can make (IVinfo's VAsize; 0 if the
    /// firmware did not say).
    pub address_bits: u8,
    pub units: Vec<Unit>,
    /// Memory to be mapped one to one for some devices (IVMD with its
    /// unity bit - as VT-d's RMRR): (first ID, last ID, start, end
    /// exclusive).
    pub reserved: Vec<(u16, u16, u64, u64)>,
}

impl Ivrs {
    pub fn parse(table: &Table) -> Result<Ivrs, AcpiError> {
        let body = table.body();
        if body.len() < 12 {
            return Err(AcpiError::BadLength(table.address));
        }
        let info = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let mut ivrs = Ivrs { address_bits: ((info >> 15) & 0x7F) as u8, units: Vec::new(), reserved: Vec::new() };
        // IVinfo (4), reserved (8); then the blocks: a type (u8), flags
        // (u8), a length (u16), the rest.
        let mut rest = &body[12..];
        while rest.len() >= 4 {
            let (kind, length) = (rest[0], usize::from(u16_at(rest, 2)));
            if length < 4 || length > rest.len() {
                return Err(AcpiError::BadLength(table.address));
            }
            let block = &rest[..length];
            match kind {
                // IVHD: 0x10's header is 24 bytes, 0x11's and 0x40's 40
                // (with the extended-feature register's image). The same
                // unit is usually described by two of them, for older
                // and newer readers: kept once, by its registers.
                0x10 | 0x11 | 0x40 => {
                    let header = if kind == 0x10 { 24 } else { 40 };
                    if length < header {
                        return Err(AcpiError::BadLength(table.address));
                    }
                    let registers = u64_at(block, 8);
                    if !ivrs.units.iter().any(|u| u.registers == registers) {
                        ivrs.units.push(Unit {
                            registers,
                            segment: u16_at(block, 16),
                            id: u16_at(block, 4),
                            ranges: device_ranges(&block[header..]),
                            io_apics: io_apics(&block[header..]),
                        });
                    }
                }
                // IVMD: for all (0x20), one (0x21) or a range (0x22) of
                // device IDs; flags bit 0 "unity": mapped one to one.
                0x20..=0x22 if length >= 32 => {
                    if block[1] & 1 != 0 {
                        let (start, size) = (u64_at(block, 16), u64_at(block, 24));
                        let (first, last) = match kind {
                            0x20 => (0, 0xFFFF),
                            0x21 => (u16_at(block, 4), u16_at(block, 4)),
                            _ => (u16_at(block, 4), u16_at(block, 6)),
                        };
                        ivrs.reserved.push((first, last, start & !0xFFF, (start + size + 0xFFF) & !0xFFF));
                    }
                }
                _ => {}
            }
            rest = &rest[length..];
        }
        Ok(ivrs)
    }

    /// The unit that translates device `id` on segment 0.
    pub fn unit_for(&self, id: u16) -> Option<&Unit> {
        self.units.iter().find(|u| u.segment == 0 && u.ranges.iter().any(|&(first, last)| (first..=last).contains(&id)))
    }
}

/// An IVHD's device entries, as ranges of IDs. Entries are 4, 8, 16 or
/// 32 bytes by their type's top bits, and 0xF0 (an ACPI device named by
/// its HID) has its own length. Aliases are read as the ID they select:
/// the alias is what the unit then sees, and it is on the same unit.
fn device_ranges(mut bytes: &[u8]) -> Vec<(u16, u16)> {
    let mut ranges = Vec::new();
    let mut start: Option<u16> = None;
    while !bytes.is_empty() {
        let kind = bytes[0];
        let length = match kind {
            0xF0 if bytes.len() >= 22 => 22 + usize::from(bytes[21]),
            0x00..=0x3F => 4,
            0x40..=0x7F => 8,
            0x80..=0xBF => 16,
            0xC0..=0xEF => 32,
            _ => break,
        };
        if length > bytes.len() {
            break;
        }
        let id = if bytes.len() >= 3 { u16_at(bytes, 1) } else { 0 };
        match kind {
            0x01 => ranges.push((0, 0xFFFF)),            // all
            0x02 | 0x42 | 0x46 => ranges.push((id, id)), // one (plain, alias, extended)
            0x03 | 0x43 | 0x47 => start = Some(id),      // a range's start
            0x04 => {
                if let Some(first) = start.take() {
                    ranges.push((first, id));
                }
            }
            _ => {}
        }
        bytes = &bytes[length..];
    }
    ranges
}

/// An IVHD's special entries (0x48, 8 bytes: type, reserved, DTE
/// setting, handle, source device ID, variety) for I/O APICs (variety
/// 1): (the I/O APIC's id - the handle - and the device ID it sends as).
fn io_apics(mut bytes: &[u8]) -> Vec<(u8, u16)> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let kind = bytes[0];
        let length = match kind {
            0xF0 if bytes.len() >= 22 => 22 + usize::from(bytes[21]),
            0x00..=0x3F => 4,
            0x40..=0x7F => 8,
            0x80..=0xBF => 16,
            0xC0..=0xEF => 32,
            _ => break,
        };
        if length > bytes.len() {
            break;
        }
        if kind == 0x48 && bytes[7] == 1 {
            found.push((bytes[4], u16_at(bytes, 5)));
        }
        bytes = &bytes[length..];
    }
    found
}

/// The registers (offsets into a unit's 16 KiB), and their bits.
pub mod reg {
    pub const DEVICE_TABLE: usize = 0x0000;
    pub const COMMAND_BUFFER: usize = 0x0008;
    pub const EVENT_LOG: usize = 0x0010;
    pub const CONTROL: usize = 0x0018;
    pub const EXTENDED_FEATURES: usize = 0x0030;
    pub const COMMAND_HEAD: usize = 0x2000;
    pub const COMMAND_TAIL: usize = 0x2008;
    pub const EVENT_HEAD: usize = 0x2010;
    pub const EVENT_TAIL: usize = 0x2018;
    pub const STATUS: usize = 0x2020;
    /// How much of the registers to map.
    pub const SIZE: u64 = 0x4000;

    /// CONTROL: translation on; the event log written; the command
    /// buffer read.
    pub const ENABLE: u64 = 1 << 0;
    pub const EVENT_LOG_ON: u64 = 1 << 2;
    pub const COMMANDS_ON: u64 = 1 << 12;
    /// STATUS: the event log overflowed (written 1 to clear); the
    /// command buffer is being read.
    pub const EVENT_OVERFLOW: u64 = 1 << 0;
    pub const COMMANDS_RUNNING: u64 = 1 << 4;

    /// The device table's base register: its address, and its size in
    /// 4 KiB pages less one (511: all 65536 entries).
    pub const fn device_table(address: u64, pages: u64) -> u64 {
        address | (pages - 1)
    }
    /// A ring's base register (command buffer, event log): its address
    /// and log2 of its entries (8 at least: 256 entries).
    pub const fn ring(address: u64, log2_entries: u32) -> u64 {
        address | (log2_entries as u64) << 56
    }
    /// The extended features say INVALIDATE_IOMMU_ALL is understood
    /// (IASup).
    pub const fn invalidates_all(features: u64) -> bool {
        features & 1 << 6 != 0
    }
}

/// The device table: 65536 entries of 32 bytes.
pub const DEVICE_TABLE_PAGES: u64 = 512;

/// A device table entry (four 64-bit words; the hardware reads only the
/// first two here): valid, translation valid, `levels` of tables at
/// `tables`, read and write as the tables say, domain `domain`.
pub const fn device_entry(tables: u64, levels: u32, domain: u16) -> [u64; 4] {
    let first = 1 | 1 << 1 | (levels as u64) << 9 | tables | crate::iotables::AMD_READ | crate::iotables::AMD_WRITE;
    [first, domain as u64, 0, 0]
}

/// Interrupt remapping (K27): each device ID's interrupts go through a
/// table of its own, named in its device table entry. 2^8 entries of 4
/// bytes (the 32-bit format: no guest APIC, xAPIC destinations): one
/// 1 KiB block, 128-byte aligned. An MSI's data bits 10:0 are the index
/// into its sender's table; an I/O APIC's redirection entry gives it in
/// the vector field, so an I/O APIC's indices are its vectors (its
/// EOIs then still match the vector it is told).
pub const INTERRUPT_ENTRIES_LOG2: u32 = 8;
pub const INTERRUPT_TABLE_BYTES: u64 = 4 << INTERRUPT_ENTRIES_LOG2;

/// A device table entry's third word for remapped interrupts: IV (the
/// fields valid), the table's size and address, IntCtl 10b (fixed and
/// arbitrated interrupts remapped). INIT, ExtINT, NMI, LINT0 and LINT1
/// passes stay clear: a device sending those is refused.
pub const fn interrupt_word(table: u64) -> u64 {
    1 | (INTERRUPT_ENTRIES_LOG2 as u64) << 1 | (table & 0x000F_FFFF_FFFF_FFC0) | 2 << 60
}

/// An interrupt remapping table entry (32-bit format): RemapEn, fixed,
/// physical destination `apic` (bits 15:8), `vector` (bits 23:16).
pub const fn interrupt_entry(apic: u8, vector: u8) -> u32 {
    1 | (apic as u32) << 8 | (vector as u32) << 16
}

/// The device ID a source's interrupts carry, whose table they go
/// through: its own, or (behind a bridge to conventional PCI) the
/// alias - the bridge's secondary bus, 00.0.
pub const fn source_id(source: crate::pci::Source) -> u16 {
    match source {
        crate::pci::Source::Exact(requester) => requester,
        crate::pci::Source::Buses { first, .. } => (first as u16) << 8,
    }
}

/// A device's MSI naming entry `index` of its table: the usual address
/// (the unit reads its destination from the entry) and the index as the
/// data's bits 10:0.
pub const fn remapped_message(index: u16) -> (u64, u32) {
    (0xFEE0_0000, (index & 0x7FF) as u32)
}

/// The entry of a device that may reach nothing: valid, translation
/// valid, mode 0, neither read nor write.
pub const BLOCKED: [u64; 4] = [1 | 1 << 1, 0, 0, 0];

/// The command ring, `bytes` long (a power of two), 16 bytes a command.
pub mod ring {
    /// How many commands may go in at byte offset `tail` without
    /// reaching the head the unit reads from (`head`, COMMAND_HEAD as
    /// read): one entry always stays empty, as head == tail is an empty
    /// ring (k221-rest-2's fifth review: the tail went on past a head
    /// that never moved, and a full ring then looked empty).
    pub const fn room(head: u64, tail: u64, bytes: u64) -> u64 {
        let (head, tail) = (head % bytes & !0xF, tail % bytes & !0xF);
        (head + bytes - tail - 16) % bytes / 16
    }
}

/// The commands used, each 16 bytes as two words. (The ring is read by
/// the unit from the head to the tail the kernel writes.)
pub mod command {
    /// COMPLETION_WAIT: when every command before it is done, the unit
    /// writes `value` at `address` (8-byte aligned) - which the kernel
    /// waits to see.
    pub const fn completion_wait(address: u64, value: u64) -> [u64; 2] {
        [(address & 0x000F_FFFF_FFFF_FFF8) | 1 | 1 << 60, value]
    }
    /// INVALIDATE_DEVTAB_ENTRY: forget what was read of device `id`'s
    /// entry.
    pub const fn device(id: u16) -> [u64; 2] {
        [id as u64 | 2 << 60, 0]
    }
    /// INVALIDATE_IOMMU_PAGES, every page of `domain`'s (S = 1 and the
    /// all-ones address; PDE = 1, the tables' entries too).
    pub const fn pages(domain: u16) -> [u64; 2] {
        [(domain as u64) << 32 | 3 << 60, 0x7FFF_FFFF_FFFF_F000 | 1 << 1 | 1]
    }
    /// INVALIDATE_INTERRUPT_TABLE: forget what was read of device
    /// `id`'s interrupt remapping table.
    pub const fn interrupt_table(id: u16) -> [u64; 2] {
        [id as u64 | 5 << 60, 0]
    }
    /// INVALIDATE_IOMMU_ALL: forget everything (if `invalidates_all`).
    pub const ALL: [u64; 2] = [8 << 60, 0];
}

/// An event log record (16 bytes) as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub code: u8,
    pub id: u16,
    /// Bits 27:16 of the second word: the kind's flags.
    pub flags: u16,
    pub address: u64,
}

impl Event {
    pub const fn from_words(low: u64, high: u64) -> Event {
        Event { code: (low >> 60) as u8, id: low as u16, flags: ((low >> 48) & 0xFFF) as u16, address: high }
    }

    /// Whether an IO_PAGE_FAULT was a write: its RW flag, read only
    /// when PR says the page was there (a permission fault) - for a page
    /// that was not, QEMU's records leave RW clear whatever the access
    /// was, so None: not known.
    pub const fn write(&self) -> Option<bool> {
        if self.flags & (1 << 4) != 0 {
            Some(self.flags & (1 << 5) != 0)
        } else {
            None
        }
    }

    /// An IO_PAGE_FAULT that was an interrupt: refused by interrupt
    /// remapping - no entry there, or not remapped. Its I flag says so,
    /// but QEMU sets I on every page fault (`amdvi_page_fault`), DMA or
    /// not - so the address must be an interrupt's too (0xFEEx_xxxx,
    /// which the unit never translates as DMA).
    pub const fn interrupt(&self) -> bool {
        self.code == 0x2 && self.flags & (1 << 3) != 0 && self.address >> 20 == 0xFEE
    }

    pub fn why(&self) -> &'static str {
        if self.interrupt() {
            return "an interrupt with no entry in its table, or of a kind not passed";
        }
        match self.code {
            0x1 => "its device table entry is not valid",
            0x2 => "nothing mapped there, or not allowed",
            0x3 => "the device table could not be read",
            0x4 => "a page table could not be read",
            0x5 => "a command could not be read",
            0x6 => "an illegal command",
            _ => "an event",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(body: &[u8]) -> Table {
        let mut bytes = alloc::vec![0u8; 36];
        bytes[0..4].copy_from_slice(b"IVRS");
        bytes.extend_from_slice(body);
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        Table { address: 0x2000, bytes }
    }

    /// As QEMU's `-device amd-iommu` writes it: IVHD 0x10 and 0x11 for
    /// the same unit at 0xFED80000 (its device ID 00:03.0 here), each
    /// selecting all devices, then a range entry.
    fn qemu() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(48u32 << 15 | 40 << 8).to_le_bytes());
        body.extend_from_slice(&[0; 8]);
        for (kind, header) in [(0x10u8, 24usize), (0x11, 40)] {
            let mut block = alloc::vec![0u8; header];
            block[0] = kind;
            block[4..6].copy_from_slice(&device_id(0, 3, 0).to_le_bytes());
            block[8..16].copy_from_slice(&0xFED8_0000u64.to_le_bytes());
            block.extend_from_slice(&[1, 0, 0, 0]); // select all
            block.extend_from_slice(&[3, 0x00, 0x01, 0]); // start 01:00.0
            block.extend_from_slice(&[4, 0xFF, 0x01, 0]); // end 01:1f.7
            let length = block.len() as u16;
            block[2..4].copy_from_slice(&length.to_le_bytes());
            body.extend_from_slice(&block);
        }
        body
    }

    #[test]
    fn qemus_table_has_one_unit_for_every_device() {
        let ivrs = Ivrs::parse(&table(&qemu())).unwrap();
        assert_eq!(ivrs.address_bits, 48);
        assert_eq!(ivrs.units.len(), 1, "IVHD 10h and 11h describe one unit");
        let unit = &ivrs.units[0];
        assert_eq!((unit.registers, unit.segment, unit.id), (0xFED8_0000, 0, 0x18));
        assert_eq!(unit.ranges, alloc::vec![(0, 0xFFFF), (0x100, 0x1FF)]);
        assert_eq!(ivrs.unit_for(device_id(0, 4, 0)).unwrap().registers, 0xFED8_0000);
    }

    #[test]
    fn two_units_split_the_devices_and_unity_ranges_are_read() {
        let mut body = alloc::vec![0u8; 12];
        for (base, first, last) in [(0xF000_0000u64, 0x0000u16, 0x00FF), (0xF100_0000, 0x0100, 0x01FF)] {
            let mut block = alloc::vec![0u8; 24];
            block[0] = 0x10;
            block[8..16].copy_from_slice(&base.to_le_bytes());
            block.extend_from_slice(&[3, first as u8, (first >> 8) as u8, 0]);
            block.extend_from_slice(&[4, last as u8, (last >> 8) as u8, 0]);
            // An ACPI-named device (0xF0), its UID 3 bytes long: skipped
            // by its own length.
            let mut hid = alloc::vec![0u8; 22];
            hid[0] = 0xF0;
            hid[21] = 3;
            block.extend_from_slice(&hid);
            block.extend_from_slice(&[0; 3]);
            block.extend_from_slice(&[2, 0x08, 0x02, 0]); // one: 02:01.0
            let length = block.len() as u16;
            block[2..4].copy_from_slice(&length.to_le_bytes());
            body.extend_from_slice(&block);
        }
        // IVMD for 00:14.0 alone, unity, 0x7000_0000 + 0x1_0000.
        let mut ivmd = alloc::vec![0u8; 32];
        ivmd[0] = 0x21;
        ivmd[1] = 1 | 2 | 4;
        ivmd[2] = 32;
        ivmd[4..6].copy_from_slice(&device_id(0, 0x14, 0).to_le_bytes());
        ivmd[16..24].copy_from_slice(&0x7000_0000u64.to_le_bytes());
        ivmd[24..32].copy_from_slice(&0x1_0000u64.to_le_bytes());
        body.extend_from_slice(&ivmd);
        let ivrs = Ivrs::parse(&table(&body)).unwrap();
        assert_eq!(ivrs.units.len(), 2);
        assert_eq!(ivrs.unit_for(device_id(0, 0x14, 0)).unwrap().registers, 0xF000_0000);
        assert_eq!(ivrs.unit_for(device_id(1, 0, 0)).unwrap().registers, 0xF100_0000);
        assert_eq!(ivrs.units[0].ranges, alloc::vec![(0, 0xFF), (0x208, 0x208)]);
        assert!(ivrs.unit_for(device_id(3, 0, 0)).is_none());
        assert_eq!(ivrs.reserved, alloc::vec![(0xA0, 0xA0, 0x7000_0000, 0x7001_0000)]);
    }

    #[test]
    fn a_block_longer_than_the_table_is_refused() {
        let mut body = qemu();
        body[14] = 0xF0; // the first IVHD's length, high byte
        assert_eq!(Ivrs::parse(&table(&body)), Err(AcpiError::BadLength(0x2000)));
        let mut body = qemu();
        body[14] = 3; // shorter than a block's own header
        assert_eq!(Ivrs::parse(&table(&body)), Err(AcpiError::BadLength(0x2000)));
    }

    #[test]
    fn entries_and_commands() {
        let entry = device_entry(0x12_3000, 4, 7);
        assert_eq!(entry[0], 0x12_3000 | 3 | 4 << 9 | 3 << 61);
        assert_eq!(entry[1], 7);
        assert_eq!(BLOCKED[0] & (3 << 61), 0, "a blocked device reads and writes nothing");
        assert_eq!(reg::device_table(0x40_0000, DEVICE_TABLE_PAGES), 0x40_01FF);
        assert_eq!(reg::ring(0x5000, 8), 0x0800_0000_0000_5000);
        assert_eq!(command::completion_wait(0x6008, 9), [0x1000_0000_0000_6009, 9]);
        assert_eq!(command::device(0x18), [0x2000_0000_0000_0018, 0]);
        assert_eq!(command::pages(5)[0], 0x3000_0005_0000_0000);
        assert_eq!(command::pages(5)[1] & 3, 3);
        assert_eq!(command::ALL[0] >> 60, 8);
        let bytes = 4096;
        assert_eq!(ring::room(0x50, 0x50, bytes), 255, "empty: every entry but one");
        assert_eq!(ring::room(0x60, 0x50, bytes), 0, "full: the tail just behind the head");
        assert_eq!(ring::room(0x50, 0x60, bytes), 254);
        assert_eq!(ring::room(0, 0xFF0, bytes), 0, "full across the wrap");
        assert_eq!(ring::room(0x20, 0xFF0, bytes), 2, "the free run wraps past the ring's end");
        assert_eq!(ring::room(0x1_0000_0020, 0xFF0, bytes), 2, "COMMAND_HEAD's other bits are not the offset");
        assert_eq!(ring::room(0x2F, 0xFF0, bytes), 2, "the low bits are not either");
        assert!(reg::invalidates_all(1 << 6) && !reg::invalidates_all(0));
    }

    #[test]
    fn a_page_fault_reads_as_qemu_writes_it() {
        // QEMU's amdvi_encode_event: the ID in bits 15:0, the code and
        // flags as one 16-bit "info" at bit 48; the address after.
        let info: u64 = 2 << 12 | 1 << 3;
        let event = Event::from_words(0x0020 | info << 48, 0x100_0200);
        assert_eq!(event.code, 2);
        assert_eq!(event.id, 0x20);
        assert_eq!(event.address, 0x100_0200);
        assert_eq!(event.why(), "nothing mapped there, or not allowed");
        assert_eq!(event.write(), None, "not present: not known");
        let denied = Event::from_words(0x0020 | (2u64 << 12 | 1 << 4 | 1 << 5) << 48, 0x100_0200);
        assert_eq!(denied.write(), Some(true));
    }

    #[test]
    fn an_io_apic_named_in_a_special_entry() {
        // QEMU's with intremap: I/O APIC 0 sending as 00:14.0 (0xA0).
        let mut block = alloc::vec![0u8; 24];
        block[0] = 0x10;
        block[8..16].copy_from_slice(&0xFED8_0000u64.to_le_bytes());
        block.extend_from_slice(&[1, 0, 0, 0]);
        block.extend_from_slice(&[0x48, 0, 0, 0xD7, 0, 0xA0, 0, 1]);
        block.extend_from_slice(&[0x48, 0, 0, 0, 7, 0xA8, 0, 2]); // an HPET: not an I/O APIC
        let length = block.len() as u16;
        block[2..4].copy_from_slice(&length.to_le_bytes());
        let mut body = alloc::vec![0u8; 12];
        body.extend_from_slice(&block);
        let ivrs = Ivrs::parse(&table(&body)).unwrap();
        assert_eq!(ivrs.units[0].io_apics, alloc::vec![(0, 0xA0)]);
        assert_eq!(ivrs.units[0].ranges, alloc::vec![(0, 0xFFFF)], "the special entries are not ranges");
    }

    #[test]
    fn interrupt_remapping_encodings() {
        let word = interrupt_word(0x12_3480);
        assert_eq!(word & 1, 1, "IV");
        assert_eq!(word >> 1 & 0xF, 8, "256 entries");
        assert_eq!(word & 0x000F_FFFF_FFFF_FFC0, 0x12_3480, "the table, 64-byte field");
        assert_eq!(word >> 60 & 3, 2, "IntCtl: remapped");
        assert_eq!(word >> 56 & 0xF, 0, "INIT, ExtINT, NMI, LINT0 not passed");
        assert_eq!(word >> 63, 0, "LINT1 not passed");
        assert_eq!(INTERRUPT_TABLE_BYTES, 1024);
        assert_eq!(interrupt_entry(3, 0x41), 1 | 3 << 8 | 0x41 << 16);
        assert_eq!(remapped_message(0x41), (0xFEE0_0000, 0x41));
        assert_eq!(remapped_message(0xFFFF).1, 0x7FF, "11 bits");
        assert_eq!(command::interrupt_table(0x00A0), [0xA0 | 5 << 60, 0]);
        assert_eq!(source_id(crate::pci::Source::Exact(0x0310)), 0x0310);
        assert_eq!(source_id(crate::pci::Source::Buses { first: 5, last: 6 }), 0x0500, "the alias: secondary bus, 00.0");
        // An index is the vector, so the message is the ordinary one.
        assert_eq!(remapped_message(0x41).1, crate::pci::msi_message(2, 0x41).1);
        // An interrupt refused: IO_PAGE_FAULT with I set.
        let refused = Event::from_words(0x0010 | 2 << 60 | 1 << 51, 0xFEE0_0000);
        assert!(refused.interrupt());
        assert!(refused.why().starts_with("an interrupt"));
        assert!(!Event::from_words(0x0010 | 2 << 60, 0x1000).interrupt());
    }
}
