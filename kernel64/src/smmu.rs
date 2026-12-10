//! Arm's SMMUv3 (K27 on AArch64): the shapes of what it reads - its
//! stream table entries, context descriptors, page tables, commands -
//! and the event records it writes. Kept apart from the hardware (the
//! kernel's `iommu_smmu.rs` drives it) so that they are tested on the
//! host, as `vtd` is for the PC's unit.
//!
//! Stage 1, not stage 2. Both confine a device as well; stage 1 is what
//! every SMMUv3 with translation has (stage 2 is optional - QEMU's has
//! had it only since 8.1, and only when asked with `stage=2`), and its
//! tables are the CPU's own format, with the read-only bit (AP[2]) the
//! DMA_MAP read-only mapping needs. Each device a context descriptor of
//! its own (one per stream: S1CDMax 0), its own address space ID and its
//! own tables; 4 KiB granules whatever the kernel's page size, 39-bit
//! device addresses (three levels, as the PC's unit walks at least).
//!
//! The SMMU v3 architecture specification (IHI 0070) names every field;
//! its section numbers are given where a field is set.

pub use crate::vtd::{index, Access, Tables};

/// What one page-table entry maps: 4 KiB. A kernel page of 16 or 64 KiB
/// is several of them.
pub const GRANULE: u64 = 1 << 12;

/// Device addresses: 39 bits (T0SZ 25), three levels of tables.
pub const LEVELS: u32 = 3;
pub const INPUT_BITS: u32 = 39;

/// Registers (6.3), in the first 64 KiB page, and two in the second.
pub mod reg {
    pub const IDR0: usize = 0x00;
    pub const IDR1: usize = 0x04;
    pub const IDR5: usize = 0x14;
    pub const CR0: usize = 0x20;
    pub const CR0ACK: usize = 0x24;
    pub const CR1: usize = 0x28;
    pub const CR2: usize = 0x2C;
    pub const IRQ_CTRL: usize = 0x50;
    pub const IRQ_CTRLACK: usize = 0x54;
    pub const GERROR: usize = 0x60;
    pub const GERRORN: usize = 0x64;
    pub const STRTAB_BASE: usize = 0x80;
    pub const STRTAB_BASE_CFG: usize = 0x88;
    pub const CMDQ_BASE: usize = 0x90;
    pub const CMDQ_PROD: usize = 0x98;
    pub const CMDQ_CONS: usize = 0x9C;
    pub const EVENTQ_BASE: usize = 0xA0;
    pub const EVENTQ_PROD: usize = 0x1_00A8;
    pub const EVENTQ_CONS: usize = 0x1_00AC;
    /// Both 64 KiB pages.
    pub const SIZE: u64 = 0x2_0000;

    pub const CR0_SMMUEN: u32 = 1 << 0;
    pub const CR0_EVENTQEN: u32 = 1 << 2;
    pub const CR0_CMDQEN: u32 = 1 << 3;
    pub const IRQ_GERROR: u32 = 1 << 0;
    pub const IRQ_EVENTQ: u32 = 1 << 2;
    /// CR1: the tables and queues inner and outer write-back cacheable,
    /// inner shareable - the CPUs' memory, coherent.
    pub const CR1_CACHED: u32 = 3 << 10 | 1 << 8 | 1 << 6 | 3 << 4 | 1 << 2 | 1;
    /// CR2: a stream ID past the table is recorded (RECINVSID).
    pub const CR2_RECORD_BAD_STREAM: u32 = 1 << 1;

    /// IDR0: stage-1 translation, AArch64 tables.
    pub const fn stage1(idr0: u32) -> bool {
        idr0 & 1 << 1 != 0 && (idr0 >> 2) & 3 >= 2
    }
    /// IDR1: how many bits of stream ID, and the queues' largest sizes.
    pub const fn stream_bits(idr1: u32) -> u32 {
        idr1 & 0x3F
    }
    pub const fn command_queue_bits(idr1: u32) -> u32 {
        (idr1 >> 21) & 0x1F
    }
    pub const fn event_queue_bits(idr1: u32) -> u32 {
        (idr1 >> 16) & 0x1F
    }
    /// IDR5: 4 KiB granules; the output (physical) address size, as
    /// the CD's IPS field says it.
    pub const fn granule_4k(idr5: u32) -> bool {
        idr5 & 1 << 4 != 0
    }
    pub const fn output_size(idr5: u32) -> u64 {
        (idr5 & 7) as u64
    }
}

/// A stream table entry (5.2): valid, stage-1 translation with stage 2
/// bypassed (Config 0b101), one context descriptor at `cd` (S1Fmt 0,
/// S1CDMax 0), fetched write-back cacheable (S1CIR, S1COR, S1CSH).
pub const fn stream_entry(cd: u64) -> [u64; 8] {
    let word0 = 1 | 0b101 << 1 | (cd & 0x000F_FFFF_FFFF_FFC0);
    let word1 = 1 << 2 | 1 << 4 | 3 << 6;
    [word0, word1, 0, 0, 0, 0, 0, 0]
}

/// The memory attributes the page entries' AttrIndx 0 names: normal
/// memory, write-back - the CPUs' own, and coherent.
pub const MAIR: u64 = 0xFF;

/// A context descriptor (5.4): valid, AArch64 tables at `tables`, for
/// INPUT_BITS of device address with 4 KiB granules, walked write-back
/// and inner shareable; TTB1 unused (EPD1); faults recorded (R) and the
/// access aborted (A), not stalled; address space `asid`, its own (ASET:
/// not shared with the CPUs' broadcast invalidations); `output` the
/// physical address size (IDR5.OAS).
pub const fn context_descriptor(tables: u64, asid: u16, output: u64) -> [u64; 8] {
    let t0sz = (64 - INPUT_BITS) as u64;
    let word0 = t0sz | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 30 | 1 << 31 | (output & 7) << 32 | 1 << 41 | 1 << 45 | 1 << 46 | 1 << 47 | (asid as u64) << 48;
    let word1 = tables & 0x000F_FFFF_FFFF_FFF0;
    [word0, word1, 0, MAIR, 0, 0, 0, 0]
}

/// The address bits of a table or page entry.
pub const ENTRY_ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;

/// A table entry: valid, a table (bits 1:0 = 0b11).
pub const fn table_entry(next: u64) -> u64 {
    (next & ENTRY_ADDRESS) | 0b11
}

/// A last-level (page) entry for `physical`: valid page, AttrIndx 0,
/// inner shareable, the access flag set (no fault on first use), never
/// executable (XN), and AP (D5.4.4): read-write, or read-only - AP[2]
/// set - for Access::Read. AP[1] set both ways: a device's accesses are
/// unprivileged ones.
pub const fn page_entry(physical: u64, access: Access) -> u64 {
    let ap: u64 = match access {
        Access::Both => 0b01,
        Access::Read => 0b11,
    };
    (physical & ENTRY_ADDRESS) | 0b11 | ap << 6 | 3 << 8 | 1 << 10 | 1 << 54
}

/// Whether a page entry lets the device write.
pub const fn writable(entry: u64) -> bool {
    entry & 1 != 0 && (entry >> 7) & 1 == 0
}

/// Maps the 4 KiB at `virt` to `physical` in the tables under `top`
/// (LEVELS deep), giving the device `access`; tables made as needed.
/// False if one could not be.
pub fn map_page(tables: &mut impl Tables, top: u64, virt: u64, physical: u64, access: Access) -> bool {
    let mut table = top;
    for level in (2..=LEVELS).rev() {
        let at = index(virt, level);
        let value = tables.read(table, at);
        table = if value & 0b11 == 0b11 {
            value & ENTRY_ADDRESS
        } else {
            let Some(next) = tables.new_table() else { return false };
            tables.write(table, at, table_entry(next));
            next
        };
    }
    tables.write(table, index(virt, 1), page_entry(physical, access));
    true
}

/// The page entry for `virt`, if the tables on the way are there.
pub fn leaf(tables: &impl Tables, top: u64, virt: u64) -> Option<u64> {
    let mut table = top;
    for level in (2..=LEVELS).rev() {
        let value = tables.read(table, index(virt, level));
        if value & 0b11 != 0b11 {
            return None;
        }
        table = value & ENTRY_ADDRESS;
    }
    Some(tables.read(table, index(virt, 1)))
}

/// Takes the page at `virt` out (its entry 0). The tables stay.
pub fn unmap_page(tables: &mut impl Tables, top: u64, virt: u64) {
    let mut table = top;
    for level in (2..=LEVELS).rev() {
        let value = tables.read(table, index(virt, level));
        if value & 0b11 != 0b11 {
            return;
        }
        table = value & ENTRY_ADDRESS;
    }
    tables.write(table, index(virt, 1), 0);
}

/// Commands (4.1), two words each.
pub mod command {
    /// The stream table entry of `stream`, and the context descriptors
    /// under it, read again (CFGI_STE, leaf 0: its CDs too).
    pub const fn stream_changed(stream: u32) -> [u64; 2] {
        [0x03 | (stream as u64) << 32, 0]
    }
    /// Every cached translation of address space `asid` forgotten
    /// (TLBI_NH_ASID).
    pub const fn forget_asid(asid: u16) -> [u64; 2] {
        [0x11 | (asid as u64) << 48, 0]
    }
    /// Every configuration cached, forgotten (CFGI_ALL: range 31).
    pub const fn forget_configuration() -> [u64; 2] {
        [0x04, 31]
    }
    /// Every stage-1 translation of every address space (TLBI_NSNH_ALL).
    pub const fn forget_all_translations() -> [u64; 2] {
        [0x30, 0]
    }
    /// The commands before it done (CMD_SYNC, no signal: the queue's
    /// consumer index passing it says so).
    pub const fn sync() -> [u64; 2] {
        [0x46, 0]
    }
}

/// A queue's base register (6.3.23): its address, its size as a power
/// of two, read-allocate.
pub const fn queue_base(address: u64, log2: u32) -> u64 {
    1 << 62 | (address & 0x000F_FFFF_FFFF_FFE0) | (log2 & 0x1F) as u64
}

/// The stream table's base and configuration (6.3.24): linear, 2^`log2`
/// entries.
pub const fn stream_table_base(address: u64) -> u64 {
    1 << 62 | (address & 0x000F_FFFF_FFFF_FFC0)
}
/// Two levels (FMT 1): the top level indexed by the stream ID's bits
/// above SPLIT, each of its descriptors naming a table of 2^SPLIT
/// entries - made only for the buses that have devices. A linear table
/// for QEMU's 16-bit stream IDs would be 4 MiB of one piece.
pub const SPLIT: u32 = 8;
pub const fn stream_table_config(log2: u32) -> u32 {
    1 << 16 | SPLIT << 6 | (log2 & 0x3F)
}
/// A top-level descriptor (5.1): its table of 2^SPLIT entries at
/// `table`, and Span SPLIT + 1 (that many entries valid).
pub const fn level1_descriptor(table: u64) -> u64 {
    (table & 0x000F_FFFF_FFFF_FFC0) | (SPLIT + 1) as u64
}
/// IDR0.ST_LEVEL: whether it walks two-level stream tables.
pub const fn two_level(idr0: u32) -> bool {
    (idr0 >> 27) & 3 == 1
}
/// IDR0.COHACC: whether its table walks see the CPUs' caches.
pub const fn coherent(idr0: u32) -> bool {
    idr0 & 1 << 4 != 0
}

/// A queue's producer or consumer index: the entry (low `log2` bits)
/// and the wrap bit above them.
pub const fn queue_next(index: u32, log2: u32) -> u32 {
    let mask = (2u32 << log2) - 1;
    (index + 1) & mask
}
pub const fn queue_slot(index: u32, log2: u32) -> usize {
    (index & ((1 << log2) - 1)) as usize
}
/// Full: the same entry, the wrap bits differing.
pub const fn queue_full(producer: u32, consumer: u32, log2: u32) -> bool {
    producer ^ consumer == 1 << log2
}

/// An event record (7.3), as far as the log says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub kind: u8,
    pub stream: u32,
    /// The device address it used (translation and permission faults).
    pub address: u64,
    pub write: bool,
}

impl Event {
    pub const BAD_STREAM: u8 = 0x02;
    pub const BAD_STREAM_ENTRY: u8 = 0x04;
    pub const TRANSLATION: u8 = 0x10;
    pub const ADDRESS_SIZE: u8 = 0x11;
    pub const ACCESS: u8 = 0x12;
    pub const PERMISSION: u8 = 0x13;

    pub fn from_words(words: [u64; 4]) -> Event {
        Event {
            kind: words[0] as u8,
            stream: (words[0] >> 32) as u32,
            address: words[2],
            // RnW (bit 35 of the second word): 1 for a read.
            write: (words[1] >> 35) & 1 == 0,
        }
    }

    /// Why, in words.
    pub fn why(&self) -> &'static str {
        match self.kind {
            Event::TRANSLATION => "nothing mapped there",
            Event::PERMISSION => "not allowed there (read-only)",
            Event::ACCESS => "the access flag",
            Event::ADDRESS_SIZE => "past its addresses",
            Event::BAD_STREAM => "a stream past the table",
            Event::BAD_STREAM_ENTRY => "its stream has no domain",
            _ => "another fault",
        }
    }

    /// A fault with an address worth saying.
    pub fn has_address(&self) -> bool {
        matches!(self.kind, Event::TRANSLATION | Event::ADDRESS_SIZE | Event::ACCESS | Event::PERMISSION)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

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
            self.next += GRANULE;
            Some(0x40_0000 + self.next)
        }
    }

    #[test]
    fn a_read_only_page_has_ap2_set_and_a_read_write_one_does_not() {
        let mut tables = Memory::default();
        let top = 0x1000;
        assert!(map_page(&mut tables, top, 0x100_0000, 0x4000_0000, Access::Read));
        assert!(map_page(&mut tables, top, 0x100_1000, 0x4000_1000, Access::Both));
        let read = leaf(&tables, top, 0x100_0000).unwrap();
        let both = leaf(&tables, top, 0x100_1000).unwrap();
        // AP[2:1] (bits 7:6): 0b11 read-only, 0b01 read-write; both
        // reachable unprivileged.
        assert_eq!((read >> 6) & 3, 0b11);
        assert_eq!((both >> 6) & 3, 0b01);
        assert!(!writable(read), "the device may not write a read-only page");
        assert!(writable(both));
        // Valid pages, the access flag set, inner shareable, never
        // executable, AttrIndx 0; the addresses kept.
        for entry in [read, both] {
            assert_eq!(entry & 0b11, 0b11);
            assert_eq!(entry & 1 << 10, 1 << 10);
            assert_eq!((entry >> 8) & 3, 3);
            assert_eq!(entry & 1 << 54, 1 << 54);
            assert_eq!((entry >> 2) & 7, 0);
        }
        assert_eq!(read & ENTRY_ADDRESS, 0x4000_0000);
        assert_eq!(both & ENTRY_ADDRESS, 0x4000_1000);
        // The tables on the way: valid table entries.
        assert_eq!(tables.read(top, index(0x100_0000, 3)) & 0b11, 0b11);
        // Mapped again the other way: the bit follows; taken out: 0.
        assert!(map_page(&mut tables, top, 0x100_0000, 0x4000_0000, Access::Both));
        assert!(writable(leaf(&tables, top, 0x100_0000).unwrap()));
        unmap_page(&mut tables, top, 0x100_0000);
        assert_eq!(leaf(&tables, top, 0x100_0000), Some(0));
        assert_eq!(leaf(&tables, top, 0x40_0000_0000 - GRANULE), None, "no tables there");
    }

    #[test]
    fn a_stream_entry_points_at_its_context_descriptor_for_stage_1() {
        let ste = stream_entry(0x8_1234_5640);
        assert_eq!(ste[0] & 1, 1, "valid");
        assert_eq!((ste[0] >> 1) & 7, 0b101, "stage 1 translates, stage 2 bypassed");
        assert_eq!(ste[0] & 0x000F_FFFF_FFFF_FFC0, 0x8_1234_5640);
        assert_eq!((ste[0] >> 4) & 3, 0, "S1Fmt: one descriptor");
        assert_eq!(ste[0] >> 59, 0, "S1CDMax 0");
        assert_eq!(ste[1] & 0xFC, 1 << 2 | 1 << 4 | 3 << 6, "the descriptor fetched write-back");
    }

    #[test]
    fn a_context_descriptor_says_its_tables_size_and_asid() {
        let cd = context_descriptor(0x9_8765_4000, 7, 5);
        assert_eq!(cd[0] & 0x3F, 25, "T0SZ: 39 bits");
        assert_eq!((cd[0] >> 6) & 3, 0, "TG0: 4 KiB");
        assert_eq!((cd[0] >> 30) & 1, 1, "EPD1: no TTB1");
        assert_eq!((cd[0] >> 31) & 1, 1, "valid");
        assert_eq!((cd[0] >> 32) & 7, 5, "IPS as the unit's OAS");
        assert_eq!((cd[0] >> 41) & 1, 1, "AArch64 tables");
        assert_eq!((cd[0] >> 45) & 3, 3, "faults recorded, accesses aborted");
        assert_eq!(cd[0] >> 48, 7, "ASID");
        assert_eq!(cd[1], 0x9_8765_4000);
        assert_eq!(cd[3], MAIR);
    }

    #[test]
    fn commands_queues_and_events() {
        assert_eq!(command::stream_changed(0x0108), [0x03 | 0x0108 << 32, 0]);
        assert_eq!(command::forget_asid(9), [0x11 | 9 << 48, 0]);
        assert_eq!(command::sync()[0] & 0xFF, 0x46);
        assert_eq!(queue_base(0x4567_8000, 8), 1 << 62 | 0x4567_8000 | 8);
        assert_eq!(stream_table_config(16), 1 << 16 | 8 << 6 | 16, "two levels, split 8, 16 bits");
        assert_eq!(level1_descriptor(0x8000_4000), 0x8000_4000 | 9);
        assert!(two_level(1 << 27) && !two_level(0));
        assert!(coherent(1 << 4) && !coherent(0));
        // A queue of 4: the wrap bit is bit 2.
        assert_eq!(queue_next(3, 2), 4);
        assert_eq!(queue_next(7, 2), 0);
        assert_eq!(queue_slot(5, 2), 1);
        assert!(queue_full(4, 0, 2));
        assert!(!queue_full(4, 4, 2));
        // A permission fault: edu (00:02.0, stream 0x10) writing.
        let event = Event::from_words([0x13 | 0x10 << 32, 0, 0x100_0300, 0]);
        assert_eq!(event, Event { kind: Event::PERMISSION, stream: 0x10, address: 0x100_0300, write: true });
        assert!(event.has_address());
        let read = Event::from_words([0x10 | 0x10 << 32, 1 << 35, 0x200_0000, 0]);
        assert!(!read.write);
        assert_eq!(read.why(), "nothing mapped there");
    }

    #[test]
    fn the_units_registers_are_read() {
        assert!(reg::stage1(0b1010));
        assert!(!reg::stage1(0b0001), "stage 2 only");
        assert!(!reg::stage1(0b0110), "AArch32 tables only");
        assert_eq!(reg::stream_bits(16), 16);
        assert_eq!(reg::command_queue_bits(19 << 21), 19);
        assert_eq!(reg::event_queue_bits(19 << 16), 19);
        assert!(reg::granule_4k(1 << 4 | 5));
        assert_eq!(reg::output_size(1 << 4 | 5), 5);
    }
}
