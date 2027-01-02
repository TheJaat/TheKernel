//! PCI configuration space on a PC: "configuration mechanism #1".
//!
//! Write the function's address and the register to 0xCF8, then read or
//! write the 32-bit register at 0xCFC. Two accesses per register, so the
//! pair must not be split by another user of the same ports - hence the
//! lock. (PCI Express also maps configuration space into memory - ECAM,
//! found through the ACPI MCFG table - with 4 KiB per function instead
//! of 256 bytes. The kernel needs nothing past the first 256 yet.)
//!
//! Ports 0xCF8-0xCFF stay the kernel's: a process that could write them
//! could reprogram any device's BARs, and with them where it does DMA.

use alloc::vec::Vec;

use kernel64::pci::{Address, ConfigSpace};
use kernel64::sync::SpinLock;

use super::port::{inl, outb, outl, outw};
use crate::irqlock::IrqLock;

const ADDRESS: u16 = 0xCF8;
const DATA: u16 = 0xCFC;

static LOCK: IrqLock<()> = IrqLock::new(());

/// Configuration space through the two ports.
pub struct Ports;

fn select(address: Address, offset: u8) {
    let value = 1 << 31 // enable
        | u32::from(address.bus) << 16
        | u32::from(address.device & 0x1F) << 11
        | u32::from(address.function & 0x7) << 8
        | u32::from(offset & 0xFC);
    // SAFETY: 0xCF8 is the configuration address register on every PC.
    unsafe { outl(ADDRESS, value) };
}

impl ConfigSpace for Ports {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: reads the register just selected; config reads have no
        // side effects.
        unsafe { inl(DATA) }
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: the kernel's own device setup is the only writer.
        unsafe { outl(DATA, value) };
    }

    // The narrow writes: the data port's byte (or half) the offset
    // names - 0xCFC to 0xCFF - written alone, so the word's other bytes
    // are not written (prt-2).
    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: as write32; a configuration window's write, checked
        // against its range by device.rs.
        unsafe { outb(DATA + u16::from(offset & 3), value) };
    }

    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: as write8; `offset` is even (devices.rs checks).
        unsafe { outw(DATA + u16::from(offset & 2), value) };
    }
}

/// The name devices.rs uses on every CPU.
pub use self::Ports as Config;

// ---- The extended configuration space (ddk-2) ------------------------
//
// ACS (kernel64::acs) is an extended capability, at 0x100 and up, which
// the ports above do not reach. PCI Express maps every function's 4 KiB
// into memory - the ECAM, named by ACPI's MCFG. Each function the boot
// scan found is mapped here, once, at boot (a mapping in a system call
// would take the MMIO window's lock there); one found later (hot plug,
// not in 0.x) is not, and reads as unreachable. The ECAM is the
// kernel's alone: platform_devices refuses it to every process.

/// MCFG's entries for segment 0: (base, first bus, last bus).
static ECAM: SpinLock<Vec<(u64, u8, u8)>> = SpinLock::new(Vec::new());
/// Each mapped function's 4 KiB: (the function, its mapped address).
static EXTENDED: SpinLock<Vec<(Address, u64)>> = SpinLock::new(Vec::new());
/// The most functions mapped: 1 MiB of the MMIO window.
const EXTENDED_MAX: usize = 256;

/// ACPI's MCFG read, for `map_extended`. Said on the log.
pub fn find_ecam(rsdp: u64) {
    let memory = crate::mm::DirectMap;
    let Ok(acpi) = kernel64::acpi::Acpi::new(&memory, rsdp) else { return };
    let mut entries = Vec::new();
    for table in acpi.find_each(&memory, b"MCFG").into_iter().flatten() {
        entries.extend(kernel64::acs::mcfg_segment0(&table.bytes));
    }
    match entries.first() {
        Some(&(base, first, last)) => kprintln!("[pci] ECAM at {base:#x}, buses {first:#04x}-{last:#04x} (ACPI's MCFG): the extended configuration space, for ACS"),
        None => kprintln!("[pci] no ECAM for segment 0 in ACPI's MCFG: no function's extended configuration space (ACS) can be read"),
    }
    *ECAM.lock() = entries;
}

/// The last bus the scan found, a bridge's subordinate numbers included
/// (`note_buses`); 255 until then.
static LAST_BUS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(255);

/// The last bus the scan found: the ECAM a BAR may not overlap ends there
/// (the ddk-2 final review's S-2). Firmware's MCFG often names more buses
/// than the chipset decodes (0-255, 256 MiB), and puts real BARs in the
/// rest - Linux trims MMCONFIG for the same reason - so a device that
/// worked before ddk-2 keeps its BAR.
pub fn note_buses(last: u8) {
    LAST_BUS.store(last, core::sync::atomic::Ordering::Relaxed);
}

/// The part of an MCFG entry's window the buses found decode.
fn ecam_decoded(base: u64, first: u8, last: u8) -> core::ops::Range<u64> {
    let last = last.min(LAST_BUS.load(core::sync::atomic::Ordering::Relaxed));
    let start = base.saturating_add(u64::from(first) << 20);
    let end = if last < first { start } else { base.saturating_add((u64::from(last) + 1) << 20) };
    start..end
}

/// Whether `range` overlaps the ECAM of any of MCFG's segment-0 entries,
/// as far as the buses found (a BAR there is not believed: devices.rs).
pub fn in_ecam(range: &core::ops::Range<u64>) -> bool {
    ECAM.lock().iter().any(|&(base, first, last)| {
        let ecam = ecam_decoded(base, first, last);
        ecam.start < range.end && range.start < ecam.end
    })
}

/// Whether `range` lies inside one of MCFG's whole windows: an ECAM
/// `platform_devices` noted, which `in_ecam` checks, trimmed.
pub fn is_ecam(range: &core::ops::Range<u64>) -> bool {
    ECAM.lock().iter().any(|&(base, first, last)| {
        let start = base.saturating_add(u64::from(first) << 20);
        let end = base.saturating_add((u64::from(last) + 1) << 20);
        start <= range.start && range.end <= end
    })
}

/// Maps the 4 KiB of each of `functions` in the ECAM, at boot. How many.
/// (Plain 32-bit loads and 16-bit stores: Linux forces EAX for AMD
/// family 10h's MMCONFIG, a quirk of that family's decoder - not met on
/// what TheTaaJ runs on, and said here in case.)
pub fn map_extended(functions: &[Address]) -> usize {
    let entries = ECAM.lock().clone();
    let mut mapped = Vec::new();
    for &address in functions.iter().take(EXTENDED_MAX) {
        let Some(page) = kernel64::acs::ecam_page(&entries, address) else { continue };
        // Never RAM the firmware's map names (the design review's S5, as
        // Linux's pci_mmcfg_reserved): an MCFG that lies is not used.
        let Some(end) = page.checked_add(0x1000) else { continue };
        if let Some(why) = crate::platform_devices::bar_lie(&(page..end)) {
            kprintln!("[pci] the ECAM's page for {address} at {page:#x} is {why}: not used");
            continue;
        }
        let Some(virt) = crate::mm::try_map_mmio(page, 0x1000) else { continue };
        // The same function there as through the ports (its ids and
        // class), or the ECAM is not this bus's: not used for it.
        // SAFETY: the page just mapped, uncached; reads have no side
        // effects in configuration space.
        let there = unsafe { [0usize, 8].map(|at| ((virt + at as u64) as *const u32).read_volatile()) };
        if there != [Ports.read32(address, 0), Ports.read32(address, 8)] {
            kprintln!("[pci] the ECAM at {page:#x} does not show {address} as the ports do: not used for it");
            continue;
        }
        mapped.push((address, virt));
    }
    if functions.len() > EXTENDED_MAX {
        kprintln!("[pci] only the first {EXTENDED_MAX} of {} functions' extended configuration space mapped: the rest are never alone (ACS unread)", functions.len());
    }
    let count = mapped.len();
    *EXTENDED.lock() = mapped;
    count
}

/// The mapped register at `offset` (0x100-0xFFC, aligned to `width`).
fn extended_register(address: Address, offset: u16, width: u16) -> Option<u64> {
    if !(0x100..0x1000).contains(&offset) || offset % width != 0 {
        return None;
    }
    let base = EXTENDED.lock().iter().find(|(at, _)| *at == address)?.1;
    Some(base + u64::from(offset))
}

/// The 32-bit register at `offset` of the function's extended space.
pub fn read_extended(address: Address, offset: u16) -> Option<u32> {
    let at = extended_register(address, offset, 4)?;
    // SAFETY: a register in the function's mapped 4 KiB of the ECAM
    // (uncached); a configuration read has no side effect.
    Some(unsafe { (at as *const u32).read_volatile() })
}

/// The 16 bits at `offset` (even) written alone: a half-word store,
/// which the ECAM carries with its byte enables.
pub fn write_extended16(address: Address, offset: u16, value: u16) -> bool {
    let Some(at) = extended_register(address, offset, 2) else { return false };
    // SAFETY: as read_extended; the kernel's own ACS setting is the only
    // writer (kernel64::acs::enable).
    unsafe { (at as *mut u16).write_volatile(value) };
    true
}

/// Every function on every bus.
pub fn scan(config: &mut Config) -> alloc::vec::Vec<kernel64::pci::Device> {
    kernel64::pci::scan(config)
}

/// A PC's devices see the CPUs' caches (K164).
pub fn coherent() -> bool {
    true
}

/// On a PC a BAR's address is the CPU's: the firmware placed it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    Some(pci)
}

/// A PC's I/O BARs stay where the firmware put them: a port is reached
/// by its own instructions, and a driver allowed port by port.
pub fn place_io_bar(_bus: u8, base: u64, _size: u32) -> Option<u64> {
    Some(base)
}

/// Ports are not memory on a PC.
#[allow(dead_code)] // only the AArch64 side maps ports (process::map_ports)
pub fn ports_page(_port: u32) -> Option<u64> {
    None
}

/// The first port the AArch64 side would give a BAR; unused on a PC,
/// where `ports_page` has none (process::map_ports names it).
#[allow(dead_code)]
pub const FIRST_PORT: u64 = 0x1000;

/// Never needed on a PC: the firmware places every BAR.
pub fn place_bar(_size: u64, _wide: bool) -> Option<(u64, u64)> {
    None
}
