//! What the firmware's AML may reach (K13, K14).
//!
//! `power` runs the firmware's AML (the `acpi` crate's interpreter) in
//! user space. AML reads and writes the machine - I/O ports, memory,
//! PCI configuration space - wherever the firmware's authors chose, so
//! `power` asks the kernel for each access (abi::power::ACCESS, on the
//! power handle the kernel gave init for it), and the kernel checks it
//! against what is someone else's:
//!
//! - **Ports:** not the kernel's own (the PICs, the PIT, the PS/2
//!   controller, the RTC's index and data, COM1, PCI's 0xCF8-0xCFF), and
//!   not inside any PCI device's I/O BAR - those are their drivers'.
//! - **Memory:** only inside a region the memory map says the firmware
//!   keeps (reserved, ACPI NVS) - never RAM - and never the kernel's own
//!   registers there: the local and I/O APICs, the IOMMU, the HPET, PCI
//!   Express's configuration space (ECAM), nor any device's memory BAR.
//!   At most `MAPPED_MAX` pages are ever mapped for it; past that, refused.
//!   One exception, reads only: the HPET's capabilities and id register,
//!   which firmware's `HPET._STA` reads to see whether the timer is there.
//! - **PCI configuration space:** reads of any function's first 256
//!   bytes; writes only to a bridge's (class 6: host, ISA/LPC, PCI
//!   bridges) own registers - offset 0x40 and up, which is where
//!   chipset settings like interrupt routing live - and not into its
//!   MSI or MSI-X capability. A device's header (its BARs, its command
//!   register) stays the kernel's and its driver's.
//!
//! It also hands `power` the tables (TABLE: the DSDT and the SSDTs, and
//! the FADT for its GPE blocks) and takes back the PCI interrupt routes
//! `power` reads from `_PRT` (ROUTES), by which a driver's pin interrupt
//! is set up (`route_for`).

use alloc::vec::Vec;
use core::ops::Range;

use abi::{power, Error, PciRoute};
use kernel64::acpi::{Acpi, Madt, PhysicalMemory};
use kernel64::pci::{Address, ConfigSpace};
use kernel64::sync::SpinLock;

use crate::mm;

/// The most pages of firmware memory ever mapped for the AML: the
/// kernel's window for device mappings is finite, and a mapping is for
/// good. Firmware uses a few (its NVS area, a chipset block).
const MAPPED_MAX: usize = 32;

/// The biggest table handed out: a real DSDT is under 1 MiB.
const TABLE_MAX: u32 = 4 << 20;

struct State {
    /// The DSDT, then each SSDT: physical address and length.
    tables: Vec<(u64, u32)>,
    /// The FADT (power::TABLE_FADT): `power` reads its GPE blocks.
    fadt: Option<(u64, u32)>,
    /// The kernel's own registers that lie in firmware regions.
    kernel_memory: Vec<Range<u64>>,
    /// The HPET's capabilities and id register (its first 8 bytes):
    /// read-only, and read by firmware's `HPET._STA` to see whether the
    /// timer is there (QEMU's does). Reads of it are let through though
    /// the rest of the HPET is the kernel's.
    hpet_id: Option<Range<u64>>,
    /// Pages mapped for the AML: physical page, virtual address.
    mapped: Vec<(u64, u64)>,
    routes: Vec<PciRoute>,
    /// Whether `power` has handed the routes on (perhaps none).
    routes_given: bool,
}

static STATE: SpinLock<Option<State>> = SpinLock::new(None);

fn page_of(address: u64) -> Range<u64> {
    let start = address & !0xFFF;
    start..start + 0x1000
}

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Finds the tables and the kernel's registers. Called once, when the
/// power controls are handed to init; `dsdt` is the FADT's.
pub fn init(rsdp: u64, dsdt: (u64, u32)) -> usize {
    let memory = mm::DirectMap;
    let mut tables = alloc::vec![dsdt];
    let mut kernel_memory = Vec::new();
    let mut fadt = None;
    let mut hpet_id = None;
    if let Ok(acpi) = Acpi::new(&memory, rsdp) {
        if let Ok(table) = acpi.find(&memory, b"FACP") {
            fadt = Some((table.address, table.bytes.len() as u32));
        }
        for table in acpi.find_all(&memory, b"SSDT") {
            if table.bytes.len() as u64 <= u64::from(TABLE_MAX) {
                tables.push((table.address, table.bytes.len() as u32));
            }
        }
        if let Ok(madt) = acpi.find(&memory, b"APIC").and_then(|t| Madt::parse(&t)) {
            kernel_memory.push(page_of(madt.local_apic_address));
            kernel_memory.extend(madt.io_apics.iter().map(|io| page_of(io.address)));
        }
        if let Ok(dmar) = acpi.find(&memory, b"DMAR").and_then(|t| kernel64::vtd::Dmar::parse(&t)) {
            kernel_memory.extend(dmar.units.iter().map(|unit| page_of(unit.registers)));
        }
        // The HPET's registers: its table's address field (a generic
        // address structure at body offset 4, its address 4 bytes in).
        if let Ok(hpet) = acpi.find(&memory, b"HPET") {
            if let Some(address) = hpet.body().get(8..16) {
                let base = u64::from_le_bytes(address.try_into().expect("eight bytes"));
                kernel_memory.push(page_of(base));
                hpet_id = Some(base..base + 8);
            }
        }
        // ECAM: each MCFG entry (16 bytes, after 8 reserved) is a base,
        // a segment, and its first and last bus - 1 MiB per bus.
        if let Ok(mcfg) = acpi.find(&memory, b"MCFG") {
            for entry in mcfg.body().get(8..).unwrap_or(&[]).chunks_exact(16) {
                let base = u64::from_le_bytes(entry[0..8].try_into().expect("eight bytes"));
                let (first, last) = (u64::from(entry[10]), u64::from(entry[11]));
                kernel_memory.push(base + (first << 20)..base + ((last.max(first) + 1) << 20));
            }
        }
    }
    let count = tables.len();
    *STATE.lock() = Some(State { tables, fadt, kernel_memory, hpet_id, mapped: Vec::new(), routes: Vec::new(), routes_given: false });
    count
}

/// abi::power::TABLE.
pub fn table(index: u64, buffer: u64, length: u64) -> Result<u64, Error> {
    let found = STATE.lock().as_ref().and_then(|state| match index {
        power::TABLE_FADT => state.fadt,
        _ => state.tables.get(index as usize).copied(),
    });
    let (address, size) = found.ok_or(Error::NotFound)?;
    let n = length.min(u64::from(size)) as usize;
    if n > 0 {
        let mut bytes = alloc::vec![0u8; n];
        if !mm::DirectMap.read(address, &mut bytes) {
            return Err(Error::NotFound);
        }
        crate::process::copy_to_user(buffer, &bytes)?;
    }
    Ok(u64::from(size))
}

/// Ports the kernel keeps: the PICs, the PIT, the PS/2 controller, the
/// RTC's index and data, COM1, and PCI configuration's address and data.
const KERNEL_PORTS: [Range<u32>; 8] = [0x20..0x22, 0xA0..0xA2, 0x40..0x44, 0x60..0x61, 0x64..0x65, 0x70..0x72, 0x3F8..0x400, 0xCF8..0xD00];

/// abi::power::ACCESS.
pub fn access(how: u64, address: u64, value: u64) -> Result<u64, Error> {
    let space = how as u8;
    let width = (how >> 8) as u8;
    let write = how >> 16 & 1 != 0;
    match space {
        power::space::IO => port_access(address, width, write, value),
        power::space::PCI_CONFIG => {
            let function = (how >> 32) as u16;
            let at = Address { bus: (function >> 8) as u8, device: (function >> 3) as u8 & 0x1F, function: function as u8 & 7 };
            config_access(at, address, width, write, value)
        }
        power::space::MEMORY => memory_access(address, width, write, value),
        _ => Err(Error::InvalidArgument),
    }
}

fn port_access(port: u64, width: u8, write: bool, value: u64) -> Result<u64, Error> {
    if !matches!(width, 1 | 2 | 4) || port % u64::from(width) != 0 || port + u64::from(width) > 0x1_0000 {
        return Err(Error::InvalidArgument);
    }
    let range = port as u32..port as u32 + u32::from(width);
    if KERNEL_PORTS.iter().any(|kept| range.start < kept.end && kept.start < range.end) {
        return Err(Error::AccessDenied);
    }
    if crate::devices::bar_overlaps(u64::from(range.start)..u64::from(range.end), true) {
        return Err(Error::AccessDenied);
    }
    let port = port as u16;
    use crate::arch::port::{inb, inl, inw, outb, outl, outw};
    // SAFETY: a port that is neither the kernel's nor any driver's
    // (checked above): the firmware's own, which its AML is for.
    unsafe {
        Ok(match (width, write) {
            (1, false) => u64::from(inb(port)),
            (2, false) => u64::from(inw(port)),
            (4, false) => u64::from(inl(port)),
            (1, true) => {
                outb(port, value as u8);
                0
            }
            (2, true) => {
                outw(port, value as u16);
                0
            }
            _ => {
                outl(port, value as u32);
                0
            }
        })
    }
}

fn config_access(at: Address, offset: u64, width: u8, write: bool, value: u64) -> Result<u64, Error> {
    if !matches!(width, 1 | 2 | 4) || offset % u64::from(width) != 0 || offset + u64::from(width) > 256 {
        return Err(Error::InvalidArgument);
    }
    if !write {
        return crate::devices::config_read(at, offset, u64::from(width));
    }
    let mut config = crate::arch::pci::Config;
    if config.read16(at, 0) == 0xFFFF {
        return Err(Error::NotFound);
    }
    // Only a bridge's own registers: class 6, offset 0x40 and up.
    let class = config.read8(at, 0x0B);
    if class != 0x06 || offset < 0x40 {
        return Err(Error::AccessDenied);
    }
    let range = offset..offset + u64::from(width);
    if let Some(msi) = kernel64::pci::msi(&mut config, at) {
        let start = u64::from(msi.capability);
        if overlaps(&range, &(start..start + 24)) {
            return Err(Error::AccessDenied);
        }
    }
    if let Some(msix) = kernel64::pci::msix(&mut config, at) {
        let start = u64::from(msix.capability);
        if overlaps(&range, &(start..start + 12)) {
            return Err(Error::AccessDenied);
        }
    }
    crate::arch::pci::write_narrow(at, offset as u8, width, value as u32);
    Ok(0)
}

fn memory_access(address: u64, width: u8, write: bool, value: u64) -> Result<u64, Error> {
    if !matches!(width, 1 | 2 | 4 | 8) || address % u64::from(width) != 0 {
        return Err(Error::InvalidArgument);
    }
    let range = address..address.checked_add(u64::from(width)).ok_or(Error::InvalidArgument)?;
    let hpet_id = !write && STATE.lock().as_ref().and_then(|state| state.hpet_id.clone()).is_some_and(|id| id.start <= range.start && range.end <= id.end);
    // Not under STATE's lock: bar_overlaps takes the devices' lock, and
    // the devices code takes STATE's (route_for) - one order only.
    if !hpet_id && (!mm::in_firmware_region(&range) || crate::devices::bar_overlaps(range.clone(), false)) {
        return Err(Error::AccessDenied);
    }
    let page = address & !0xFFF;
    let virt = {
        let mut state = STATE.lock();
        let state = state.as_mut().ok_or(Error::NotFound)?;
        if !hpet_id && state.kernel_memory.iter().any(|kept| overlaps(kept, &range)) {
            return Err(Error::AccessDenied);
        }
        match state.mapped.iter().find(|(p, _)| *p == page) {
            Some(&(_, virt)) => virt,
            None if state.mapped.len() >= MAPPED_MAX => return Err(Error::OutOfMemory),
            None => {
                let virt = mm::map_mmio(page, 0x1000);
                state.mapped.push((page, virt));
                virt
            }
        }
    };
    let at = virt + (address - page);
    // SAFETY: a mapping of firmware memory made for exactly this (above),
    // aligned for the width, inside one page (the address is aligned to
    // a width that divides 4096); volatile, as any device register.
    unsafe {
        Ok(match (width, write) {
            (1, false) => u64::from((at as *const u8).read_volatile()),
            (2, false) => u64::from((at as *const u16).read_volatile()),
            (4, false) => u64::from((at as *const u32).read_volatile()),
            (8, false) => (at as *const u64).read_volatile(),
            (1, true) => {
                (at as *mut u8).write_volatile(value as u8);
                0
            }
            (2, true) => {
                (at as *mut u16).write_volatile(value as u16);
                0
            }
            (4, true) => {
                (at as *mut u32).write_volatile(value as u32);
                0
            }
            _ => {
                (at as *mut u64).write_volatile(value);
                0
            }
        })
    }
}

/// abi::power::ROUTES.
pub fn set_routes(buffer: u64, count: u64) -> Result<u64, Error> {
    if count > power::ROUTES_MAX {
        return Err(Error::InvalidArgument);
    }
    let bytes = crate::process::copy_from_user(buffer, count * PciRoute::SIZE as u64)?;
    let mut routes = Vec::with_capacity(count as usize);
    for chunk in bytes.chunks_exact(PciRoute::SIZE) {
        let route = PciRoute::from_bytes(chunk).ok_or(Error::InvalidArgument)?;
        if route.device >= 32 || route.pin >= 4 || (route.flags & PciRoute::ISA != 0 && route.gsi >= 16) {
            return Err(Error::InvalidArgument);
        }
        routes.push(route);
    }
    let mut state = STATE.lock();
    let state = state.as_mut().ok_or(Error::NotFound)?;
    state.routes = routes;
    state.routes_given = true;
    kprintln!("[acpi] {} PCI interrupt routes from _PRT, for cards without MSI", state.routes.len());
    Ok(count)
}

/// Whether `power` has handed the routes on: before that, a pin with no
/// route may yet have one.
pub fn routes_given() -> bool {
    STATE.lock().as_ref().is_some_and(|state| state.routes_given)
}

/// Where function `at`'s pin `pin` (1 INTA .. 4 INTD, as its header
/// says) goes: its own slot's route, or - behind a bridge with no
/// `_PRT` of its own - the bridge's, the pin turned by the slot number
/// as the PCI bridge specification wires it. None if no route says.
pub fn route_for(at: Address, pin: u8) -> Option<PciRoute> {
    if !(1..=4).contains(&pin) {
        return None;
    }
    let routes = STATE.lock().as_ref().map(|state| state.routes.clone()).unwrap_or_default();
    let (mut bus, mut device, mut pin) = (at.bus, at.device, pin - 1);
    for _ in 0..8 {
        if let Some(route) = routes.iter().find(|r| r.bus == bus && r.device == device && r.pin == pin) {
            return Some(*route);
        }
        let bridge = crate::devices::bridge_to(bus)?;
        pin = (pin + device) % 4;
        bus = bridge.bus;
        device = bridge.device;
    }
    None
}
