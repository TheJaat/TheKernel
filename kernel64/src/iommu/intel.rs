//! Intel VT-d's units (K27; several at once, K221): kernel64::vtd has
//! the hardware's shape, this its registers.
//!
//! A PC may have several units, each translating some functions (its
//! DMAR scope) and one, usually, "all the rest" (INCLUDE_PCI_ALL): a
//! function goes to the unit naming it, else to that one. Each unit has
//! its own root table, its own domain numbers, its own fault records;
//! the fault interrupts of all of them come to the one vector.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::acpi::Acpi;
use kernel64::iotables::Format;
use kernel64::pci::Address;
use kernel64::vtd::{self, reg, Dmar, Fault};

use super::{table_page, words, Claim, Unit, PAGE};
use crate::mm;

/// Units whose fault records the interrupt reads.
const MOST: usize = 8;

/// Each unit's registers and capability, for the fault interrupt,
/// which takes no lock (0: none).
static REGISTERS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
static CAPS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

fn read32(base: u64, register: usize) -> u32 {
    // SAFETY: a register of the unit, inside its mapped page.
    unsafe { ((base + register as u64) as *const u32).read_volatile() }
}

fn write32(base: u64, register: usize, value: u32) {
    // SAFETY: as `read32`.
    unsafe { ((base + register as u64) as *mut u32).write_volatile(value) }
}

fn read64(base: u64, register: usize) -> u64 {
    // SAFETY: as `read32`.
    unsafe { ((base + register as u64) as *const u64).read_volatile() }
}

fn write64(base: u64, register: usize, value: u64) {
    // SAFETY: as `read32`.
    unsafe { ((base + register as u64) as *mut u64).write_volatile(value) }
}

/// Until `done`, or about a second of trying: false if never.
fn until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..50_000_000u64 {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

struct Intel {
    /// The registers, mapped.
    base: u64,
    cap: u64,
    ecap: u64,
    /// The page tables' depth: 4 (48-bit addresses) or 3 (39-bit).
    levels: u32,
    root: u64,
    /// "Every function not named by another unit" (INCLUDE_PCI_ALL).
    all: bool,
    scope: Vec<(u8, u8, u8)>,
    /// Buses below a bridge its scope names as a bridge.
    below: Vec<(u8, u8)>,
    /// RMRRs for its functions: (bus, device, function, start, end
    /// inclusive).
    reserved: Vec<(u8, u8, u8, u64, u64)>,
    on: bool,
}

impl Intel {
    /// A GCMD bit set, and waited for in GSTS (`wanted` the bits that
    /// should then be in it).
    fn command(&self, bit: u32, wanted: u32) -> bool {
        let status = read32(self.base, reg::STATUS);
        write32(self.base, reg::COMMAND, reg::command_from(status, bit));
        until(|| read32(self.base, reg::STATUS) & wanted == wanted)
    }

    /// Forgets every context entry and translation it remembers: after
    /// any change to the tables. (Writes to the tables are in memory
    /// first: on a unit that does not see the caches, the CPU's lines
    /// written back.)
    fn invalidate(&self) {
        if !reg::coherent(self.ecap) {
            // SAFETY: wbinvd writes back and drops every cache line;
            // nothing is lost, only slow - and table changes are rare.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        if reg::needs_write_buffer_flush(self.cap) {
            self.command(reg::WRITE_BUFFER, 0);
            until(|| read32(self.base, reg::STATUS) & reg::WRITE_BUFFER == 0);
        }
        write64(self.base, reg::CONTEXT_COMMAND, reg::CONTEXT_INVALIDATE_ALL);
        until(|| read64(self.base, reg::CONTEXT_COMMAND) & (1 << 63) == 0);
        let iotlb = reg::iotlb(self.ecap) + 8;
        write64(self.base, iotlb, reg::IOTLB_INVALIDATE_ALL);
        until(|| read64(self.base, iotlb) & reg::IOTLB_BUSY == 0);
    }
}

impl Unit for Intel {
    fn format(&self) -> Format {
        Format::Vtd
    }
    fn levels(&self) -> u32 {
        self.levels
    }
    fn coherent(&self) -> bool {
        // `invalidate` writes the caches back itself (wbinvd).
        true
    }
    fn claims(&self, address: Address) -> Claim {
        if self.scope.contains(&(address.bus, address.device, address.function)) || self.below.iter().any(|&(first, last)| (first..=last).contains(&address.bus)) {
            Claim::Named
        } else if self.all {
            Claim::All
        } else {
            Claim::No
        }
    }
    fn domains(&self) -> u32 {
        reg::domains(self.cap)
    }

    fn attach(&mut self, address: Address, domain: u16, top: u64) -> bool {
        // The bus's context table, made the first time.
        let root = words(self.root).wrapping_add(2 * usize::from(address.bus));
        // SAFETY: the root table's entry for this bus (256 of 2 words).
        let mut context = unsafe { root.read_volatile() } & vtd::ENTRY_ADDRESS;
        if context == 0 {
            let Some(page) = table_page(true) else { return false };
            super::write_entry(self.root + 16 * u64::from(address.bus), &vtd::root_entry(page), true);
            context = page;
        }
        let slot = u64::from(address.device) << 3 | u64::from(address.function);
        // The high word first, the present bit (low word) last.
        super::write_entry(context + 16 * slot, &vtd::context_entry(top, self.levels, domain), true);
        if self.on {
            self.invalidate();
        }
        true
    }

    fn reserved(&self, address: Address) -> Vec<(u64, u64)> {
        self.reserved
            .iter()
            .filter(|r| (r.0, r.1, r.2) == (address.bus, address.device, address.function))
            .map(|r| (r.3 & !(PAGE - 1), (r.4 | (PAGE - 1)) + 1))
            .collect()
    }

    fn flush(&mut self, _address: Address, _domain: u16) {
        if self.on {
            self.invalidate();
        }
    }

    fn enable(&mut self) -> bool {
        let apic = crate::arch::platform::boot_apic_id();
        let (address, data) = kernel64::pci::msi_message(apic, crate::arch::platform::IOMMU_VECTOR);
        write32(self.base, 0x3C, data); // FEDATA
        write32(self.base, 0x40, address as u32); // FEADDR
        write32(self.base, 0x44, (address >> 32) as u32); // FEUADDR
        write32(self.base, reg::FAULT_CONTROL, 0); // IM off: faults interrupt
        self.invalidate();
        self.on = self.command(reg::TRANSLATION, reg::TRANSLATION);
        self.on
    }
}

/// The DMAR's units, set up, translation still off. None if there is no
/// DMAR.
pub(super) fn find(rsdp: u64) -> Option<Result<super::Units, &'static str>> {
    let memory = mm::DirectMap;
    let table = Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"DMAR")).ok()?;
    let mut dmar = match Dmar::parse(&table) {
        Ok(dmar) => dmar,
        Err(_) => return Some(Err("its DMAR table is malformed")),
    };
    // Scopes that name a device behind a bridge (a root port's device,
    // say) by its path: followed through the bridges' bus numbers, as
    // the firmware left them - read before any driver can change them.
    dmar.resolve(|bus, device, function| {
        let address = Address { bus, device, function };
        let mut config = crate::arch::pci::Config;
        use kernel64::pci::ConfigSpace;
        if config.read16(address, 0) == 0xFFFF || config.read8(address, 0x0E) & 0x7F != 1 {
            return None; // nothing there, or not a bridge
        }
        let buses = config.read32(address, 0x18);
        Some(((buses >> 8) as u8, (buses >> 16) as u8))
    });
    let mut units: Vec<Box<dyn Unit>> = Vec::new();
    let mut lines = Vec::new();
    for unit in &dmar.units {
        kprintln!(
            "[iommu] DMAR: a remapping unit at {:#x}, segment {}, for {}",
            unit.registers,
            unit.segment,
            if unit.all {
                alloc::format!("every function ({} named)", unit.scope.len())
            } else {
                alloc::format!("{} named function(s){}", unit.scope.len(), if unit.below.is_empty() { "" } else { " and the buses below a bridge" })
            }
        );
        // QEMU 10's names each function on the bus rather than saying
        // "all" (bug 1 of entry 317): with one unit, it takes them all,
        // named or not - a function in no unit's scope never reaches a
        // unit, and its context entry is simply never read.
        let all = unit.all || dmar.units.len() == 1;
        if unit.segment != 0 {
            kprintln!("[iommu] the unit at {:#x} is not for segment 0: its functions reach all of memory", unit.registers);
            continue;
        }
        if units.len() == MOST {
            kprintln!("[iommu] more than {MOST} units: the one at {:#x} and those after are not used", unit.registers);
            break;
        }
        match start(unit.registers, all, (unit.scope.clone(), unit.below.clone()), &dmar, units.len()) {
            Ok((intel, line)) => {
                units.push(Box::new(intel));
                lines.push(line);
            }
            Err(why) => kprintln!("[iommu] the unit at {:#x} is not used - {why}: its functions reach all of memory", unit.registers),
        }
    }
    if units.is_empty() {
        return Some(Err("no remapping unit it can use"));
    }
    Some(Ok((units, lines)))
}

/// One unit set up: its root table taken, translation off.
fn start(registers: u64, all: bool, (scope, below): (Vec<(u8, u8, u8)>, Vec<(u8, u8)>), dmar: &Dmar, slot: usize) -> Result<(Intel, String), &'static str> {
    let base = mm::map_mmio(registers, PAGE);
    let (version, cap, ecap) = (read32(base, reg::VERSION), read64(base, reg::CAPABILITY), read64(base, reg::EXTENDED));
    let levels = if reg::walks(cap, 4) {
        4
    } else if reg::walks(cap, 3) {
        3
    } else {
        return Err("it walks neither 3- nor 4-level tables");
    };
    let root = table_page(true).ok_or("no memory for its tables")?;
    // Its RMRRs: those for the functions it claims. (With several units
    // a function's RMRR is kept by each; only the claiming unit maps.)
    let reserved = dmar.reserved.clone();
    let unit = Intel { base, cap, ecap, levels, root, all, scope, below, reserved, on: false };
    // Off, if the firmware left it on, before the tables change.
    if read32(base, reg::STATUS) & reg::TRANSLATION != 0 {
        let status = read32(base, reg::STATUS);
        write32(base, reg::COMMAND, reg::command_from(status, 0) & !reg::TRANSLATION);
        until(|| read32(base, reg::STATUS) & reg::TRANSLATION == 0);
    }
    write64(base, reg::ROOT_TABLE, root);
    if !unit.command(reg::ROOT_POINTER, reg::ROOT_POINTER) {
        return Err("it did not take the root table");
    }
    unit.invalidate();
    REGISTERS[slot].store(base, Ordering::Relaxed);
    CAPS[slot].store(cap, Ordering::Relaxed);
    let line = alloc::format!(
        "VT-d {}.{} at {registers:#x}: {levels}-level tables, {} domains",
        version >> 4 & 0xF,
        version & 0xF,
        reg::domains(cap)
    );
    Ok((unit, line))
}

/// From the fault interrupt: each unit's faults recorded, said, and
/// cleared. No lock: the registers alone.
pub(super) fn faults() {
    for slot in 0..MOST {
        let base = REGISTERS[slot].load(Ordering::Relaxed);
        if base != 0 {
            faults_of(base, CAPS[slot].load(Ordering::Relaxed));
        }
    }
}

fn faults_of(base: u64, cap: u64) {
    let (first, count) = reg::fault_records(cap);
    let status = read32(base, reg::FAULT_STATUS);
    let mut index = ((status >> 8) & 0xFF) as usize % count;
    if status & reg::FAULT_PENDING != 0 {
        for _ in 0..count {
            let at = first + 16 * index;
            let (low, high) = (read64(base, at), read64(base, at + 8));
            let Some(fault) = Fault::from_words(low, high) else { break };
            kprintln!(
                "[iommu] refused: {:02x}:{:02x}.{} {} {:#x} - {} (reason {:#04x})",
                fault.bus,
                fault.device,
                fault.function,
                if fault.write { "writing" } else { "reading" },
                fault.address,
                fault.why(),
                fault.reason
            );
            // F is cleared by writing 1 to it.
            write32(base, at + 12, 1 << 31);
            index = (index + 1) % count;
        }
    }
    if status & reg::FAULT_OVERFLOW != 0 {
        kprintln!("[iommu] more faults than its records: some not said");
    }
    // PFO cleared; PPF clears itself as the records do.
    write32(base, reg::FAULT_STATUS, reg::FAULT_OVERFLOW);
}
