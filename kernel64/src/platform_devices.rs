//! Platform devices (abi::device::PLATFORM, platform-dev-1; MaK-WSL's
//! rules, mail 589): devices the firmware names that no bus can be
//! asked about, handed out as device handles shaped like a PCI one's -
//! registers and a wired line, no DMA.
//!
//! Who may ask: the holder of the platform handle (`Object::Platform`),
//! offered to init as "platform" with the right to copy it. init gives a
//! copy to power alone (for what the AML describes: an AMD laptop's GPIO
//! and I2C controllers) and keeps its own for the device table's `dt`
//! rows. A driver gets the device that results, never the handle.
//!
//! What is asked: on a machine with a device tree, a node's number from
//! its "dtnode" message - the range and line are the kernel's own
//! reading of the tree (`Tree::platform_nodes`), so the asker cannot name
//! an address. On a PC, a `PlatformAsk`: power's reading of `_CRS`.
//!
//! What is refused: kernel64::platform_check's rules, on the facts
//! gathered here - the firmware's memory map and the kernel's image
//! (`note_memory`, from mm::init), the PCI BARs and OpRegions
//! (devices.rs), the TPM's page (tpm.rs), the interrupt controllers'
//! frames and lines (arch), the tree's own devices. Each grant is kept
//! for good, as every PCI function's device is: asked again - a
//! restarted init or power - the same device.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use abi::device::{self as op, PlatformAsk};
use abi::{DtNodeInfo, Error};
use kernel64::cap::Rights;
use kernel64::devicetree::PlatformNode;
use kernel64::platform_check::{self as rules, Ask, Facts, Line, MapEntry, Refusal};
use kernel64::sync::SpinLock;

use crate::device::{Bus, Device};
use crate::ipc::{self, Object};

const PAGE: u64 = kernel64::memory::addr::PAGE_SIZE;

/// The firmware's memory map's memory (usable; on a tree's machine also
/// ACPI reclaimable and NVS), the whole map (each range and whether it
/// says reserved), and the kernel's image, from mm::init - before the
/// heap, so fixed. A map longer than kept refuses every ask (fail
/// closed).
const MEMORY_MAX: usize = 128;
struct Memory {
    ranges: [Range<u64>; MEMORY_MAX],
    count: usize,
    map: [(Range<u64>, bool); MEMORY_MAX],
    map_count: usize,
    overflow: bool,
    /// A list cut short (`note_cut`): what.
    cut: Option<&'static str>,
    kernel: Range<u64>,
    /// Every region of the map that is RAM (`MemoryRegion::is_ram`),
    /// whatever kind, on every machine: what no PCI BAR may be in
    /// (followups-1; `ranges` leaves out a PC's ACPI memory and the
    /// loader's). Kept on past the map's own overflow, regions side by
    /// side joined, and past MEMORY_MAX ranges the closest neighbours
    /// joined (`RamList`, bugfix-3-1).
    ram: kernel64::pci::RamList<MEMORY_MAX>,
}
static MEMORY: SpinLock<Memory> = SpinLock::new(Memory {
    ranges: [const { 0..0 }; MEMORY_MAX],
    count: 0,
    map: [const { (0..0, false) }; MEMORY_MAX],
    map_count: 0,
    overflow: false,
    cut: None,
    kernel: 0..0,
    ram: kernel64::pci::RamList::new(),
});

/// Where only reserved memory and the map's holes may be given: a PC,
/// whose map says what is the firmware's (review of platform-dev-1).
/// A tree's machine names its devices' ranges itself.
const MAP_ALLOWS: bool = cfg!(target_arch = "x86_64");

/// What else is not free: the TPM's page, the interrupt controllers'
/// frames, the devices the kernel drives (a tree's, or on a PC its
/// ECAM, HPET, IOMMUs, WDAT's registers and the console's framebuffer),
/// PCI hosts' windows, UEFI's runtime regions, the lines the tree gives
/// virtio places and the serial port; the PC's SCI.
struct Kept {
    firmware: Vec<Range<u64>>,
    /// A PC's ACPI tables' pages, and the memory its SRAT names (the
    /// third review of platform-dev-1).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    acpi_tables: Vec<Range<u64>>,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    srat_memory: Vec<Range<u64>>,
    /// Where an Intel chipset says its own registers are (the fifth
    /// review of platform-dev-1: MCHBAR, DMIBAR, EPBAR, RCBA).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    chipset: Vec<Range<u64>>,
    /// Whether the PC is AMD's or Hygon's: `PC_PLACES` only there (the
    /// sixth review).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    amd_host: bool,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    sci: Option<u32>,
    tpm: Vec<Range<u64>>,
    controllers: Vec<Range<u64>>,
    kernel_devices: Vec<Range<u64>>,
    windows: Vec<Range<u64>>,
    #[cfg_attr(not(any(target_arch = "aarch64", target_arch = "riscv64")), allow(dead_code))]
    lines: Vec<u32>,
    /// RISC-V: the interrupt controller's sources, 1 to this (the
    /// PLIC's `riscv,ndev`, the APLIC's `riscv,num-sources`; the fewer
    /// where a tree has both).
    #[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
    sources: u32,
}
static KEPT: SpinLock<Kept> = SpinLock::new(Kept { firmware: Vec::new(), acpi_tables: Vec::new(), srat_memory: Vec::new(), chipset: Vec::new(), amd_host: false, sci: None, tpm: Vec::new(), controllers: Vec::new(), kernel_devices: Vec::new(), windows: Vec::new(), lines: Vec::new(), sources: 0 });

/// The tree's nodes, as sent to init: PLATFORM's node numbers index it.
static NODES: SpinLock<Vec<PlatformNode>> = SpinLock::new(Vec::new());

/// What a grant was asked as, to give the same device when asked again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Node(u32),
    Acpi(PlatformAsk),
}

/// One device granted, for good.
struct Grant {
    key: Key,
    pages: Range<u64>,
    line: Option<Line>,
    device: Arc<Device>,
}
static GRANTS: SpinLock<Vec<Grant>> = SpinLock::new(Vec::new());

/// Sealed (PLATFORM_SEAL, by init once the boot is done): no new grant,
/// for any holder; the grants made stay, found again by their keys.
/// Read and set under GRANTS' lock, so no ask checked before the seal
/// is granted after it.
static SEALED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn range(start: u64, size: u64) -> Range<u64> {
    start..start.saturating_add(size)
}

/// mm::init: the firmware's map and the kernel's physical image.
pub fn note_memory(regions: &[kernel64::bootinfo::MemoryRegion], kernel: Range<u64>) {
    use kernel64::bootinfo::{MEMORY_ACPI_NVS, MEMORY_ACPI_RECLAIMABLE};
    use kernel64::bootinfo::MEMORY_RESERVED;
    let mut memory = MEMORY.lock();
    memory.kernel = kernel;
    for region in regions {
        memory.ram.note(region);
        if memory.overflow {
            continue;
        }
        let at = memory.map_count;
        if at == MEMORY_MAX {
            memory.overflow = true;
            continue;
        }
        memory.map[at] = (range(region.base, region.length), region.kind == MEMORY_RESERVED);
        memory.map_count += 1;
        let acpi = region.kind == MEMORY_ACPI_RECLAIMABLE || region.kind == MEMORY_ACPI_NVS;
        if region.is_usable() || (acpi && !MAP_ALLOWS) {
            let at = memory.count;
            memory.ranges[at] = range(region.base, region.length);
            memory.count += 1;
        }
    }
}

/// The memory the firmware's map calls usable (on a tree's machine also
/// ACPI's): what no PCI BAR may be in (devices.rs, platform-dev-1).
pub fn usable_memory() -> Vec<Range<u64>> {
    let memory = MEMORY.lock();
    memory.ranges[..memory.count].to_vec()
}

/// Why a memory BAR at `range` cannot be believed (devices.rs
/// `believed`): in RAM the firmware's map names, of every kind
/// (`MemoryRegion::is_ram`; followups-1 - `usable_memory` leaves out a
/// PC's ACPI memory and the loader's), or the kernel's image; among RAM
/// ranges joined over a gap to keep the list short (bugfix-3-1: refused,
/// not believed); or
/// past this machine's addresses. None: it can.
pub fn bar_lie(range: &Range<u64>) -> Option<&'static str> {
    let limit = address_limit();
    let memory = MEMORY.lock();
    memory.ram.lie(range, core::slice::from_ref(&memory.kernel), limit)
}

/// The console's framebuffer, as `note_pc` was given it: among the
/// kernel's devices for platform asks, but a display's BAR holds it.
#[cfg(target_arch = "x86_64")]
static FRAMEBUFFER: SpinLock<Option<Range<u64>>> = SpinLock::new(None);

/// Whether a memory BAR at `range` overlaps a device the kernel drives
/// or the firmware keeps, as ACPI names them (`note_pc`: the ECAM, the
/// IOMMU units, the HPET, WDAT's registers) - but the console's
/// framebuffer (ddk-2, the design review's B3: a device that says its
/// BAR is over the ECAM or an IOMMU unit's registers would have its
/// driver given a writable mapping of them - ACS switched off, or the
/// IOMMU). Which, if one.
#[cfg(target_arch = "x86_64")]
pub fn kernel_device(range: &Range<u64>) -> Option<Range<u64>> {
    // The local APIC's place, whatever the MADT said (its page is noted
    // in `controllers`; this is every CPU's, fixed by the architecture).
    const LOCAL_APIC: Range<u64> = 0xFEE0_0000..0xFEF0_0000;
    let framebuffer = FRAMEBUFFER.lock().clone();
    let kept = KEPT.lock();
    // The interrupt controllers and the TPM too (code round 2's S1: a
    // BAR over the local APIC would give its driver the ICR - IPIs to
    // every CPU).
    kept.kernel_devices
        .iter()
        .filter(|&device| Some(device) != framebuffer.as_ref())
        .chain(&kept.controllers)
        .chain(&kept.tpm)
        .chain(core::iter::once(&LOCAL_APIC))
        .find(|device| device.start < range.end && range.start < device.end)
        .cloned()
}

/// The largest gap between RAM regions joined over to keep the list
/// within MEMORY_MAX ranges, if the firmware's map was longer (devices.rs
/// says it once).
pub fn ram_joined() -> Option<u64> {
    MEMORY.lock().ram.joined()
}

/// The firmware's runtime regions (UEFI's code, data and the devices
/// its services reach), which the loader's map calls reserved.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn note_firmware(regions: &[kernel64::bootinfo::MemoryRegion]) {
    KEPT.lock().firmware.extend(regions.iter().map(|r| range(r.base, r.length)));
}

/// The facts cannot be trusted, and why: a list they come from was cut
/// short by its keeper (the loader's map, the 64 runtime regions kept),
/// so what was left out would be a hole, or a reserved range, and
/// given; a loader too old to tell persistent or the firmware's memory
/// from a device's; a table that could not be read. Every ask is then
/// refused, as for a map too long to keep (fail closed; the reviews of
/// platform-dev-1).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn note_cut(what: &'static str) {
    MEMORY.lock().cut = Some(what);
}

/// A PC's devices the kernel itself drives or the firmware keeps, from
/// ACPI's tables, and its console's framebuffer: never a platform
/// device's. Once, at boot, before `offer`. A table that names a thing
/// in I/O space names nothing here. Any table these come from that is
/// there but cannot be read or parsed - or no ACPI at all - and every
/// ask is refused (the third review of platform-dev-1: fail closed).
#[cfg(target_arch = "x86_64")]
pub fn note_pc(rsdp: u64, framebuffer: Option<Range<u64>>) {
    *FRAMEBUFFER.lock() = framebuffer.clone();
    match read_pc(rsdp, framebuffer) {
        Ok(facts) => {
            let mut kept = KEPT.lock();
            kept.kernel_devices.extend(facts.devices);
            kept.tpm.extend(facts.tpm);
            kept.acpi_tables.extend(facts.acpi_tables);
            kept.srat_memory.extend(facts.srat_memory);
            kept.chipset.extend(facts.chipset);
            kept.amd_host = facts.amd_host;
            kept.sci = facts.sci;
        }
        Err(why) => note_cut(why),
    }
}

/// What `note_pc` reads.
#[cfg(target_arch = "x86_64")]
struct PcFacts {
    devices: Vec<Range<u64>>,
    tpm: Vec<Range<u64>>,
    acpi_tables: Vec<Range<u64>>,
    srat_memory: Vec<Range<u64>>,
    chipset: Vec<Range<u64>>,
    amd_host: bool,
    sci: Option<u32>,
}

#[cfg(target_arch = "x86_64")]
fn read_pc(rsdp: u64, framebuffer: Option<Range<u64>>) -> Result<PcFacts, &'static str> {
    use kernel64::acpi::{Acpi, Fadt, Table};
    let memory = crate::mm::DirectMap;
    let acpi = Acpi::new(&memory, rsdp).map_err(|_| "ACPI's root tables could not be read")?;
    // Every table of `signature`, each read whole and checked.
    let each = |signature: &[u8; 4], why: &'static str| -> Result<Vec<Table>, &'static str> { acpi.find_each(&memory, signature).into_iter().collect::<Result<Vec<_>, _>>().map_err(|_| why) };
    let mut devices: Vec<Range<u64>> = framebuffer.into_iter().collect();
    for table in each(b"MCFG", "ACPI's MCFG could not be read")? {
        devices.extend(rules::mcfg_ranges_checked(&table.bytes).ok_or("ACPI's MCFG could not be read")?);
    }
    for table in each(b"HPET", "ACPI's HPET could not be read")? {
        devices.extend(rules::hpet_range(&table.bytes).ok_or("ACPI's HPET could not be read")?);
    }
    for table in each(b"DMAR", "ACPI's DMAR could not be read")? {
        let dmar = kernel64::vtd::Dmar::parse(&table).map_err(|_| "ACPI's DMAR could not be read")?;
        // A unit's registers: 4 KiB in VT-d 1, up to 64 KiB since.
        devices.extend(dmar.units.iter().map(|u| range(u.registers & !(PAGE - 1), 0x1_0000)));
    }
    for table in each(b"IVRS", "ACPI's IVRS could not be read")? {
        let ivrs = kernel64::amdvi::Ivrs::parse(&table).map_err(|_| "ACPI's IVRS could not be read")?;
        // An AMD-Vi unit's: 16 KiB, 512 KiB with its extensions.
        devices.extend(ivrs.units.iter().map(|u| range(u.registers & !(PAGE - 1), 0x8_0000)));
    }
    for table in each(b"WDAT", "ACPI's WDAT could not be read")? {
        // Whether or not the watchdog can use it (one switched off still
        // names its registers): refused only if not read whole.
        devices.extend(kernel64::wdat::Wdat::memory_pages(&table.bytes).map_err(|_| "ACPI's WDAT could not be read")?);
    }
    // The TPM: its whole place, a CRB TPM's control area and, read from
    // that, its command and response buffers.
    // Every TPM2 table's, not only the first's (the fifth review).
    let mut tpm = rules::pc_tpm(None);
    for tpm2 in each(b"TPM2", "ACPI's TPM2 could not be read")? {
        tpm.extend(rules::pc_tpm(Some(&tpm2.bytes)).into_iter().filter(|r| *r != rules::TPM_PLACE));
        if let Some(control) = rules::tpm2_crb_control(&tpm2.bytes) {
            tpm.extend(rules::crb_buffers(&read_crb_control(control).ok_or("the TPM's CRB control area could not be read")?));
        }
    }
    // Memory the SRAT names, whatever the loader's map says.
    let mut srat_memory = Vec::new();
    for table in each(b"SRAT", "ACPI's SRAT could not be read")? {
        let srat = kernel64::topology::Srat::parse(&table.bytes).filter(|srat| !srat.cut).ok_or("ACPI's SRAT could not be read")?;
        srat_memory.extend(srat.memory.iter().map(|&(base, length, _)| range(base, length)));
    }
    // Every table's own pages: the RSDP, the root, each table it lists,
    // the DSDT and the FACS.
    let (fadt, also) = match acpi.find(&memory, b"FACP") {
        Ok(table) => (Some(Fadt::parse(&table).map_err(|_| "ACPI's FADT could not be read")?), kernel64::acpi::fadt_tables(&table.bytes)),
        Err(kernel64::acpi::AcpiError::NotFound(_)) => (None, [0; 4]),
        Err(_) => return Err("ACPI's FADT could not be read"),
    };
    let acpi_tables = acpi.table_ranges(&memory, &also).ok_or("an ACPI table's length could not be read")?;
    // The SCI: an ISA IRQ's number below 16, where the MADT routes it.
    let sci = fadt.map(|fadt| {
        let irq = u32::from(fadt.sci);
        if irq < 16 { crate::arch::platform::isa_gsi(irq as u8).unwrap_or(irq) } else { irq }
    });
    // An Intel chipset's own registers, wherever firmware put them.
    let read = |device, offset| {
        use kernel64::pci::ConfigSpace;
        crate::arch::pci::Config.read32(kernel64::pci::Address { bus: 0, device, function: 0 }, offset)
    };
    let chipset = rules::intel_chipset(read);
    // AMD's or Hygon's: its host bridge's vendor, or its CPU's.
    let cpu = core::arch::x86_64::__cpuid(0); // CPUID exists on every x86_64 CPU
    let mut vendor = [0u8; 12];
    vendor[..4].copy_from_slice(&cpu.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&cpu.edx.to_le_bytes());
    vendor[8..].copy_from_slice(&cpu.ecx.to_le_bytes());
    let amd_host = rules::amd_host(read(0, 0), &vendor);
    Ok(PcFacts { devices, tpm, acpi_tables, srat_memory, chipset, amd_host, sci })
}

/// A CRB TPM's control area's first bytes, read as the device registers
/// they are: mapped uncached, a 32-bit read at a time (the fourth review:
/// not through the direct map, which is cached and reads bytes - as
/// Linux's tpm_crb maps it, even where the firmware keeps it in memory).
#[cfg(target_arch = "x86_64")]
fn read_crb_control(at: u64) -> Option<[u8; rules::CRB_CONTROL_SIZE]> {
    let mut control = [0u8; rules::CRB_CONTROL_SIZE];
    // Never usable memory (cached in the direct map; a lie anyway).
    let end = at.checked_add(rules::CRB_CONTROL_SIZE as u64)?;
    if at % 4 != 0 || usable_memory().iter().any(|m| m.start < end && at < m.end) {
        return None;
    }
    let mapped = crate::mm::try_map_mmio(at, rules::CRB_CONTROL_SIZE as u64)?;
    for (n, word) in control.chunks_exact_mut(4).enumerate() {
        // SAFETY: the control area, just mapped uncached, 4-aligned; read
        // a 32-bit register at a time, as the interface asks (none of
        // these has a side effect when read).
        let value = unsafe { core::ptr::read_volatile((mapped + 4 * n as u64) as *const u32) };
        word.copy_from_slice(&value.to_le_bytes());
    }
    Some(control)
}

/// tpm.rs: the TPM's registers, tpmd's.
pub fn note_tpm(start: u64, size: u64) {
    KEPT.lock().tpm.push(range(start, size));
}

/// The arch: an interrupt controller's frame (LAPIC, I/O APIC).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn note_controller(start: u64, size: u64) {
    KEPT.lock().controllers.push(range(start, size));
}

/// A tree's machine (AArch64, RISC-V): its controllers, the devices the
/// kernel drives, PCI windows, the virtio places' and serial port's
/// lines; and the nodes offered.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub fn note_tree(machine: &kernel64::devicetree::Machine, tree: Option<&kernel64::devicetree::Tree<'_>>) {
    let r = |x: kernel64::devicetree::Range| range(x.start, x.size);
    let mut kept = KEPT.lock();
    if let Some(gic) = machine.interrupt_controller {
        kept.controllers.push(r(gic.distributor));
        kept.controllers.push(r(gic.per_cpu));
    }
    kept.controllers.extend(machine.msi_frame.iter().chain(&machine.its).map(|&x| r(x)));
    kept.controllers.extend(machine.riscv.plic.iter().map(|p| r(p.registers)));
    kept.controllers.extend(machine.riscv.aplic.iter().map(|a| r(a.registers)));
    kept.sources = machine.riscv.plic.iter().map(|p| p.sources).chain(machine.riscv.aplic.iter().map(|a| a.sources)).min().unwrap_or(0);
    if let Some(serial) = machine.serial {
        kept.kernel_devices.push(r(serial.registers));
        kept.lines.extend(serial.interrupt.map(|(line, _)| line));
    }
    kept.kernel_devices.extend(machine.rtc.iter().chain(&machine.smmu).chain(&machine.riscv.rtc).chain(&machine.riscv.test_device).chain(&machine.riscv.iommu).map(|&x| r(x)));
    if let Some(fw_cfg) = tree.and_then(|t| t.compatible("qemu,fw-cfg-mmio")).and_then(|n| n.reg().next()) {
        kept.kernel_devices.push(r(fw_cfg));
    }
    if let Some(host) = &machine.pci {
        kept.kernel_devices.push(r(host.ecam));
        kept.windows.extend(host.windows().iter().filter(|w| w.space != kernel64::devicetree::PciSpace::Io).map(|w| range(w.cpu, w.size)));
    }
    kept.lines.extend(machine.virtio().iter().filter_map(|slot| slot.interrupt));
    drop(kept);
    if let Some(tree) = tree {
        NODES.lock().extend(tree.platform_nodes());
    }
}

/// Whether line `number` (a GSI on the PC) is a platform device's: a
/// PCI function's pin is then not wired to it (devices.rs).
pub fn holds_line(number: u32) -> bool {
    GRANTS.lock().iter().any(|grant| grant.line.is_some_and(|line| line.number == number))
}

// ---- The lines, by machine ------------------------------------------------

#[cfg(target_arch = "x86_64")]
fn line_exists(gsi: u32) -> bool {
    crate::arch::platform::gsi_exists(gsi)
}
#[cfg(target_arch = "x86_64")]
fn line_kernels(gsi: u32) -> bool {
    let sci = KEPT.lock().sci;
    rules::pc_kernels(gsi, |irq| crate::arch::platform::isa_gsi(irq).unwrap_or(u32::MAX), sci)
}
#[cfg(target_arch = "x86_64")]
fn line_held(gsi: u32) -> bool {
    crate::interrupts::wired_line(gsi + 1).is_some() || crate::devices::routed_to(gsi)
}

#[cfg(target_arch = "aarch64")]
fn line_exists(intid: u32) -> bool {
    intid < 32 || crate::arch::shared_line_exists(intid)
}
#[cfg(target_arch = "aarch64")]
fn line_kernels(intid: u32) -> bool {
    rules::gic_kernels(intid)
}

#[cfg(target_arch = "riscv64")]
fn line_exists(source: u32) -> bool {
    source != 0 && source <= KEPT.lock().sources
}
#[cfg(target_arch = "riscv64")]
fn line_kernels(_source: u32) -> bool {
    false
}

#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
fn line_held(number: u32) -> bool {
    crate::interrupts::wired_line(number).is_some() || KEPT.lock().lines.contains(&number)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_exists(_number: u32) -> bool {
    false
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_kernels(_number: u32) -> bool {
    true
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_held(_number: u32) -> bool {
    true
}

/// The first physical address past this machine's: the CPU's on a PC
/// (CPUID, less encryption's bits); on the others what a page table's
/// entry holds (AArch64's 48 bits; RISC-V's 44-bit page number), a
/// tree's nodes being the kernel's own reading anyway.
pub fn address_limit() -> u64 {
    #[cfg(target_arch = "x86_64")]
    return crate::arch::platform::address_limit();
    #[cfg(target_arch = "riscv64")]
    return 1 << 56;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "riscv64")))]
    return 1 << 48;
}

// ---- The check ------------------------------------------------------------

/// Everything `platform_check::check` is given, gathered now; `extra`
/// adds to it (the self-test's stand-ins for what a machine lacks).
#[derive(Clone)]
struct Gathered {
    address_limit: u64,
    place: Option<Vec<Range<u64>>>,
    chipset: Vec<Range<u64>>,
    map: Option<Vec<MapEntry>>,
    firmware: Vec<Range<u64>>,
    acpi_tables: Vec<Range<u64>>,
    usable: Vec<Range<u64>>,
    kernel: Vec<Range<u64>>,
    bars: Vec<Range<u64>>,
    granted: Vec<Range<u64>>,
    tpm: Vec<Range<u64>>,
    opregion: Vec<Range<u64>>,
    controllers: Vec<Range<u64>>,
    kernel_devices: Vec<Range<u64>>,
    neighbours: Vec<Range<u64>>,
    granted_lines: Vec<u32>,
}

/// The facts as they are, `grants` the grants made (held locked by the
/// caller). A memory map too long to keep counts as all memory.
fn gather(grants: &[Grant]) -> Gathered {
    let (usable, kernel, map) = {
        let memory = MEMORY.lock();
        let failed = memory.overflow || memory.cut.is_some() || memory.map_count == 0;
        let usable = if failed { alloc::vec![0..u64::MAX] } else { memory.ranges[..memory.count].to_vec() };
        let map = MAP_ALLOWS.then(|| memory.map[..memory.map_count].iter().map(|(range, reserved)| MapEntry { range: range.clone(), reserved: *reserved }).collect());
        (usable, alloc::vec![memory.kernel.clone()], map)
    };
    let kept = KEPT.lock();
    let mut bars = crate::devices::bar_ranges();
    bars.extend(kept.windows.iter().cloned());
    let mut usable = usable;
    usable.extend(kept.srat_memory.iter().cloned());
    Gathered {
        address_limit: address_limit(),
        place: MAP_ALLOWS.then(|| if kept.amd_host { rules::PC_PLACES.to_vec() } else { Vec::new() }),
        chipset: if MAP_ALLOWS { rules::PC_CHIPSET.iter().chain(&kept.chipset).cloned().collect() } else { Vec::new() },
        map,
        firmware: kept.firmware.clone(),
        acpi_tables: kept.acpi_tables.clone(),
        usable,
        kernel,
        bars,
        granted: grants.iter().map(|g| g.pages.clone()).collect(),
        tpm: kept.tpm.clone(),
        opregion: crate::devices::opregions(),
        controllers: kept.controllers.clone(),
        kernel_devices: kept.kernel_devices.clone(),
        neighbours: Vec::new(),
        granted_lines: grants.iter().filter_map(|g| g.line.map(|l| l.number)).collect(),
    }
}

fn check_with(ask: &Ask, g: &Gathered) -> Result<Range<u64>, Refusal> {
    let exists = |n: u32| line_exists(n);
    let kernels = |n: u32| line_kernels(n);
    let held = |n: u32| line_held(n);
    rules::check(
        ask,
        &Facts {
            page: PAGE,
            size_max: op::PLATFORM_SIZE_MAX,
            address_limit: g.address_limit,
            place: g.place.as_deref(),
            chipset: &g.chipset,
            map: g.map.as_deref(),
            firmware: &g.firmware,
            acpi_tables: &g.acpi_tables,
            usable: &g.usable,
            kernel: &g.kernel,
            bars: &g.bars,
            granted: &g.granted,
            tpm: &g.tpm,
            opregion: &g.opregion,
            controllers: &g.controllers,
            kernel_devices: &g.kernel_devices,
            neighbours: &g.neighbours,
            granted_lines: &g.granted_lines,
            line_exists: &exists,
            line_kernels: &kernels,
            line_held: &held,
        },
    )
}

/// The other nodes' registers, as the tree gives them: what node
/// `number`'s pages may not take in.
fn neighbours(number: usize) -> Vec<Range<u64>> {
    NODES.lock().iter().enumerate().filter(|&(n, _)| n != number).map(|(_, node)| range(node.registers.start, node.registers.size)).collect()
}

/// A node's ask: its first range rounded out to whole pages (the
/// kernel's rounding: the tree's reg need not be), its first line.
fn node_ask(node: &PlatformNode) -> Ask {
    let start = node.registers.start & !(PAGE - 1);
    let end = node.registers.start.saturating_add(node.registers.size).saturating_add(PAGE - 1) & !(PAGE - 1);
    Ask {
        start,
        size: end.saturating_sub(start),
        line: node.interrupt.map(|(number, edge, active_low)| Line { number, level: !edge, active_low }),
    }
}

/// The ask: `argument` and, on a PC, the PlatformAsk read from `out`
/// (None if none could be read). The device, made or already given.
fn ask(argument: u64, acpi: Option<PlatformAsk>, who: &str) -> Result<Arc<Device>, Error> {
    let (key, asked, name) = if argument == op::PLATFORM_ACPI {
        // An address is power's word on a PC alone: a tree's machine
        // names nodes.
        if cfg!(not(target_arch = "x86_64")) {
            kprintln!("[platform] an address asked by {who}, on a machine whose tree names its devices: refused");
            return Err(Error::AccessDenied);
        }
        let acpi = acpi.ok_or(Error::BadAddress)?;
        let line = acpi.interrupt().map_err(|()| Error::InvalidArgument)?.map(|(number, level, active_low)| Line { number, level, active_low });
        (Key::Acpi(acpi), Ask { start: acpi.start, size: acpi.size, line }, String::from("ACPI's"))
    } else {
        let number = u32::try_from(argument).map_err(|_| Error::NotFound)?;
        let node = *NODES.lock().get(number as usize).ok_or(Error::NotFound)?;
        if node.kernels {
            kprintln!("[platform] node {number} ({}) asked by {who}: refused - {}", node.name(), Refusal::KernelDevice.why());
            return Err(Error::AccessDenied);
        }
        (Key::Node(number), node_ask(&node), alloc::format!("node {number} ({})", node.name()))
    };
    let others = match key {
        Key::Node(number) => neighbours(number as usize),
        Key::Acpi(_) => Vec::new(),
    };
    // Held throughout: two asks for one range at once make one grant,
    // and none is made once sealed.
    let mut grants = GRANTS.lock();
    match rules::find_grant(grants.iter().map(|g| g.key), &key, SEALED.load(core::sync::atomic::Ordering::Relaxed)) {
        rules::Found::Given(at) => return Ok(Arc::clone(&grants[at].device)),
        rules::Found::Sealed => {
            kprintln!("[platform] {name} ({:#x}, {:#x} bytes) asked by {who}: refused - sealed: no new platform device after the boot", asked.start, asked.size);
            return Err(Error::AccessDenied);
        }
        rules::Found::New => {}
    }
    let mut gathered = gather(&grants);
    gathered.neighbours = others;
    match check_with(&asked, &gathered) {
        Ok(pages) => {
            grants.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            let device = Arc::new(Device::new(Bus::Fixed { start: pages.start, size: pages.end - pages.start, interrupt: asked.line }, true));
            let line = match asked.line {
                Some(l) => alloc::format!("line {} ({}, active {})", l.number, if l.level { "level" } else { "edge" }, if l.active_low { "low" } else { "high" }),
                None => String::from("no line"),
            };
            kprintln!("[platform] {name} granted to {who}: {:#x}-{:#x}, {line}; registers and its line only, no DMA", pages.start, pages.end - 1);
            grants.push(Grant { key, pages, line: asked.line, device: Arc::clone(&device) });
            Ok(device)
        }
        Err(refusal) => {
            kprintln!("[platform] {name} ({:#x}, {:#x} bytes) asked by {who}: refused - {}", asked.start, asked.size, refusal.why());
            Err(match refusal {
                Refusal::Malformed | Refusal::NoSuchLine => Error::InvalidArgument,
                _ => Error::AccessDenied,
            })
        }
    }
}

/// PLATFORM_SEAL: no new grant from now on (under GRANTS' lock: an ask
/// already past its check is granted before the seal, any other after
/// it is refused).
fn seal(who: &str) {
    let grants = GRANTS.lock();
    if !SEALED.swap(true, core::sync::atomic::Ordering::Relaxed) {
        kprintln!("[platform] sealed by {who}: {} platform device(s) granted, no new one from now on", grants.len());
    }
}

/// call::DEVICE on a platform handle: PLATFORM alone.
pub fn call(process: &crate::process::Process, which: u64, argument: u64, out: u64) -> Result<u64, Error> {
    if which != op::PLATFORM {
        return Err(Error::WrongType);
    }
    if argument == op::PLATFORM_SEAL {
        seal(&alloc::format!("{} ({})", process.name, process.pid));
        return Ok(0);
    }
    if process.handles.lock().room() == 0 {
        return Err(Error::TooManyHandles);
    }
    let acpi = if argument == op::PLATFORM_ACPI {
        let bytes = crate::process::copy_from_user(out, PlatformAsk::SIZE as u64)?;
        Some(PlatformAsk::from_bytes(&bytes).ok_or(Error::BadAddress)?)
    } else {
        None
    };
    let who = alloc::format!("{} ({})", process.name, process.pid);
    let device = ask(argument, acpi, &who)?;
    process.handles.lock().insert(Object::Device(device), Rights::ALL)
}

/// abi::device::INTERRUPT for a platform device: its line, wired with
/// the trigger and polarity it was granted with - on the PC through
/// ROUTE's own wiring (`arch::wire_pci`), on a GIC or PLIC as a tree's
/// line (neither can take an active-low line: NotFound, and its driver
/// polls).
pub fn interrupt(device: &Device, kind: u64, index: u16) -> Result<&'static crate::interrupts::InterruptLine, Error> {
    let Bus::Fixed { interrupt, start, .. } = device.bus else { return Err(Error::InvalidArgument) };
    if kind != op::WIRED {
        return Err(Error::NotFound);
    }
    let line = match (interrupt, index) {
        (Some(line), 0) => line,
        _ => return Err(Error::NotFound),
    };
    #[cfg(target_arch = "x86_64")]
    let wired = crate::arch::wire_pci(line.number, line.level, line.active_low);
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let wired = if line.active_low { None } else { crate::arch::interrupt_controller().wired(line.number, !line.level) };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
    let wired: Option<&'static crate::interrupts::InterruptLine> = None;
    match wired {
        Some(wired) => {
            kprintln!("[platform] {start:#x}: line {} set up for its driver, off until it waits", line.number);
            Ok(wired)
        }
        None => {
            kprintln!("[platform] {start:#x}: line {} could not be wired here: its driver polls", line.number);
            Err(Error::NotFound)
        }
    }
}

// ---- Offered to init ------------------------------------------------------

/// The platform handle, then each tree node, to init - after the
/// self-test, which needs every fact (PCI's BARs, the TPM) in place.
pub fn offer(to_init: &Object) {
    match selftest() {
        Ok(said) => kprintln!("[selftest] platform: {said}"),
        Err(why) => kprintln!("[selftest] platform: FAILED: {why}"),
    }
    let rights = Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER);
    if let Err(error) = ipc::kernel_send(to_init, b"platform", alloc::vec![(Object::Platform, rights)]) {
        kprintln!("[platform] could not hand the platform handle to init: {error:?}");
        return;
    }
    let nodes = NODES.lock().clone();
    for (number, node) in nodes.iter().enumerate() {
        let mut flags = 0;
        if let Some((_, edge, low)) = node.interrupt {
            flags |= abi::DT_INTERRUPT | if edge { abi::DT_EDGE } else { 0 } | if low { abi::DT_ACTIVE_LOW } else { 0 };
        }
        // The kernel's by name, or refused by the rules as things are:
        // said here, so that init does not ask in vain.
        let refused = node.kernels || {
            let others = neighbours(number);
            let grants = GRANTS.lock();
            let mut gathered = gather(&grants);
            gathered.neighbours = others;
            check_with(&node_ask(node), &gathered).is_err()
        };
        if refused {
            flags |= abi::DT_KERNELS;
        }
        let info = DtNodeInfo {
            node: number as u32,
            flags,
            interrupt: node.interrupt.map_or(0, |(line, _, _)| line),
            registers: node.registers.start,
            registers_size: node.registers.size,
        };
        let mut message = b"dtnode".to_vec();
        message.extend_from_slice(&info.to_bytes());
        message.extend_from_slice(node.compatible());
        if let Err(error) = ipc::kernel_send(to_init, &message, alloc::vec![]) {
            kprintln!("[platform] node {number} could not be described to init: {error:?}");
        }
    }
    let kernels = nodes.iter().filter(|n| n.kernels).count();
    if !nodes.is_empty() {
        kprintln!("[platform] {} device-tree nodes described to init ({kernels} the kernel's own), and the platform handle", nodes.len());
    } else {
        kprintln!("[platform] the platform handle handed to init, for power's asks");
    }
}

// ---- The self-test --------------------------------------------------------

/// Every refusal, on this machine's own facts where it has the thing
/// refused (memory, the kernel, a BAR, a controller, a kept line), on a
/// stand-in added to them where it has not (a TPM, an OpRegion, a
/// grant): each ask must be refused for exactly its reason, a free page
/// must pass, and nothing may be granted meanwhile. On a tree's machine
/// also an address asked (refused) and a node of the kernel's (refused)
/// through `ask` itself.
fn selftest() -> Result<String, String> {
    // A CPU with no interrupt lines to grant (the stubs above: K175's
    // ARMv7 and RV32, MIPS64, SPARC64) has no held, kept or free line to
    // ask about - every line ask is refused there - so the test, whose
    // cases need one of each, is not run. platform-dev-1 runs it from
    // `start_init`, which those CPUs share: ARMv7's init boot said
    // "platform: FAILED: no line to stand in as held" (stack-night-5).
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")) {
        return Ok(String::from("not run - no interrupt lines are granted on this CPU"));
    }
    if let Some(what) = MEMORY.lock().cut {
        return Ok(alloc::format!("not run - {what}, so every ask is refused"));
    }
    let grants = GRANTS.lock();
    let before = grants.len();
    let mut g = gather(&grants);
    drop(grants);
    // A free stretch of 20 pages, below 2^39 (every machine here has
    // that much address): the lowest after the end of some fact that
    // touches none - a gap, not above everything (AArch64's virt has a
    // PCI window up to 1 TiB).
    let not_reserved: Vec<Range<u64>> = g.map.iter().flatten().filter(|e| !e.reserved).map(|e| e.range.clone()).collect();
    let facts: Vec<Range<u64>> = g
        .usable
        .iter()
        .chain(&not_reserved)
        .chain(&g.firmware)
        .chain(&g.acpi_tables)
        .chain(&g.kernel)
        .chain(&g.bars)
        .chain(&g.granted)
        .chain(&g.tpm)
        .chain(&g.opregion)
        .chain(&g.controllers)
        .chain(&g.kernel_devices)
        .cloned()
        .collect();
    let stretch = 20 * PAGE;
    let mut candidates: Vec<u64> = facts.iter().filter_map(|r| r.end.checked_add(PAGE << 8)).map(|end| end.next_multiple_of(PAGE << 8)).collect();
    candidates.push(PAGE << 16);
    candidates.extend(g.place.iter().flatten().map(|p| p.start));
    candidates.sort_unstable();
    let clear = |at: u64, size: u64| at + size <= (1 << 39).min(g.address_limit) && !facts.iter().any(|r| r.start < at + size && at < r.end);
    let placed = |at: u64, size: u64| g.place.as_ref().is_none_or(|place| place.iter().any(|p| p.start <= at && at + size <= p.end));
    // A free stretch for the stand-ins (refused for their own reasons
    // before the place is asked); a free page where a platform device
    // may be, given dry - outside the stretch - or, where every such page
    // is some fact's (QEMU's AMD-Vi takes in AMD's I2C window), a
    // stand-in place in the stretch's second page; and (a PC) a free
    // page outside the place and the stretch, and no chipset's.
    let Some(spare) = candidates.iter().copied().find(|&at| clear(at, stretch)) else {
        return Err(String::from("no free 20 pages below 2^39 to test with"));
    };
    let in_spare = |at: u64| spare <= at && at < spare + stretch;
    let free = candidates.iter().copied().flat_map(|at| (0..20).map(move |n| at + n * PAGE)).find(|&at| clear(at, PAGE) && placed(at, PAGE) && !in_spare(at));
    let outside = candidates.iter().copied().find(|&at| clear(at, PAGE) && !placed(at, PAGE) && !in_spare(at) && !g.chipset.iter().any(|r| r.start < at + PAGE && at < r.end));
    if g.place.is_some() && outside.is_none() {
        return Err(String::from("no free page outside where platform devices are, to test with"));
    }
    let mut stand_ins = 0;
    let free = match free {
        Some(free) => free,
        None => {
            let free = spare + PAGE;
            if let Some(place) = g.place.as_mut() {
                place.push(free..free + PAGE);
            }
            stand_ins += 1;
            free
        }
    };
    // Each kind's page: the first of its ranges that is refused for that
    // reason - another fact may come first (a framebuffer that is a PCI
    // BAR too) - or a stand-in in the free stretch where none is.
    let mut pick = |g: &mut Gathered, list: fn(&mut Gathered) -> &mut Vec<Range<u64>>, refusal: Refusal, at: u64| -> u64 {
        let pages: Vec<u64> = list(g).iter().map(|r| r.start & !(PAGE - 1)).collect();
        if let Some(found) = pages.into_iter().find(|&p| check_with(&Ask { start: p, size: PAGE, line: None }, g) == Err(refusal)) {
            return found;
        }
        list(g).push(at..at + PAGE);
        stand_ins += 1;
        at
    };
    let tpm = pick(&mut g, |g| &mut g.tpm, Refusal::Tpm, spare + 2 * PAGE);
    let opregion = pick(&mut g, |g| &mut g.opregion, Refusal::OpRegion, spare + 4 * PAGE);
    let granted = pick(&mut g, |g| &mut g.granted, Refusal::Granted, spare + 6 * PAGE);
    let bar = pick(&mut g, |g| &mut g.bars, Refusal::PciBar, spare + 8 * PAGE);
    let kernel_device = pick(&mut g, |g| &mut g.kernel_devices, Refusal::KernelDevice, spare + 10 * PAGE);
    let controller = pick(&mut g, |g| &mut g.controllers, Refusal::InterruptController, spare + 12 * PAGE);
    let firmware = pick(&mut g, |g| &mut g.firmware, Refusal::FirmwareRuntime, spare + 14 * PAGE);
    let acpi_table = pick(&mut g, |g| &mut g.acpi_tables, Refusal::AcpiTable, spare + 18 * PAGE);
    let neighbour = pick(&mut g, |g| &mut g.neighbours, Refusal::SharedPage, spare + 17 * PAGE);
    let chipset = pick(&mut g, |g| &mut g.chipset, Refusal::ChipsetWindow, spare + 19 * PAGE);
    // Memory the map covers and does not call reserved, other than
    // usable: ACPI's, the loader's (a PC's map alone says).
    // Its first page, where no other fact is (the kernel's image is in
    // the loader's memory, say).
    let other_facts: Vec<Range<u64>> = g.usable.iter().chain(&g.kernel).chain(&g.firmware).chain(&g.acpi_tables).chain(&g.bars).chain(&g.granted).chain(&g.tpm).chain(&g.opregion).chain(&g.controllers).chain(&g.kernel_devices).cloned().collect();
    let firmware_memory = g.map.as_ref().map(|map| {
        map.iter()
            .filter(|e| !e.reserved)
            .map(|e| (e.range.start.next_multiple_of(PAGE), e.range.end))
            .find(|&(at, end)| at.checked_add(PAGE).is_some_and(|after| after <= end) && !other_facts.iter().any(|r| r.start < at + PAGE && at < r.end))
            .map(|(at, _)| at)
    });
    let firmware_memory = match firmware_memory {
        Some(Some(at)) => Some(at),
        Some(None) => {
            g.map.as_mut().map(|map| map.push(MapEntry { range: spare + 15 * PAGE..spare + 16 * PAGE, reserved: false }));
            stand_ins += 1;
            Some(spare + 15 * PAGE)
        }
        None => None,
    };
    let usable = g.usable.iter().find(|r| r.end - r.start >= PAGE).map(|r| r.start.next_multiple_of(PAGE)).unwrap_or(0);
    let kernel = g.kernel[0].start & !(PAGE - 1);
    // Lines: a kept one, a held one (wired already, or a stand-in grant's).
    // A line the kernel keeps: none on RISC-V (the timer and the IPIs
    // are not the PLIC's), where KernelLine cannot be asked for.
    let kernel_line = (0..1024u32).find(|&n| line_exists(n) && line_kernels(n));
    let held_line = (0..crate::interrupts::DEVICE_LINES)
        .map(crate::interrupts::device_source)
        .filter(|&s| s != 0)
        .map(|s| if cfg!(target_arch = "x86_64") { s - 1 } else { s })
        .find(|&n| line_exists(n) && !line_kernels(n));
    let held_line = match held_line {
        Some(n) => n,
        None => {
            let n = (3..1020).find(|&n| line_exists(n) && !line_kernels(n) && !line_held(n)).ok_or_else(|| String::from("no line to stand in as held"))?;
            g.granted_lines.push(n);
            stand_ins += 1;
            n
        }
    };
    let free_line = (3..1020).find(|&n| line_exists(n) && !line_kernels(n) && !line_held(n) && !g.granted_lines.contains(&n));
    let page = |start: u64| Ask { start, size: PAGE, line: None };
    let on_free = |number: u32| Ask { start: free, size: PAGE, line: Some(Line { number, level: true, active_low: false }) };
    let mut cases: Vec<(Ask, Refusal)> = alloc::vec![
        (Ask { start: free, size: 0, line: None }, Refusal::Malformed),
        (Ask { start: free + 0x500, size: 0x400, line: None }, Refusal::Unaligned),
        // The review's alias: the kernel's own page with a bit past the
        // machine's addresses set; and the first page past them.
        (page(g.address_limit | kernel), Refusal::BeyondAddress),
        (page(g.address_limit), Refusal::BeyondAddress),
        (page(firmware), Refusal::FirmwareRuntime),
        (page(acpi_table), Refusal::AcpiTable),
        (page(usable), Refusal::UsableMemory),
        (page(kernel), Refusal::KernelPages),
        (page(bar), Refusal::PciBar),
        (page(granted), Refusal::Granted),
        (page(tpm), Refusal::Tpm),
        (page(opregion), Refusal::OpRegion),
        (page(controller), Refusal::InterruptController),
        (page(kernel_device), Refusal::KernelDevice),
        (page(neighbour), Refusal::SharedPage),
        (page(chipset), Refusal::ChipsetWindow),
        (on_free(0xFFFF_FFF0), Refusal::NoSuchLine),
        (on_free(held_line), Refusal::LineHeld),
    ];
    if let Some(at) = firmware_memory {
        cases.push((page(at), Refusal::FirmwareMemory));
    }
    if let Some(at) = outside.filter(|_| g.place.is_some()) {
        cases.push((page(at), Refusal::Placement));
    }
    // Every locality of the PC's TPM, whether or not TPM2 named one -
    // unless the firmware's runtime regions take the page in (refused
    // first, for that).
    let locality_4 = rules::TPM_PLACE.end - PAGE;
    if cfg!(target_arch = "x86_64") && !g.firmware.iter().any(|r| r.start < locality_4 + PAGE && locality_4 < r.end) {
        cases.push((page(locality_4), Refusal::Tpm));
    }
    match kernel_line {
        Some(n) => cases.push((on_free(n), Refusal::KernelLine)),
        None if (0..1024u32).any(line_kernels) => return Err(String::from("no kernel's line found to ask for")),
        None => {}
    }
    for (asked, refusal) in &cases {
        let got = check_with(asked, &g);
        if got != Err(*refusal) {
            return Err(alloc::format!("{:#x} ({:#x} bytes, {:?}) gave {got:x?}, not {refusal:?}", asked.start, asked.size, asked.line.map(|l| l.number)));
        }
    }
    // No more grants than the kernel gives: as many stand-in grants as
    // that, past the machine's addresses where no ask reaches.
    let mut full = g.clone();
    full.granted.extend((0..rules::GRANTS_MAX as u64).map(|i| g.address_limit + i * PAGE..g.address_limit + (i + 1) * PAGE));
    let too_many = Ask { start: free, size: PAGE, line: None };
    let got = check_with(&too_many, &full);
    if got != Err(Refusal::TooMany) {
        return Err(alloc::format!("{} grants made, and one more gave {got:x?}", full.granted.len()));
    }
    cases.push((too_many, Refusal::TooMany));
    let counted = cases.iter().map(|(_, r)| *r).collect::<Vec<_>>();
    let untestable = |r: Refusal| (r == Refusal::KernelLine && kernel_line.is_none()) || (r == Refusal::FirmwareMemory && firmware_memory.is_none()) || (r == Refusal::Placement && g.place.is_none());
    if Refusal::ALL.iter().any(|&r| !counted.contains(&r) && !untestable(r)) {
        return Err(String::from("a refusal is not tested"));
    }
    let pass = Ask { start: free, size: PAGE, line: free_line.map(|number| Line { number, level: true, active_low: false }) };
    if let Err(refusal) = check_with(&pass, &g) {
        return Err(alloc::format!("a free page at {free:#x} was refused: {}", refusal.why()));
    }
    // Through `ask` itself, where a tree names the nodes: an address
    // refused, a node of the kernel's refused, a number past the nodes
    // not found.
    #[cfg(not(target_arch = "x86_64"))]
    {
        let fake = PlatformAsk { start: free, size: PAGE, route: op::NO_ROUTE };
        if ask(op::PLATFORM_ACPI, Some(fake), "the self-test").err() != Some(Error::AccessDenied) {
            return Err(String::from("an address was not refused on a tree's machine"));
        }
        let kernels = NODES.lock().iter().position(|n| n.kernels);
        if let Some(number) = kernels {
            if ask(number as u64, None, "the self-test").err() != Some(Error::AccessDenied) {
                return Err(String::from("a node of the kernel's was not refused"));
            }
        }
        let past = NODES.lock().len() as u64;
        if ask(past, None, "the self-test").err() != Some(Error::NotFound) {
            return Err(String::from("a node past the list was found"));
        }
    }
    #[cfg(target_arch = "x86_64")]
    if ask(0, None, "the self-test").err() != Some(Error::NotFound) {
        return Err(String::from("a node was found on a PC"));
    }
    if GRANTS.lock().len() != before {
        return Err(String::from("something was granted by the self-test"));
    }
    Ok(alloc::format!(
        "{} refusals, each for its reason ({} stand-ins for what this machine lacks{}); a free page {}granted dry; nothing granted",
        cases.len(),
        stand_ins,
        alloc::format!("{}{}", if kernel_line.is_none() { "; no line is the kernel's here" } else { "" }, if firmware_memory.is_none() { "; no firmware map here" } else { "" }),
        if free_line.is_some() { "and line " } else { "" }
    ))
}
