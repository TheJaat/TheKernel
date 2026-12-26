//! What the kernel refuses to hand out as a platform device
//! (abi::device::PLATFORM, platform-dev-1; MaK-WSL's rules, mail 589).
//!
//! A platform device is memory and a line the firmware names - the AML's
//! `_CRS` on a PC (power's word), a device-tree node's `reg` and
//! `interrupts` elsewhere (the kernel's own reading). Nothing on a bus
//! can be asked whether it is really a device's, so the kernel checks it
//! against everything it knows is *not* free to give: memory, its own
//! pages, other devices' registers, the interrupt controllers, its own
//! devices and lines. This is that check, apart from where the facts
//! come from (the kernel's `platform_devices`), so that every refusal is
//! tested here on the host and again by the kernel's self-test.

use core::ops::Range;

/// The line a platform device asks for, in its controller's numbering:
/// a GSI on the PC, an INTID on a GIC, a source on a PLIC or APLIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub number: u32,
    pub level: bool,
    pub active_low: bool,
}

/// One ask: whole pages, and maybe a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    pub start: u64,
    pub size: u64,
    pub line: Option<Line>,
}

/// Why an ask was refused. Each is said in the kernel's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No size, a range that wraps, or more than PLATFORM_SIZE_MAX.
    Malformed,
    /// Not page-aligned: the asker rounds out to whole pages first.
    Unaligned,
    /// Past the physical addresses this machine has: a bit above them
    /// (MAXPHYADDR, less an encryption C-bit or TME's key-id bits) is no
    /// address at all, or another name of a low one - the kernel's
    /// memory under an alias (the review of platform-dev-1).
    BeyondAddress,
    /// No more grants: PLATFORM_GRANTS_MAX of them, or
    /// PLATFORM_BYTES_MAX in all, are made already.
    TooMany,
    /// Memory the firmware's map calls usable.
    UsableMemory,
    /// Anything else the firmware's map covers but does not call
    /// reserved (x86, where only reserved memory and the map's holes
    /// may be given): ACPI's tables and NVS, the loader's, bad,
    /// persistent or not-yet-accepted memory.
    FirmwareMemory,
    /// The firmware's runtime code and data, and what it reaches (UEFI's
    /// runtime regions: the loader calls them reserved).
    FirmwareRuntime,
    /// The pages of an ACPI table - the RSDP, the root table, every
    /// table it lists, the DSDT and the FACS - wherever the map puts
    /// them (the third review of platform-dev-1).
    AcpiTable,
    /// The kernel's own pages.
    KernelPages,
    /// A PCI function's BAR, or a PCI host's window of them.
    PciBar,
    /// Another platform device's pages.
    Granted,
    /// The TPM's page (tpmd's).
    Tpm,
    /// An Intel display's OpRegion (its driver's).
    OpRegion,
    /// An interrupt controller's frame: LAPIC, I/O APIC, GIC, ITS, v2m,
    /// PLIC, APLIC, IMSIC.
    InterruptController,
    /// A device the kernel drives itself: its serial port, its clock,
    /// fw_cfg, an IOMMU.
    KernelDevice,
    /// A tree's node whose registers, rounded out to whole pages, take
    /// in another node's: two devices' registers in one page (the
    /// review of platform-dev-1).
    SharedPage,
    /// A chipset's own registers, named as a backstop to the place
    /// (`PC_CHIPSET`, and Intel's MCHBAR, DMIBAR, EPBAR and RCBA where
    /// the chipset says them): flash and its SPI controllers, AMD's
    /// AcpiMmio, Intel's memory controller and TXT, the LAPIC's
    /// megabyte (the fifth review of platform-dev-1).
    ChipsetWindow,
    /// Outside the windows a platform device a driver here drives is
    /// known to be in (a PC's `PC_PLACES`: AMD's FCH I2C controllers) -
    /// not memory, a BAR, the PCI hole, nor any other chipset register
    /// (the third and fifth reviews of platform-dev-1).
    Placement,
    /// A line no interrupt controller here has.
    NoSuchLine,
    /// A line the kernel keeps: the timer's, the IPIs', the GIC's
    /// maintenance and every private one, the PC's ISA 0, 1, 2, 4, 12.
    KernelLine,
    /// A line another holder has: routed already, a PCI function's
    /// route, another grant's, a virtio place's.
    LineHeld,
}

impl Refusal {
    /// What the log says.
    pub fn why(self) -> &'static str {
        match self {
            Refusal::Malformed => "a range of no size, that wraps, or larger than PLATFORM_SIZE_MAX",
            Refusal::Unaligned => "a range not page-aligned",
            Refusal::BeyondAddress => "an address past this machine's physical ones",
            Refusal::TooMany => "more platform devices than the kernel gives",
            Refusal::UsableMemory => "memory the firmware's map calls usable",
            Refusal::FirmwareMemory => "memory the firmware's map covers and does not call reserved",
            Refusal::FirmwareRuntime => "the firmware's runtime code, data or devices",
            Refusal::AcpiTable => "an ACPI table's pages",
            Refusal::KernelPages => "the kernel's own pages",
            Refusal::PciBar => "a PCI BAR or a PCI host's window",
            Refusal::Granted => "another platform device's pages",
            Refusal::Tpm => "the TPM's page",
            Refusal::OpRegion => "an Intel display's OpRegion",
            Refusal::InterruptController => "an interrupt controller's frame",
            Refusal::KernelDevice => "a device the kernel drives itself",
            Refusal::SharedPage => "a page another device's registers are in too",
            Refusal::ChipsetWindow => "a chipset's own registers (flash, SPI, the memory controller, TXT, AMD's AcpiMmio)",
            Refusal::Placement => "outside the windows this machine's platform devices are known to be in",
            Refusal::NoSuchLine => "an interrupt no controller here has",
            Refusal::KernelLine => "one of the kernel's interrupts (timer, IPI, private, ISA)",
            Refusal::LineHeld => "an interrupt another holder has",
        }
    }

    /// Every refusal, for the self-test's count.
    pub const ALL: [Refusal; 21] = [
        Refusal::Malformed,
        Refusal::Unaligned,
        Refusal::BeyondAddress,
        Refusal::TooMany,
        Refusal::UsableMemory,
        Refusal::FirmwareMemory,
        Refusal::FirmwareRuntime,
        Refusal::AcpiTable,
        Refusal::KernelPages,
        Refusal::PciBar,
        Refusal::Granted,
        Refusal::Tpm,
        Refusal::OpRegion,
        Refusal::InterruptController,
        Refusal::KernelDevice,
        Refusal::SharedPage,
        Refusal::ChipsetWindow,
        Refusal::Placement,
        Refusal::NoSuchLine,
        Refusal::KernelLine,
        Refusal::LineHeld,
    ];
}

/// One range of the firmware's memory map, and whether it says
/// "reserved" (E820's 2, UEFI's reserved and MMIO kinds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapEntry {
    pub range: Range<u64>,
    pub reserved: bool,
}

/// How many platform devices the kernel gives in all, and how many
/// bytes of registers: an AMD laptop has two or three controllers, a
/// board a few dozen nodes.
pub const GRANTS_MAX: usize = 64;
pub const GRANTED_BYTES_MAX: u64 = 64 << 20;

/// What the kernel knows is not free to give, as physical ranges and
/// questions about lines.
pub struct Facts<'a> {
    pub page: u64,
    pub size_max: u64,
    /// The first physical address past this machine's (x86_address_limit).
    pub address_limit: u64,
    /// The whole firmware map, on a machine where only its reserved
    /// ranges and its holes may be given (x86); None where a tree names
    /// the devices.
    pub map: Option<&'a [MapEntry]>,
    /// Where a platform device's registers may be at all (a PC's
    /// `PC_PLACES`); None where a tree names the devices.
    pub place: Option<&'a [Range<u64>]>,
    /// A chipset's own registers (a PC's `PC_CHIPSET`, and what its
    /// chipset says); none on a tree's machine.
    pub chipset: &'a [Range<u64>],
    /// UEFI's runtime regions.
    pub firmware: &'a [Range<u64>],
    /// The ACPI tables' pages.
    pub acpi_tables: &'a [Range<u64>],
    pub usable: &'a [Range<u64>],
    pub kernel: &'a [Range<u64>],
    pub bars: &'a [Range<u64>],
    pub granted: &'a [Range<u64>],
    pub tpm: &'a [Range<u64>],
    pub opregion: &'a [Range<u64>],
    pub controllers: &'a [Range<u64>],
    pub kernel_devices: &'a [Range<u64>],
    /// For a tree's node: the other nodes' registers, as the tree says
    /// (not rounded).
    pub neighbours: &'a [Range<u64>],
    /// Lines other platform devices have.
    pub granted_lines: &'a [u32],
    /// Whether a controller here has the line.
    pub line_exists: &'a dyn Fn(u32) -> bool,
    /// Whether the kernel keeps it for itself.
    pub line_kernels: &'a dyn Fn(u32) -> bool,
    /// Whether another holder has it already.
    pub line_held: &'a dyn Fn(u32) -> bool,
}

fn overlaps(range: &Range<u64>, others: &[Range<u64>]) -> bool {
    others.iter().any(|other| other.start < range.end && range.start < other.end)
}

/// Whether `ask` may be granted, given `facts`: the pages it covers if
/// so, else the first rule it breaks, in the order the doc lists them.
pub fn check(ask: &Ask, facts: &Facts<'_>) -> Result<Range<u64>, Refusal> {
    let end = ask.start.checked_add(ask.size).ok_or(Refusal::Malformed)?;
    if ask.size == 0 || ask.size > facts.size_max {
        return Err(Refusal::Malformed);
    }
    if ask.start % facts.page != 0 || ask.size % facts.page != 0 {
        return Err(Refusal::Unaligned);
    }
    if end > facts.address_limit {
        return Err(Refusal::BeyondAddress);
    }
    let range = ask.start..end;
    let rules: [(&[Range<u64>], Refusal); 12] = [
        (facts.kernel, Refusal::KernelPages),
        (facts.usable, Refusal::UsableMemory),
        (facts.firmware, Refusal::FirmwareRuntime),
        (facts.acpi_tables, Refusal::AcpiTable),
        (facts.bars, Refusal::PciBar),
        (facts.granted, Refusal::Granted),
        (facts.tpm, Refusal::Tpm),
        (facts.opregion, Refusal::OpRegion),
        (facts.controllers, Refusal::InterruptController),
        (facts.kernel_devices, Refusal::KernelDevice),
        (facts.neighbours, Refusal::SharedPage),
        (facts.chipset, Refusal::ChipsetWindow),
    ];
    for (ranges, refusal) in rules {
        if overlaps(&range, ranges) {
            return Err(refusal);
        }
        // After the kernel's own pages and usable memory, said as such:
        // what else the map covers, unless it calls it reserved.
        if refusal == Refusal::UsableMemory {
            if let Some(map) = facts.map {
                if map.iter().any(|e| !e.reserved && e.range.start < range.end && range.start < e.range.end) {
                    return Err(Refusal::FirmwareMemory);
                }
            }
        }
    }
    // Last of the range rules, so that what is refused for a reason of
    // its own (memory, a BAR) is said as such: anywhere else outside the
    // place.
    if let Some(place) = facts.place {
        if !place.iter().any(|p| p.start <= range.start && range.end <= p.end) {
            return Err(Refusal::Placement);
        }
    }
    let granted_bytes = facts.granted.iter().map(|r| r.end.saturating_sub(r.start)).fold(0u64, u64::saturating_add);
    if facts.granted.len() >= GRANTS_MAX || granted_bytes.saturating_add(ask.size) > GRANTED_BYTES_MAX {
        return Err(Refusal::TooMany);
    }
    if let Some(line) = ask.line {
        if !(facts.line_exists)(line.number) {
            return Err(Refusal::NoSuchLine);
        }
        if (facts.line_kernels)(line.number) {
            return Err(Refusal::KernelLine);
        }
        if facts.granted_lines.contains(&line.number) || (facts.line_held)(line.number) {
            return Err(Refusal::LineHeld);
        }
    }
    Ok(range)
}

/// What an ask finds among the grants made, by the key each was asked
/// as (a node's number, or the very same range and line): the grant made
/// for it - asked again, the same device - or, once the platform handle
/// is sealed, nothing more; else a new one may be checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Given(usize),
    Sealed,
    New,
}

pub fn find_grant<K: PartialEq>(keys: impl IntoIterator<Item = K>, key: &K, sealed: bool) -> Found {
    match keys.into_iter().position(|k| k == *key) {
        Some(at) => Found::Given(at),
        None if sealed => Found::Sealed,
        None => Found::New,
    }
}

/// Whether a GIC line is the kernel's: every SGI (0-15, the IPIs) and
/// PPI (16-31: the timers, the maintenance interrupt 25, the PMU) is
/// private to each CPU, never a device's to give.
pub const fn gic_kernels(intid: u32) -> bool {
    intid < 32
}

/// Whether a PC's GSI is the kernel's: ISA IRQ 0's (the timer), 1's
/// (the keyboard), 4's (COM1, the kernel's console), 8's (the RTC) and
/// 12's (the mouse), wherever the MADT routes them (`isa_gsi(irq)`); GSI
/// 2 (the 8254's usual override target, the old cascade); and the SCI,
/// the FADT's, which power's AML runs on - whether or not wired yet.
pub fn pc_kernels(gsi: u32, isa_gsi: impl Fn(u8) -> u32, sci: Option<u32>) -> bool {
    gsi == 2 || sci == Some(gsi) || [0u8, 1, 4, 8, 12].iter().any(|&irq| isa_gsi(irq) == gsi)
}

/// The first physical address past a PC's: 2^MAXPHYADDR (CPUID
/// 0x8000_0008's EAX[7:0]; 36 if the CPU does not say), less AMD's
/// memory encryption - `encryption` is (the C-bit's position, the bits
/// the address space shrinks by: CPUID 0x8000_001F's EBX[5:0] and
/// EBX[11:6]) where the CPU has SME or SEV - and less TME-MK's key-id
/// bits, the top of the address (IA32_TME_ACTIVATE[35:32]). Paging's
/// entries hold 52 bits at most.
pub fn x86_address_limit(maxphyaddr: u8, encryption: Option<(u8, u8)>, keyid_bits: u8) -> u64 {
    let mut bits = if maxphyaddr == 0 { 36 } else { u32::from(maxphyaddr).min(52) };
    if let Some((c_bit, reduction)) = encryption {
        bits = bits.saturating_sub(u32::from(reduction));
        if c_bit != 0 {
            bits = bits.min(u32::from(c_bit));
        }
    }
    bits = bits.saturating_sub(u32::from(keyid_bits)).max(32);
    1u64 << bits
}

/// AMD's memory encryption as `x86_address_limit` takes it: the C-bit's
/// place and the address bits it takes (CPUID 0x8000_001F's EBX) - only
/// where it is on, not merely there (the fourth review: an SME-capable
/// CPU with SME off keeps all its address bits). `leaf`: that leaf's
/// (EAX, EBX), if the CPU has it; `syscfg`: SYSCFG (0xC001_0010), read
/// where EAX says SME - its bit 23 is SME on; `sev_status`: SEV_STATUS
/// (0xC001_0131), read where EAX says SEV - its bit 0 is this guest's
/// memory encrypted.
pub fn amd_encryption(leaf: Option<(u32, u32)>, syscfg: Option<u64>, sev_status: Option<u64>) -> Option<(u8, u8)> {
    let (eax, ebx) = leaf?;
    let sme = eax & 1 != 0 && syscfg.is_some_and(|v| v & (1 << 23) != 0);
    let sev = eax & 2 != 0 && sev_status.is_some_and(|v| v & 1 != 0);
    (sme || sev).then_some(((ebx & 0x3F) as u8, ((ebx >> 6) & 0x3F) as u8))
}

/// Where an AMD (or Hygon) PC's platform devices may be (the fifth
/// review of platform-dev-1: an allowlist, not 0xFEC00000 to 4 GiB less
/// what is refused; the sixth: on an AMD host only, see `amd_host` -
/// an Intel PC has none): the windows of the controllers a driver here
/// drives - AMD's FCH I2C controllers, a page each from 0xFEDC2000. The
/// last page, 0xFEDC6000, is I2C or UART0, depending on the family.
/// Not AMD's GPIO: its banks (0xFED81500) are not page-aligned and
/// share AcpiMmio's page (PM, SMI, the watchdog), which no grant may
/// give. Not Intel's GPIO communities (P2SB's SBREG, unknown here), nor
/// AMD's UARTs (no driver here), nor Intel's LPSS controllers, which are
/// PCI functions handed out as such.
pub const PC_PLACES: [Range<u64>; 1] = [0xFEDC_2000..0xFEDC_7000];

/// Whether a PC is AMD's (or Hygon's), whose FCH's windows `PC_PLACES`
/// names (the sixth review of platform-dev-1): its host bridge's (00:00.0)
/// PCI vendor, or its CPU's CPUID vendor string. An Intel PC gives no
/// platform device: what lies at AMD's addresses there is not known.
pub fn amd_host(bridge_vendor: u32, cpu_vendor: &[u8; 12]) -> bool {
    matches!(bridge_vendor & 0xFFFF, 0x1022 | 0x1D94) || cpu_vendor == b"AuthenticAMD" || cpu_vendor == b"HygonGenuine"
}

/// A PC's chipset registers no platform device may have, named as a
/// backstop to `PC_PLACES` (the fifth review of platform-dev-1): AMD's
/// SPI (0xFEC10000) and eSPI (0xFEC20000) controllers - flash
/// programming; Intel's MCHBAR, DMIBAR and EPBAR where firmware usually
/// puts them (0xFED10000-0xFED1BFFF: memory timings, RAPL) and RCBA
/// (0xFED1C000-0xFED1FFFF: the SPI controller, top swap); TXT
/// (0xFED20000-0xFED3FFFF); AMD's AcpiMmio (0xFED80000-0xFED81FFF: PM,
/// SMI, the watchdog, GPIO's bank 0); the LAPIC's megabyte
/// (0xFEE00000-0xFEEFFFFF); the BIOS flash's window (0xFF000000-4 GiB).
pub const PC_CHIPSET: [Range<u64>; 7] = [
    0xFEC1_0000..0xFEC3_0000,
    0xFED1_0000..0xFED1_C000,
    0xFED1_C000..0xFED2_0000,
    0xFED2_0000..0xFED4_0000,
    0xFED8_0000..0xFED8_2000,
    0xFEE0_0000..0xFEF0_0000,
    0xFF00_0000..0x1_0000_0000,
];

/// Intel's host bridge's MCHBAR (00:00.0, 0x48, 64 bits, bit 0 enable;
/// 32 KiB, or 64 KiB from Skylake - 64 taken), DMIBAR (0x68, 4 KiB, 8
/// taken) and EPBAR (0x40, 4 KiB), each where enabled; and the LPC
/// bridge's RCBA (00:1F.0, 0xF0, bit 0 enable, 16 KiB) - its chipset's
/// own registers, wherever firmware put them (the fifth review). `read`
/// gives a 32-bit configuration word of the function at `(device,
/// offset)`; only an Intel function's (vendor 0x8086) are read.
pub fn intel_chipset(mut read: impl FnMut(u8, u8) -> u32) -> alloc::vec::Vec<Range<u64>> {
    const INTEL: u32 = 0x8086;
    let mut ranges = alloc::vec::Vec::new();
    let mut bar64 = |read: &mut dyn FnMut(u8, u8) -> u32, offset: u8, mask: u64, size: u64| {
        let value = u64::from(read(0, offset)) | u64::from(read(0, offset + 4)) << 32;
        if value & 1 != 0 && value & mask != 0 {
            let base = value & mask;
            ranges.push(base..base.saturating_add(size));
        }
    };
    if read(0, 0) & 0xFFFF == INTEL {
        bar64(&mut read, 0x48, 0x7F_FFFF_8000, 0x1_0000);
        bar64(&mut read, 0x68, 0x7F_FFFF_F000, 0x2000);
        bar64(&mut read, 0x40, 0x7F_FFFF_F000, 0x1000);
    }
    if read(0x1F, 0) & 0xFFFF == INTEL {
        let rcba = read(0x1F, 0xF0);
        if rcba & 1 != 0 && rcba & 0xFFFF_C000 != 0 {
            let base = u64::from(rcba & 0xFFFF_C000);
            ranges.push(base..base + 0x4000);
        }
    }
    ranges
}

/// The command and response buffers of a CRB TPM, from its control area's
/// first 0x30 bytes (TCG's PC Client Platform TPM Profile: command size
/// at 0x18, its address at 0x1C and 0x20, response size at 0x24, its
/// address at 0x28): the TPM's, never a platform device's (the third
/// review of platform-dev-1). A buffer of no size, or at 0, is none.
pub const CRB_CONTROL_SIZE: usize = 0x30;
pub fn crb_buffers(control: &[u8; CRB_CONTROL_SIZE]) -> alloc::vec::Vec<Range<u64>> {
    let u32_at = |at: usize| u32::from_le_bytes([control[at], control[at + 1], control[at + 2], control[at + 3]]);
    let command = (u64::from(u32_at(0x1C)) | u64::from(u32_at(0x20)) << 32, u64::from(u32_at(0x18)));
    let response = (u64::from(u32_at(0x28)) | u64::from(u32_at(0x2C)) << 32, u64::from(u32_at(0x24)));
    [command, response].into_iter().filter(|&(at, size)| at != 0 && size != 0).map(|(at, size)| at..at.saturating_add(size)).collect()
}

/// TPM2's start method (at 48) is the CRB interface's - every method but
/// the FIFO one (6) has a control area - and its control area (at 40).
pub fn tpm2_crb_control(table: &[u8]) -> Option<u64> {
    const START_FIFO: u32 = 6;
    let method = u32::from_le_bytes(table.get(48..52)?.try_into().ok()?);
    let control = u64::from_le_bytes(table.get(40..48)?.try_into().ok()?);
    (method != START_FIFO && control != 0).then_some(control)
}

/// An MCFG's windows (`mcfg_ranges`), or None for a table that is not
/// whole entries after its 44 bytes: a table that cannot be read whole
/// refuses every ask (the third review: fail closed).
pub fn mcfg_ranges_checked(table: &[u8]) -> Option<alloc::vec::Vec<Range<u64>>> {
    // An entry whose last bus is below its first is not read either (the
    // fifth review): `mcfg_ranges` would leave it out.
    let whole = table.len() >= 44 && (table.len() - 44) % 16 == 0;
    let ordered = table.get(44..).is_some_and(|entries| entries.chunks_exact(16).all(|e| e[11] >= e[10]));
    (whole && ordered).then(|| mcfg_ranges(table))
}

/// The PCIe configuration windows an MCFG names: one per entry, from its
/// first bus to its last (a MiB a bus).
pub fn mcfg_ranges(table: &[u8]) -> alloc::vec::Vec<Range<u64>> {
    let mut ranges = alloc::vec::Vec::new();
    let mut at = 44;
    while at + 16 <= table.len() {
        let base = u64::from_le_bytes(table[at..at + 8].try_into().unwrap_or([0; 8]));
        let (first, last) = (u64::from(table[at + 10]), u64::from(table[at + 11]));
        if base != 0 && last >= first {
            ranges.push(base.saturating_add(first << 20)..base.saturating_add((last + 1) << 20));
        }
        at += 16;
    }
    ranges
}

/// The HPET's registers (its table's base address, a KiB), if in
/// memory: Some(None) for one in I/O space or at 0; None for a table too
/// short to say (platform-dev-1's fourth review: refuses every ask).
pub fn hpet_range(table: &[u8]) -> Option<Option<Range<u64>>> {
    if table.len() < 52 {
        return None;
    }
    let base = u64::from_le_bytes(table[44..52].try_into().ok()?);
    Some((table[40] == 0 && base != 0).then(|| base..base.saturating_add(0x400)))
}

/// The TPM's registers whatever TPM2 says - every locality of the PC's
/// TPM place (0xFED40000, five 4 KiB localities) - and, from a TPM2
/// table, a CRB TPM's control area, wherever it is.
pub const TPM_PLACE: Range<u64> = 0xFED4_0000..0xFED4_5000;
pub fn tpm2_control(table: &[u8]) -> Option<Range<u64>> {
    if table.len() < 48 {
        return None;
    }
    let control = u64::from_le_bytes(table[40..48].try_into().ok()?);
    (control != 0).then(|| control..control.saturating_add(0x1000))
}

/// A PC's TPM ranges, whatever the kernel's TPM driver noted (locality
/// 0's page alone, for tpmd) and whether or not there is a TPM2 table:
/// the whole TPM place, and a CRB TPM's control area if `tpm2` names
/// one (the review of platform-dev-1: localities 1-4 were given).
pub fn pc_tpm(tpm2: Option<&[u8]>) -> alloc::vec::Vec<Range<u64>> {
    let mut ranges = alloc::vec![TPM_PLACE];
    ranges.extend(tpm2.and_then(tpm2_control));
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 0x1000;

    struct World {
        usable: [Range<u64>; 2],
        kernel: [Range<u64>; 1],
        bars: [Range<u64>; 1],
        granted: [Range<u64>; 1],
        tpm: [Range<u64>; 1],
        opregion: [Range<u64>; 1],
        controllers: [Range<u64>; 2],
        kernel_devices: [Range<u64>; 1],
        granted_lines: [u32; 1],
    }

    fn world() -> World {
        World {
            usable: [0..0x9F000, 0x10_0000..0x4000_0000],
            kernel: [0x20_0000..0x40_0000],
            bars: [0xFEB0_0000..0xFEB0_4000],
            granted: [0xFEDC_2000..0xFEDC_3000],
            // What tpm.rs notes: locality 0's page (review: a 0x5000
            // world hid that localities 1-4 were not refused).
            tpm: [0xFED4_0000..0xFED4_1000],
            opregion: [0x7F00_0000..0x7F00_2000],
            controllers: [0xFEC0_0000..0xFEC0_1000, 0xFEE0_0000..0xFEE0_1000],
            kernel_devices: [0xFE00_0000..0xFE00_1000],
            granted_lines: [10],
        }
    }

    fn with<R>(w: &World, f: impl FnOnce(&Facts<'_>) -> R) -> R {
        let exists = |n: u32| n < 24;
        let kernels = |n: u32| pc_kernels(n, |irq| if irq == 0 { 2 } else { u32::from(irq) }, Some(9));
        let held = |n: u32| n == 11;
        f(&Facts {
            page: PAGE,
            size_max: 16 << 20,
            address_limit: 1 << 46,
            place: None,
            chipset: &[],
            map: None,
            firmware: &[],
            acpi_tables: &[],
            usable: &w.usable,
            kernel: &w.kernel,
            bars: &w.bars,
            granted: &w.granted,
            tpm: &w.tpm,
            opregion: &w.opregion,
            controllers: &w.controllers,
            kernel_devices: &w.kernel_devices,
            neighbours: &[],
            granted_lines: &w.granted_lines,
            line_exists: &exists,
            line_kernels: &kernels,
            line_held: &held,
        })
    }

    fn ask(start: u64, size: u64, line: Option<u32>) -> Ask {
        Ask { start, size, line: line.map(|number| Line { number, level: true, active_low: true }) }
    }

    /// The third review: a range must lie wholly in one place - not
    /// reach out of it at either end, nor span two places' gap.
    #[test]
    fn a_range_must_lie_wholly_in_one_place() {
        let place = [0x9000_0000..0x9000_4000, 0x9000_5000..0x9000_6000];
        with(&world(), |f| {
            let f = Facts { place: Some(&place), ..*f };
            for (start, size) in [(0x8FFF_F000, 2 * PAGE), (0x9000_3000, 2 * PAGE), (0x9000_3000, 3 * PAGE), (0x9000_5000, 2 * PAGE), (0x9000_4000, PAGE)] {
                assert_eq!(check(&ask(start, size, None), &f), Err(Refusal::Placement), "{start:#x} + {size:#x}");
            }
            for (start, size) in [(0x9000_0000, 4 * PAGE), (0x9000_3000, PAGE), (0x9000_5000, PAGE)] {
                assert!(check(&ask(start, size, None), &f).is_ok(), "{start:#x} + {size:#x}");
            }
        });
    }

    /// The third review: after the seal no new key is granted, and one
    /// granted before is found again (power started again after it).
    #[test]
    fn once_sealed_only_what_was_granted_is_found_again() {
        let keys = [3u32, 7, 9];
        assert_eq!(find_grant(keys, &7, false), Found::Given(1));
        assert_eq!(find_grant(keys, &7, true), Found::Given(1), "granted before the seal: the same device");
        assert_eq!(find_grant(keys, &8, false), Found::New);
        assert_eq!(find_grant(keys, &8, true), Found::Sealed);
        assert_eq!(find_grant([0u32; 0], &1, true), Found::Sealed);
    }

    #[test]
    fn a_free_page_and_a_free_line_are_granted() {
        let w = world();
        with(&w, |f| assert_eq!(check(&ask(0xFED8_1000, PAGE, Some(7)), f), Ok(0xFED8_1000..0xFED8_2000)));
        with(&w, |f| assert_eq!(check(&ask(0xFED8_1000, 2 * PAGE, None), f), Ok(0xFED8_1000..0xFED8_3000), "no line: polled"));
        // Right beside each refused range: no overlap is no refusal.
        with(&w, |f| assert!(check(&ask(0xFEB0_4000, PAGE, None), f).is_ok(), "the page after a BAR"));
        with(&w, |f| assert!(check(&ask(0xFEDC_1000, PAGE, None), f).is_ok(), "the page before a grant"));
    }

    #[test]
    fn every_range_rule_refuses() {
        let w = world();
        let cases = [
            (ask(0xFED8_1000, 0, None), Refusal::Malformed),
            (ask(u64::MAX - 0xFFF, 2 * PAGE, None), Refusal::Malformed),
            (ask(0xFE00_0000, 32 << 20, None), Refusal::Malformed),
            (ask(0xFED8_1500, 0x400, None), Refusal::Unaligned),
            (ask(0xFED8_1000, 0x400, None), Refusal::Unaligned),
            (ask(0x3FFF_F000, PAGE, None), Refusal::UsableMemory),
            (ask(0x9E000, 2 * PAGE, None), Refusal::UsableMemory),
            (ask(0x20_0000, PAGE, None), Refusal::KernelPages),
            (ask(0xFEB0_3000, 2 * PAGE, None), Refusal::PciBar),
            (ask(0xFEDC_2000, PAGE, None), Refusal::Granted),
            (ask(0xFED4_0000, PAGE, None), Refusal::Tpm),
            (ask(0x7F00_1000, PAGE, None), Refusal::OpRegion),
            (ask(0xFEE0_0000, PAGE, None), Refusal::InterruptController),
            (ask(0xFEC0_0000, PAGE, None), Refusal::InterruptController),
            (ask(0xFE00_0000, PAGE, None), Refusal::KernelDevice),
        ];
        for (asked, refusal) in cases {
            with(&w, |f| assert_eq!(check(&asked, f), Err(refusal), "{asked:x?}"));
        }
    }

    #[test]
    fn a_nodes_pages_may_not_take_in_another_nodes_registers() {
        // Two nodes in one page: 0x9030000 (0x100 bytes) and 0x9030800.
        let w = world();
        let exists = |n: u32| n < 24;
        let no = |_: u32| false;
        let neighbours = [0x903_0800..0x903_0900];
        let f = Facts {
            page: PAGE,
            size_max: 16 << 20,
            address_limit: 1 << 46,
            place: None,
            chipset: &[],
            map: None,
            firmware: &[],
            acpi_tables: &[],
            usable: &w.usable[..1],
            kernel: &[],
            bars: &[],
            granted: &[],
            tpm: &[],
            opregion: &[],
            controllers: &[],
            kernel_devices: &[],
            neighbours: &neighbours,
            granted_lines: &[],
            line_exists: &exists,
            line_kernels: &no,
            line_held: &no,
        };
        assert_eq!(check(&ask(0x903_0000, PAGE, None), &f), Err(Refusal::SharedPage));
        assert!(check(&ask(0x903_1000, PAGE, None), &f).is_ok(), "the next page");
    }

    #[test]
    fn the_kernels_pages_are_refused_even_outside_usable_memory() {
        // The image in memory the map does not call usable (a loader's
        // own region): still the kernel's.
        let mut w = world();
        w.usable = [0..0x9F000, 0x50_0000..0x4000_0000];
        with(&w, |f| assert_eq!(check(&ask(0x30_0000, PAGE, None), f), Err(Refusal::KernelPages)));
    }

    #[test]
    fn every_line_rule_refuses() {
        let w = world();
        let page = 0xFED8_1000;
        for (line, refusal) in [
            (24, Refusal::NoSuchLine),
            (2, Refusal::KernelLine),
            (1, Refusal::KernelLine),
            (4, Refusal::KernelLine),
            (8, Refusal::KernelLine),
            (9, Refusal::KernelLine),
            (12, Refusal::KernelLine),
            (10, Refusal::LineHeld),
            (11, Refusal::LineHeld),
        ] {
            with(&w, |f| assert_eq!(check(&ask(page, PAGE, Some(line)), f), Err(refusal), "line {line}"));
        }
    }

    #[test]
    fn the_gic_keeps_its_private_lines() {
        assert!(gic_kernels(0) && gic_kernels(15) && gic_kernels(25) && gic_kernels(27) && gic_kernels(31));
        assert!(!gic_kernels(32) && !gic_kernels(39));
    }

    #[test]
    fn the_pcs_isa_lines_are_found_where_the_madt_routes_them() {
        // QEMU: ISA 0 overridden to GSI 2; a board routing COM1 to 20.
        let route = |irq: u8| match irq {
            0 => 2,
            4 => 20,
            irq => u32::from(irq),
        };
        assert!(pc_kernels(20, route, None) && pc_kernels(2, route, None) && pc_kernels(1, route, None) && pc_kernels(12, route, None));
        assert!(!pc_kernels(4, route, None), "COM1 is at 20 here, so GSI 4 is free");
        assert!(!pc_kernels(7, route, None) && !pc_kernels(9, route, None));
        // No override at all: ISA 0 at GSI 0, and GSI 2 - the old
        // cascade - still nobody's to be given.
        let identity = |irq: u8| u32::from(irq);
        assert!(pc_kernels(0, identity, None) && pc_kernels(2, identity, None));
        // The RTC's IRQ 8 and the SCI, always the kernel's (the review
        // of platform-dev-1: only when wired already, before).
        assert!(pc_kernels(8, identity, None) && pc_kernels(9, identity, Some(9)) && !pc_kernels(9, identity, None));
    }

    #[test]
    fn an_address_past_the_machines_is_refused_whatever_its_low_bits_name() {
        // The review's alias: bit 52 set over the kernel's own page,
        // which an x86 entry took as bits it ignores and mapped anyway.
        let w = world();
        for start in [(1u64 << 52) | 0x20_0000, (1 << 46) | 0xFED8_1000, 1 << 46] {
            with(&w, |f| assert_eq!(check(&ask(start, PAGE, None), f), Err(Refusal::BeyondAddress), "{start:#x}"));
        }
        // Its last page is below the limit, and free.
        with(&w, |f| assert!(check(&ask((1 << 46) - PAGE, PAGE, None), f).is_ok()));
        // A range that starts below and ends past it.
        with(&w, |f| assert_eq!(check(&ask((1 << 46) - PAGE, 2 * PAGE, None), f), Err(Refusal::BeyondAddress)));
    }

    #[test]
    fn a_pcs_address_limit_is_maxphyaddr_less_encryption_and_key_ids() {
        assert_eq!(x86_address_limit(48, None, 0), 1 << 48);
        assert_eq!(x86_address_limit(0, None, 0), 1 << 36, "a CPU that does not say");
        assert_eq!(x86_address_limit(57, None, 0), 1 << 52, "no more than an entry holds");
        // AMD SME: C-bit 47, 5 bits less address.
        assert_eq!(x86_address_limit(48, Some((47, 5)), 0), 1 << 43);
        assert_eq!(x86_address_limit(48, Some((47, 0)), 0), 1 << 47);
        // Intel TME-MK with 6 key-id bits at the top.
        assert_eq!(x86_address_limit(46, None, 6), 1 << 40);
    }

    /// The fourth review: AMD's encryption takes address bits only where
    /// it is on - SME by SYSCFG's bit 23, SEV by SEV_STATUS's bit 0.
    #[test]
    fn amds_encryption_takes_bits_only_where_it_is_on() {
        let leaf = Some((0b11, 47 | 5 << 6));
        assert_eq!(amd_encryption(None, Some(1 << 23), Some(1)), None, "no leaf");
        assert_eq!(amd_encryption(leaf, Some(0), Some(0)), None, "there, but off");
        assert_eq!(amd_encryption(leaf, None, None), None, "not read");
        assert_eq!(amd_encryption(leaf, Some(1 << 23), None), Some((47, 5)), "SME on");
        assert_eq!(amd_encryption(leaf, None, Some(1)), Some((47, 5)), "a SEV guest");
        assert_eq!(amd_encryption(Some((0b10, 47 | 5 << 6)), Some(1 << 23), None), None, "SYSCFG counts only where SME is");
        assert_eq!(amd_encryption(Some((0b01, 47 | 5 << 6)), None, Some(1)), None, "SEV_STATUS counts only where SEV is");
    }

    #[test]
    fn no_more_than_the_grants_and_bytes_the_kernel_gives() {
        let w = world();
        let many: alloc::vec::Vec<Range<u64>> = (0..GRANTS_MAX as u64).map(|i| 0x1_0000_0000 + i * PAGE..0x1_0000_0000 + (i + 1) * PAGE).collect();
        let big = [0x2_0000_0000..0x2_0000_0000 + GRANTED_BYTES_MAX - PAGE];
        let exists = |n: u32| n < 24;
        let no = |_: u32| false;
        for (granted, size, refused) in [(&many[..], PAGE, true), (&many[..GRANTS_MAX - 1], PAGE, false), (&big[..], PAGE, false), (&big[..], 2 * PAGE, true)] {
            let f = Facts {
                page: PAGE,
                size_max: 16 << 20,
                address_limit: 1 << 46,
                place: None,
                chipset: &[],
                map: None,
                firmware: &[],
                acpi_tables: &[],
                usable: &w.usable,
                kernel: &w.kernel,
                bars: &[],
                granted,
                tpm: &[],
                opregion: &[],
                controllers: &[],
                kernel_devices: &[],
                neighbours: &[],
                granted_lines: &[],
                line_exists: &exists,
                line_kernels: &no,
                line_held: &no,
            };
            let got = check(&ask(0xFED8_1000, size, None), &f);
            assert_eq!(got.is_err(), refused, "{} grants, {size:#x}", granted.len());
            if refused {
                assert_eq!(got, Err(Refusal::TooMany));
            }
        }
    }

    /// A PC as OVMF on QEMU's q35 lays it out (its E820, as TheTaaJ's
    /// loader passes it, and the ACPI tables' devices).
    struct Ovmf {
        map: alloc::vec::Vec<MapEntry>,
        usable: alloc::vec::Vec<Range<u64>>,
        firmware: [Range<u64>; 2],
        acpi_tables: [Range<u64>; 2],
        kernel: [Range<u64>; 1],
        bars: [Range<u64>; 1],
        tpm: [Range<u64>; 3],
        controllers: [Range<u64>; 2],
        kernel_devices: [Range<u64>; 6],
    }

    fn ovmf() -> Ovmf {
        let e = |start: u64, end: u64, reserved: bool| MapEntry { range: start..end, reserved };
        let map = alloc::vec![
            e(0, 0xA_0000, false),                         // usable
            e(0x10_0000, 0x80_0000, false),                // usable
            e(0x80_0000, 0x80_8000, false),                // ACPI NVS
            e(0x80_8000, 0x7E00_0000, false),              // usable
            e(0x7E00_0000, 0x7E40_0000, false),            // the loader's
            e(0x7E40_0000, 0x7E80_0000, true),             // EFI runtime, reserved by the loader
            e(0x7E80_0000, 0x7EC0_0000, false),            // ACPI tables (reclaimable)
            e(0x7EC0_0000, 0x7EC0_1000, false),            // bad memory
            e(0x7F00_0000, 0x8000_0000, true),             // reserved: firmware's own
            e(0xB000_0000, 0xC000_0000, true),             // reserved: the MCFG's ECAM
            e(0xFFC0_0000, 0x1_0000_0000, true),           // reserved: the flash
            e(0x1_0000_0000, 0x1_8000_0000, false),        // usable, above 4 GiB
            e(0x1_8000_0000, 0x1_8100_0000, false),        // persistent memory (E820 7)
            e(0x1_8100_0000, 0x1_8200_0000, false),        // unaccepted memory
        ];
        Ovmf {
            usable: map.iter().filter(|e| !e.reserved).filter(|e| [0, 0x10_0000, 0x80_8000, 0x1_0000_0000].contains(&e.range.start)).map(|e| e.range.clone()).collect(),
            map,
            firmware: [0x7E40_0000..0x7E50_0000, 0x7E60_0000..0x7E70_0000],
            // A table in the ACPI memory, and a FACS where some firmware
            // puts it: in reserved memory, in the place.
            acpi_tables: [0x7E80_0000..0x7E80_0100, 0xFEF0_0040..0xFEF0_0080],
            kernel: [0x100_0000..0x140_0000],
            bars: [0xC000_0000..0xC100_0000],
            // And a CRB TPM's command and response buffers.
            tpm: [TPM_PLACE, 0x7F80_0000..0x7F80_1000, 0xFEF8_0000..0xFEF8_1000],
            controllers: [0xFEC0_0000..0xFEC0_1000, 0xFEE0_0000..0xFEE0_1000],
            // ECAM, HPET, VT-d's unit, AMD-Vi's, WDAT's register, the
            // console's framebuffer.
            kernel_devices: [0xB000_0000..0xC000_0000, 0xFED0_0000..0xFED0_0400, 0xFED9_0000..0xFED9_1000, 0xFEB8_0000..0xFEC0_0000, 0xFED1_F000..0xFED2_0000, 0x8000_0000..0x8030_0000],
        }
    }

    fn with_ovmf<R>(o: &Ovmf, f: impl FnOnce(&Facts<'_>) -> R) -> R {
        let exists = |n: u32| n < 24;
        let no = |_: u32| false;
        f(&Facts {
            page: PAGE,
            size_max: 16 << 20,
            address_limit: 1 << 39,
            place: Some(&PC_PLACES),
            chipset: &PC_CHIPSET,
            map: Some(&o.map),
            firmware: &o.firmware,
            acpi_tables: &o.acpi_tables,
            usable: &o.usable,
            kernel: &o.kernel,
            bars: &o.bars,
            granted: &[],
            tpm: &o.tpm,
            opregion: &[],
            controllers: &o.controllers,
            kernel_devices: &o.kernel_devices,
            neighbours: &[],
            granted_lines: &[],
            line_exists: &exists,
            line_kernels: &no,
            line_held: &no,
        })
    }

    #[test]
    fn on_ovmfs_pc_only_reserved_memory_and_the_maps_holes_are_given() {
        let o = ovmf();
        for (start, refusal) in [
            (0x9_F000, Refusal::UsableMemory),
            (0x80_1000, Refusal::FirmwareMemory),       // ACPI NVS
            (0x7E10_0000, Refusal::FirmwareMemory),     // the loader's
            (0x7E90_0000, Refusal::FirmwareMemory),     // ACPI tables
            (0x7EC0_0000, Refusal::FirmwareMemory),     // bad
            (0x1_8000_0000, Refusal::FirmwareMemory),   // persistent
            (0x1_8100_0000, Refusal::FirmwareMemory),   // unaccepted
            (0x7E40_0000, Refusal::FirmwareRuntime),    // EFI runtime, though reserved
            (0x7E60_0000, Refusal::FirmwareRuntime),
            (0xB000_0000, Refusal::KernelDevice),       // ECAM
            (0xBFFF_F000, Refusal::KernelDevice),
            (0xFED0_0000, Refusal::KernelDevice),       // HPET
            (0xFED9_0000, Refusal::KernelDevice),       // VT-d
            (0xFEBF_F000, Refusal::KernelDevice),       // AMD-Vi
            (0xFED1_F000, Refusal::KernelDevice),       // WDAT
            (0x8010_0000, Refusal::KernelDevice),       // the console's framebuffer
            (0xFEC0_0000, Refusal::InterruptController),
            (0xFEE0_0000, Refusal::InterruptController),
            (0xFED4_4000, Refusal::Tpm),                // locality 4
            (0x7F80_0000, Refusal::Tpm),                // a CRB control area
            (0xFEF8_0000, Refusal::Tpm),                // a CRB buffer
            (0x110_0000, Refusal::KernelPages),
            (0xC000_0000, Refusal::PciBar),
            (0x2_0000_0000 << 8, Refusal::BeyondAddress),
            (0xFEF0_0000, Refusal::AcpiTable),          // the FACS, in reserved memory
            // The third review: nothing outside 0xFEC00000-4 GiB - reserved
            // memory nothing else names, the PCI hole, a hole above
            // memory - nor a range reaching out of it.
            (0x7F10_0000, Refusal::Placement),
            (0xE000_0000, Refusal::Placement),
            (0xFEBF_F000 - 0x10_0000, Refusal::Placement),
            (0x2_0000_0000, Refusal::Placement),
        ] {
            with_ovmf(&o, |f| assert_eq!(check(&ask(start, PAGE, None), f), Err(refusal), "{start:#x}"));
        }
        // The ACPI memory's table: its memory, said first.
        with_ovmf(&o, |f| assert_eq!(check(&ask(0x7E80_0000, PAGE, None), f), Err(Refusal::FirmwareMemory)));
        // The fifth review: every chipset window named, refused as such -
        // AMD's SPI and eSPI, Intel's MCHBAR/DMIBAR/EPBAR, RCBA and TXT,
        // AMD's AcpiMmio with GPIO's bank 0, the LAPIC's megabyte, the
        // flash's window (its reserved memory too, and its last page).
        for start in [0xFEC1_0000, 0xFEC2_F000, 0xFED1_0000, 0xFED1_B000, 0xFED1_C000, 0xFED1_E000, 0xFED2_0000, 0xFED3_F000, 0xFED8_0000, 0xFED8_1000, 0xFEE1_0000, 0xFEEF_F000, 0xFF00_0000, 0xFFC0_0000, 0xFFFF_F000] {
            with_ovmf(&o, |f| assert_eq!(check(&ask(start, PAGE, None), f), Err(Refusal::ChipsetWindow), "{start:#x}"));
        }
        // Anywhere else in 0xFEC00000-4 GiB nothing names: outside the
        // allowlist - a hole, the page past the I2C controllers'.
        for start in [0xFEF0_1000, 0xFEDC_7000, 0xFEDC_1000, 0xFEC4_0000] {
            with_ovmf(&o, |f| assert_eq!(check(&ask(start, PAGE, None), f), Err(Refusal::Placement), "{start:#x}"));
        }
        // Given: AMD's FCH I2C controllers' pages, the first and last.
        for start in [0xFEDC_2000, 0xFEDC_6000] {
            with_ovmf(&o, |f| assert!(check(&ask(start, PAGE, None), f).is_ok(), "{start:#x}"));
        }
        with_ovmf(&o, |f| assert!(check(&ask(0xFEDC_2000, 5 * PAGE, None), f).is_ok(), "all five"));
    }

    /// The fifth review: Intel's chipset says where its MCHBAR, DMIBAR,
    /// EPBAR and RCBA are, each only where enabled, and only an Intel
    /// function's are read.
    #[test]
    fn only_an_amd_or_hygon_host_has_the_fchs_windows() {
        assert!(amd_host(0x1022, b"GenuineIntel"), "AMD's host bridge");
        assert!(amd_host(0x1450_1D94, b"GenuineIntel"), "Hygon's host bridge, the device id above");
        assert!(amd_host(0x8086, b"AuthenticAMD"), "AMD's CPU (QEMU's q35 has Intel's bridge)");
        assert!(amd_host(0xFFFF_FFFF, b"HygonGenuine"), "Hygon's CPU, no bridge");
        assert!(!amd_host(0x8086, b"GenuineIntel"), "Intel's");
        assert!(!amd_host(0x1022_8086, b"GenuineIntel"), "the device id is not the vendor");
        assert!(!amd_host(0xFFFF_FFFF, b"CentaurHauls"), "neither");
    }

    #[test]
    fn intels_chipset_says_where_its_own_registers_are() {
        let config = |vendor: u32, words: &'static [(u8, u8, u32)]| move |device: u8, offset: u8| {
            if offset == 0 && (device == 0 || device == 0x1F) {
                return vendor;
            }
            words.iter().find(|&&(d, o, _)| d == device && o == offset).map_or(0, |&(_, _, v)| v)
        };
        let words: &[(u8, u8, u32)] = &[(0, 0x48, 0xFED1_0001), (0, 0x4C, 0), (0, 0x68, 0xFED1_8001), (0, 0x40, 0xFED1_9000), (0x1F, 0xF0, 0xFED1_C001)];
        assert_eq!(intel_chipset(config(0x8086, words)), [0xFED1_0000..0xFED2_0000, 0xFED1_8000..0xFED1_A000, 0xFED1_C000..0xFED2_0000]);
        assert!(intel_chipset(config(0x1022, words)).is_empty(), "AMD's: not Intel's registers");
        let moved: &[(u8, u8, u32)] = &[(0, 0x48, 0x0001), (0, 0x4C, 0x2), (0x1F, 0xF0, 0xE000_0000)];
        assert_eq!(intel_chipset(config(0x8086, moved)), [0x2_0000_0000..0x2_0001_0000], "MCHBAR above 4 GiB; RCBA not enabled");
    }

    /// The third review: a CRB TPM's buffers, from its control area; the
    /// FIFO interface has none; an MCFG not made of whole entries is not
    /// read.
    #[test]
    fn a_crb_tpms_buffers_and_a_whole_mcfg_are_read() {
        let mut control = [0u8; CRB_CONTROL_SIZE];
        control[0x18..0x1C].copy_from_slice(&0xF80u32.to_le_bytes());
        control[0x1C..0x20].copy_from_slice(&0xFED4_0080u32.to_le_bytes());
        control[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        control[0x24..0x28].copy_from_slice(&0x1000u32.to_le_bytes());
        control[0x28..0x30].copy_from_slice(&0x9_8765_4000u64.to_le_bytes());
        assert_eq!(crb_buffers(&control), [0x1_FED4_0080..0x1_FED4_1000, 0x9_8765_4000..0x9_8765_5000]);
        control[0x24..0x28].fill(0);
        assert_eq!(crb_buffers(&control), [0x1_FED4_0080..0x1_FED4_1000], "a response buffer of no size");
        assert!(crb_buffers(&[0; CRB_CONTROL_SIZE]).is_empty());
        let tpm2 = |control: u64, method: u32| {
            let mut t = alloc::vec![0u8; 52];
            t[40..48].copy_from_slice(&control.to_le_bytes());
            t[48..52].copy_from_slice(&method.to_le_bytes());
            t
        };
        assert_eq!(tpm2_crb_control(&tpm2(0xFED4_0040, 7)), Some(0xFED4_0040));
        assert_eq!(tpm2_crb_control(&tpm2(0x7F80_0000, 2)), Some(0x7F80_0000), "ACPI start: an AMD fTPM's");
        assert_eq!(tpm2_crb_control(&tpm2(0xFED4_0000, 6)), None, "FIFO");
        assert_eq!(tpm2_crb_control(&tpm2(0, 7)), None);
        assert_eq!(tpm2_crb_control(&tpm2(0xFED4_0040, 7)[..50]), None, "short");
        assert_eq!(mcfg_ranges_checked(&[0u8; 44 + 16]).map(|r| r.len()), Some(0), "an entry at 0: none");
        assert_eq!(mcfg_ranges_checked(&[0u8; 44]), Some(alloc::vec![]));
        assert_eq!(mcfg_ranges_checked(&[0u8; 44 + 15]), None);
        assert_eq!(mcfg_ranges_checked(&[0u8; 40]), None);
        let mut backwards = [0u8; 44 + 16];
        backwards[44..52].copy_from_slice(&0xB000_0000u64.to_le_bytes());
        backwards[54] = 5;
        backwards[55] = 4;
        assert_eq!(mcfg_ranges_checked(&backwards), None, "its last bus below its first: not read (the fifth review)");
    }

    #[test]
    fn the_firmwares_tables_name_their_devices() {
        // An MCFG with one window, buses 0-255, and one for buses 0x10-0x1f.
        let mut mcfg = alloc::vec![0u8; 44 + 32];
        mcfg[44..52].copy_from_slice(&0xB000_0000u64.to_le_bytes());
        mcfg[54] = 0;
        mcfg[55] = 255;
        mcfg[60..68].copy_from_slice(&0xE000_0000u64.to_le_bytes());
        mcfg[70] = 0x10;
        mcfg[71] = 0x1F;
        assert_eq!(mcfg_ranges(&mcfg), [0xB000_0000..0xC000_0000, 0xE100_0000..0xE200_0000]);
        assert!(mcfg_ranges(&mcfg[..50]).is_empty());
        let mut hpet = alloc::vec![0u8; 56];
        hpet[44..52].copy_from_slice(&0xFED0_0000u64.to_le_bytes());
        assert_eq!(hpet_range(&hpet), Some(Some(0xFED0_0000..0xFED0_0400)));
        assert_eq!(hpet_range(&hpet[..51]), None, "too short to say: refuses every ask");
        hpet[40] = 1; // in I/O space: not memory's
        assert_eq!(hpet_range(&hpet), Some(None));
        let mut tpm2 = alloc::vec![0u8; 52];
        assert_eq!(tpm2_control(&tpm2), None);
        tpm2[40..48].copy_from_slice(&0x7F80_0000u64.to_le_bytes());
        assert_eq!(tpm2_control(&tpm2), Some(0x7F80_0000..0x7F80_1000));
        assert_eq!(TPM_PLACE, 0xFED4_0000..0xFED4_5000, "all five localities");
    }

    #[test]
    fn every_tpm_locality_and_a_crb_area_are_refused_with_or_without_tpm2() {
        let mut tpm2 = alloc::vec![0u8; 52];
        tpm2[40..48].copy_from_slice(&0x7F80_0000u64.to_le_bytes());
        for (table, crb) in [(None, false), (Some(&tpm2[..]), true)] {
            let mut w = world();
            let mut ranges = alloc::vec::Vec::from(w.tpm.clone());
            ranges.extend(pc_tpm(table));
            let exists = |n: u32| n < 24;
            let no = |_: u32| false;
            w.usable = [0..0x9F000, 0x10_0000..0x4000_0000];
            let f = Facts {
                page: PAGE,
                size_max: 16 << 20,
                address_limit: 1 << 46,
                place: None,
                chipset: &[],
                map: None,
                firmware: &[],
                acpi_tables: &[],
                usable: &w.usable,
                kernel: &w.kernel,
                bars: &w.bars,
                granted: &[],
                tpm: &ranges,
                opregion: &[],
                controllers: &w.controllers,
                kernel_devices: &w.kernel_devices,
                neighbours: &[],
                granted_lines: &[],
                line_exists: &exists,
                line_kernels: &no,
                line_held: &no,
            };
            for locality in 0..5u64 {
                assert_eq!(check(&ask(0xFED4_0000 + locality * PAGE, PAGE, None), &f), Err(Refusal::Tpm), "locality {locality}");
            }
            assert_eq!(check(&ask(0x7F80_0000, PAGE, None), &f).is_err(), crb, "the CRB area");
            assert!(check(&ask(0xFED4_5000, PAGE, None), &f).is_ok(), "the page after the TPM's");
        }
    }
}
