//! ARM's SMMUv3, the IOMMU of ARM machines (K221): what the kernel's
//! `iommu` module needs that is not a register access - the stream
//! table's and context descriptors' layout, the commands and the event
//! queue's records. All of it tested on the host.
//!
//! What the hardware does: every DMA carries a stream ID - for a PCI
//! function, its requester ID through the host bridge's `iommu-map`
//! (one to one on QEMU's `virt`). The SMMU looks it up in a stream
//! table: here two levels, a descriptor per group of IDs pointing to a
//! table of stream table entries (STEs) of 64 bytes, made as the
//! group's first device is handed out. A device's STE says "translate at stage 1"
//! and points to one context descriptor (CD), which holds the page
//! tables' address (iotables::Format::Arm - the CPU's own format) and
//! an ASID, the device's domain, tagging its cached translations.
//!
//! An ID with no valid STE reaches nothing, and the SMMU records it
//! (C_BAD_STE). Changes are told through a command queue in memory,
//! and what it refused is written to an event queue.

/// The registers (offsets into the SMMU's two 64 KiB pages), and their
/// bits.
pub mod reg {
    pub const IDR0: usize = 0x00;
    pub const IDR1: usize = 0x04;
    pub const IDR5: usize = 0x14;
    pub const CR0: usize = 0x20;
    pub const CR0_ACK: usize = 0x24;
    pub const CR1: usize = 0x28;
    pub const CR2: usize = 0x2C;
    pub const GBPA: usize = 0x44;
    pub const GERROR: usize = 0x60;
    pub const STREAM_TABLE: usize = 0x80;
    pub const STREAM_TABLE_CONFIG: usize = 0x88;
    pub const COMMAND_QUEUE: usize = 0x90;
    pub const COMMAND_PRODUCE: usize = 0x98;
    pub const COMMAND_CONSUME: usize = 0x9C;
    pub const EVENT_QUEUE: usize = 0xA0;
    /// The event queue's indexes are on the second page.
    pub const EVENT_PRODUCE: usize = 0x1_00A8;
    pub const EVENT_CONSUME: usize = 0x1_00AC;
    pub const SIZE: u64 = 0x2_0000;

    /// CR0: translation on; the event queue and command queue read.
    pub const ENABLE: u32 = 1 << 0;
    pub const EVENTS_ON: u32 = 1 << 2;
    pub const COMMANDS_ON: u32 = 1 << 3;
    /// CR1: the tables and queues are normal, write-back, inner
    /// shareable memory - as the kernel's are.
    pub const CR1_CACHED: u32 = 1 | 1 << 2 | 3 << 4 | 1 << 6 | 1 << 8 | 3 << 10;
    /// CR2: record a stream ID beyond the table (RECINVSID).
    pub const CR2_RECORD_INVALID: u32 = 1 << 1;
    /// GBPA: while translation is off, abort every DMA (ABORT), set by
    /// writing it with UPDATE and waiting for UPDATE to clear.
    pub const GBPA_ABORT: u32 = 1 << 20;
    pub const GBPA_UPDATE: u32 = 1 << 31;

    /// What IDR0 says: stage 1 translation; a two-level stream table;
    /// 16-bit ASIDs; the SMMU's walks see the CPUs' caches (COHACC).
    pub const fn stage1(idr0: u32) -> bool {
        idr0 & 1 << 1 != 0
    }
    pub const fn two_level(idr0: u32) -> bool {
        (idr0 >> 27) & 3 == 1
    }
    pub const fn asid_bits(idr0: u32) -> u32 {
        if idr0 & 1 << 12 != 0 {
            16
        } else {
            8
        }
    }
    pub const fn coherent(idr0: u32) -> bool {
        idr0 & 1 << 4 != 0
    }
    /// IDR1: the stream ID's bits; log2 of the largest queues.
    pub const fn stream_bits(idr1: u32) -> u32 {
        idr1 & 0x3F
    }
    pub const fn event_queue_max(idr1: u32) -> u32 {
        (idr1 >> 16) & 0x1F
    }
    pub const fn command_queue_max(idr1: u32) -> u32 {
        (idr1 >> 21) & 0x1F
    }
    /// IDR5: the output address size, as the CD's IPS field encodes it
    /// (0: 32 bits, 1: 36, 2: 40, 3: 42, 4: 44, 5: 48, 6: 52).
    pub const fn output_size(idr5: u32) -> u32 {
        idr5 & 7
    }
    pub const fn pages_4k(idr5: u32) -> bool {
        idr5 & 1 << 4 != 0
    }

    /// STRTAB_BASE_CFG for a two-level table of `bits`-bit stream IDs,
    /// a level-2 table per 2^`split` of them (6, 8 or 10).
    pub const fn two_level_config(bits: u32, split: u32) -> u32 {
        1 << 16 | split << 6 | bits
    }
    /// A queue's base register: its address, log2 of its entries, and
    /// RA/WA (read- and write-allocate in the caches).
    pub const fn queue(address: u64, log2_entries: u32) -> u64 {
        1 << 62 | address | log2_entries as u64
    }
}

/// A level-1 descriptor: the level-2 table at `table`, of 2^`split`
/// STEs (SPAN = split + 1: its 2^(SPAN-1) entries are valid).
pub const fn level1(table: u64, split: u32) -> u64 {
    table | (split as u64 + 1)
}

/// A stream table entry (eight 64-bit words): valid, stage 1 (Config
/// 0b101), one context descriptor at `cd` (S1Fmt 0, S1CDMax 0); the CD
/// and the tables read through the caches (S1CIR/COR = write-back,
/// S1CSH = inner shareable).
pub const fn stream_entry(cd: u64) -> [u64; 8] {
    let first = 1 | 0b101 << 1 | cd;
    let second = 1 << 2 | 1 << 4 | 3 << 6;
    [first, second, 0, 0, 0, 0, 0, 0]
}

/// A context descriptor (eight 64-bit words): AArch64 tables at
/// `tables`, 48 bits of input address (T0SZ 16) with 4 KiB pages
/// (TG0 0), walked through write-back inner-shareable caches; the
/// upper half of addresses (TTB1) off; `output` the IPS field; faults
/// recorded (R) and the access aborted (A); ASID `asid`, private to
/// the SMMU (ASET: never matched by the CPUs' TLB broadcasts). MAIR's
/// attribute 0: normal memory, write-back (0xFF), as `Format::Arm`'s
/// pages ask for.
pub const fn context(tables: u64, asid: u16, output: u32) -> [u64; 8] {
    let first = 16 | 0 << 6 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 30 | 1 << 31 | (output as u64) << 32 | 1 << 41 | 1 << 45 | 1 << 46 | 1 << 47 | (asid as u64) << 48;
    [first, tables, 0, 0xFF, 0, 0, 0, 0]
}

/// The commands used, each 16 bytes as two words.
pub mod command {
    /// CFGI_STE: forget what was read of stream `id`'s STE (Leaf).
    pub const fn stream(id: u32) -> [u64; 2] {
        [0x03 | (id as u64) << 32, 1]
    }
    /// CFGI_CD: forget stream `id`'s context descriptor 0 (Leaf).
    pub const fn context(id: u32) -> [u64; 2] {
        [0x05 | (id as u64) << 32, 1]
    }
    /// TLBI_NH_ASID: forget every translation tagged `asid`.
    pub const fn asid(asid: u16) -> [u64; 2] {
        [0x11 | (asid as u64) << 48, 0]
    }
    /// TLBI_NSNH_ALL: forget every translation.
    pub const ALL: [u64; 2] = [0x30, 0];
    /// CFGI_ALL: forget every STE and CD read (Range 31).
    pub const CONFIG_ALL: [u64; 2] = [0x04, 31];
    /// CMD_SYNC with no signal: done when the consumer index passes it.
    pub const SYNC: [u64; 2] = [0x46, 0];
}

/// A queue index: the entry (low `log2` bits) and a wrap bit above.
pub const fn next_index(index: u32, log2: u32) -> u32 {
    let mask = (2u32 << log2) - 1; // the entry bits and the wrap bit
    (index + 1) & mask
}

/// Whether the consumer has caught up with the producer (both indexes
/// with their wrap bits).
pub const fn caught_up(produce: u32, consume: u32, log2: u32) -> bool {
    let mask = (2u32 << log2) - 1;
    produce & mask == consume & mask
}

/// Whether the queue is full: the same entry, the wrap bits differing.
pub const fn full(produce: u32, consume: u32, log2: u32) -> bool {
    let entries = (1u32 << log2) - 1;
    produce & entries == consume & entries && (produce >> log2) & 1 != (consume >> log2) & 1
}

/// An event record (32 bytes) as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub code: u8,
    pub stream: u32,
    pub write: bool,
    pub address: u64,
}

impl Event {
    pub const fn from_words(words: [u64; 4]) -> Event {
        // RnW, bit 35 of the second word: 1 a read.
        Event { code: words[0] as u8, stream: (words[0] >> 32) as u32, write: words[1] & 1 << 35 == 0, address: words[2] }
    }

    /// Whether the record names an address (the translation faults).
    pub const fn has_address(&self) -> bool {
        matches!(self.code, 0x10..=0x13)
    }

    pub fn why(&self) -> &'static str {
        match self.code {
            0x02 => "a stream ID beyond the table",
            0x03 => "the stream table could not be read",
            0x04 => "its stream table entry is not valid",
            0x06 => "a substream ID it may not use",
            0x07 => "the context descriptor could not be read",
            0x08 => "its context descriptor is not valid",
            0x10 => "nothing mapped there",
            0x11 => "an address beyond the tables",
            0x12 => "the access flag",
            0x13 => "not allowed",
            _ => "an event",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qemus_identity_reads() {
        // QEMU 10's SMMUv3: IDR0 with S1P, S2P, TTF AArch64, COHACC,
        // ASID16, two-level stream tables; IDR1 SIDSIZE 16, queues of
        // 2^19 commands, 2^19 events; IDR5 OAS 44 bits, 4 KiB pages.
        let idr0: u32 = 1 | 1 << 1 | 2 << 2 | 1 << 4 | 1 << 12 | 1 << 27;
        let idr1: u32 = 16 | 19 << 16 | 19 << 21;
        let idr5: u32 = 4 | 1 << 4 | 1 << 6;
        assert!(reg::stage1(idr0) && reg::two_level(idr0) && reg::coherent(idr0));
        assert_eq!(reg::asid_bits(idr0), 16);
        assert_eq!(reg::stream_bits(idr1), 16);
        assert_eq!((reg::event_queue_max(idr1), reg::command_queue_max(idr1)), (19, 19));
        assert_eq!(reg::output_size(idr5), 4);
        assert!(reg::pages_4k(idr5));
        assert_eq!(reg::two_level_config(15, 6), 1 << 16 | 6 << 6 | 15);
        assert_eq!(reg::queue(0x4000_0000, 8), 0x4000_0000_4000_0008);
    }

    #[test]
    fn entries() {
        assert_eq!(level1(0x4001_0000, 6), 0x4001_0007);
        let ste = stream_entry(0x4002_0040);
        assert_eq!(ste[0], 0x4002_0040 | 0b1011);
        assert_eq!(ste[1], 0xD4);
        let cd = context(0x4003_0000, 0x1234, 5);
        assert_eq!(cd[0] & 0x3F, 16, "T0SZ: 48 bits");
        assert_eq!(cd[0] >> 31 & 1, 1, "valid");
        assert_eq!(cd[0] >> 30 & 1, 1, "TTB1 walks off");
        assert_eq!(cd[0] >> 32 & 7, 5);
        assert_eq!(cd[0] >> 41 & 1, 1, "AArch64 tables");
        assert_eq!(cd[0] >> 48, 0x1234);
        assert_eq!(cd[1], 0x4003_0000);
        assert_eq!(cd[3], 0xFF);
    }

    #[test]
    fn commands() {
        assert_eq!(command::stream(0x0108), [0x0000_0108_0000_0003, 1]);
        assert_eq!(command::context(0x0108), [0x0000_0108_0000_0005, 1]);
        assert_eq!(command::asid(7), [0x0007_0000_0000_0011, 0]);
        assert_eq!(command::SYNC[0] & 0xFF, 0x46);
    }

    #[test]
    fn queue_indexes_wrap() {
        // 4 entries (log2 2): indexes 0..3, the wrap bit 4.
        assert_eq!(next_index(3, 2), 4);
        assert_eq!(next_index(7, 2), 0);
        assert!(caught_up(5, 5, 2));
        assert!(!caught_up(5, 1, 2));
        assert!(full(4, 0, 2));
        assert!(!full(4, 4, 2));
        assert!(!full(3, 0, 2));
    }

    #[test]
    fn a_translation_fault_reads_as_written() {
        let event = Event::from_words([0x10 | 0x0018u64 << 32, 0, 0x100_0200, 0]);
        assert_eq!((event.code, event.stream, event.address), (0x10, 0x18, 0x100_0200));
        assert!(event.write && event.has_address());
        assert_eq!(event.why(), "nothing mapped there");
        let read = Event::from_words([0x10, 1 << 35, 0, 0]);
        assert!(!read.write);
        let bad = Event::from_words([0x04 | 0x20u64 << 32, 0, 0, 0]);
        assert!(!bad.has_address());
        assert_eq!(bad.why(), "its stream table entry is not valid");
    }
}
