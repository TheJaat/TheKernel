//! ACPI tables: how the firmware describes the machine.
//!
//! The RSDP (which the loader found) points to a root table, the XSDT
//! (64-bit pointers) or, on ACPI 1.0, the RSDT (32-bit pointers). That
//! lists every other table by physical address. Each table starts with
//! the same 36-byte header - a 4-letter signature, its length, and a
//! checksum: all bytes of the table must sum to 0 (mod 256).
//!
//! For interrupts, the table that matters is the MADT (signature "APIC"):
//! the CPUs' local APICs, the I/O APICs, and how the old ISA IRQ numbers
//! map onto I/O APIC inputs ("interrupt source overrides" - on almost
//! every PC, the timer's IRQ 0 is wired to input 2, for instance).
//!
//! Firmware tables are input the kernel does not control, and buggy
//! firmware exists, so everything here is checked - signatures,
//! checksums, lengths - and a bad table is an error, not a crash. The
//! parsing reads through a `PhysicalMemory` so host tests can hand it
//! tables built in a buffer.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

/// Read access to physical memory.
pub trait PhysicalMemory {
    /// Fills `buffer` from physical `address`; false if it cannot.
    fn read(&self, address: u64, buffer: &mut [u8]) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpiError {
    Unreadable(u64),
    BadSignature(u64),
    BadChecksum(u64),
    BadLength(u64),
    NotFound([u8; 4]),
    /// A table this kernel reads, describing something it cannot use.
    Unsupported(&'static str),
}

impl fmt::Display for AcpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AcpiError::Unreadable(a) => write!(f, "cannot read memory at {a:#x}"),
            AcpiError::BadSignature(a) => write!(f, "bad signature at {a:#x}"),
            AcpiError::BadChecksum(a) => write!(f, "bad checksum at {a:#x}"),
            AcpiError::BadLength(a) => write!(f, "implausible length at {a:#x}"),
            AcpiError::Unsupported(what) => write!(f, "{what}"),
            AcpiError::NotFound(s) => {
                write!(f, "no {} table", core::str::from_utf8(s).unwrap_or("????"))
            }
        }
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) == 0
}

const HEADER_LENGTH: usize = 36;
/// No real table is anywhere near this; a bigger length is corruption.
const MAX_TABLE_LENGTH: u32 = 1 << 20;

/// A table read into memory, checksum verified.
pub struct Table {
    pub address: u64,
    pub bytes: Vec<u8>,
}

impl Table {
    pub fn signature(&self) -> [u8; 4] {
        self.bytes[0..4].try_into().unwrap()
    }
    /// The bytes after the common header.
    pub fn body(&self) -> &[u8] {
        &self.bytes[HEADER_LENGTH..]
    }
}

/// The table at `address`, checked: a plausible length, its checksum.
/// (For a table the root does not list, such as the DSDT.)
pub fn read_table(memory: &impl PhysicalMemory, address: u64) -> Result<Table, AcpiError> {
    let mut header = [0u8; HEADER_LENGTH];
    if !memory.read(address, &mut header) {
        return Err(AcpiError::Unreadable(address));
    }
    let length = u32_at(&header, 4);
    if !(HEADER_LENGTH as u32..=MAX_TABLE_LENGTH).contains(&length) {
        return Err(AcpiError::BadLength(address));
    }
    let mut bytes = vec![0u8; length as usize];
    if !memory.read(address, &mut bytes) {
        return Err(AcpiError::Unreadable(address));
    }
    if !checksum_ok(&bytes) {
        return Err(AcpiError::BadChecksum(address));
    }
    Ok(Table { address, bytes })
}

/// Where a PC's BIOS leaves the RSDP, for a loader that does not hand
/// its address over (multiboot 1: the i686 kernel, k175-5b-1). ACPI 6.5,
/// 5.2.5.1: on a 16-byte boundary in the first KiB of the extended BIOS
/// data area - whose segment is the BIOS data area's word at 0x40E - or
/// in the BIOS's read-only area, 0xE0000 to 0xFFFFF.
pub const EBDA_SEGMENT_AT: u64 = 0x40E;
pub const EBDA_SEARCHED: u64 = 1024;
pub const BIOS_AREA: core::ops::Range<u64> = 0xE_0000..0x10_0000;

/// The physical address of the first RSDP in `area` (whose first byte
/// is at physical `base`): "RSD PTR " on a 16-byte boundary, its first
/// 20 bytes adding up to 0 (`Acpi::new` checks the rest). A signature
/// whose checksum is wrong is passed over - the BIOS's code may hold the
/// string too.
pub fn find_rsdp(area: &[u8], base: u64) -> Option<u64> {
    let skip = (base.wrapping_neg() % 16) as usize; // to the first boundary
    (skip..area.len())
        .step_by(16)
        .find(|&at| area.get(at..at + 20).is_some_and(|bytes| &bytes[..8] == b"RSD PTR " && checksum_ok(bytes)))
        .map(|at| base + at as u64)
}

/// The root of the tables: every table's address, from the XSDT or RSDT.
pub struct Acpi {
    pub revision: u8,
    pub oem: [u8; 6],
    tables: Vec<u64>,
    /// The RSDP's bytes and the root table's, where they are.
    rsdp: core::ops::Range<u64>,
    root: core::ops::Range<u64>,
}

impl Acpi {
    /// Reads the RSDP at `rsdp` and the root table it points to.
    pub fn new(memory: &impl PhysicalMemory, rsdp: u64) -> Result<Acpi, AcpiError> {
        // The ACPI 1.0 RSDP is 20 bytes; 2.0 extends it to 36.
        let mut bytes = [0u8; 36];
        if !memory.read(rsdp, &mut bytes[..20]) {
            return Err(AcpiError::Unreadable(rsdp));
        }
        if &bytes[0..8] != b"RSD PTR " {
            return Err(AcpiError::BadSignature(rsdp));
        }
        if !checksum_ok(&bytes[..20]) {
            return Err(AcpiError::BadChecksum(rsdp));
        }
        let revision = bytes[15];
        let oem = bytes[9..15].try_into().unwrap();

        // Revision 2+: prefer the XSDT, whose entries are 64-bit.
        let (root, entry_size, signature) = if revision >= 2 {
            if !memory.read(rsdp, &mut bytes) {
                return Err(AcpiError::Unreadable(rsdp));
            }
            if !checksum_ok(&bytes) {
                return Err(AcpiError::BadChecksum(rsdp));
            }
            (u64_at(&bytes, 24), 8, b"XSDT")
        } else {
            (u64::from(u32_at(&bytes, 16)), 4, b"RSDT")
        };

        let root_table = read_table(memory, root)?;
        if &root_table.signature() != signature {
            return Err(AcpiError::BadSignature(root));
        }
        let tables = root_table
            .body()
            .chunks_exact(entry_size)
            .map(|entry| if entry_size == 8 { u64_at(entry, 0) } else { u64::from(u32_at(entry, 0)) })
            .collect();
        let rsdp_length = if revision >= 2 { 36 } else { 20 };
        let root_range = root..root + root_table.bytes.len() as u64;
        Ok(Acpi { revision, oem, tables, rsdp: rsdp..rsdp + rsdp_length, root: root_range })
    }

    /// The signatures of every table the root lists (unreadable ones
    /// are skipped).
    pub fn signatures(&self, memory: &impl PhysicalMemory) -> Vec<[u8; 4]> {
        self.tables
            .iter()
            .filter_map(|&address| {
                let mut signature = [0u8; 4];
                memory.read(address, &mut signature).then_some(signature)
            })
            .collect()
    }

    /// Every table with this signature (the SSDTs: there may be many).
    pub fn find_all(&self, memory: &impl PhysicalMemory, signature: &[u8; 4]) -> Vec<Table> {
        self.tables
            .iter()
            .filter(|&&address| {
                let mut found = [0u8; 4];
                memory.read(address, &mut found) && &found == signature
            })
            .filter_map(|&address| read_table(memory, address).ok())
            .collect()
    }

    /// Every table the root lists with this signature, each read and
    /// checked - an error where one could not be: for a reader that must
    /// know a table is there but unreadable (platform-dev-1's third
    /// review: such a table refuses every platform device).
    pub fn find_each(&self, memory: &impl PhysicalMemory, signature: &[u8; 4]) -> Vec<Result<Table, AcpiError>> {
        self.tables
            .iter()
            .filter(|&&address| {
                let mut found = [0u8; 4];
                memory.read(address, &mut found) && &found == signature
            })
            .map(|&address| read_table(memory, address))
            .collect()
    }

    /// Where every table is (platform-dev-1's third review: none is a
    /// platform device's): the RSDP, the root table, each table the root
    /// lists, and each of `also` (the DSDT and the FACS, from the FADT;
    /// 0 for none) - each by the length its header says (at 4, the FACS's
    /// too). None if one's length cannot be read.
    pub fn table_ranges(&self, memory: &impl PhysicalMemory, also: &[u64]) -> Option<Vec<core::ops::Range<u64>>> {
        let mut ranges = alloc::vec![self.rsdp.clone(), self.root.clone()];
        for &address in self.tables.iter().chain(also).filter(|&&address| address != 0) {
            let mut header = [0u8; 8];
            if !memory.read(address, &mut header) {
                return None;
            }
            let length = u64::from(u32_at(&header, 4)).max(header.len() as u64);
            ranges.push(address..address.checked_add(length)?);
        }
        Some(ranges)
    }

    /// The first table with this signature.
    pub fn find(&self, memory: &impl PhysicalMemory, signature: &[u8; 4]) -> Result<Table, AcpiError> {
        for &address in &self.tables {
            let mut found = [0u8; 4];
            if memory.read(address, &mut found) && &found == signature {
                return read_table(memory, address);
            }
        }
        Err(AcpiError::NotFound(*signature))
    }
}

// ---- the MADT ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Processor {
    /// Its local APIC id: 8 bits in a Local APIC entry, 32 in a Local
    /// x2APIC entry (K7) - which firmware lists for ids above 254.
    pub apic_id: u32,
    /// Usable now, or could be brought online.
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApic {
    pub id: u8,
    pub address: u64,
    /// The first global system interrupt (GSI) this I/O APIC handles.
    pub gsi_base: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity {
    ActiveHigh,
    ActiveLow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Edge,
    Level,
}

/// Where an ISA IRQ really arrives, and how its signal behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsaRoute {
    pub irq: u8,
    pub gsi: u32,
    pub polarity: Polarity,
    pub trigger: Trigger,
}

#[derive(Debug, Default)]
pub struct Madt {
    pub local_apic_address: u64,
    /// The machine also has the old 8259 PICs, which must be disabled.
    pub has_legacy_pics: bool,
    pub processors: Vec<Processor>,
    pub io_apics: Vec<IoApic>,
    pub overrides: Vec<IsaRoute>,
}

impl Madt {
    pub fn parse(table: &Table) -> Result<Madt, AcpiError> {
        let body = table.body();
        if body.len() < 8 {
            return Err(AcpiError::BadLength(table.address));
        }
        let mut madt = Madt {
            local_apic_address: u64::from(u32_at(body, 0)),
            has_legacy_pics: u32_at(body, 4) & 1 != 0,
            ..Madt::default()
        };

        // Variable-length entries: a type byte, a length byte, data.
        let mut entries = &body[8..];
        while entries.len() >= 2 {
            let (kind, length) = (entries[0], entries[1] as usize);
            if length < 2 || length > entries.len() {
                return Err(AcpiError::BadLength(table.address));
            }
            let entry = &entries[..length];
            match (kind, length) {
                (0, 8..) => madt.processors.push(Processor {
                    apic_id: u32::from(entry[3]),
                    // bit 0: enabled; bit 1: online-capable
                    enabled: u32_at(entry, 4) & 0b11 != 0,
                }),
                // Local x2APIC (K7): reserved 2-3, id 4-7, flags 8-11,
                // the processor's ACPI number 12-15. A CPU listed in
                // both is started once (smp::plan).
                (9, 16..) => madt.processors.push(Processor {
                    apic_id: u32_at(entry, 4),
                    enabled: u32_at(entry, 8) & 0b11 != 0,
                }),
                (1, 12..) => madt.io_apics.push(IoApic {
                    id: entry[2],
                    address: u64::from(u32_at(entry, 4)),
                    gsi_base: u32_at(entry, 8),
                }),
                (2, 10..) => {
                    let flags = u16_at(entry, 8);
                    madt.overrides.push(IsaRoute {
                        irq: entry[3],
                        gsi: u32_at(entry, 4),
                        // Bits 0-1 and 2-3: 00 means "the bus's default",
                        // which for ISA is active high, edge triggered.
                        polarity: if flags & 0b11 == 0b11 { Polarity::ActiveLow } else { Polarity::ActiveHigh },
                        trigger: if (flags >> 2) & 0b11 == 0b11 { Trigger::Level } else { Trigger::Edge },
                    });
                }
                // A 64-bit local APIC address replaces the 32-bit one.
                (5, 12..) => madt.local_apic_address = u64_at(entry, 4),
                _ => {} // NMIs, x2APIC entries, ...: not needed yet
            }
            entries = &entries[length..];
        }
        Ok(madt)
    }

    /// Where ISA `irq` arrives: an override if the firmware gives one,
    /// otherwise the ISA default - the same number, active high, edge.
    pub fn isa_route(&self, irq: u8) -> IsaRoute {
        self.overrides.iter().copied().find(|o| o.irq == irq).unwrap_or(IsaRoute {
            irq,
            gsi: u32::from(irq),
            polarity: Polarity::ActiveHigh,
            trigger: Trigger::Edge,
        })
    }
}

/// How a wired input of the PC's I/O APICs signals, for a line asked
/// for by its global system interrupt alone (`InterruptController::
/// wired`, K165, k165-1): what the MADT says of that GSI where one of
/// `routes` (the sixteen ISA IRQs' routes, `Madt::isa_route`) was
/// overridden to it - the firmware's word beats the caller's - and
/// otherwise the caller's `edge` with the polarity that goes with it on
/// a PC: an edge active high (ISA's way), a level active low (PCI's,
/// PCI-to-PCI interrupt pins are level and active low). A route left as
/// the default (IRQ n at GSI n, edge, active high) says nothing more
/// than the caller would, and is not taken over its `edge`.
pub fn wired_signal(routes: &[IsaRoute], gsi: u32, edge: bool) -> (Trigger, Polarity) {
    let default = |route: &IsaRoute| route.gsi == u32::from(route.irq) && route.polarity == Polarity::ActiveHigh && route.trigger == Trigger::Edge;
    match routes.iter().find(|route| route.gsi == gsi && !default(route)) {
        Some(route) => (route.trigger, route.polarity),
        None if edge => (Trigger::Edge, Polarity::ActiveHigh),
        None => (Trigger::Level, Polarity::ActiveLow),
    }
}

// ---- the FADT ---------------------------------------------------------

/// What the FADT (signature "FACP", the "fixed ACPI description table")
/// says about switching the machine off and resetting it: which I/O
/// ports do it. The values to write to switch off are not here - they
/// are in the DSDT's AML (`\_S5`), which is not the kernel's to read;
/// the kernel only finds the DSDT and hands it on.
///
/// The FADT has grown with each ACPI version. Version 1's is 116 bytes,
/// with 32-bit addresses. Version 2 added the reset register (at 116)
/// and 64-bit "X_" addresses, each a generic address structure (GAS:
/// which address space, then the address), which take precedence when
/// they are there and not zero. Only I/O-space registers are taken: on
/// a PC the PM1 registers are always I/O ports, and a machine that has
/// them in memory (or none at all: "hardware-reduced" ACPI, as on most
/// ARM servers) is one this kernel does not switch off this way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fadt {
    /// The DSDT's physical address.
    pub dsdt: u64,
    /// The port that switches the chipset into ACPI mode, and the value
    /// to write (0, 0: already in ACPI mode, always).
    pub smi_command: u16,
    pub acpi_enable: u8,
    /// The PM1 control registers (PM1b: 0 if none), and their width in
    /// bytes.
    pub pm1a_control: u16,
    pub pm1b_control: u16,
    pub pm1_control_length: u8,
    /// The reset register, if the FADT names one in I/O space: its port
    /// and the value that resets.
    pub reset: Option<(u16, u8)>,
    /// The SCI, ACPI's interrupt: its ISA number (K15). The power
    /// button, among others, raises it.
    pub sci: u16,
    /// The PM1 event registers (PM1b: 0 if none; either 0 if not in I/O
    /// space): status, then enable, each half `pm1_event_length` bytes.
    pub pm1a_event: u16,
    pub pm1b_event: u16,
    pub pm1_event_length: u8,
    /// The general-purpose event blocks (gpe-1): their ports (0: none,
    /// or not in I/O space) and lengths in bytes - status in the first
    /// half, enable in the second; GPE1's first event number.
    pub gpe0_block: u16,
    pub gpe0_length: u8,
    pub gpe1_block: u16,
    pub gpe1_length: u8,
    pub gpe1_base: u8,
    /// The FACS's physical address (suspend-1): where the waking vector
    /// is written before S3. 0 if none.
    pub facs: u64,
}

/// Every table a FADT's bytes point to, each 0 if absent: DSDT (40),
/// X_DSDT (140), FIRMWARE_CTRL (36, the FACS) and X_FIRMWARE_CTRL (132),
/// whichever its length holds - both of each pair, where they differ
/// (platform-dev-1's fifth review: `Fadt` uses one, firmware may put a
/// table at either, and neither is a platform device's).
pub fn fadt_tables(fadt: &[u8]) -> [u64; 4] {
    let length = fadt.len();
    let at32 = |at: usize| if length >= at + 4 { u64::from(u32_at(fadt, at)) } else { 0 };
    let at64 = |at: usize| if length >= at + 8 { u64_at(fadt, at) } else { 0 };
    [at32(40), at64(140), at32(36), at64(132)]
}

/// The FACS (ACPI 6.5, 5.2.10): what firmware reads on the way back
/// from S3. `firmware_waking_vector` (32 bits at 12) is where it jumps,
/// in real mode, to `vector >> 4 : vector & 0xF`; `x_firmware_waking_vector`
/// (64 bits at 24, version 1 and later) would be used instead if set,
/// so it is cleared. Writes both into the table's `bytes`; false if
/// they are not a FACS.
pub fn set_waking_vector(facs: &mut [u8], vector: u32) -> bool {
    if facs.len() < 32 || &facs[0..4] != b"FACS" {
        return false;
    }
    facs[12..16].copy_from_slice(&vector.to_le_bytes());
    if facs.len() > 32 && facs[32] >= 1 {
        facs[24..32].fill(0);
    }
    true
}

/// PM1 control's value for sleep state `typ` (its SLP_TYP, bits 10-12)
/// with SLP_EN (bit 13): what puts the machine to sleep, the other bits
/// as they were.
pub fn sleep_control(now: u16, typ: u8) -> u16 {
    (now & !(0x7 << 10)) | (u16::from(typ & 7) << 10) | 1 << 13
}

/// The MSRs each CPU reads before an S3 sleep and again after its wake
/// (s3-msrs-1, K18), by number and name. S3 resets the CPU, so each must
/// have been put back by the wake's path: hibernation's context (STAR,
/// LSTAR, FMASK, GS_BASE), the trampoline (EFER, with NXE and SCE), the
/// suspend code (PAT), the APIC's rearming (APIC_BASE, x2APIC mode),
/// and the wake's own mending (SPEC_CTRL: the kernel's speculation
/// guard, set once per CPU at its start, which nothing else sets again).
/// FS_BASE and KERNEL_GS_BASE are left out: they are a thread's, kept by
/// the context, and may differ for a reason. SPEC_CTRL is last
/// (`S3_SPEC_CTRL`): read only on a CPU that has it.
pub const S3_MSRS: [(u32, &str); 8] = [
    (0xC000_0080, "EFER"),
    (0xC000_0081, "STAR"),
    (0xC000_0082, "LSTAR"),
    (0xC000_0084, "FMASK"),
    (0xC000_0101, "GS_BASE"),
    (0x277, "PAT"),
    (0x1B, "APIC_BASE"),
    (0x48, "SPEC_CTRL"),
];
/// `S3_MSRS`' index of SPEC_CTRL.
pub const S3_SPEC_CTRL: usize = 7;

/// Which of `S3_MSRS` a wake did not put back: bit i for the i-th, set
/// where `after` differs from `before` (both in `S3_MSRS`' order; an MSR
/// not read is 0 in both). EFER's LMA (bit 10) is the CPU's own and
/// set by entering long mode, so it is compared too - it must be set
/// again, or the CPU is not in long mode.
pub fn s3_msrs_changed(before: &[u64; S3_MSRS.len()], after: &[u64; S3_MSRS.len()]) -> u32 {
    before.iter().zip(after).enumerate().filter(|(_, (b, a))| b != a).fold(0, |mask, (i, _)| mask | 1 << i)
}

/// The names of the MSRs in `mask` (`s3_msrs_changed`), in order.
pub fn s3_msr_names(mask: u32) -> impl Iterator<Item = &'static str> {
    S3_MSRS.iter().enumerate().filter(move |(i, _)| mask & (1 << i) != 0).map(|(_, (_, name))| *name)
}

/// FADT flags: the reset register is there and works.
const FADT_RESET_REGISTER: u32 = 1 << 10;
/// And: "hardware-reduced ACPI" - no PM1 registers at all.
const FADT_HARDWARE_REDUCED: u32 = 1 << 20;
/// A generic address structure's address space: I/O ports.
const GAS_IO: u8 = 1;

impl Fadt {
    pub fn parse(table: &Table) -> Result<Fadt, AcpiError> {
        let b = &table.bytes;
        let length = b.len();
        if &table.signature() != b"FACP" {
            return Err(AcpiError::BadSignature(table.address));
        }
        if length < 116 {
            return Err(AcpiError::BadLength(table.address));
        }
        let flags = u32_at(b, 112);
        if flags & FADT_HARDWARE_REDUCED != 0 {
            return Err(AcpiError::Unsupported("hardware-reduced ACPI: no PM1 registers"));
        }
        // A generic address at `at`, if the table is long enough to have
        // it and it is not zero: (address space, address).
        let gas = |at: usize| -> Option<(u8, u64)> {
            (length >= at + 12).then(|| (b[at], u64_at(b, at + 4))).filter(|&(_, address)| address != 0)
        };
        // A port: an I/O-space address that fits in 16 bits.
        let port = |(space, address): (u8, u64), what: &'static str| -> Result<u16, AcpiError> {
            if space != GAS_IO {
                return Err(AcpiError::Unsupported(what));
            }
            u16::try_from(address).map_err(|_| AcpiError::Unsupported(what))
        };
        let dsdt = match (length >= 148).then(|| u64_at(b, 140)).filter(|&a| a != 0) {
            Some(wide) => wide,
            None => u64::from(u32_at(b, 40)),
        };
        if dsdt == 0 {
            return Err(AcpiError::Unsupported("the FADT names no DSDT"));
        }
        let pm1a_control = match gas(172) {
            Some(address) => port(address, "the PM1a control register is not an I/O port")?,
            None => port((GAS_IO, u64::from(u32_at(b, 64))), "the PM1a control register is not an I/O port")?,
        };
        if pm1a_control == 0 {
            return Err(AcpiError::Unsupported("the FADT names no PM1a control register"));
        }
        let pm1b_control = match gas(184) {
            Some(address) => port(address, "the PM1b control register is not an I/O port")?,
            None => port((GAS_IO, u64::from(u32_at(b, 68))), "the PM1b control register is not an I/O port")?,
        };
        let smi_command = port((GAS_IO, u64::from(u32_at(b, 48))), "the SMI command port is past 0xFFFF")?;
        let reset = if length >= 129 && flags & FADT_RESET_REGISTER != 0 {
            // A reset register in memory or PCI space: not taken. 0xCF9
            // does the same on any PC.
            gas(116).and_then(|address| port(address, "").ok()).map(|p| (p, b[128]))
        } else {
            None
        };
        // The event blocks (K15): not needed to switch off, so one that
        // is not an I/O port is no error - there is then no button.
        let event = |wide: usize, narrow: usize| match gas(wide) {
            Some(address) => port(address, "").unwrap_or(0),
            None => u16::try_from(u32_at(b, narrow)).unwrap_or(0),
        };
        Ok(Fadt {
            dsdt,
            smi_command,
            acpi_enable: b[52],
            pm1a_control,
            pm1b_control,
            pm1_control_length: match b[89] { 0 => 2, n => n },
            reset,
            sci: u16_at(b, 46),
            pm1a_event: event(148, 56),
            pm1b_event: event(160, 60),
            pm1_event_length: match b[88] { 0 => 4, n => n },
            // X_GPE0_BLK and X_GPE1_BLK at 220 and 232, else GPE0_BLK
            // and GPE1_BLK at 80 and 84; lengths at 92 and 93, GPE1's
            // base at 94.
            gpe0_block: event(220, 80),
            gpe0_length: b[92],
            gpe1_block: event(232, 84),
            gpe1_length: b[93],
            gpe1_base: b[94],
            // X_FIRMWARE_CTRL (132, ACPI 2+) if set, else FIRMWARE_CTRL (36).
            facs: match (length >= 140).then(|| u64_at(b, 132)).filter(|&a| a != 0) {
                Some(wide) => wide,
                None => u64::from(u32_at(b, 36)),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    /// k175-5b-1: the RSDP found where a BIOS leaves it - on a 16-byte
    /// boundary, adding up; a bad checksum or an odd place passed over.
    #[test]
    fn the_rsdp_is_found_on_a_boundary_where_it_adds_up() {
        use super::find_rsdp;
        fn rsdp() -> [u8; 20] {
            let mut bytes = [0u8; 20];
            bytes[..8].copy_from_slice(b"RSD PTR ");
            bytes[9..15].copy_from_slice(b"BOCHS ");
            bytes[16..20].copy_from_slice(&0x3FFE_1234u32.to_le_bytes());
            let sum = bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b));
            bytes[8] = 0u8.wrapping_sub(sum);
            bytes
        }
        let base = 0xE_0000;
        let mut area = vec![0u8; 0x2_0000];
        // QEMU's SeaBIOS puts it at 0xF5xx0; first a bad copy, then one
        // off the boundary, then the real one.
        let mut bad = rsdp();
        bad[8] ^= 1;
        area[0x100..0x114].copy_from_slice(&bad);
        area[0x208..0x21C].copy_from_slice(&rsdp());
        area[0x1_5AE0..0x1_5AF4].copy_from_slice(&rsdp());
        assert_eq!(find_rsdp(&area, base), Some(0xF_5AE0));
        // Nothing there.
        assert_eq!(find_rsdp(&[0u8; 4096], base), None);
        // One cut off at the end of the area: not read past it.
        let mut short = vec![0u8; 0x110];
        short[0x100..0x110].copy_from_slice(&rsdp()[..16]);
        assert_eq!(find_rsdp(&short, base), None);
        // An area not starting on a boundary (the EBDA's segment is any
        // 16 bytes - but say 0x9FC08): the boundaries are physical.
        let mut odd = vec![0u8; 64];
        odd[8..28].copy_from_slice(&rsdp());
        assert_eq!(find_rsdp(&odd, 0x9_FC08), Some(0x9_FC10));
        assert_eq!(find_rsdp(&odd[..27], 0x9_FC08), None);
    }

    /// k165-1: the MADT's word on a GSI beats the caller's; elsewhere
    /// an edge is ISA's (high), a level PCI's (low).
    #[test]
    fn a_wired_gsi_signals_as_the_madt_says_or_as_asked() {
        use super::{wired_signal, IsaRoute, Polarity, Trigger};
        let route = |irq: u8, gsi: u32, polarity, trigger| IsaRoute { irq, gsi, polarity, trigger };
        let routes = [
            route(0, 2, Polarity::ActiveHigh, Trigger::Edge),  // the timer moved: an override
            route(4, 4, Polarity::ActiveHigh, Trigger::Edge),  // left as it was
            route(9, 9, Polarity::ActiveLow, Trigger::Level),  // the SCI, a real PC's
            route(10, 10, Polarity::ActiveHigh, Trigger::Level), // QEMU's PCI links
        ];
        assert_eq!(wired_signal(&routes, 9, true), (Trigger::Level, Polarity::ActiveLow), "the MADT's override, not the caller's edge");
        assert_eq!(wired_signal(&routes, 10, false), (Trigger::Level, Polarity::ActiveHigh), "an override's polarity kept");
        assert_eq!(wired_signal(&routes, 2, false), (Trigger::Edge, Polarity::ActiveHigh), "moved to GSI 2: its route's");
        assert_eq!(wired_signal(&routes, 4, false), (Trigger::Level, Polarity::ActiveLow), "a default route says nothing");
        assert_eq!(wired_signal(&routes, 4, true), (Trigger::Edge, Polarity::ActiveHigh));
        assert_eq!(wired_signal(&routes, 16, false), (Trigger::Level, Polarity::ActiveLow), "a PCI pin's GSI");
        assert_eq!(wired_signal(&routes, 16, true), (Trigger::Edge, Polarity::ActiveHigh));
        assert_eq!(wired_signal(&[], 0, true), (Trigger::Edge, Polarity::ActiveHigh), "no MADT routes");
    }

    use super::*;

    /// Fake physical memory: a buffer, with physical address = offset.
    struct Memory(Vec<u8>);

    impl PhysicalMemory for Memory {
        fn read(&self, address: u64, buffer: &mut [u8]) -> bool {
            let start = address as usize;
            match self.0.get(start..start + buffer.len()) {
                Some(bytes) => {
                    buffer.copy_from_slice(bytes);
                    true
                }
                None => false,
            }
        }
    }

    impl Memory {
        fn put(&mut self, address: usize, bytes: &[u8]) {
            self.0[address..address + bytes.len()].copy_from_slice(bytes);
        }
    }

    /// Makes `bytes` sum to zero by setting the byte at `at`.
    fn fix_checksum(bytes: &mut [u8], at: usize) {
        bytes[at] = 0;
        let sum = bytes.iter().fold(0u8, |s, &b| s.wrapping_add(b));
        bytes[at] = 0u8.wrapping_sub(sum);
    }

    fn table(signature: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; HEADER_LENGTH];
        bytes[0..4].copy_from_slice(signature);
        bytes.extend_from_slice(body);
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes[10..16].copy_from_slice(b"TAAJ  ");
        fix_checksum(&mut bytes, 9);
        bytes
    }

    /// A MADT like QEMU's: one CPU, one I/O APIC, and the usual
    /// overrides (IRQ 0 -> GSI 2; IRQ 9 level-triggered, active high).
    fn qemu_madt() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0xFEE0_0000u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes()); // PCAT_COMPAT
        body.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]); // CPU 0, APIC 0, enabled
        body.extend_from_slice(&[0, 8, 1, 1, 0, 0, 0, 0]); // CPU 1, APIC 1, disabled
        // CPU 2, x2APIC 300, enabled (K7)
        body.extend_from_slice(&[9, 16, 0, 0, 0x2C, 0x01, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
        body.extend_from_slice(&[1, 12, 0, 0]);
        body.extend_from_slice(&0xFEC0_0000u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&[2, 10, 0, 0]);
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&[2, 10, 0, 9]);
        body.extend_from_slice(&9u32.to_le_bytes());
        body.extend_from_slice(&0b1101u16.to_le_bytes()); // high, level
        body.extend_from_slice(&[4, 6, 0xFF, 5, 0, 1]); // an NMI entry, ignored
        table(b"APIC", &body)
    }

    /// RSDP at 0, XSDT at 0x100, an "HPET" at 0x200, the MADT at 0x300.
    fn machine(revision: u8) -> Memory {
        let mut memory = Memory(vec![0; 0x1000]);
        memory.put(0x200, &table(b"HPET", &[0; 20]));
        memory.put(0x300, &qemu_madt());

        let mut rsdp = [0u8; 36];
        rsdp[0..8].copy_from_slice(b"RSD PTR ");
        rsdp[9..15].copy_from_slice(b"TAAJ  ");
        rsdp[15] = revision;
        if revision >= 2 {
            let mut entries = Vec::new();
            entries.extend_from_slice(&0x200u64.to_le_bytes());
            entries.extend_from_slice(&0x300u64.to_le_bytes());
            memory.put(0x100, &table(b"XSDT", &entries));
            rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
            rsdp[24..32].copy_from_slice(&0x100u64.to_le_bytes());
            fix_checksum(&mut rsdp[..20], 8);
            fix_checksum(&mut rsdp, 32);
        } else {
            let mut entries = Vec::new();
            entries.extend_from_slice(&0x200u32.to_le_bytes());
            entries.extend_from_slice(&0x300u32.to_le_bytes());
            memory.put(0x100, &table(b"RSDT", &entries));
            rsdp[16..20].copy_from_slice(&0x100u32.to_le_bytes());
            fix_checksum(&mut rsdp[..20], 8);
        }
        memory.put(0, &rsdp);
        memory
    }

    #[test]
    fn finds_tables_through_the_xsdt_and_the_rsdt() {
        for revision in [0, 2] {
            let memory = machine(revision);
            let acpi = Acpi::new(&memory, 0).unwrap();
            assert_eq!(acpi.revision, revision);
            assert_eq!(&acpi.oem, b"TAAJ  ");
            assert_eq!(acpi.signatures(&memory), vec![*b"HPET", *b"APIC"]);
            assert_eq!(acpi.find(&memory, b"APIC").unwrap().address, 0x300);
            assert_eq!(acpi.find(&memory, b"FACP").err(), Some(AcpiError::NotFound(*b"FACP")));
        }
    }

    /// platform-dev-1's third review: every table's pages, the RSDP's and
    /// the root's among them; a table there but unreadable is an error,
    /// not "none".
    #[test]
    fn every_tables_place_is_known_and_an_unreadable_one_is_said() {
        for (revision, rsdp_length) in [(0, 20), (2, 36)] {
            let memory = machine(revision);
            let acpi = Acpi::new(&memory, 0).unwrap();
            let madt_length = qemu_madt().len() as u64;
            let root_length = HEADER_LENGTH as u64 + if revision >= 2 { 16 } else { 8 };
            assert_eq!(acpi.table_ranges(&memory, &[]), Some(vec![0..rsdp_length, 0x100..0x100 + root_length, 0x200..0x200 + 56, 0x300..0x300 + madt_length]));
            // The FADT's DSDT and FACS (here the HPET's bytes stand in), 0
            // for none.
            assert_eq!(acpi.table_ranges(&memory, &[0x200, 0]).unwrap().len(), 5);
            assert_eq!(acpi.table_ranges(&memory, &[0x10_0000]), None, "a length that cannot be read");
            assert_eq!(acpi.find_each(&memory, b"APIC").len(), 1);
            assert!(acpi.find_each(&memory, b"FACP").is_empty(), "none: no error");
        }
        // A FADT's DSDT and FACS, both of each pair (the fifth review).
        let mut fadt = vec![0u8; 148];
        fadt[40..44].copy_from_slice(&0x7FE0_0000u32.to_le_bytes());
        fadt[140..148].copy_from_slice(&0x7FD0_0000u64.to_le_bytes());
        fadt[36..40].copy_from_slice(&0x7FC0_0000u32.to_le_bytes());
        fadt[132..140].copy_from_slice(&0x7FB0_0000u64.to_le_bytes());
        assert_eq!(fadt_tables(&fadt), [0x7FE0_0000, 0x7FD0_0000, 0x7FC0_0000, 0x7FB0_0000]);
        assert_eq!(fadt_tables(&fadt[..116]), [0x7FE0_0000, 0, 0x7FC0_0000, 0], "an ACPI 1 FADT: no X_ fields");
        let mut memory = machine(2);
        memory.0[0x300 + 40] ^= 0xFF;
        let acpi = Acpi::new(&memory, 0).unwrap();
        assert!(matches!(acpi.find_each(&memory, b"APIC").as_slice(), [Err(AcpiError::BadChecksum(0x300))]));
    }

    #[test]
    fn parses_the_madt() {
        let memory = machine(2);
        let acpi = Acpi::new(&memory, 0).unwrap();
        let madt = Madt::parse(&acpi.find(&memory, b"APIC").unwrap()).unwrap();

        assert_eq!(madt.local_apic_address, 0xFEE0_0000);
        assert!(madt.has_legacy_pics);
        assert_eq!(
            madt.processors,
            vec![
                Processor { apic_id: 0, enabled: true },
                Processor { apic_id: 1, enabled: false },
                Processor { apic_id: 300, enabled: true }
            ]
        );
        assert_eq!(madt.io_apics, vec![IoApic { id: 0, address: 0xFEC0_0000, gsi_base: 0 }]);

        // The timer is rerouted, the keyboard is not.
        assert_eq!(madt.isa_route(0).gsi, 2);
        let keyboard = madt.isa_route(1);
        assert_eq!((keyboard.gsi, keyboard.polarity, keyboard.trigger), (1, Polarity::ActiveHigh, Trigger::Edge));
        assert_eq!(madt.isa_route(9).trigger, Trigger::Level);
    }

    #[test]
    fn rejects_corrupt_tables() {
        // A flipped byte in the MADT breaks its checksum.
        let mut memory = machine(2);
        memory.0[0x300 + 40] ^= 0xFF;
        let acpi = Acpi::new(&memory, 0).unwrap();
        assert_eq!(acpi.find(&memory, b"APIC").err(), Some(AcpiError::BadChecksum(0x300)));

        // A wrong RSDP signature or checksum.
        let mut memory = machine(2);
        memory.0[0] = b'X';
        assert_eq!(Acpi::new(&memory, 0).err(), Some(AcpiError::BadSignature(0)));
        let mut memory = machine(0);
        memory.0[10] ^= 1;
        assert_eq!(Acpi::new(&memory, 0).err(), Some(AcpiError::BadChecksum(0)));

        // A table claiming to run past the end of memory.
        let mut memory = machine(2);
        memory.put(0x304, &0x10_0000u32.to_le_bytes());
        let acpi = Acpi::new(&memory, 0).unwrap();
        assert_eq!(acpi.find(&memory, b"APIC").err(), Some(AcpiError::Unreadable(0x300)));
    }

    #[test]
    fn rejects_a_madt_entry_running_off_the_end() {
        let mut body = vec![0u8; 8];
        body.extend_from_slice(&[1, 40, 0, 0]); // claims 40 bytes, has 4
        let bytes = table(b"APIC", &body);
        let t = Table { address: 0x300, bytes };
        assert_eq!(Madt::parse(&t).err(), Some(AcpiError::BadLength(0x300)));
    }

    /// A FADT `length` bytes long (header included), with QEMU's PC
    /// values: DSDT, SMI command 0xB2 (ACPI enable 0xF1), PM1a control
    /// at 0x604, 2 bytes wide.
    fn fadt(length: usize) -> Table {
        let mut b = vec![0u8; length];
        b[0..4].copy_from_slice(b"FACP");
        b[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        b[40..44].copy_from_slice(&0x7FE0_0040u32.to_le_bytes());
        b[48..52].copy_from_slice(&0xB2u32.to_le_bytes());
        b[52] = 0xF1;
        b[64..68].copy_from_slice(&0x604u32.to_le_bytes());
        b[89] = 2;
        b[46..48].copy_from_slice(&9u16.to_le_bytes()); // the SCI
        b[56..60].copy_from_slice(&0x600u32.to_le_bytes()); // PM1a events
        b[88] = 4;
        b[80..84].copy_from_slice(&0x620u32.to_le_bytes()); // GPE0 (q35's)
        b[92] = 16;
        Table { address: 0x1000, bytes: b }
    }

    /// A generic address: I/O space (1) or memory (0), at `address`.
    fn put_gas(t: &mut Table, at: usize, space: u8, address: u64) {
        t.bytes[at] = space;
        t.bytes[at + 1] = 16;
        t.bytes[at + 4..at + 12].copy_from_slice(&address.to_le_bytes());
    }

    #[test]
    fn a_version_1_fadt_gives_its_ports() {
        let f = Fadt::parse(&fadt(116)).unwrap();
        assert_eq!(f, Fadt {
            dsdt: 0x7FE0_0040,
            smi_command: 0xB2,
            acpi_enable: 0xF1,
            pm1a_control: 0x604,
            pm1b_control: 0,
            pm1_control_length: 2,
            reset: None,
            sci: 9,
            pm1a_event: 0x600,
            pm1b_event: 0,
            pm1_event_length: 4,
            gpe0_block: 0x620,
            gpe0_length: 16,
            gpe1_block: 0,
            gpe1_length: 0,
            gpe1_base: 0,
            facs: 0,
        });
    }

    #[test]
    fn the_facs_is_found_and_its_waking_vector_set() {
        let mut t = fadt(244);
        t.bytes[36..40].copy_from_slice(&0x7FE0_0000u32.to_le_bytes());
        assert_eq!(Fadt::parse(&t).unwrap().facs, 0x7FE0_0000);
        t.bytes[132..140].copy_from_slice(&0x1_7FE0_0000u64.to_le_bytes());
        assert_eq!(Fadt::parse(&t).unwrap().facs, 0x1_7FE0_0000, "X_FIRMWARE_CTRL wins");
        let mut facs = vec![0u8; 64];
        facs[0..4].copy_from_slice(b"FACS");
        facs[4..8].copy_from_slice(&64u32.to_le_bytes());
        facs[32] = 2; // version
        facs[24..32].copy_from_slice(&0xDEAD_BEEFu64.to_le_bytes());
        assert!(set_waking_vector(&mut facs, 0x9F000));
        assert_eq!(u32_at(&facs, 12), 0x9F000);
        assert_eq!(&facs[24..32], &[0; 8], "the 64-bit vector cleared: firmware would prefer it");
        assert!(!set_waking_vector(&mut [0u8; 64], 1), "not a FACS");
    }

    /// s3-msrs-1: the MSRs a wake did not put back are found, by name.
    #[test]
    fn the_msrs_a_wake_did_not_put_back_are_named() {
        let before = [0xD01, 0x0023_0010_0000_0000, 0xFFFF_8000_0010_0000, 0x4_7700, 0xFFFF_8000_0200_0000, 0x0007_0406_0007_0406, 0xFEE0_0D00, 1];
        assert_eq!(s3_msrs_changed(&before, &before), 0, "all put back");
        assert_eq!(s3_msr_names(0).count(), 0);
        // The CPU's reset values where nothing put them back: SPEC_CTRL
        // 0 (IBRS off), and PAT at its power-on default.
        let mut after = before;
        after[S3_SPEC_CTRL] = 0;
        after[5] = 0x0007_0406_0007_0406 ^ 0x0100;
        let mask = s3_msrs_changed(&before, &after);
        assert_eq!(mask, 1 << S3_SPEC_CTRL | 1 << 5);
        assert_eq!(s3_msr_names(mask).collect::<alloc::vec::Vec<_>>(), ["PAT", "SPEC_CTRL"]);
        assert_eq!(S3_MSRS[S3_SPEC_CTRL], (0x48, "SPEC_CTRL"));
        // Every one alone.
        for i in 0..S3_MSRS.len() {
            let mut one = before;
            one[i] ^= 1 << 3;
            assert_eq!(s3_msrs_changed(&before, &one), 1 << i, "{}", S3_MSRS[i].1);
        }
    }

    #[test]
    fn the_sleep_control_value() {
        // QEMU's \_S3 is 1; PM1 control with SCI_EN (bit 0) kept.
        assert_eq!(sleep_control(0x0001, 1), 0x0001 | 1 << 10 | 1 << 13);
        assert_eq!(sleep_control(0x1C01, 5), 0x0001 | 5 << 10 | 1 << 13, "the old SLP_TYP replaced");
    }

    #[test]
    fn the_wide_gpe_block_wins() {
        let mut t = fadt(244);
        put_gas(&mut t, 220, GAS_IO, 0x1880); // X_GPE0_BLK, a PCH's
        t.bytes[92] = 32;
        let f = Fadt::parse(&t).unwrap();
        assert_eq!((f.gpe0_block, f.gpe0_length, f.gpe1_block), (0x1880, 32, 0));
        put_gas(&mut t, 220, 0, 0xFED0_0000); // in memory: not taken
        assert_eq!(Fadt::parse(&t).unwrap().gpe0_block, 0);
    }

    #[test]
    fn the_wide_fields_win_and_the_reset_register_is_taken() {
        let mut t = fadt(244); // ACPI 5's length
        t.bytes[112..116].copy_from_slice(&FADT_RESET_REGISTER.to_le_bytes());
        put_gas(&mut t, 116, GAS_IO, 0xCF9);
        t.bytes[128] = 0x0F;
        t.bytes[140..148].copy_from_slice(&0x1_0000_2000u64.to_le_bytes()); // X_DSDT
        put_gas(&mut t, 172, GAS_IO, 0x1804); // X_PM1a_CNT
        put_gas(&mut t, 184, GAS_IO, 0x1904); // X_PM1b_CNT
        put_gas(&mut t, 148, GAS_IO, 0x1800); // X_PM1a_EVT
        put_gas(&mut t, 160, 0, 0xFED0_0000); // X_PM1b_EVT, in memory: none
        let f = Fadt::parse(&t).unwrap();
        assert_eq!((f.pm1a_event, f.pm1b_event, f.sci), (0x1800, 0, 9));
        assert_eq!((f.dsdt, f.pm1a_control, f.pm1b_control), (0x1_0000_2000, 0x1804, 0x1904));
        assert_eq!(f.reset, Some((0xCF9, 0x0F)));
        // The reset register without the flag that says it works: not taken.
        t.bytes[112..116].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Fadt::parse(&t).unwrap().reset, None);
        // In memory: not taken either (0xCF9 will do).
        t.bytes[112..116].copy_from_slice(&FADT_RESET_REGISTER.to_le_bytes());
        put_gas(&mut t, 116, 0, 0xFED0_0000);
        assert_eq!(Fadt::parse(&t).unwrap().reset, None);
        // Zero wide fields: the 32-bit ones count.
        let mut t = fadt(244);
        put_gas(&mut t, 172, GAS_IO, 0);
        assert_eq!(Fadt::parse(&t).unwrap().pm1a_control, 0x604);
        assert_eq!(Fadt::parse(&t).unwrap().dsdt, 0x7FE0_0040);
    }

    #[test]
    fn what_cannot_be_switched_off_this_way_is_refused() {
        let mut t = fadt(244);
        t.bytes[112..116].copy_from_slice(&FADT_HARDWARE_REDUCED.to_le_bytes());
        assert_eq!(Fadt::parse(&t), Err(AcpiError::Unsupported("hardware-reduced ACPI: no PM1 registers")));
        // In memory - at an address small enough to pass for a port, so
        // that only the address space can be what refuses it.
        let mut t = fadt(244);
        put_gas(&mut t, 172, 0, 0x1804);
        assert_eq!(Fadt::parse(&t), Err(AcpiError::Unsupported("the PM1a control register is not an I/O port")));
        let mut t = fadt(116);
        t.bytes[64..68].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Fadt::parse(&t), Err(AcpiError::Unsupported("the FADT names no PM1a control register")));
        let mut t = fadt(116);
        t.bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Fadt::parse(&t), Err(AcpiError::Unsupported("the FADT names no DSDT")));
        assert_eq!(Fadt::parse(&fadt(100)), Err(AcpiError::BadLength(0x1000)));
        let mut t = fadt(116);
        t.bytes[0..4].copy_from_slice(b"APIC");
        assert_eq!(Fadt::parse(&t), Err(AcpiError::BadSignature(0x1000)));
        // A width of 0 in a version 1 table: 2, the size every PC has.
        let mut t = fadt(116);
        t.bytes[89] = 0;
        assert_eq!(Fadt::parse(&t).unwrap().pm1_control_length, 2);
    }
}
