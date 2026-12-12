//! RISC-V's IOMMU (K169, rv-iommu-1): what the kernel's `iommu` module
//! needs that is not a register access - the device directory's and
//! device contexts' layout, the MSI page table, the commands and the
//! fault queue's records, as the RISC-V IOMMU specification (1.0) has
//! them. All of it tested on the host, with a model of what the IOMMU
//! does with a device's write (`reach`).
//!
//! What the hardware does: every DMA carries a device ID - for a PCI
//! function, its requester ID through the host bridge's `iommu-map`
//! (one to one on QEMU's `virt,iommu-sys=on`). The IOMMU looks it up in
//! a device directory: here two levels, a page of 512 pointers each to
//! a page of 64 device contexts (DCs) of 64 bytes - the extended format,
//! which an IOMMU with MSI page tables uses. So 2^15 IDs, buses 0 to
//! 127, as the SMMU's stream table here.
//!
//! A device's context says: translate at the second stage only
//! (`iohgatp`, Sv48x4 or Sv39x4 - iotables::Format::Riscv), its domain
//! the GSCID that tags its cached translations; the first stage bare.
//! Why the second and not the first: a device's messages (MSI) are
//! remapped by the MSI page table only for an address that is the
//! output of the first stage untranslated (QEMU checks for an MSI only
//! when the first stage is bare), so a first-stage domain could not
//! have it.
//!
//! The MSI page table: a write whose page number matches the IMSIC's
//! pattern (`msi_addr_pattern`, outside `msi_addr_mask`) is a message
//! to an interrupt file; the masked bits, packed, number the file, and
//! the table's entry for it says where the write goes. Each device's
//! table has valid entries only for the files its own interrupts were
//! given on (`message`): a write to another hart's file finds an
//! invalid entry and faults (cause 262). A write to the IMSIC that does
//! not match the pattern (the machine-level files, a guest file) is an
//! ordinary address, which the second stage does not map: it faults
//! too. Within its own file a device can raise any identity - the
//! file does not tell writers apart (said at boot, as GICv2m's is).
//!
//! An ID with no valid context reaches nothing, and the IOMMU records
//! it (cause 258). Changes are told through a command queue in memory;
//! what it refused is written to a fault queue.

/// The registers (offsets into the IOMMU's 4 KiB), and their bits.
pub mod reg {
    pub const CAPABILITIES: usize = 0x00;
    pub const FCTL: usize = 0x08;
    pub const DDTP: usize = 0x10;
    pub const CQB: usize = 0x18;
    pub const CQH: usize = 0x20;
    pub const CQT: usize = 0x24;
    pub const FQB: usize = 0x28;
    pub const FQH: usize = 0x30;
    pub const FQT: usize = 0x34;
    pub const CQCSR: usize = 0x48;
    pub const FQCSR: usize = 0x4C;
    pub const IPSR: usize = 0x54;
    pub const SIZE: u64 = 0x1000;

    /// The specification's version this driver is written for: 1.0.
    pub const VERSION: u64 = 0x10;

    /// What `capabilities` says.
    pub const fn version(capabilities: u64) -> u64 {
        capabilities & 0xFF
    }
    pub const fn sv39x4(capabilities: u64) -> bool {
        capabilities & 1 << 17 != 0
    }
    pub const fn sv48x4(capabilities: u64) -> bool {
        capabilities & 1 << 18 != 0
    }
    /// Flat MSI page tables - and with them, extended device contexts.
    pub const fn msi_flat(capabilities: u64) -> bool {
        capabilities & 1 << 22 != 0
    }
    /// The physical address bits it makes (PAS).
    pub const fn address_bits(capabilities: u64) -> u32 {
        ((capabilities >> 32) & 0x3F) as u32
    }

    /// fctl: big-endian accesses to memory (BE), wired interrupts (WSI),
    /// 32-bit second stage (GXL) - all off here.
    pub const FCTL_BIG_ENDIAN: u32 = 1 << 0;

    /// ddtp's modes, and its busy bit.
    pub const MODE_OFF: u64 = 0;
    pub const MODE_BARE: u64 = 1;
    pub const MODE_TWO_LEVELS: u64 = 3;
    pub const DDTP_BUSY: u64 = 1 << 4;
    pub const fn ddtp_mode(ddtp: u64) -> u64 {
        ddtp & 0xF
    }

    /// ddtp: the directory's top table (`table`), `mode` deep.
    pub const fn ddtp(table: u64, mode: u64) -> u64 {
        super::number(table) | mode
    }

    /// cqb, fqb: a queue of 2^`log2` entries at `address`.
    pub const fn queue(address: u64, log2: u32) -> u64 {
        super::number(address) | (log2 as u64 - 1)
    }

    /// cqcsr: on (cqen), and what stops it - a memory fault reading
    /// the queue (cqmf), a command not finished in time (cmd_to), one
    /// it does not know (cmd_ill); the queue running (cqon) and still
    /// changing state (busy).
    pub const QUEUE_ENABLE: u32 = 1 << 0;
    pub const COMMAND_ERRORS: u32 = 1 << 8 | 1 << 9 | 1 << 10;
    pub const QUEUE_ON: u32 = 1 << 16;
    pub const QUEUE_BUSY: u32 = 1 << 17;
    /// fqcsr: a memory fault writing the queue (fqmf), the queue full
    /// with a record lost (fqof).
    pub const FAULT_MEMORY: u32 = 1 << 8;
    pub const FAULT_OVERFLOW: u32 = 1 << 9;
    /// ipsr: the fault queue's interrupt pending (fip), cleared by a 1.
    pub const IPSR_FAULTS: u32 = 1 << 1;

    /// Whether a queue's control register says what was asked: on (or
    /// off), and not changing.
    pub const fn settled(csr: u32, on: bool) -> bool {
        csr & QUEUE_BUSY == 0 && (csr & QUEUE_ON != 0) == on
    }
}

/// Physical `address`'s page number where the IOMMU holds one: from
/// bit 10, 44 bits.
pub const fn number(address: u64) -> u64 {
    ((address >> 12) & ((1 << 44) - 1)) << 10
}

/// The device directory: device contexts of 64 bytes, 64 to a page,
/// under one page of 512 pointers.
pub const CONTEXT_BYTES: u64 = 64;
pub const LEAF_BITS: u32 = 6;
pub const ID_BITS: u32 = LEAF_BITS + 9;

/// Device `id`'s place: its pointer in the top table, its context in
/// that pointer's page. None beyond 2^15.
pub const fn place(id: u32) -> Option<(usize, usize)> {
    if id >= 1 << ID_BITS {
        return None;
    }
    Some(((id >> LEAF_BITS) as usize, (id & ((1 << LEAF_BITS) - 1)) as usize))
}

/// A pointer of the directory's top table to a page of contexts.
pub const fn directory_entry(table: u64) -> u64 {
    number(table) | 1
}

/// `iohgatp`'s modes: the second stage's depth.
pub const SV39X4: u64 = 8;
pub const SV48X4: u64 = 9;

/// The second stage's top table: four pages, aligned to 16 KiB (its
/// index has two more bits than a page's 512 entries).
pub const TOP_PAGES: u64 = 4;

/// Where a device's messages go: its MSI page table and the IMSIC's
/// pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsiTable {
    pub table: u64,
    pub files: Files,
}

/// A device's context (extended format): valid; second stage `mode`
/// (SV39X4, SV48X4) through `tables`, tagged `domain`; first stage
/// bare; its messages through `msi` if given (else "off": a message is
/// an ordinary write, which the second stage does not map).
pub const fn context(tables: u64, mode: u64, domain: u16, msi: Option<MsiTable>) -> [u64; 8] {
    let iohgatp = mode << 60 | (domain as u64) << 44 | (tables >> 12) & ((1 << 44) - 1);
    let (msiptp, mask, pattern) = match msi {
        Some(msi) => (1 << 60 | (msi.table >> 12) & ((1 << 44) - 1), msi.files.mask, msi.files.pattern),
        None => (0, 0, 0),
    };
    // tc: V; DTF clear - every fault reported.
    [1, iohgatp, 0, 0, msiptp, mask, pattern, 0]
}

/// The IMSIC's supervisor files as the MSI page table sees them: page
/// numbers matching `pattern` outside `mask` are messages, and the
/// bits under `mask`, packed, number the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Files {
    pub pattern: u64,
    pub mask: u64,
}

/// The most files an MSI page table here is made for: 2^12 entries of
/// 16 bytes, 16 pages.
pub const FILE_BITS_MAX: u32 = 12;

impl Files {
    /// From the IMSIC's shape (the device tree's): the hart's bits
    /// above the guest files', the group's at their shift. The guest
    /// files' bits are not under the mask, so a write to a guest file
    /// is no message - and unmapped.
    pub const fn of(files: &crate::riscv64::aia::Files) -> Files {
        let hart = ((1u64 << files.hart_bits) - 1) << files.guest_bits;
        let group = if files.group_bits == 0 { 0 } else { ((1u64 << files.group_bits) - 1) << (files.group_shift - 12) };
        let mask = hart | group;
        Files { pattern: (files.base >> 12) & !mask, mask }
    }

    /// Entries in the MSI page table: one per file the mask can name.
    pub const fn entries(&self) -> u64 {
        1 << self.mask.count_ones()
    }

    /// The table's pages (at least one): it is aligned to its size.
    pub const fn pages(&self) -> u64 {
        let bytes = self.entries() * 16;
        if bytes < 4096 { 1 } else { bytes / 4096 }
    }

    /// Whether a write to `address` is a message.
    pub const fn matches(&self, address: u64) -> bool {
        (address >> 12) & !self.mask & ((1 << 52) - 1) == self.pattern & !self.mask
    }

    /// The file a message to `address` goes to: the mask's bits of its
    /// page number, packed from the lowest.
    pub const fn file(&self, address: u64) -> u64 {
        let page = address >> 12;
        let (mut mask, mut file, mut bit) = (self.mask, 0, 0);
        while mask != 0 {
            let lowest = mask.trailing_zeros();
            file |= ((page >> lowest) & 1) << bit;
            bit += 1;
            mask &= mask - 1;
        }
        file
    }
}

/// An MSI page table's entry (flat mode, M = 3) sending a file's
/// messages to the real file at `address`.
pub const fn msi_entry(address: u64) -> [u64; 2] {
    [number(address) | 3 << 1 | 1, 0]
}

/// The commands, 16 bytes each.
pub mod command {
    /// IOTINVAL.GVMA for domain `domain` (GV): its second stage's
    /// cached translations, and its MSI page table's cached entries.
    pub const fn domain(domain: u16) -> [u64; 2] {
        [1 | 1 << 7 | 1 << 33 | (domain as u64) << 44, 0]
    }
    /// IOTINVAL.GVMA for every domain.
    pub const ALL_DOMAINS: [u64; 2] = [1 | 1 << 7, 0];
    /// IODIR.INVAL_DDT for device `id` (DV): its context, as the IOMMU
    /// may have read it.
    pub const fn device(id: u32) -> [u64; 2] {
        [3 | 1 << 33 | (id as u64) << 40, 0]
    }
    /// IODIR.INVAL_DDT for every device.
    pub const ALL_DEVICES: [u64; 2] = [3, 0];
    /// IOFENCE.C with PR and PW: done when every command before it is,
    /// and every read and write the IOMMU let through before is seen.
    pub const FENCE: [u64; 2] = [2 | 1 << 12 | 1 << 13, 0];
}

/// A queue's next index: entries 0 to 2^`log2` - 1, around.
pub const fn next_index(index: u32, log2: u32) -> u32 {
    (index + 1) & ((1 << log2) - 1)
}

/// The command queue full: one more and the tail would meet the head.
pub const fn full(tail: u32, head: u32, log2: u32) -> bool {
    next_index(tail, log2) == head
}

/// Every command written has been read.
pub const fn caught_up(tail: u32, head: u32) -> bool {
    tail == head
}

/// A fault queue record, as far as it is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub cause: u16,
    /// TTYP: the transaction's kind.
    pub kind: u8,
    pub device: u32,
    /// iotval: the address the device used.
    pub address: u64,
}

impl Fault {
    pub const fn from_words(words: [u64; 4]) -> Fault {
        Fault { cause: (words[0] & 0xFFF) as u16, kind: ((words[0] >> 34) & 0x3F) as u8, device: (words[0] >> 40) as u32, address: words[2] }
    }

    /// Whether it was a write (Some(true)), a read (Some(false)), or
    /// neither said (no transaction: the IOMMU's own).
    pub const fn write(&self) -> Option<bool> {
        match self.kind {
            3 | 7 => Some(true),
            1 | 2 | 5 | 6 => Some(false),
            _ => None,
        }
    }

    /// Whether `address` means anything: a transaction's.
    pub const fn has_address(&self) -> bool {
        self.write().is_some()
    }

    pub fn why(&self) -> &'static str {
        match self.cause {
            5 | 7 => "the address is beyond what it may reach",
            13 | 15 | 21 | 23 => "not mapped for it",
            256 => "all its DMA is refused",
            257 => "its directory entry could not be read",
            258 => "it has no device context",
            259 => "its device context is misconfigured",
            260 => "a transaction of a kind it may not make",
            261 => "its MSI page table could not be read",
            262 => "a message to an interrupt file not its own",
            263 => "its MSI page table entry is misconfigured",
            _ => "a fault of another kind",
        }
    }
}

/// The causes `reach` gives.
pub const GUEST_PAGE_FAULT_READ: u16 = 21;
pub const GUEST_PAGE_FAULT_WRITE: u16 = 23;
pub const NO_CONTEXT: u16 = 258;
pub const MSI_NOT_VALID: u16 = 262;
pub const MSI_MISCONFIGURED: u16 = 263;

/// What the IOMMU does with a device's access to `address` (a write if
/// `write`), given its context - the specification's process for a
/// context with the first stage bare, as this driver makes them: where
/// it goes, or the fault's cause. A model, for the tests: the real one
/// is the hardware's.
pub fn reach(context: &[u64; 8], memory: &impl crate::iotables::Memory, address: u64, write: bool) -> Result<u64, u16> {
    use crate::iotables::{Format, Tables};
    if context[0] & 1 == 0 {
        return Err(NO_CONTEXT);
    }
    // A message: only a write is one (QEMU sends reads on to the second
    // stage).
    let files = Files { mask: context[5], pattern: context[6] };
    if write && context[4] >> 60 == 1 && files.matches(address) {
        let table = (context[4] & ((1 << 44) - 1)) << 12;
        let entry = memory.read(table + (files.file(address) * 16) & !0xFFF, ((files.file(address) * 2) % 512) as usize);
        if entry & 1 == 0 {
            return Err(MSI_NOT_VALID);
        }
        if (entry >> 1) & 3 != 3 {
            return Err(MSI_MISCONFIGURED);
        }
        return Ok(Format::Riscv.address(entry) | (address & 0xFFF));
    }
    let levels = match context[1] >> 60 {
        SV39X4 => 3,
        SV48X4 => 4,
        _ => return Err(259),
    };
    let tables = Tables { format: Format::Riscv, top: (context[1] & ((1 << 44) - 1)) << 12, levels };
    let fault = if write { GUEST_PAGE_FAULT_WRITE } else { GUEST_PAGE_FAULT_READ };
    match tables.translate(memory, address) {
        Some((to, writable)) if writable || !write => Ok(to),
        _ => Err(fault),
    }
}

/// The ID function `requester`'s DMA carries, by the host's
/// `iommu-map` (empty: its requester ID). None if the map leaves it
/// out. (An entry of no IDs - QEMU's `virt` writes one first - names
/// nothing.)
pub fn device_id(map: &[(u32, u32, u32)], requester: u16) -> Option<u32> {
    let requester = u32::from(requester);
    if map.is_empty() {
        return Some(requester);
    }
    map.iter().find(|&&(first, _, count)| requester >= first && requester - first < count).map(|&(first, id, _)| id + (requester - first))
}

/// The function whose DMA carries `id`, for a report.
pub fn requester(map: &[(u32, u32, u32)], id: u32) -> u16 {
    let found = map.iter().find(|&&(_, first, count)| id >= first && id - first < count);
    found.map_or(id, |&(requester, first, _)| requester + (id - first)) as u16
}

/// The IOMMU as a PCI function (rv-iommu-2): its class, as the
/// specification gives it for the PCIe form (base class 08h "system
/// peripheral", subclass 06h "IOMMU", programming interface 00h), and
/// its registers in BAR 0 - the same registers as the
/// system-bus form's. QEMU's `riscv-iommu-pci` is Red Hat's 1b36:0014
/// (hw/riscv/riscv-iommu-pci.c). The class is what is checked: the
/// tree names the function, and a function of another class there is
/// not taken for an IOMMU.
pub const PCI_CLASS: (u8, u8, u8) = (0x08, 0x06, 0x00);
pub const PCI_REGISTERS_BAR: usize = 0;

/// Whether a function of this class is a RISC-V IOMMU.
pub const fn is_pci_iommu(class: u8, subclass: u8, prog_if: u8) -> bool {
    class == PCI_CLASS.0 && subclass == PCI_CLASS.1 && prog_if == PCI_CLASS.2
}

/// Whether the IOMMU whose own requester ID is `own` would translate
/// `requester`: never itself - its reads of its own tables and queues
/// must not go through the tables it is reading - and otherwise as the
/// host's map says.
pub fn translates(map: &[(u32, u32, u32)], own: Option<u16>, requester: u16) -> bool {
    own != Some(requester) && device_id(map, requester).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iotables::{Format, Memory, Tables};
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;

    /// Pages by address; tables made from 0x10_0000 up.
    struct Pages {
        pages: BTreeMap<u64, Vec<u64>>,
        next: u64,
    }

    impl Pages {
        fn new() -> Pages {
            Pages { pages: BTreeMap::new(), next: 0x10_0000 }
        }
    }

    impl Memory for Pages {
        fn read(&self, table: u64, index: usize) -> u64 {
            self.pages.get(&table).map_or(0, |page| page[index])
        }
        fn write(&mut self, table: u64, index: usize, value: u64) {
            self.pages.entry(table).or_insert_with(|| alloc::vec![0; 512])[index] = value;
        }
        fn page(&mut self) -> Option<u64> {
            let at = self.next;
            self.next += 0x1000;
            self.pages.insert(at, alloc::vec![0; 512]);
            Some(at)
        }
    }

    /// QEMU's `virt,aia=aplic-imsic` with four harts: supervisor files
    /// a page each from 0x2800_0000, no guest files, no groups.
    const VIRT: crate::riscv64::aia::Files = crate::riscv64::aia::Files { base: 0x2800_0000, guest_bits: 0, hart_bits: 2, group_bits: 0, group_shift: 24 };

    #[test]
    fn qemus_files_are_four_pages_under_the_mask() {
        let files = Files::of(&VIRT);
        assert_eq!(files, Files { pattern: 0x2_8000, mask: 0b11 });
        assert_eq!(files.entries(), 4);
        assert_eq!(files.pages(), 1);
        for hart in 0..4u32 {
            assert!(files.matches(VIRT.address(hart)));
            assert_eq!(files.file(VIRT.address(hart) + 0x40), u64::from(hart));
        }
        // The machine-level files, and the page after the fourth file.
        assert!(!files.matches(0x2400_0000));
        assert!(!files.matches(0x2800_4000));
    }

    #[test]
    fn groups_and_guests_number_files_as_the_imsic_does() {
        // Two groups of four harts, each hart with 2^1 guest files, the
        // group at bit 24 of the address.
        let shape = crate::riscv64::aia::Files { base: 0x2800_0000, guest_bits: 1, hart_bits: 2, group_bits: 1, group_shift: 24 };
        let files = Files::of(&shape);
        assert_eq!(files.mask, 0b110 | 1 << 12);
        assert_eq!(files.entries(), 8);
        for index in 0..8 {
            assert_eq!(files.file(shape.address(index)), u64::from(index), "file {index}");
        }
        // A guest file (the page after hart 0's own) is no message.
        assert!(!files.matches(shape.address(0) + 0x1000));
    }

    #[test]
    fn a_big_machines_table_is_aligned_pages() {
        let files = Files { pattern: 0, mask: (1 << 9) - 1 };
        assert_eq!(files.pages(), 2);
        assert_eq!(Files { pattern: 0, mask: (1 << FILE_BITS_MAX) - 1 }.pages(), 16);
    }

    #[test]
    fn the_directory_has_two_levels_of_2_to_the_15() {
        assert_eq!(place(0), Some((0, 0)));
        assert_eq!(place(0x0008), Some((0, 8))); // 00:01.0
        assert_eq!(place(0x0140), Some((5, 0)));
        assert_eq!(place(0x7FFF), Some((511, 63)));
        assert_eq!(place(0x8000), None);
        assert_eq!(64 * CONTEXT_BYTES, 4096);
        assert_eq!(directory_entry(0x8765_4000), 0x8765_4 << 10 | 1);
    }

    #[test]
    fn a_context_is_the_specifications() {
        let msi = MsiTable { table: 0x9_0000_3000, files: Files::of(&VIRT) };
        let dc = context(0x8000_4000, SV48X4, 7, Some(msi));
        assert_eq!(dc[0], 1, "tc: V only");
        assert_eq!(dc[1], 9 << 60 | 7 << 44 | 0x8_0004, "iohgatp: Sv48x4, GSCID, PPN");
        assert_eq!(dc[2], 0, "ta");
        assert_eq!(dc[3], 0, "fsc: the first stage bare");
        assert_eq!(dc[4], 1 << 60 | 0x90_0003, "msiptp: flat");
        assert_eq!((dc[5], dc[6]), (0b11, 0x2_8000));
        assert_eq!(context(0x8000_4000, SV39X4, 1, None)[4..7], [0, 0, 0]);
    }

    #[test]
    fn registers_are_written_as_numbers() {
        assert_eq!(reg::ddtp(0x8765_4000, reg::MODE_TWO_LEVELS), 0x8765_4 << 10 | 3);
        assert_eq!(reg::queue(0x8765_4000, 8), 0x8765_4 << 10 | 7);
        let caps = 0x10 | 1 << 17 | 1 << 18 | 1 << 22 | 56 << 32;
        assert_eq!(reg::version(caps), reg::VERSION);
        assert!(reg::sv39x4(caps) && reg::sv48x4(caps) && reg::msi_flat(caps));
        assert_eq!(reg::address_bits(caps), 56);
        assert!(reg::settled(reg::QUEUE_ON, true));
        assert!(!reg::settled(reg::QUEUE_ON | reg::QUEUE_BUSY, true));
        assert!(reg::settled(0, false));
    }

    #[test]
    fn commands_are_the_specifications() {
        // IOTINVAL (1), GVMA (func3 1), GV at 33, GSCID from 44.
        assert_eq!(command::domain(0x1234), [0x81 | 1 << 33 | 0x1234 << 44, 0]);
        assert_eq!(command::ALL_DOMAINS, [0x81, 0]);
        // IODIR (3), INVAL_DDT (func3 0), DV at 33, DID from 40.
        assert_eq!(command::device(0x0108), [3 | 1 << 33 | 0x0108 << 40, 0]);
        // IOFENCE (2), C (func3 0), PR and PW.
        assert_eq!(command::FENCE, [2 | 1 << 12 | 1 << 13, 0]);
    }

    #[test]
    fn the_command_queue_goes_around_and_fills() {
        assert_eq!(next_index(254, 8), 255);
        assert_eq!(next_index(255, 8), 0);
        assert!(full(255, 0, 8));
        assert!(full(9, 10, 8));
        assert!(!full(10, 10, 8));
        assert!(caught_up(17, 17));
        assert!(!caught_up(18, 17));
        // A whole queue's worth written, one short of full.
        let (mut tail, head) = (5, 5);
        for _ in 0..255 {
            assert!(!full(tail, head, 8));
            tail = next_index(tail, 8);
        }
        assert!(full(tail, head, 8));
    }

    #[test]
    fn fault_records_are_read() {
        // A write (TTYP 3) by device 0x10 to 0x1234_5000, not mapped.
        let fault = Fault::from_words([23 | 3 << 34 | 0x10 << 40, 0, 0x1234_5678, 0]);
        assert_eq!(fault, Fault { cause: 23, kind: 3, device: 0x10, address: 0x1234_5678 });
        assert_eq!(fault.write(), Some(true));
        assert_eq!(fault.why(), "not mapped for it");
        let message = Fault::from_words([262 | 3 << 34 | 0x18 << 40, 0, 0x2800_2000, 0]);
        assert_eq!(message.why(), "a message to an interrupt file not its own");
        assert_eq!(Fault::from_words([258 | 2 << 34, 0, 0, 0]).write(), Some(false));
        assert!(!Fault::from_words([272, 0, 0, 0]).has_address());
    }

    #[test]
    fn qemus_map_names_every_function() {
        // virt,iommu-sys=on: <0 iommu 0 0>, <0 iommu 0 0xffff>.
        let map = [(0, 0, 0), (0, 0, 0xFFFF)];
        assert_eq!(device_id(&map, 0x0008), Some(8));
        assert_eq!(requester(&map, 8), 8);
        assert_eq!(device_id(&[(0x100, 0x2000, 0x100)], 0x0008), None);
        assert_eq!(device_id(&[(0x100, 0x2000, 0x100)], 0x0108), Some(0x2008));
        assert_eq!(requester(&[(0x100, 0x2000, 0x100)], 0x2008), 0x0108);
        assert_eq!(device_id(&[], 0x0108), Some(0x0108));
    }

    /// A device as the driver sets one up: second-stage tables with its
    /// DMA memory, an MSI table with only the files it was given.
    fn device(memory: &mut Pages, given: &[u32]) -> [u64; 8] {
        let top = memory.page().unwrap();
        let tables = Tables { format: Format::Riscv, top, levels: 4 };
        assert!(tables.map(memory, 0x8100_0000, 0x8100_0000, 2, true));
        assert!(tables.map(memory, 0x100_0000, 0x8200_0000, 1, false));
        let table = memory.page().unwrap();
        for &file in given {
            let entry = msi_entry(VIRT.address(file));
            memory.write(table, file as usize * 2 + 1, entry[1]);
            memory.write(table, file as usize * 2, entry[0]);
        }
        context(top, SV48X4, 1, Some(MsiTable { table, files: Files::of(&VIRT) }))
    }

    #[test]
    fn a_message_goes_only_to_the_devices_own_files() {
        let mut memory = Pages::new();
        let dc = device(&mut memory, &[1, 2]);
        // Its own files: through, to the same file.
        assert_eq!(reach(&dc, &memory, VIRT.address(1), true), Ok(VIRT.address(1)));
        assert_eq!(reach(&dc, &memory, VIRT.address(2) + 0x40, true), Ok(VIRT.address(2) + 0x40));
        // Another hart's file: the MSI page table's entry is invalid.
        assert_eq!(reach(&dc, &memory, VIRT.address(0), true), Err(MSI_NOT_VALID));
        assert_eq!(reach(&dc, &memory, VIRT.address(3), true), Err(MSI_NOT_VALID));
        // Machine-level files: no message, and not mapped.
        assert_eq!(reach(&dc, &memory, 0x2400_1000, true), Err(GUEST_PAGE_FAULT_WRITE));
        // Reading its own file is no message either, and not mapped.
        assert_eq!(reach(&dc, &memory, VIRT.address(1), false), Err(GUEST_PAGE_FAULT_READ));
    }

    #[test]
    fn a_device_with_no_files_can_raise_nothing() {
        let mut memory = Pages::new();
        let dc = device(&mut memory, &[]);
        for hart in 0..4 {
            assert_eq!(reach(&dc, &memory, VIRT.address(hart), true), Err(MSI_NOT_VALID));
        }
        // With messages off altogether, a write to a file is an
        // ordinary one, which the second stage does not map.
        let mut off = dc;
        off[4] = 0;
        assert_eq!(reach(&off, &memory, VIRT.address(0), true), Err(GUEST_PAGE_FAULT_WRITE));
    }

    #[test]
    fn dma_reaches_only_what_is_mapped_and_as_mapped() {
        let mut memory = Pages::new();
        let dc = device(&mut memory, &[0]);
        assert_eq!(reach(&dc, &memory, 0x8100_1010, true), Ok(0x8100_1010));
        assert_eq!(reach(&dc, &memory, 0x100_0008, false), Ok(0x8200_0008));
        // Lent for reading only.
        assert_eq!(reach(&dc, &memory, 0x100_0008, true), Err(GUEST_PAGE_FAULT_WRITE));
        assert_eq!(reach(&dc, &memory, 0x8100_2000, false), Err(GUEST_PAGE_FAULT_READ));
        // No context.
        assert_eq!(reach(&[0; 8], &memory, 0x8100_1000, false), Err(NO_CONTEXT));
    }

    #[test]
    fn the_pci_form_is_known_by_its_class_and_never_translates_itself() {
        assert!(is_pci_iommu(0x08, 0x06, 0x00));
        // AMD-Vi's class is the same 08.06; QEMU's tree is what names a
        // RISC-V one. Anything else is not one.
        assert!(!is_pci_iommu(0x08, 0x06, 0x01));
        assert!(!is_pci_iommu(0x01, 0x08, 0x02));
        // QEMU's map leaves the IOMMU's own ID (00:01.0) out...
        let map = [(0, 0, 8), (9, 9, 0xFFF7)];
        assert!(!translates(&map, Some(8), 8));
        assert!(translates(&map, Some(8), 0x10));
        assert!(translates(&map, Some(8), 7));
        // ...and with a map that does not, it is left out all the same.
        assert!(!translates(&[], Some(8), 8));
        assert!(translates(&[], Some(8), 0x10));
        assert!(translates(&[], None, 8));
    }
}
