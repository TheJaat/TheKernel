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
    /// The I/O APICs whose interrupts it remaps: (I/O APIC id, the
    /// requester id their messages carry) - a scope of type 3. Interrupt
    /// remapping checks each entry's requester, so an I/O APIC not
    /// named here cannot be given entries.
    pub io_apics: Vec<(u8, u16)>,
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
    /// The firmware says the platform supports interrupt remapping
    /// (flags bit 0, INTR_REMAP).
    pub remaps_interrupts: bool,
    /// The firmware asks the OS not to switch to x2APIC mode (flags bit
    /// 1, X2APIC_OPT_OUT): read before the APICs are set up (sched-27).
    pub x2apic_opt_out: bool,
}

impl Dmar {
    pub fn parse(table: &Table) -> Result<Dmar, AcpiError> {
        let body = table.body();
        if body.len() < 12 {
            return Err(AcpiError::BadLength(table.address));
        }
        let mut dmar = Dmar { address_bits: body[0] + 1, units: Vec::new(), reserved: Vec::new(), reserved_paths: Vec::new(), remaps_interrupts: body[1] & 1 != 0, x2apic_opt_out: body[1] & 2 != 0 };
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
                        io_apics: io_apic_scopes(&entry[16..]),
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
    /// IOTLB register: invalidate domain `domain`'s translations only
    /// (IIRG 10, DID in bits 47:32), waiting for writes to drain
    /// (k221-rest-2: what a page table change needs - the context
    /// entries are unchanged, and other domains' translations stay).
    pub const fn iotlb_invalidate_domain(domain: u16) -> u64 {
        1 << 63 | 2 << 60 | 1 << 49 | 1 << 48 | (domain as u64) << 32
    }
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
    /// It may cache entries it found not present (CM, caching mode):
    /// then a page made present must be invalidated too, as one taken
    /// away is. Without it, nothing absent is remembered (VT-d 6.1).
    pub const fn caching_mode(cap: u64) -> bool {
        cap & (1 << 7) != 0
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
    /// Domain `domain`'s translations only (G = 10, DID in bits 31:16),
    /// writes and reads drained (k221-rest-2).
    pub const fn iotlb_domain(domain: u16) -> [u64; 2] {
        [0x2 | 2 << 4 | 1 << 6 | 1 << 7 | (domain as u64) << 16, 0]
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
    /// IQH as read: the index of the next descriptor the unit fetches.
    pub const fn head(register: u64) -> u32 {
        ((register >> 4) as u32) % ENTRIES
    }
    /// How many descriptors may go in at `tail` without reaching `head`
    /// (k221-rest-2's fourth review): one slot always stays empty, as
    /// head == tail is an empty queue.
    pub const fn room(head: u32, tail: u32) -> u32 {
        (head % ENTRIES + ENTRIES - tail % ENTRIES - 1) % ENTRIES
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

/// A device's own DMA memory, freed, kept out of its window for a while
/// (k221-rest-2): [start, end) runs, each with the count of its driver
/// ends (bus mastering switched off) at which it may go back.
///
/// Why: the memory was mapped one to one, so its device addresses are
/// its physical ones, and the window is in the same addresses. The
/// device itself may still hold them - an old ring's place - until a
/// driver resets it. Bus mastering is off between drivers, but the next
/// driver switches it on before it resets the device; had the window
/// handed those addresses out meanwhile (a client's page, DMA_MAP), the
/// device's stale writes would land in that page. Kept out until a whole
/// driver has run after the free (it reset the device, and ended), the
/// addresses can reach no client's page while the device remembers them.
pub struct Held {
    /// Out of the window: (start, end, until).
    runs: Vec<(u64, u64, u64)>,
    /// Held memory mapped one to one again (in use: not in the window),
    /// with the time it had - kept for when it is freed again
    /// (k221-rest-2's second review: dropped, memory freed again with no
    /// driver running went back to the window before its old time).
    used: Vec<(u64, u64, u64)>,
    /// Records it may keep: HELD_RUNS_MAX; smaller in the tests.
    runs_max: usize,
    /// A record was dropped (past `runs_max`, or no memory): from
    /// then on memory freed with no driver running is never given back
    /// - it may be on a dropped record's addresses.
    lost: bool,
}

/// Records a domain keeps at most, held and mapped again together
/// (k221-rest-2 review: unbounded, a driver freeing DMA memory again and
/// again grew the list - and the kernel's heap - for as long as its
/// device's bus mastering stayed on).
///
/// The list grows as it needs (try_reserve), as the window's does
/// (k221-rest-2's fourth review: 64 were soon lost, and from then on the
/// domain's freed memory with no driver running never came back to its
/// window). Unlike the window's it keeps a bound: the window's runs are
/// at most one more than the mappings alive, which the device's budget
/// bounds, while held runs come from frees, which nothing bounds while
/// a driver runs. 4096 records are at most about 192 KiB of heap a
/// domain: `runs` and `used` may each grow to 4096 entries of 24 bytes.
pub const HELD_RUNS_MAX: usize = 4096;

impl Held {
    pub const fn new() -> Held {
        Held { runs: Vec::new(), used: Vec::new(), runs_max: HELD_RUNS_MAX, lost: false }
    }

    fn records(&self) -> usize {
        self.runs.len() + self.used.len()
    }

    /// Room for one more record in `runs` (`used` false) or `used`,
    /// none dropped for it: false, and `lost`, if there is none.
    fn room(&mut self, used: bool) -> bool {
        let records = self.records();
        let list = if used { &mut self.used } else { &mut self.runs };
        let room = records < self.runs_max && list.try_reserve(1).is_ok();
        self.lost |= !room;
        room
    }

    /// Keeps [start, end) out until the driver-end count is `until`.
    /// Joined to the runs it touches, the whole kept until the latest
    /// of their times. Past `runs_max` records the oldest run is
    /// dropped, and with no memory for one more the new one: either
    /// stays out of the window for good - addresses DMA_MAP no longer
    /// lends (its frames are the system's again either way), never one
    /// lent while the device may remember it (`lost`).
    pub fn hold(&mut self, mut start: u64, mut end: u64, mut until: u64) {
        if start >= end {
            return;
        }
        while let Some(n) = self.runs.iter().position(|&(s, e, _)| s == end || e == start) {
            let (s, e, u) = self.runs.remove(n);
            (start, end, until) = (start.min(s), end.max(e), until.max(u));
        }
        if self.records() >= self.runs_max {
            self.lost = true;
            if self.runs.is_empty() {
                self.used.remove(0);
            } else {
                self.runs.remove(0);
            }
        }
        if self.room(false) {
            self.runs.push((start, end, until));
        }
    }

    /// [start, end) mapped one to one again (new DMA memory on the same
    /// frames): no longer held, whatever part of it was - given back
    /// later, it would put addresses in use into the window. That part's
    /// time is kept (`used`), for `freed`.
    ///
    /// In place (k221-rest-2 review: it built a new list each time). A
    /// record that has no room (a run split in two, a part mapped again)
    /// is dropped, and `lost` set: the part past `end` then stays out of
    /// the window for good.
    pub fn take_out(&mut self, start: u64, end: u64) {
        let mut n = 0;
        while n < self.runs.len() {
            let (s, e, until) = self.runs[n];
            if e <= start || s >= end {
                n += 1;
                continue;
            }
            match (s < start, e > end) {
                (false, false) => {
                    self.runs.remove(n);
                }
                (true, false) => {
                    self.runs[n].1 = start;
                    n += 1;
                }
                (false, true) => {
                    self.runs[n].0 = end;
                    n += 1;
                }
                (true, true) => {
                    self.runs[n].1 = start;
                    n += 1;
                    if self.room(false) {
                        self.runs.push((end, e, until));
                    }
                }
            }
            if self.room(true) {
                self.used.push((s.max(start), e.min(end), until));
            }
        }
    }

    /// Memory mapped one to one, freed: true if its addresses may go
    /// back to the window now - `until` None (no driver could reach it
    /// through this mapping), none of it held when it was mapped
    /// (`used`), and no record ever dropped (`lost`). Else it is held
    /// until the latest of `until` and the times it had.
    pub fn freed(&mut self, start: u64, end: u64, mut until: Option<u64>) -> bool {
        let mut n = 0;
        while n < self.used.len() {
            let (s, e, u) = self.used[n];
            if e <= start || s >= end {
                n += 1;
                continue;
            }
            until = Some(until.map_or(u, |t| t.max(u)));
            match (s < start, e > end) {
                (false, false) => {
                    self.used.remove(n);
                }
                (true, false) => {
                    self.used[n].1 = start;
                    n += 1;
                }
                (false, true) => {
                    self.used[n].0 = end;
                    n += 1;
                }
                (true, true) => {
                    self.used[n].1 = start;
                    n += 1;
                    if self.room(true) {
                        self.used.push((end, e, u));
                    }
                }
            }
        }
        match until {
            Some(until) => {
                self.hold(start, end, until);
                false
            }
            None => !self.lost,
        }
    }

    /// The runs whose time has come at driver-end count `ends`, no
    /// longer held: for the window. Memory mapped again whose time has
    /// come needs its old time no more.
    pub fn release(&mut self, ends: u64, mut give: impl FnMut(u64, u64)) {
        self.runs.retain(|&(start, end, until)| {
            if until <= ends {
                give(start, end);
            }
            until > ends
        });
        self.used.retain(|&(_, _, until)| until > ends);
    }

    pub fn held_bytes(&self) -> u64 {
        self.runs.iter().map(|&(s, e, _)| e - s).sum()
    }

    /// Freed memory kept out of the window for good, unrecorded (its
    /// unit did not confirm a flush): as a dropped record, memory freed
    /// with no driver running is never given back from then on.
    pub fn lose(&mut self) {
        self.lost = true;
    }
}

impl Default for Held {
    fn default() -> Held {
        Held::new()
    }
}

/// A domain's own addresses (k221-rest-2): its window, where programs'
/// memory is lent (DMA_MAP), and its freed DMA memory held out of it -
/// the steps of `iommu::map_own` and `unmap_own` on both, kept together
/// so that neither is changed without the other.
pub struct Space {
    pub window: Window,
    pub held: Held,
}

impl Space {
    /// None with no memory for its window's list.
    pub fn new(start: u64, end: u64) -> Option<Space> {
        Some(Space { window: Window::new(start, end)?, held: Held::new() })
    }

    /// [start, end) mapped one to one by `map` (true if it did; refused,
    /// it leaves nothing of it in the tables): out of the window, and
    /// whatever part of it was held in use again. Refused, neither is
    /// changed (k221-rest-2's second review: the range was taken out of
    /// the window first and a refusal gave it all back but the runs
    /// still held - a run kept out for good, past `Held::runs_max`, came
    /// back to the window while the device might remember it). Nothing
    /// else reads the window meanwhile: `iommu`'s state lock is held
    /// throughout.
    pub fn own(&mut self, start: u64, end: u64, map: impl FnOnce() -> bool) -> bool {
        if !map() {
            return false;
        }
        self.window.remove(start, end);
        self.held.take_out(start, end);
        true
    }

    /// Memory mapped one to one, freed and taken out of the tables: back
    /// in the window now if the device never could reach it (`until`
    /// None, `Held::freed`), else held until the driver-end count is
    /// `until` - or later, if it was held when mapped.
    pub fn own_freed(&mut self, start: u64, end: u64, until: Option<u64>) {
        if self.held.freed(start, end, until) {
            self.window.give_own(start, end);
        }
    }

    /// The driver-end count is `ends`: the held memory whose time has
    /// come goes back to the window.
    pub fn release(&mut self, ends: u64) {
        let window = &mut self.window;
        self.held.release(ends, |start, end| {
            window.give_own(start, end);
        });
    }
}

/// Where a device's own addresses for programs' memory go (K80): free
/// runs, of pages, in a window. Taken first-fit, below the limit the
/// device can reach; given back and merged.
pub struct Window {
    /// Free runs: (start, end), sorted, not touching.
    free: Vec<(u64, u64)>,
    /// Where it starts and ends, for `give_own`.
    bounds: (u64, u64),
    /// Runs it may keep: no bound but memory (usize::MAX); smaller in the
    /// tests, which stand it in for memory running out.
    runs_max: usize,
}

/// Free runs a window has room for from the start (k221-rest-2's second
/// review): its list grows past this only as it needs to, and fallibly
/// (`room`) - never a panic under `iommu`'s lock.
///
/// Not a bound (the third review: a fixed cap of 256 runs drained a
/// window for good under ordinary DMA_MAP churn - each run cut in two
/// with no room lost a part). The runs are at most one more than the
/// pieces out of it - live mappings, held and reserved memory - which
/// memory itself bounds.
pub const WINDOW_RUNS_RESERVED: usize = 256;

impl Window {
    /// None with no memory for its list.
    pub fn new(start: u64, end: u64) -> Option<Window> {
        let mut free = Vec::new();
        free.try_reserve_exact(WINDOW_RUNS_RESERVED).ok()?;
        free.push((start, end));
        Some(Window { free, bounds: (start, end), runs_max: usize::MAX })
    }

    /// Room for one more run: false only if memory ran out (or, in the
    /// tests, `runs_max`).
    fn room(&mut self) -> bool {
        self.free.len() < self.runs_max && self.free.try_reserve(1).is_ok()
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

    /// Gives back what `take` gave. False if it touches no free run and
    /// there is no memory for one more: then it stays out for good
    /// (addresses DMA_MAP no longer lends - never one lent twice).
    pub fn give(&mut self, start: u64, pages: u64) -> bool {
        let end = start + pages * 4096;
        let n = self.free.partition_point(|&(s, _)| s < start);
        let after = n < self.free.len() && self.free[n].0 == end;
        let before = n > 0 && self.free[n - 1].1 == start;
        match (before, after) {
            (true, true) => {
                self.free[n - 1].1 = self.free[n].1;
                self.free.remove(n);
            }
            (true, false) => self.free[n - 1].1 = end,
            (false, true) => self.free[n].0 = start,
            (false, false) => {
                if !self.room() {
                    return false;
                }
                self.free.insert(n, (start, end));
            }
        }
        true
    }

    /// Takes [start, end) out of the free runs, whatever part of it is
    /// in them: memory mapped one to one (a device's own DMA memory) is
    /// never given out again. In place (k221-rest-2's second review: a
    /// new list each time). False if a run cut in two had no room for
    /// both parts (no memory): the smaller then stays out for good.
    pub fn remove(&mut self, start: u64, end: u64) -> bool {
        let mut n = self.free.partition_point(|&(_, e)| e <= start);
        while n < self.free.len() && self.free[n].0 < end {
            let (s, e) = self.free[n];
            match (s < start, e > end) {
                (false, false) => {
                    self.free.remove(n);
                }
                (true, false) => {
                    self.free[n].1 = start;
                    n += 1;
                }
                (false, true) => {
                    self.free[n].0 = end;
                    n += 1;
                }
                (true, true) => {
                    // Nothing past it reaches [start, end): runs are
                    // sorted, apart. With no room for both parts, the
                    // bigger is kept.
                    if !self.room() {
                        self.free[n] = if e - end > start - s { (end, e) } else { (s, start) };
                        return false;
                    }
                    self.free[n].1 = start;
                    self.free.insert(n + 1, (end, e));
                    return true;
                }
            }
        }
        true
    }

    /// Gives back memory mapped one to one as it goes (k221-rest-1: a
    /// device's DMA memory, freed): the part of [start, end) inside the
    /// window - what `remove` took out of it, provided none of it was
    /// given out then (`iommu::map_own` refuses a range any page of
    /// which is mapped, and a page given out is mapped). The rest was
    /// never the window's: given back, it would hand out addresses past
    /// its ends, or below 16 MiB.
    ///
    /// Any part already free is not given twice (k221-rest-2): a run
    /// inserted over a free one made two runs that overlap, and `take`
    /// then handed the same addresses out twice. Nothing does that now
    /// (`iommu::map_own` says whether it mapped for real, and only that
    /// is given back), so this is a guard, not a path.
    ///
    /// False if some of it stays out for good (`give`, `remove`).
    pub fn give_own(&mut self, start: u64, end: u64) -> bool {
        let (start, end) = (start.max(self.bounds.0), end.min(self.bounds.1));
        if start >= end {
            return true;
        }
        self.remove(start, end) & self.give(start, (end - start) / 4096)
    }

    pub fn free_bytes(&self) -> u64 {
        self.free.iter().map(|&(s, e)| e - s).sum()
    }
}

/// Interrupt remapping across several units (K27): which unit's table
/// an interrupt's entry goes in, and whether remapping may be used at
/// all. Kept here, apart from the registers, so the host tests can
/// give it several units - QEMU has only one.
pub mod remap {
    use super::{reg, Source};

    /// How a unit claims a function: not at all, as "all the rest"
    /// (INCLUDE_PCI_ALL), or by name (its scope, or a bus below a bridge
    /// its scope names). The highest claim wins, as for DMA.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Claim {
        No,
        All,
        Named,
    }

    pub fn claim(all: bool, scope: &[(u8, u8, u8)], below: &[(u8, u8)], (bus, device, function): (u8, u8, u8)) -> Claim {
        if scope.contains(&(bus, device, function)) || below.iter().any(|&(first, last)| (first..=last).contains(&bus)) {
            Claim::Named
        } else if all {
            Claim::All
        } else {
            Claim::No
        }
    }

    /// What remapping needs to know of one unit.
    #[derive(Clone, Copy)]
    pub struct Unit<'a> {
        pub ecap: u64,
        pub all: bool,
        pub scope: &'a [(u8, u8, u8)],
        pub below: &'a [(u8, u8)],
        /// The I/O APICs its scope names: (id, requester id).
        pub io_apics: &'a [(u8, u16)],
    }

    /// The function a source's messages say they come from: a requester's
    /// own, or (behind a bridge to conventional PCI) the alias's - the
    /// first bus, 00.0.
    pub const fn function_of(source: Source) -> (u8, u8, u8) {
        match source {
            Source::Exact(requester) => ((requester >> 8) as u8, (requester >> 3 & 0x1F) as u8, (requester & 7) as u8),
            Source::Buses { first, .. } => (first, 0, 0),
        }
    }

    /// The unit an I/O APIC's interrupts pass through: the one whose
    /// scope names it.
    pub fn unit_of_io_apic(units: &[Unit], id: u8) -> Option<usize> {
        units.iter().position(|u| u.io_apics.iter().any(|&(i, _)| i == id))
    }

    /// The unit a device's messages pass through: the one that
    /// translates the function they say they come from - the first of
    /// the strongest claims, as `Dmar::unit_for` and the kernel's DMA
    /// side take it (k221-rest-2's eighth review: `max_by_key` took the
    /// last on a tie).
    pub fn unit_of_device(units: &[Unit], source: Source) -> Option<usize> {
        let at = function_of(source);
        let mut best: Option<(usize, Claim)> = None;
        for (n, unit) in units.iter().enumerate() {
            let claim = claim(unit.all, unit.scope, unit.below, at);
            if claim != Claim::No && best.is_none_or(|(_, b)| claim > b) {
                best = Some((n, claim));
            }
        }
        best.map(|(n, _)| n)
    }

    /// Why remapping is not used: then it is off on every unit.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Refusal {
        NoUnit,
        /// Unit n has no ECAP.IR.
        CannotRemap(usize),
        /// Unit n has no queued invalidation (ECAP.QI).
        NoQueue(usize),
        /// No unit's scope names this I/O APIC.
        IoApicUnnamed(u8),
        /// No unit translates this function (its requester id).
        DeviceWithoutUnit(u16, Source),
    }

    impl Refusal {
        pub const fn why(self) -> &'static str {
            match self {
                Refusal::NoUnit => "no VT-d unit in use",
                Refusal::CannotRemap(_) => "a unit cannot remap interrupts",
                Refusal::NoQueue(_) => "a unit has no queued invalidation",
                Refusal::IoApicUnnamed(_) => "the DMAR does not name every I/O APIC",
                Refusal::DeviceWithoutUnit(..) => "a device has no unit",
            }
        }
    }

    /// May remapping be used on these units, for these I/O APICs (ids)
    /// and devices (requester id, source)? All or none: one unit that
    /// cannot, or one source with no unit, and it is off everywhere.
    pub fn check(units: &[Unit], io_apics: &[u8], sources: &[(u16, Source)]) -> Result<(), Refusal> {
        if units.is_empty() {
            return Err(Refusal::NoUnit);
        }
        if let Some(n) = units.iter().position(|u| !reg::remaps_interrupts(u.ecap)) {
            return Err(Refusal::CannotRemap(n));
        }
        if let Some(n) = units.iter().position(|u| !reg::queued(u.ecap)) {
            return Err(Refusal::NoQueue(n));
        }
        if let Some(&id) = io_apics.iter().find(|&&id| unit_of_io_apic(units, id).is_none()) {
            return Err(Refusal::IoApicUnnamed(id));
        }
        if let Some(&(requester, source)) = sources.iter().find(|&&(_, source)| unit_of_device(units, source).is_none()) {
            return Err(Refusal::DeviceWithoutUnit(requester, source));
        }
        Ok(())
    }

    /// Switches `count` units on, in order (`on(n)`: true if it did);
    /// if one does not, those before it are switched off again
    /// (`off(n)`), so remapping is on everywhere or nowhere.
    pub fn switch_all(count: usize, mut on: impl FnMut(usize) -> bool, mut off: impl FnMut(usize)) -> bool {
        for n in 0..count {
            if !on(n) {
                (0..n).for_each(&mut off);
                return false;
            }
        }
        count > 0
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
        assert_eq!(dmar.units, alloc::vec![Unit { registers: 0xFED9_0000, segment: 0, all: true, scope: Vec::new(), below: Vec::new(), paths: Vec::new(), io_apics: Vec::new() }]);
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
        assert!(!dmar.x2apic_opt_out, "QEMU's DMAR does not opt out");
        // Without the flag: the firmware does not offer it.
        body[1] = 0;
        assert!(!Dmar::parse(&table(&body)).unwrap().remaps_interrupts);
        // sched-27: bit 1, X2APIC_OPT_OUT, read on its own.
        body[1] = 2;
        let dmar = Dmar::parse(&table(&body)).unwrap();
        assert!(dmar.x2apic_opt_out && !dmar.remaps_interrupts);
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
        // Type 2, G 10 (domain), DW and DR, DID 0x1234 at bits 31:16.
        assert_eq!(queue::iotlb_domain(0x1234), [0x2 | 0x20 | 0xC0 | 0x1234 << 16, 0]);
        assert_eq!(queue::iotlb_domain(1)[0] & 0x30, 0x20, "domain-selective, not global");
        // IVT, IIRG 10, DR, DW, DID 7 at 47:32.
        assert_eq!(reg::iotlb_invalidate_domain(7), 1 << 63 | 1 << 61 | 1 << 49 | 1 << 48 | 7 << 32);
        assert_eq!(queue::interrupt_entries(), [0x4, 0]);
        assert_eq!(queue::wait(0x2000_0040, 7), [0x25 | 7 << 32, 0x2000_0040]);
        assert_eq!(queue::tail(1), 0x10);
        assert_eq!(queue::tail(256), 0, "the queue wraps");
        assert_eq!(queue::head(0x10), 1);
        assert_eq!(queue::head(0xFF0), 255);
        assert_eq!(queue::head(0x1_0000_0FF0), 255, "IQH's other bits are not the index");
        assert_eq!(queue::room(5, 5), 255, "empty: every slot but one");
        assert_eq!(queue::room(6, 5), 0, "full: the tail just behind the head");
        assert_eq!(queue::room(5, 6), 254);
        assert_eq!(queue::room(0, 255), 0, "full across the wrap");
        assert_eq!(queue::room(2, 255), 2, "the free run wraps past the page's end");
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
        // QEMU's default (caching-mode=off): nothing absent cached.
        assert!(!reg::caching_mode(cap));
        assert!(reg::caching_mode(cap | 1 << 7));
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
        let mut window = Window::new(0x10_0000, 0x1000_0000).unwrap();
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
        let mut window = Window::new(0x10_0000, 0x20_0000).unwrap();
        window.remove(0x10_0000, 0x18_0000);
        window.remove(0x1A_0000, 0x1B_0000);
        assert_eq!(window.take(1, u64::MAX), Some(0x18_0000));
        assert_eq!(window.take(0x20, u64::MAX), Some(0x1B_0000), "32 pages: only past the hole");
        window.remove(0, u64::MAX);
        assert_eq!(window.free_bytes(), 0);
    }

    #[test]
    fn memory_mapped_one_to_one_goes_back_only_where_it_was_taken_out() {
        // k221-rest-1: a device's DMA memory, freed, gives the window
        // back exactly what mapping it took: whatever part of it lay
        // inside the window - in the middle, across either end, or
        // outside it altogether.
        let (start, end) = (0x100_0000, 0x1_0000_0000);
        let all = end - start;
        for (from, to) in [(0x200_0000, 0x280_0000), (0xFFF0_0000, 0x1_0010_0000), (0x80_0000, 0x110_0000), (0x2_0000_0000, 0x2_0080_0000), (0, 0x2_0000_0000)] {
            let mut window = Window::new(start, end).unwrap();
            window.remove(from, to);
            window.give_own(from, to);
            assert_eq!(window.free_bytes(), all, "{from:#x}..{to:#x}: all of the window, and no more");
            assert_eq!(window.take(1, u64::MAX), Some(start), "{from:#x}..{to:#x}: still its first page first");
            assert_eq!(window.free, [(start + 0x1000, end)], "{from:#x}..{to:#x}: one run, its ends where they were");
        }
        // Beside memory still taken out: merged with neither's part.
        let mut window = Window::new(start, end).unwrap();
        window.remove(0x200_0000, 0x210_0000);
        window.remove(0x210_0000, 0x220_0000);
        window.give_own(0x200_0000, 0x210_0000);
        assert_eq!(window.free_bytes(), all - 0x10_0000);
        assert_eq!(window.free, [(start, 0x210_0000), (0x220_0000, end)]);
    }

    #[test]
    fn memory_given_back_twice_is_free_once() {
        // k221-rest-2: given back over runs already free (memory never
        // taken out, as a function with no domain then had), the window
        // still hands each address out once.
        let (start, end) = (0x100_0000, 0x200_0000);
        let mut window = Window::new(start, end).unwrap();
        window.give_own(0x140_0000, 0x180_0000);
        assert_eq!(window.free, [(start, end)], "nothing taken out: nothing added");
        window.remove(0x140_0000, 0x150_0000);
        window.give_own(0x140_0000, 0x180_0000);
        assert_eq!(window.free, [(start, end)], "half taken out: that half back, once");
        assert_eq!(window.free_bytes(), end - start);
        let mut seen = alloc::vec::Vec::new();
        while let Some(at) = window.take(1, u64::MAX) {
            seen.push(at);
        }
        let count = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), count, "no address handed out twice");
        assert_eq!(count as u64, (end - start) / 4096);
    }

    #[test]
    fn freed_memory_is_held_until_a_whole_driver_has_run() {
        let mut held = Held::new();
        // Freed during driver 1 (no end yet): back at the second end.
        let released = |held: &mut Held, ends| {
            let mut back = alloc::vec::Vec::new();
            held.release(ends, |start, end| back.push((start, end)));
            back
        };
        held.hold(0x200_0000, 0x201_0000, 2);
        held.hold(0x300_0000, 0x300_0000, 2);
        assert_eq!(held.held_bytes(), 0x1_0000, "an empty run is not kept");
        assert!(released(&mut held, 0).is_empty());
        assert!(released(&mut held, 1).is_empty(), "the next driver has not ended yet");
        assert_eq!(released(&mut held, 2), [(0x200_0000, 0x201_0000)]);
        assert!(released(&mut held, 3).is_empty(), "released once");
        // Mapped one to one again, in part: that part never comes back.
        held.hold(0x400_0000, 0x404_0000, 5);
        held.take_out(0x401_0000, 0x402_0000);
        assert_eq!(released(&mut held, 5), [(0x400_0000, 0x401_0000), (0x402_0000, 0x404_0000)]);
        held.hold(0x500_0000, 0x501_0000, 7);
        held.take_out(0x4FF_0000, 0x502_0000);
        assert_eq!(held.held_bytes(), 0);
        assert!(released(&mut held, u64::MAX).is_empty());
        // Each its own time.
        held.hold(0x600_0000, 0x601_0000, 8);
        held.hold(0x700_0000, 0x701_0000, 9);
        assert_eq!(released(&mut held, 8), [(0x600_0000, 0x601_0000)]);
        assert_eq!(released(&mut held, 9), [(0x700_0000, 0x701_0000)]);
    }

    #[test]
    fn held_memory_is_bounded() {
        let mut held = Held::new();
        // Freed page by page, each next to the last: one run, kept until
        // the later time of the two each time.
        for n in 0..1000u64 {
            held.hold(0x100_0000 + n * 4096, 0x100_1000 + n * 4096, 5 + n % 3);
        }
        assert_eq!(held.runs, [(0x100_0000, 0x100_0000 + 1000 * 4096, 7)]);
        // A run that touches two, between them: one.
        let mut held = Held::new();
        held.hold(0x100_0000, 0x100_1000, 3);
        held.hold(0x100_2000, 0x100_3000, 4);
        held.hold(0x100_1000, 0x100_2000, 2);
        assert_eq!(held.runs, [(0x100_0000, 0x100_3000, 4)]);
        // Runs apart: never more than its bound; past it the oldest
        // stays out of the window for good, no longer counted.
        let mut held = Held::new();
        held.runs_max = SMALL;
        for n in 0..1000u64 {
            held.hold(0x100_0000 + n * 0x8000, 0x100_4000 + n * 0x8000, 9);
        }
        assert_eq!(held.runs.len(), SMALL);
        assert_eq!(held.held_bytes(), SMALL as u64 * 0x4000);
        let newest = (1000 - SMALL as u64..1000).map(|n| 0x100_0000 + n * 0x8000);
        assert!(newest.zip(&held.runs).all(|(at, r)| r.0 == at), "the newest kept");
        // Split by a mapping in its middle when full: the part past it
        // stays out for good, the count still bounded.
        let s = held.runs[3].0;
        held.take_out(s + 0x1000, s + 0x2000);
        assert_eq!(held.runs.len(), SMALL);
        assert!(held.runs.iter().all(|&(a, b, _)| b <= s + 0x1000 || a >= s + 0x2000), "nothing of the mapped part held");
        assert!(held.runs.contains(&(s, s + 0x1000, 9)), "the part before it still held");
        // Room again: split, both parts held.
        held.runs.truncate(10);
        let s = held.runs[5].0;
        held.take_out(s + 0x1000, s + 0x2000);
        assert!(held.runs.contains(&(s, s + 0x1000, 9)) && held.runs.contains(&(s + 0x2000, s + 0x4000, 9)));
        let mut back = alloc::vec::Vec::new();
        held.release(9, |a, b| back.push((a, b)));
        assert!(held.runs.is_empty());
        assert!(back.len() <= SMALL);
    }

    /// A held list's bound in the tests: small, so that past it is
    /// reached quickly.
    const SMALL: usize = 64;

    #[test]
    fn a_held_list_grows_as_it_needs_up_to_its_bound() {
        // Runs apart, more than the 64 it once kept: all held, none lost.
        let mut held = Held::new();
        for n in 0..1000u64 {
            held.hold(0x100_0000 + n * 0x8000, 0x100_4000 + n * 0x8000, 9);
        }
        assert_eq!(held.runs.len(), 1000);
        assert!(!held.lost);
        assert!(held.freed(0x900_0000, 0x900_1000, None), "nothing lost: memory no driver reached goes back");
        // Its bound still holds.
        for n in 1000..HELD_RUNS_MAX as u64 + 10 {
            held.hold(0x100_0000 + n * 0x8000, 0x100_4000 + n * 0x8000, 9);
        }
        assert_eq!(held.records(), HELD_RUNS_MAX);
        assert!(held.lost);
    }

    #[test]
    fn a_refused_own_mapping_leaves_held_memory_held() {
        let (start, end) = (0x100_0000u64, 0x200_0000u64);
        let mut space = Space::new(start, end).unwrap();
        // Memory a driver's device could reach, freed: held.
        assert!(space.own(0x140_0000, 0x144_0000, || true));
        space.own_freed(0x140_0000, 0x144_0000, Some(3));
        let free = space.window.free_bytes();
        // New memory over half of it and a page past it, refused.
        assert!(!space.own(0x142_0000, 0x145_0000, || false));
        assert_eq!(space.held.held_bytes(), 0x4_0000, "still held, all of it");
        assert_eq!(space.window.free_bytes(), free, "the window as before: only the page that was free");
        let mut seen = alloc::vec::Vec::new();
        while let Some(at) = space.window.take(1, u64::MAX) {
            seen.push(at);
        }
        assert!(seen.iter().all(|&at| !(0x140_0000..0x144_0000).contains(&at)), "none of the held addresses lent");
        // Its time comes: back, once.
        space.release(3);
        assert_eq!(space.held.held_bytes(), 0);
        assert_eq!(space.window.free_bytes(), 0x4_0000);
        // Mapped for real over held memory: in use, never given back.
        let mut space = Space::new(start, end).unwrap();
        assert!(space.own(0x140_0000, 0x144_0000, || true));
        space.own_freed(0x140_0000, 0x144_0000, Some(3));
        assert!(space.own(0x142_0000, 0x143_0000, || true));
        space.release(3);
        assert_eq!(space.window.free_bytes(), end - start - 0x1_0000);
        // Freed where no driver could reach it: back at once.
        space.own_freed(0x142_0000, 0x143_0000, None);
        assert_eq!(space.window.free_bytes(), end - start);
    }

    #[test]
    fn a_refused_own_mapping_gives_back_nothing_it_did_not_take() {
        let (start, end) = (0x100_0000u64, 0x200_0000u64);
        let mut space = Space::new(start, end).unwrap();
        space.held.runs_max = SMALL;
        // One run more than are held: the first stays out for good.
        for n in 0..=SMALL as u64 {
            let at = start + n * 0x2000;
            assert!(space.own(at, at + 0x1000, || true));
            space.own_freed(at, at + 0x1000, Some(5));
        }
        let free = space.window.free_bytes();
        assert_eq!(free, end - start - (SMALL as u64 + 1) * 0x1000);
        // New memory there and on the free page after, refused.
        assert!(!space.own(start, start + 0x2000, || false));
        assert_eq!(space.window.free_bytes(), free, "the page out for good stays out");
        assert!(space.window.take(1, start + 0x1000).is_none());
    }

    #[test]
    fn held_memory_mapped_again_keeps_its_time() {
        let (start, end) = (0x100_0000u64, 0x200_0000u64);
        let mut space = Space::new(start, end).unwrap();
        let all = end - start;
        // Freed during driver N (its device may remember it): until the
        // driver-end count is 7.
        assert!(space.own(0x140_0000, 0x141_0000, || true));
        space.own_freed(0x140_0000, 0x141_0000, Some(7));
        // The same frames mapped again, and freed with no driver running
        // since: its old time still holds.
        assert!(space.own(0x140_0000, 0x141_0000, || true));
        space.own_freed(0x140_0000, 0x141_0000, None);
        assert_eq!(space.window.free_bytes(), all - 0x1_0000, "not back before its time");
        space.release(6);
        assert_eq!(space.window.free_bytes(), all - 0x1_0000);
        space.release(7);
        assert_eq!(space.window.free_bytes(), all, "back at its time");
        // Mapped again and freed with a later time: the later one.
        assert!(space.own(0x150_0000, 0x151_0000, || true));
        space.own_freed(0x150_0000, 0x151_0000, Some(8));
        assert!(space.own(0x150_0000, 0x151_0000, || true));
        space.own_freed(0x150_0000, 0x151_0000, Some(10));
        space.release(9);
        assert_eq!(space.window.free_bytes(), all - 0x1_0000);
        space.release(10);
        assert_eq!(space.window.free_bytes(), all);
        // Freed again with an earlier time than it had: the one it had.
        assert!(space.own(0x170_0000, 0x171_0000, || true));
        space.own_freed(0x170_0000, 0x171_0000, Some(13));
        assert!(space.own(0x170_0000, 0x171_0000, || true));
        space.own_freed(0x170_0000, 0x171_0000, Some(12));
        space.release(12);
        assert_eq!(space.window.free_bytes(), all - 0x1_0000, "the later of the two");
        space.release(13);
        assert_eq!(space.window.free_bytes(), all);
        // Its time passed while mapped: freed with no driver, back at once.
        assert!(space.own(0x160_0000, 0x161_0000, || true));
        space.own_freed(0x160_0000, 0x161_0000, Some(11));
        assert!(space.own(0x160_0000, 0x161_0000, || true));
        space.release(11);
        space.own_freed(0x160_0000, 0x161_0000, None);
        assert_eq!(space.window.free_bytes(), all);
        // A record lost (more runs than are kept): from then on memory
        // freed with no driver running is never given back - it may be
        // the lost run's.
        space.held.runs_max = SMALL;
        for n in 0..=SMALL as u64 {
            let at = 0x180_0000 + n * 0x2000;
            assert!(space.own(at, at + 0x1000, || true));
            space.own_freed(at, at + 0x1000, Some(20));
        }
        let free = space.window.free_bytes();
        assert!(space.own(0x180_0000, 0x180_1000, || true));
        space.own_freed(0x180_0000, 0x180_1000, None);
        assert_eq!(space.window.free_bytes(), free, "the lost run stays out");
    }

    #[test]
    fn a_window_with_no_room_for_a_run_never_lends_an_address_twice() {
        let (start, end) = (0x100_0000u64, 0x1100_0000u64);
        let mut window = Window::new(start, end).unwrap();
        // Memory for 256 runs only (as if allocation failed past them).
        const MAX: usize = 256;
        window.runs_max = MAX;
        // Every other page taken out: far more runs than there is room for.
        for n in 0..1000u64 {
            let at = start + 0x1000 + n * 0x2000;
            window.remove(at, at + 0x1000);
            assert!(window.free.len() <= MAX);
        }
        assert!(window.free_bytes() > (end - start) / 2, "the bigger part kept with no room");
        // Pages given back apart from every run: kept only while there is room.
        let mut seen = alloc::vec::Vec::new();
        for n in 0..1000u64 {
            let at = start + 0x1000 + n * 0x2000;
            window.give(at, 1);
            assert!(window.free.len() <= MAX);
        }
        assert!(window.free.windows(2).all(|w| w[0].1 < w[1].0), "sorted, apart");
        while let Some(at) = window.take(1, u64::MAX) {
            seen.push(at);
        }
        let count = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), count, "no address handed out twice");
        assert!(seen.iter().all(|&at| (start..end).contains(&at)));
    }

    #[test]
    fn a_window_grows_its_list_as_it_needs() {
        let (start, end) = (0x100_0000u64, 0x1100_0000u64);
        let mut window = Window::new(start, end).unwrap();
        for n in 0..1000u64 {
            let at = start + 0x1000 + n * 0x2000;
            assert!(window.remove(at, at + 0x1000));
        }
        assert_eq!(window.free.len(), 1001, "every part kept");
        for n in 0..1000u64 {
            assert!(window.give(start + 0x1000 + n * 0x2000, 1));
        }
        assert_eq!(window.free, [(start, end)], "whole again");
    }

    #[test]
    fn a_window_under_dma_map_churn_comes_back_whole() {
        // The third review's churn: a thousand mappings live at once,
        // of 1 to 8 pages, freed and made again at random for many
        // rounds; every one given back at the end, the window is whole.
        let (start, end) = (0x100_0000u64, 0x1_0000_0000u64);
        let mut window = Window::new(start, end).unwrap();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut live: alloc::vec::Vec<(u64, u64)> = alloc::vec::Vec::new();
        for _ in 0..1000 {
            let pages = 1 + next() % 8;
            live.push((window.take(pages, u64::MAX).unwrap(), pages));
        }
        for _ in 0..400_000 {
            let n = (next() % live.len() as u64) as usize;
            let (at, pages) = live[n];
            assert!(window.give(at, pages), "given back whole");
            let pages = 1 + next() % 8;
            live[n] = (window.take(pages, u64::MAX).expect("room: a thousand small mappings"), pages);
        }
        for (at, pages) in live {
            assert!(window.give(at, pages), "given back whole");
        }
        assert_eq!(window.free, [(start, end)], "whole again");
    }

    #[test]
    fn a_window_under_mixed_churn_never_lends_twice_and_finds_its_room() {
        // The fourth review's churn: small and large mappings (1 page,
        // or 32 to 256), a device that reaches below 1 GiB only (bits
        // 30) among ones that reach everything; no two live mappings
        // overlap, a limited one ends below its limit, and a take as
        // long as the longest gap the live mappings leave succeeds
        // (the free list fragments no more than they do).
        let (start, end) = (0x100_0000u64, 0x10_0000_0000u64);
        let low = 1u64 << 30;
        let mut window = Window::new(start, end).unwrap();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let choose = |next: &mut dyn FnMut() -> u64| {
            let pages = if next() % 10 < 7 { 1 } else { 32 + next() % 225 };
            let limit = if next() % 4 == 0 { low } else { u64::MAX };
            (pages, limit)
        };
        let mut live: alloc::collections::BTreeMap<u64, u64> = alloc::collections::BTreeMap::new();
        let put = |live: &mut alloc::collections::BTreeMap<u64, u64>, at: u64, pages: u64, limit: u64| {
            let bytes = pages * 4096;
            assert!(at >= start && at + bytes <= end.min(limit), "inside the window, below its limit");
            if let Some((&s, &p)) = live.range(..=at).next_back() {
                assert!(s + p * 4096 <= at, "never lent twice");
            }
            if let Some((&s, _)) = live.range(at..).next() {
                assert!(s >= at + bytes, "never lent twice");
            }
            live.insert(at, pages);
        };
        for _ in 0..500 {
            let (pages, limit) = choose(&mut next);
            let at = window.take(pages, limit).expect("room");
            put(&mut live, at, pages, limit);
        }
        let mut order: alloc::vec::Vec<u64> = live.keys().copied().collect();
        for round in 0..200_000u32 {
            let n = (next() % order.len() as u64) as usize;
            let at = order[n];
            let pages = live.remove(&at).unwrap();
            assert!(window.give(at, pages), "given back whole");
            let (pages, limit) = choose(&mut next);
            let at = window.take(pages, limit).expect("room: mappings far smaller than the window");
            put(&mut live, at, pages, limit);
            order[n] = at;
            if round % 10_000 == 0 {
                // The longest gap below the limit, from the live
                // mappings alone, and a take that long.
                let mut longest = 0;
                let mut from = start;
                for (&s, &p) in &live {
                    longest = longest.max(s.min(low).saturating_sub(from));
                    from = from.max(s + p * 4096);
                }
                longest = longest.max(low.saturating_sub(from));
                let pages = longest / 4096;
                let at = window.take(pages, low).expect("a take as long as the longest gap");
                assert!(window.give(at, pages));
                assert!(window.take(pages + 1, low).is_none(), "no gap longer than the live mappings leave");
            }
        }
        for (at, pages) in live {
            assert!(window.give(at, pages), "given back whole");
        }
        assert_eq!(window.free, [(start, end)], "whole again");
    }

    #[test]
    fn several_units_each_get_their_own_sources() {
        use super::remap::{check, switch_all, unit_of_device, unit_of_io_apic, Refusal, Unit};
        let both = 1 << 1 | 1 << 3; // QI and IR
        // Unit 0 names the NVMe at 03:00.0 and the bridge's buses 5-6;
        // unit 1 takes all the rest and names I/O APIC 0 (ff:00.0); unit
        // 2 names I/O APIC 1 only.
        let units = [
            Unit { ecap: both, all: false, scope: &[(3, 0, 0)], below: &[(5, 6)], io_apics: &[] },
            Unit { ecap: both, all: true, scope: &[], below: &[], io_apics: &[(0, 0xFF00)] },
            Unit { ecap: both, all: false, scope: &[], below: &[], io_apics: &[(1, 0xFE00)] },
        ];
        assert_eq!(unit_of_device(&units, Source::Exact(0x0300)), Some(0), "named");
        assert_eq!(unit_of_device(&units, Source::Exact(0x0010)), Some(1), "all the rest");
        assert_eq!(unit_of_device(&units, Source::Buses { first: 5, last: 6 }), Some(0), "an alias below a named bridge");
        assert_eq!(unit_of_device(&units, Source::Exact(0x0608)), Some(0), "a bus below a named bridge");
        // A function two units name (firmware's mistake): the first, as
        // `Dmar::unit_for` and the DMA side take it.
        let twice = [
            Unit { ecap: both, all: true, scope: &[], below: &[], io_apics: &[] },
            Unit { ecap: both, all: false, scope: &[(3, 0, 0)], below: &[], io_apics: &[] },
            Unit { ecap: both, all: false, scope: &[(3, 0, 0)], below: &[], io_apics: &[] },
            Unit { ecap: both, all: true, scope: &[], below: &[], io_apics: &[] },
        ];
        assert_eq!(unit_of_device(&twice, Source::Exact(0x0300)), Some(1), "named twice: the first");
        assert_eq!(unit_of_device(&twice, Source::Exact(0x0010)), Some(0), "two take all the rest: the first");
        assert_eq!(unit_of_io_apic(&units, 0), Some(1));
        assert_eq!(unit_of_io_apic(&units, 1), Some(2));
        let sources = [(0x0300, Source::Exact(0x0300)), (0x0010, Source::Exact(0x0010)), (0x0600, Source::Buses { first: 5, last: 6 })];
        assert_eq!(check(&units, &[0, 1], &sources), Ok(()));
        // One unit without IR: off on all of them.
        let mut lacking = units;
        lacking[2].ecap = 1 << 1;
        assert_eq!(check(&lacking, &[0, 1], &sources), Err(Refusal::CannotRemap(2)));
        lacking[2].ecap = 1 << 3;
        assert_eq!(check(&lacking, &[0, 1], &sources), Err(Refusal::NoQueue(2)));
        // An I/O APIC no unit names; a device no unit translates.
        assert_eq!(check(&units, &[0, 1, 2], &sources), Err(Refusal::IoApicUnnamed(2)));
        let no_all = [Unit { ecap: both, all: false, scope: &[(3, 0, 0)], below: &[], io_apics: &[(0, 0xFF00)] }];
        assert_eq!(check(&no_all, &[0], &sources), Err(Refusal::DeviceWithoutUnit(0x0010, Source::Exact(0x0010))));
        assert_eq!(check(&[], &[0], &[]), Err(Refusal::NoUnit));
        // The switch: all on, or - unit 2 refusing - units 0 and 1 off again.
        let mut state = [false; 3];
        assert!(switch_all(3, |n| { state[n] = true; true }, |_| unreachable!()));
        assert_eq!(state, [true; 3]);
        let state = core::cell::RefCell::new([false; 3]);
        assert!(!switch_all(3, |n| { if n == 2 { return false; } state.borrow_mut()[n] = true; true }, |n| state.borrow_mut()[n] = false));
        assert_eq!(*state.borrow(), [false; 3], "the ones switched on, off again");
        assert!(!switch_all(0, |_| true, |_| {}), "no unit: not on");
    }
}
