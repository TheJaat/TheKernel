//! Intel VT-d's units (K27; several at once, K221): kernel64::vtd has
//! the hardware's shape, this its registers.
//!
//! A PC may have several units, each translating some functions (its
//! DMAR scope) and one, usually, "all the rest" (INCLUDE_PCI_ALL): a
//! function goes to the unit naming it, else to that one. Each unit has
//! its own root table, its own domain numbers, its own fault records;
//! the fault interrupts of all of them come to the one vector.
//!
//! Interrupt remapping (K27), when every unit that is used can do it
//! and `intremap=off` is not on the command line: without it a device's
//! MSI may name any vector on any CPU - a device can raise another's
//! interrupts, or the kernel's own. With it every message names an
//! entry in a unit's table, and the entry names the one requester that
//! may use it (SVT): a device raises only the interrupts given to it.
//! Each unit has its own table: an I/O APIC's entries go in the table
//! of the unit whose scope names it (type 3), a device's in that of the
//! unit that translates it (`claim`, the same rule as its DMA) - a
//! message is remapped by the unit it passes through. If any source has
//! no unit, or the walk up its bridges cannot say what its messages
//! carry, remapping stays off on every unit, as before. Set up at boot
//! by `platform::remap_interrupts` before any device has been given a
//! message; compatibility-format interrupts are then blocked (CFI
//! clear). Needs queued invalidation, which then also does each unit's
//! context and IOTLB invalidations (the registers may no longer be used
//! once it is on).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::acpi::Acpi;
use kernel64::iotables::Format;
use kernel64::pci::Address;
use kernel64::memory::addr::{phys_to_virt, PhysAddr};
use kernel64::vtd::{self, reg, Dmar, Fault, Source};

use super::{table_page, words, Claim, Unit, PAGE};
use crate::irqlock::IrqLock;
use crate::mm;

/// Units whose fault records the interrupt reads.
const MOST: usize = 8;

/// Each unit's registers and capability, for the fault interrupt,
/// which takes no lock (0: none).
static REGISTERS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
static CAPS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

/// `intremap=off` on the command line: interrupt remapping not used,
/// for diagnosing (an interrupt that does not arrive with it on).
static INTREMAP_OFF: AtomicBool = AtomicBool::new(false);
/// Interrupt remapping is on, on every unit: messages and I/O APIC
/// inputs name entries of the units' tables.
static REMAPPING: AtomicBool = AtomicBool::new(false);

/// What interrupt remapping needs of each unit, by its slot: kept here,
/// not in `Intel` (which the shared code holds, under its own lock), so
/// that a driver's message (`interrupt_entry`) does not wait on the DMA
/// tables. Lock order: the shared state's, then this one - never the
/// other way.
static REMAP: IrqLock<Vec<Remap>> = IrqLock::new(Vec::new());

struct Remap {
    base: u64,
    ecap: u64,
    all: bool,
    scope: Vec<(u8, u8, u8)>,
    below: Vec<(u8, u8)>,
    /// The I/O APICs its DMAR scope names: (id, requester id).
    io_apics: Vec<(u8, u16)>,
    /// Queued invalidation, once on: the queue's page, the next free
    /// descriptor, and the word a wait descriptor writes.
    queue: Option<(u64, u32, u64)>,
    /// The last wait's number (k221-rest-2's third review): each wait
    /// writes its own, so that a wait that timed out and completes late
    /// cannot pass for a later one.
    sequence: u32,
    /// It did not do what it was given (k221-rest-2's fourth review): a
    /// wait that never came, a queue that never had room, an
    /// invalidation by its registers that never finished. Nothing more
    /// is put on its queue - descriptors behind ones it never fetched
    /// could lap them - and the shared code's DMA calls refuse it too
    /// (`Intel::flush` false, then `iommu::broke`).
    broken: bool,
    /// The interrupt remapping table (physical), once made, and the
    /// entries given out, by index.
    table: u64,
    entries: Vec<[u64; 2]>,
}

/// Which unit translates (and remaps the messages of) function
/// `address`: vtd::remap's rule, host-tested.
fn claim(all: bool, scope: &[(u8, u8, u8)], below: &[(u8, u8)], address: Address) -> Claim {
    match vtd::remap::claim(all, scope, below, (address.bus, address.device, address.function)) {
        vtd::remap::Claim::Named => Claim::Named,
        vtd::remap::Claim::All => Claim::All,
        vtd::remap::Claim::No => Claim::No,
    }
}

/// The units as vtd::remap sees them.
fn views(remaps: &[Remap]) -> Vec<vtd::remap::Unit<'_>> {
    remaps.iter().map(|r| vtd::remap::Unit { ecap: r.ecap, all: r.all, scope: &r.scope, below: &r.below, io_apics: &r.io_apics }).collect()
}

/// Each PCI function's interrupt source, by requester id, as the walk
/// at boot found it (`pci::interrupt_source`).
static SOURCES: IrqLock<Vec<(u16, Source)>> = IrqLock::new(Vec::new());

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
    /// Its index in `REMAP` (and `REGISTERS`).
    slot: usize,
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
    /// written back.) False if it did not confirm it, or is broken
    /// (k221-rest-2's sixth review: nothing was answered).
    fn invalidate(&self) -> bool {
        if self.is_broken() {
            return false;
        }
        if !reg::coherent(self.ecap) {
            // SAFETY: wbinvd writes back and drops every cache line;
            // nothing is lost, only slow - and table changes are rare.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        // Not finished, broken (`flush_write_buffer`; k221-rest-2's fifth
        // review: its answer was dropped here).
        if !self.flush_write_buffer() {
            return false;
        }
        if let Some(remap) = REMAP.lock().get_mut(self.slot).filter(|r| r.queue.is_some()) {
            // Queued invalidation on: the registers may not be used.
            // (Not confirmed, `submit` marked it broken, and said so.)
            return remap.submit(&[vtd::queue::context_all(), vtd::queue::iotlb_all()]);
        }
        write64(self.base, reg::CONTEXT_COMMAND, reg::CONTEXT_INVALIDATE_ALL);
        let context = until(|| read64(self.base, reg::CONTEXT_COMMAND) & (1 << 63) == 0);
        let iotlb = reg::iotlb(self.ecap) + 8;
        write64(self.base, iotlb, reg::IOTLB_INVALIDATE_ALL);
        let done = until(|| read64(self.base, iotlb) & reg::IOTLB_BUSY == 0) && context;
        if !done {
            self.broke();
        }
        done
    }

    /// Whether it is broken (`Remap::broken`).
    fn is_broken(&self) -> bool {
        REMAP.lock().get(self.slot).is_some_and(|r| r.broken)
    }

    /// Marks it broken (`Remap::broken`).
    fn broke(&self) {
        if let Some(remap) = REMAP.lock().get_mut(self.slot) {
            remap.broke();
        }
    }

    /// Forgets domain `domain`'s translations only: after a change to
    /// its page tables (k221-rest-2). The table writes in memory first,
    /// as `invalidate`'s.
    ///
    /// False if the unit did not confirm it (k221-rest-2's second review:
    /// a timeout was only said, or not even that).
    fn invalidate_domain(&self, domain: u16) -> bool {
        if self.is_broken() {
            return false;
        }
        if !reg::coherent(self.ecap) {
            // SAFETY: as in `invalidate`.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        if !self.flush_write_buffer() {
            return false;
        }
        if let Some(remap) = REMAP.lock().get_mut(self.slot).filter(|r| r.queue.is_some()) {
            return remap.submit(&[vtd::queue::iotlb_domain(domain)]);
        }
        let iotlb = reg::iotlb(self.ecap) + 8;
        write64(self.base, iotlb, reg::iotlb_invalidate_domain(domain));
        let done = until(|| read64(self.base, iotlb) & reg::IOTLB_BUSY == 0);
        if !done {
            self.broke();
        }
        done
    }

    /// Its write buffers flushed, if it says it needs that (RWBF): false
    /// if it never finished.
    fn flush_write_buffer(&self) -> bool {
        if !reg::needs_write_buffer_flush(self.cap) {
            return true;
        }
        self.command(reg::WRITE_BUFFER, 0);
        let done = until(|| read32(self.base, reg::STATUS) & reg::WRITE_BUFFER == 0);
        if !done {
            self.broke();
        }
        done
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
        claim(self.all, &self.scope, &self.below, address)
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
        // Not confirmed (k221-rest-2's sixth review), false, as AMD-Vi's
        // `attach`: the shared code forgets the domain, and marks the
        // unit broken (`Unit::broken`). The tables are never freed.
        if self.on {
            return self.invalidate();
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

    /// Domain `domain`'s translations forgotten (k221-rest-2): its page
    /// tables changed, not any context entry. Before, every flush
    /// forgot every context entry and every domain's translations - each
    /// other device's next DMA walking its tables again.
    fn flush(&mut self, _address: Address, domain: u16) -> bool {
        !self.on || self.invalidate_domain(domain)
    }

    /// Pages added: told only with caching mode (absent entries
    /// remembered, VT-d 6.1). Without it the unit walks the tables at the
    /// next DMA there and finds them - once they are in memory: on a unit
    /// that does not see the caches (QEMU's: ECAP.C 0) the CPU's lines
    /// written back (wbinvd, ~1 us under KVM, against ~10 us for an
    /// invalidation's trap), and its write buffers flushed if it says so.
    fn added(&mut self, _address: Address, domain: u16) -> bool {
        if !self.on {
            return true;
        }
        if self.is_broken() {
            return false;
        }
        if reg::caching_mode(self.cap) {
            return self.invalidate_domain(domain);
        }
        if !reg::coherent(self.ecap) {
            // SAFETY: as in `invalidate`.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        self.flush_write_buffer()
    }

    fn enable(&mut self) -> bool {
        let apic = crate::arch::platform::boot_apic_id();
        let (address, data) = kernel64::pci::msi_message(apic, crate::arch::platform::IOMMU_VECTOR);
        write32(self.base, 0x3C, data); // FEDATA
        write32(self.base, 0x40, address as u32); // FEADDR
        write32(self.base, 0x44, (address >> 32) as u32); // FEUADDR
        write32(self.base, reg::FAULT_CONTROL, 0); // IM off: faults interrupt
        // (Its answer is the flag read next.)
        let _ = self.invalidate();
        // Broken (now or before), translation stays off (k221-rest-2's
        // fifth review): what it caches is not known to be forgotten.
        // The shared code then maps nothing through it (`iommu::enable`).
        if self.is_broken() {
            kprintln!("[iommu] the unit at {:#x} is broken: translation not turned on", self.base);
            self.on = false;
            return false;
        }
        self.on = self.command(reg::TRANSLATION, reg::TRANSLATION);
        self.on
    }

    fn translating(&self) -> bool {
        self.on
    }

    fn broken(&self) -> bool {
        self.is_broken()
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
    // Units that could not be started, after the others (their slots
    // in `REMAP` are the started ones'): their functions are refused,
    // not let through (`iommu::Dead`, k221-rest-2's seventh review).
    let mut dead: Vec<Box<dyn Unit>> = Vec::new();
    let dead_unit = |all: bool, scope: Vec<(u8, u8, u8)>, below: Vec<(u8, u8)>| -> Box<dyn Unit> {
        Box::new(super::Dead { format: Format::Vtd, claims: Box::new(move |address| claim(all, &scope, &below, address)) })
    };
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
            kprintln!("[iommu] more than {MOST} units: the one at {:#x} is not used - its functions may not master the bus", unit.registers);
            dead.push(dead_unit(all, unit.scope.clone(), unit.below.clone()));
            continue;
        }
        match start(unit.registers, all, (unit.scope.clone(), unit.below.clone()), &dmar, units.len(), unit.io_apics.clone()) {
            Ok((intel, line)) => {
                units.push(Box::new(intel));
                lines.push(line);
            }
            Err(why) => {
                kprintln!("[iommu] the unit at {:#x} is not used - {why}: its functions may not master the bus", unit.registers);
                dead.push(dead_unit(all, unit.scope.clone(), unit.below.clone()));
            }
        }
    }
    if units.is_empty() && dead.is_empty() {
        return Some(Err("no remapping unit it can use"));
    }
    units.extend(dead);
    Some(Ok((units, lines)))
}

/// One unit set up: its root table taken, translation off.
fn start(registers: u64, all: bool, (scope, below): (Vec<(u8, u8, u8)>, Vec<(u8, u8)>), dmar: &Dmar, slot: usize, io_apics: Vec<(u8, u16)>) -> Result<(Intel, String), &'static str> {
    let base = mm::try_map_mmio(registers, PAGE).ok_or("its registers are past this machine's addresses")?;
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
    let remap = Remap { base, ecap, all, scope: scope.clone(), below: below.clone(), io_apics, queue: None, sequence: 0, broken: false, table: 0, entries: Vec::new() };
    let unit = Intel { base, cap, ecap, levels, root, all, scope, below, reserved, on: false, slot };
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
    // In `REMAP` before its first invalidation (k221-rest-2's fifth
    // review: pushed after, a failure there had nowhere to be marked):
    // a unit that does not finish it is broken, said, and never turns
    // translation on (`enable`).
    {
        let mut held = REMAP.lock();
        held.truncate(slot);
        held.push(remap);
    }
    // (Its answer is the unit's flag, which `enable` reads.)
    let _ = unit.invalidate();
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
            // Said only as often as `may_say` lets (k221-rest-2's ninth
            // review); every record is cleared whether said or not.
            let say = super::may_say();
            if let Some(entry) = fault.interrupt {
                // An interrupt refused (remapping on): who sent it, and
                // which entry it asked for - none for an old-style one.
                if say && fault.reason == 0x25 {
                    kprintln!("[iommu] refused: {:02x}:{:02x}.{} an interrupt - {} (reason {:#04x})", fault.bus, fault.device, fault.function, fault.why(), fault.reason);
                } else if say {
                    kprintln!(
                        "[iommu] refused: {:02x}:{:02x}.{} an interrupt through entry {entry} - {} (reason {:#04x})",
                        fault.bus,
                        fault.device,
                        fault.function,
                        fault.why(),
                        fault.reason
                    );
                }
                write32(base, at + 12, 1 << 31);
                index = (index + 1) % count;
                continue;
            }
            if say {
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
            }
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

impl Remap {
    /// Puts `descriptors` on the invalidation queue, then a wait, and
    /// waits for the unit to have done them. False if it did not.
    ///
    /// Never on a broken unit; and the descriptors only once the queue
    /// has room for them all, the tail never lapping ones the unit has
    /// not fetched (k221-rest-2's fourth review). A unit that never makes
    /// room, or never writes the wait, is broken from then on.
    fn submit(&mut self, descriptors: &[[u64; 2]]) -> bool {
        let Some((queue, mut tail, status)) = self.queue else { return false };
        if self.broken {
            return false;
        }
        let needed = descriptors.len() as u32 + 1;
        let base = self.base;
        if !until(|| vtd::queue::room(vtd::queue::head(read64(base, reg::QUEUE_HEAD)), tail) >= needed) {
            self.broke();
            return false;
        }
        // Never 0: the word as it starts.
        self.sequence = self.sequence.wrapping_add(1).max(1);
        let sequence = self.sequence;
        // SAFETY: the status word, a page of the unit's, written by the wait.
        unsafe { (phys_to_virt(PhysAddr::new(status)).as_mut_ptr::<u32>()).write_volatile(0) };
        for descriptor in descriptors.iter().chain(core::iter::once(&vtd::queue::wait(status, sequence))) {
            let slot = (vtd::queue::tail(tail) / 8) as usize;
            // SAFETY: a descriptor of the queue (its page, 256 of them).
            unsafe {
                words(queue).add(slot).write_volatile(descriptor[0]);
                words(queue).add(slot + 1).write_volatile(descriptor[1]);
            }
            tail = (tail + 1) % vtd::queue::ENTRIES;
        }
        self.queue = Some((queue, tail, status));
        if !reg::coherent(self.ecap) {
            // SAFETY: as in `Intel::invalidate`.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        write64(self.base, reg::QUEUE_TAIL, vtd::queue::tail(tail));
        // SAFETY: as above.
        let done = until(|| unsafe { (phys_to_virt(PhysAddr::new(status)).as_ptr::<u32>()).read_volatile() } == sequence);
        if !done {
            self.broke();
        }
        done
    }

    /// Broken from now on, said once.
    fn broke(&mut self) {
        if !self.broken {
            self.broken = true;
            kprintln!("[iommu] the unit at {:#x} did not do what it was given: nothing more is put on its queue", self.base);
        }
    }

    fn command(&self, bit: u32, wanted: u32) -> bool {
        let status = read32(self.base, reg::STATUS);
        write32(self.base, reg::COMMAND, reg::command_from(status, bit));
        until(|| read32(self.base, reg::STATUS) & wanted == wanted)
    }
}

/// `intremap=off` was on the command line.
pub fn intremap_off() {
    INTREMAP_OFF.store(true, Ordering::Relaxed);
}

/// `intremap=off` is on the command line (AMD-Vi's remapping asks too).
pub(super) fn intremap_is_off() -> bool {
    INTREMAP_OFF.load(Ordering::Relaxed)
}

/// Each PCI function's interrupt source, kept for `device_source`
/// (AMD-Vi's remapping uses the walk's results too).
pub(super) fn set_sources(sources: Vec<(u16, Source)>) {
    *SOURCES.lock() = sources;
}

/// Interrupt remapping is on.
pub fn remapping() -> bool {
    REMAPPING.load(Ordering::Relaxed)
}

/// The requester id I/O APIC `id`'s messages carry, as the DMAR says.
pub fn io_apic_source(id: u8) -> Option<Source> {
    REMAP.lock().iter().flat_map(|r| r.io_apics.iter()).find(|&&(i, _)| i == id).map(|&(_, requester)| Source::Exact(requester))
}

/// Where the function with requester id `requester` sends its messages
/// from, as the walk at boot found (`pci::interrupt_source`). None for
/// a function the walk did not see.
pub fn device_source(requester: u16) -> Option<Source> {
    SOURCES.lock().iter().find(|&&(r, _)| r == requester).map(|&(_, source)| source)
}

/// The unit whose table holds the entries for `source`: by I/O APIC id
/// (`io_apic`) or, for a device, the unit that translates it.
fn unit_of(remaps: &[Remap], io_apic: Option<u8>, source: Source) -> Option<usize> {
    let units = views(remaps);
    match io_apic {
        Some(id) => vtd::remap::unit_of_io_apic(&units, id),
        None => vtd::remap::unit_of_device(&units, source),
    }
}

/// Readies interrupt remapping, still off: checks every unit can do it,
/// every I/O APIC (`io_apics`, their ids) is named by a unit and every
/// device (`sources`) has one; then switches each unit's queued
/// invalidation on and gives it its (empty) table. Why not, if not -
/// and then remapping stays off on every unit (one whose queue was
/// already started keeps it: the invalidations then go through it).
pub fn prepare_remapping(io_apics: &[u8], sources: Vec<(u16, Source)>) -> Result<(), &'static str> {
    if INTREMAP_OFF.load(Ordering::Relaxed) {
        return Err("intremap=off on the command line");
    }
    let mut remaps = REMAP.lock();
    if let Err(refusal) = vtd::remap::check(&views(&remaps), io_apics, &sources) {
        use vtd::remap::Refusal;
        match refusal {
            Refusal::CannotRemap(n) => kprintln!("[iommu] the unit at {:#x} cannot remap interrupts", remaps[n].base),
            Refusal::NoQueue(n) => kprintln!("[iommu] the unit at {:#x} has no queued invalidation", remaps[n].base),
            Refusal::IoApicUnnamed(id) => kprintln!("[iommu] no unit's DMAR scope names I/O APIC {id}: its interrupts could not be given entries"),
            Refusal::DeviceWithoutUnit(requester, source) => kprintln!("[iommu] {requester:#06x}: no unit translates it ({source:?}): its interrupts could not be given entries"),
            Refusal::NoUnit => {}
        }
        return Err(refusal.why());
    }
    *SOURCES.lock() = sources;
    for remap in remaps.iter_mut() {
        let (Some(queue), Some(status), Some(table)) = (table_page(true), table_page(true), table_page(true)) else {
            return Err("no memory for its tables");
        };
        // Queued invalidation on: the tail at 0, the queue's address (QS
        // 0, one page), then QIE.
        write64(remap.base, reg::QUEUE_TAIL, 0);
        write64(remap.base, reg::QUEUE_ADDRESS, queue);
        if !remap.command(reg::QUEUED, reg::QUEUED) {
            return Err("a unit did not start its invalidation queue");
        }
        remap.queue = Some((queue, 0, status));
        // The table, empty: no entry present yet.
        write64(remap.base, reg::INTERRUPT_TABLE, vtd::interrupt_table(table));
        if !remap.command(reg::INTERRUPT_POINTER, reg::INTERRUPT_POINTER) {
            return Err("a unit did not take its interrupt table");
        }
        remap.table = table;
        if !remap.submit(&[vtd::queue::interrupt_entries()]) {
            return Err("a unit did not do its first invalidation");
        }
    }
    Ok(())
}

/// Remapping given up after `prepare_remapping` (k221-rest-2's seventh
/// review, as AMD-Vi's): every entry given cleared, and the tables
/// forgotten, so that `interrupt_entry` gives no more - interrupts stay
/// in the old format, which a unit with IRE off passes as they are. The
/// queue stays on, for the DMA tables' invalidations.
pub fn abandon_remapping() {
    let mut remaps = REMAP.lock();
    for remap in remaps.iter_mut() {
        if remap.table == 0 {
            continue;
        }
        for index in 0..remap.entries.len() {
            // SAFETY: entry `index` of the table's page, the low half
            // (the present bit) first.
            unsafe {
                words(remap.table).add(2 * index).write_volatile(0);
                words(remap.table).add(2 * index + 1).write_volatile(0);
            }
        }
        remap.entries.clear();
        remap.table = 0;
    }
}

/// An entry for interrupts from `source` to `vector` on the CPU whose
/// APIC id is `apic`, in the table of the unit they pass through (that
/// of I/O APIC `io_apic`, or the device's): its index - the same one
/// again for the same interrupt (a driver started again). None before
/// `prepare_remapping`, with no unit for it, or with its table full.
pub fn interrupt_entry(io_apic: Option<u8>, source: Source, apic: u8, vector: u8, level: bool) -> Option<u16> {
    let mut remaps = REMAP.lock();
    let unit = unit_of(&remaps, io_apic, source)?;
    let remap = &mut remaps[unit];
    if remap.table == 0 {
        return None;
    }
    let entry = vtd::interrupt_entry(apic, vector, level, source);
    if let Some(index) = remap.entries.iter().position(|&e| e == entry) {
        return u16::try_from(index).ok();
    }
    // A broken unit is given nothing more (k221-rest-2's fourth review):
    // the new entry could not be made sure of.
    if remap.broken {
        return None;
    }
    let index = remap.entries.len();
    if index >= 1 << vtd::INTERRUPT_ENTRIES_LOG2 {
        return None;
    }
    // SAFETY: entry `index` of the table's page (16 bytes each, 256):
    // the high half first, the low one - with the present bit - last.
    unsafe {
        words(remap.table).add(2 * index + 1).write_volatile(entry[1]);
        words(remap.table).add(2 * index).write_volatile(entry[0]);
    }
    // A cached "not present" for it forgotten - confirmed, or the entry
    // is not given (k221-rest-2's sixth review, as AMD-Vi's): cleared
    // again, the low half with its present bit first, and not
    // recorded, so that asking again does not find it.
    if !remap.submit(&[vtd::queue::interrupt_entries()]) {
        // SAFETY: as above.
        unsafe {
            words(remap.table).add(2 * index).write_volatile(0);
            words(remap.table).add(2 * index + 1).write_volatile(0);
        }
        kprintln!("[iommu] the unit at {:#x} did not confirm a new interrupt entry: not given", remap.base);
        return None;
    }
    remap.entries.push(entry);
    u16::try_from(index).ok()
}

/// Every entry given out moved where `plan` says (k256-offline-1): its
/// destination only - the low word, with the present bit, in one
/// 64-bit store, so the unit reads the old entry or the new one - then
/// the interrupt entry cache invalidated and a wait descriptor waited
/// for (`submit`). When the wait's word is written the unit uses the
/// new entries, and every interrupt it remapped with an old one has
/// been delivered (VT-d 3.x, 6.5.2.7 and its interrupt draining: an
/// IEC invalidation completes only once such requests are drained). How
/// many moved; Err if a unit did not confirm - then it may still send
/// some to the old CPU, which must not be switched off.
pub fn retarget(plan: &mut dyn FnMut(&[kernel64::irqmove::Found]) -> Vec<(usize, u8)>) -> Result<usize, &'static str> {
    use kernel64::irqmove::{self, Found};
    let mut remaps = REMAP.lock();
    let mut moved = 0;
    for remap in remaps.iter_mut().filter(|r| r.table != 0) {
        let found: Vec<Found> = remap.entries.iter().map(|e| Found { vector: irqmove::vtd::vector(e[0]), apic: irqmove::vtd::destination(e[0]) }).collect();
        let moves = plan(&found);
        if moves.is_empty() {
            continue;
        }
        for &(index, apic) in &moves {
            let low = irqmove::vtd::with_destination(remap.entries[index][0], apic);
            // SAFETY: entry `index` of the table's page, given out.
            unsafe { words(remap.table).add(2 * index).write_volatile(low) };
            remap.entries[index][0] = low;
        }
        if !remap.submit(&[vtd::queue::interrupt_entries()]) {
            kprintln!("[iommu] the unit at {:#x} did not confirm its interrupt entries moved", remap.base);
            return Err("an IOMMU unit did not confirm its interrupt entries moved");
        }
        moved += moves.len();
    }
    Ok(moved)
}

/// Interrupt remapping on (IRE) on every unit, compatibility-format
/// interrupts left blocked (CFI clear). After `prepare_remapping`, and
/// every source's entry given; the caller rewrites the sources at once.
/// All or none: if a unit does not switch on, those that did are
/// switched off again.
pub fn start_remapping() -> bool {
    let remaps = REMAP.lock();
    if remaps.is_empty() || remaps.iter().any(|r| r.table == 0) {
        return false;
    }
    // All or none: not with a broken unit (k221-rest-2's sixth review),
    // whose entries could not be made sure of.
    if let Some(r) = remaps.iter().find(|r| r.broken) {
        kprintln!("[iommu] the unit at {:#x} is broken: interrupt remapping not switched on", r.base);
        return false;
    }
    let on = vtd::remap::switch_all(
        remaps.len(),
        |n| {
            let base = remaps[n].base;
            let status = read32(base, reg::STATUS);
            write32(base, reg::COMMAND, reg::command_from(status, reg::INTERRUPT_REMAPPING) & !reg::COMPATIBILITY);
            let on = until(|| read32(base, reg::STATUS) & reg::INTERRUPT_REMAPPING != 0);
            if !on {
                kprintln!("[iommu] the unit at {base:#x} did not switch interrupt remapping on");
            }
            on
        },
        |n| {
            let base = remaps[n].base;
            let status = read32(base, reg::STATUS);
            write32(base, reg::COMMAND, reg::command_from(status, 0) & !reg::INTERRUPT_REMAPPING);
            until(|| read32(base, reg::STATUS) & reg::INTERRUPT_REMAPPING == 0);
        },
    );
    if !on {
        return false;
    }
    REMAPPING.store(true, Ordering::Relaxed);
    true
}
