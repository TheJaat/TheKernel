//! The PC's IOMMU, Intel VT-d (K27): each PCI function's DMA confined
//! to the memory the kernel gave it.
//!
//! Without one, a device can write any byte of memory, and its driver -
//! a program in ring 3, which the kernel otherwise confines - can make
//! it: hand it any address as a buffer. K77 switches a device's DMA off
//! when its driver dies; this confines it while the driver runs.
//!
//! How (kernel64::vtd has the hardware's shape): every function the
//! kernel hands out (devices.rs) gets a domain of its own - a context
//! entry and its own second-level page tables, empty. What the device
//! may reach is put in them as it is given out:
//!
//!   - its DMA memory (`Device::dma`, abi::device::DMA), mapped one to
//!     one: the address its driver is told is the physical one, with an
//!     IOMMU or without, so no driver changes;
//!   - memory of the driver's own that it maps for the device (K80,
//!     abi::device::DMA_MAP), at an address of the device's own, taken
//!     from a window, until the mapping's handle is closed;
//!   - what the firmware says the device's own firmware uses (RMRR),
//!     one to one.
//!
//! Everything else the device writes or reads is refused, and the
//! refusal said on the log: the unit raises its fault interrupt
//! (FAULT_VECTOR), and `faults` reads its records.
//!
//! Only machines with one remapping unit (QEMU's `-device intel-iommu`,
//! many PCs) are handled; with more, or none,
//! devices reach all of memory as before, and the boot log says so.
//!
//! Interrupt remapping (when the unit has it, and `intremap=off` is not
//! on the command line): without it a device's MSI may name any vector
//! on any CPU - a device can raise another's interrupts, or the kernel's
//! own. With it every message names an entry in the unit's table, and
//! the entry names the one requester that may use it (SVT): a device
//! raises only the interrupts given to it. Set up at boot by
//! `platform::remap_interrupts` - the I/O APIC's inputs routed so far
//! given entries and rewritten, then remapping on - before any device
//! has been given a message; from then on every message
//! (`controller::message`) and every input routed (`IoApic::route`)
//! gets an entry first. Compatibility-format interrupts are blocked
//! (CFI clear): an old-style message is refused and said. Needs queued
//! invalidation, which then also does the context and IOTLB
//! invalidations (the registers may no longer be used once it is on).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::acpi::Acpi;
use kernel64::memory::addr::{phys_to_virt, PhysAddr};
use kernel64::pci::Address;
use kernel64::vtd::{self, reg, Access, Dmar, Fault, Source, Window};

use crate::irqlock::IrqLock;
use crate::mm;

/// Where programs' memory goes in a device's addresses (K80): from
/// 16 MiB - above anything an ISA-era limit reaches - up to 4 GiB, so
/// that a device that can make only 32-bit addresses reaches it too.
/// The device's own DMA memory, mapped one to one, is taken out of it.
const WINDOW: (u64, u64) = (0x100_0000, 0x1_0000_0000);

/// One function's domain: its top table, the window. (Its number is in
/// its context entry, and needed nowhere else.)
struct Domain {
    address: Address,
    top: u64,
    window: Window,
}

struct Unit {
    /// The registers, mapped.
    base: u64,
    cap: u64,
    ecap: u64,
    /// The page tables' depth: 4 (48-bit addresses) or 3 (39-bit).
    levels: u32,
    root: u64,
    domains: Vec<Domain>,
    /// RMRRs: (bus, device, function, start, end inclusive).
    reserved: Vec<(u8, u8, u8, u64, u64)>,
    on: bool,
    /// The I/O APICs the DMAR names: (id, requester id).
    io_apics: Vec<(u8, u16)>,
    /// Queued invalidation, once on: the queue's page, the next free
    /// descriptor, and the word a wait descriptor writes.
    queue: Option<(u64, u32, u64)>,
    /// The interrupt remapping table (physical), once made, and the
    /// entries given out, by index.
    interrupt_table: u64,
    interrupt_entries: Vec<[u64; 2]>,
    /// Each PCI function's interrupt source, by requester id: its own,
    /// or the alias a bridge to conventional PCI gives it.
    sources: Vec<(u16, Source)>,
}

static UNIT: IrqLock<Option<Unit>> = IrqLock::new(None);
/// `intremap=off` on the command line: interrupt remapping not used,
/// for diagnosing (an interrupt that does not arrive with it on).
static INTREMAP_OFF: AtomicBool = AtomicBool::new(false);
/// Interrupt remapping is on: messages and I/O APIC inputs name
/// entries of the unit's table.
static REMAPPING: AtomicBool = AtomicBool::new(false);
/// The unit's registers, for the fault interrupt, which takes no lock.
static REGISTERS: AtomicU64 = AtomicU64::new(0);
static CAP: AtomicU64 = AtomicU64::new(0);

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

/// A zeroed page for a table: the unit's, for good (or until the
/// domain's tables go, which they never do: a function keeps its
/// domain while the machine runs).
fn table_page() -> Option<u64> {
    let frame = mm::with_frames(|frames| frames.allocate())?;
    // SAFETY: a fresh frame, through the direct map.
    unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0, 4096) };
    Some(frame.as_u64())
}

fn entries(table: u64) -> *mut u64 {
    phys_to_virt(PhysAddr::new(table)).as_mut_ptr::<u64>()
}

/// The unit's tables, in the kernel's frames, for vtd::map_page.
struct Frames;

impl vtd::Tables for Frames {
    fn read(&self, table: u64, index: usize) -> u64 {
        // SAFETY: an entry of a table page of the unit's (index < 512).
        unsafe { entries(table).add(index).read_volatile() }
    }
    fn write(&mut self, table: u64, index: usize, value: u64) {
        // SAFETY: as above.
        unsafe { entries(table).add(index).write_volatile(value) }
    }
    fn new_table(&mut self) -> Option<u64> {
        table_page()
    }
}

impl Unit {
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
    fn invalidate(&mut self) {
        if !reg::coherent(self.ecap) {
            // SAFETY: wbinvd writes back and drops every cache line;
            // nothing is lost, only slow - and table changes are rare.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        if reg::needs_write_buffer_flush(self.cap) {
            self.command(reg::WRITE_BUFFER, 0);
            until(|| read32(self.base, reg::STATUS) & reg::WRITE_BUFFER == 0);
        }
        if self.queue.is_some() {
            // Queued invalidation on: the registers may not be used.
            if !self.submit(&[vtd::queue::context_all(), vtd::queue::iotlb_all()]) {
                kprintln!("[iommu] the unit did not confirm an invalidation");
            }
            return;
        }
        write64(self.base, reg::CONTEXT_COMMAND, reg::CONTEXT_INVALIDATE_ALL);
        until(|| read64(self.base, reg::CONTEXT_COMMAND) & (1 << 63) == 0);
        let iotlb = reg::iotlb(self.ecap) + 8;
        write64(self.base, iotlb, reg::IOTLB_INVALIDATE_ALL);
        until(|| read64(self.base, iotlb) & reg::IOTLB_BUSY == 0);
    }

    /// Puts `descriptors` on the invalidation queue, then a wait, and
    /// waits for the unit to have done them. False if it did not.
    fn submit(&mut self, descriptors: &[[u64; 2]]) -> bool {
        let Some((queue, mut tail, status)) = self.queue else { return false };
        // SAFETY: the status word, the unit's page, written by the wait.
        unsafe { (phys_to_virt(PhysAddr::new(status)).as_mut_ptr::<u32>()).write_volatile(0) };
        for descriptor in descriptors.iter().chain(core::iter::once(&vtd::queue::wait(status, 1))) {
            let slot = (vtd::queue::tail(tail) / 8) as usize;
            // SAFETY: a descriptor of the queue (its page, 256 of them).
            unsafe {
                entries(queue).add(slot).write_volatile(descriptor[0]);
                entries(queue).add(slot + 1).write_volatile(descriptor[1]);
            }
            tail = (tail + 1) % vtd::queue::ENTRIES;
        }
        self.queue = Some((queue, tail, status));
        if !reg::coherent(self.ecap) {
            // SAFETY: as in `invalidate`.
            unsafe { core::arch::asm!("wbinvd", options(nostack)) };
        }
        write64(self.base, reg::QUEUE_TAIL, vtd::queue::tail(tail));
        // SAFETY: as above.
        until(|| unsafe { (phys_to_virt(PhysAddr::new(status)).as_ptr::<u32>()).read_volatile() } == 1)
    }

    fn domain(&mut self, address: Address) -> Option<&mut Domain> {
        self.domains.iter_mut().find(|d| d.address == address)
    }

    /// Maps `pages` pages at `at` in `top`'s tables to `physical` on,
    /// giving the device `access` (vtd::map_page; host-tested there).
    fn map(&self, top: u64, at: u64, physical: u64, pages: u64, access: Access) -> bool {
        (0..pages).all(|n| vtd::map_page(&mut Frames, top, self.levels, at + n * 4096, physical + n * 4096, access))
    }

    /// Takes `pages` pages at `at` out of `top`'s tables. (The tables
    /// left empty stay, for the next mapping there.)
    fn unmap(&self, top: u64, at: u64, pages: u64) {
        for n in 0..pages {
            let virt = at + n * 4096;
            let mut table = top;
            let mut present = true;
            for level in (2..=self.levels).rev() {
                // SAFETY: an entry of a table page of this unit's.
                let value = unsafe { entries(table).add(vtd::index(virt, level)).read_volatile() };
                if value & 3 == 0 {
                    present = false;
                    break;
                }
                table = value & vtd::ENTRY_ADDRESS;
            }
            if present {
                // SAFETY: as above.
                unsafe { entries(table).add(vtd::index(virt, 1)).write_volatile(0) };
            }
        }
    }
}

/// What `init` found, for the boot log.
pub enum Found {
    Nothing,
    /// A DMAR the kernel cannot use, and why.
    Unused(&'static str),
    /// One unit: where, its version, the page tables' depth, domains.
    Unit { registers: u64, version: u32, levels: u32, domains: u32 },
}

/// Reads the DMAR and sets the unit up, translation still off: devices
/// are given domains (`attach`) as they are found, and then `enable`.
pub fn init(rsdp: u64) -> Found {
    let memory = mm::DirectMap;
    let Ok(table) = Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"DMAR")) else {
        return Found::Nothing;
    };
    let dmar = match Dmar::parse(&table) {
        Ok(dmar) => dmar,
        Err(_) => return Found::Unused("its DMAR table is malformed"),
    };
    for unit in &dmar.units {
        kprintln!(
            "[iommu] DMAR: a remapping unit at {:#x}, segment {}, for {}",
            unit.registers,
            unit.segment,
            if unit.all { alloc::format!("every function ({} named)", unit.scope.len()) } else { alloc::format!("{} named function(s)", unit.scope.len()) }
        );
    }
    let [unit] = dmar.units.as_slice() else {
        return Found::Unused("more than one remapping unit");
    };
    // One unit: every function gets a domain in it, named in its scope
    // or not. QEMU 10's names each function on the bus rather than
    // saying "all" (bug 1); a function in no unit's scope never reaches
    // the unit, and its context entry is simply never read.
    if unit.segment != 0 {
        return Found::Unused("its remapping unit is not for segment 0");
    }
    let base = mm::map_mmio(unit.registers, 4096);
    let (version, cap, ecap) = (read32(base, reg::VERSION), read64(base, reg::CAPABILITY), read64(base, reg::EXTENDED));
    let levels = if reg::walks(cap, 4) {
        4
    } else if reg::walks(cap, 3) {
        3
    } else {
        return Found::Unused("it walks neither 3- nor 4-level tables");
    };
    let Some(root) = table_page() else { return Found::Unused("no memory for its tables") };
    let io_apics = unit.io_apics.clone();
    let mut unit = Unit {
        base,
        cap,
        ecap,
        levels,
        root,
        domains: Vec::new(),
        reserved: dmar.reserved,
        on: false,
        io_apics,
        queue: None,
        interrupt_table: 0,
        interrupt_entries: Vec::new(),
        sources: Vec::new(),
    };
    // Off, if the firmware left it on, before the tables change.
    if read32(base, reg::STATUS) & reg::TRANSLATION != 0 {
        let status = read32(base, reg::STATUS);
        write32(base, reg::COMMAND, reg::command_from(status, 0) & !reg::TRANSLATION);
        until(|| read32(base, reg::STATUS) & reg::TRANSLATION == 0);
    }
    write64(base, reg::ROOT_TABLE, root);
    if !unit.command(reg::ROOT_POINTER, reg::ROOT_POINTER) {
        return Found::Unused("it did not take the root table");
    }
    unit.invalidate();
    REGISTERS.store(base, Ordering::Relaxed);
    CAP.store(cap, Ordering::Relaxed);
    let found = Found::Unit { registers: dmar.units[0].registers, version, levels, domains: reg::domains(cap) };
    *UNIT.lock() = Some(unit);
    found
}

/// Gives function `address` a domain of its own, empty: from `enable`
/// on it reaches nothing until memory is mapped for it (`map_own`,
/// `map`). With its RMRR memory, if the firmware names any. Nothing
/// without a unit; false if the unit has no domain or memory left.
pub fn attach(address: Address) -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return true };
    if unit.domain(address).is_some() {
        return true;
    }
    // Domain 0 is reserved when the unit caches non-present entries
    // (CM); never used, simply.
    let id = unit.domains.len() as u32 + 1;
    if id >= reg::domains(unit.cap) {
        return false;
    }
    let Some(top) = table_page() else { return false };
    // The bus's context table, made the first time.
    let root = entries(unit.root).wrapping_add(2 * usize::from(address.bus));
    // SAFETY: the root table's entry for this bus (256 of 2 words).
    let mut context = unsafe { root.read_volatile() } & vtd::ENTRY_ADDRESS;
    if context == 0 {
        let Some(page) = table_page() else { return false };
        let entry = vtd::root_entry(page);
        // SAFETY: as above.
        unsafe {
            root.add(1).write_volatile(entry[1]);
            root.write_volatile(entry[0]);
        }
        context = page;
    }
    let slot = usize::from(address.device) << 3 | usize::from(address.function);
    let entry = vtd::context_entry(top, unit.levels, id as u16);
    let at = entries(context).wrapping_add(2 * slot);
    // SAFETY: the context table's entry for this function; the high
    // word first, the present bit (low word) last.
    unsafe {
        at.add(1).write_volatile(entry[1]);
        at.write_volatile(entry[0]);
    }
    let mut domain = Domain { address, top, window: Window::new(WINDOW.0, WINDOW.1) };
    let reserved: Vec<(u64, u64)> = unit
        .reserved
        .iter()
        .filter(|r| (r.0, r.1, r.2) == (address.bus, address.device, address.function))
        .map(|r| (r.3 & !0xFFF, (r.4 | 0xFFF) + 1))
        .collect();
    for (start, end) in reserved {
        unit.map(top, start, start, (end - start) / 4096, Access::Both);
        domain.window.remove(start, end);
    }
    unit.domains.push(domain);
    if unit.on {
        unit.invalidate();
    }
    true
}

/// Function `address`'s own DMA memory (`Device::dma`): mapped one to
/// one, for good.
pub fn map_own(address: Address, physical: u64, pages: u64) -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return true };
    let Some(domain) = unit.domains.iter_mut().find(|d| d.address == address) else { return false };
    domain.window.remove(physical, physical + pages * 4096);
    let top = domain.top;
    let mapped = unit.map(top, physical, physical, pages, Access::Both);
    if unit.on {
        unit.invalidate();
    }
    mapped
}

/// Memory of a program's for function `address` (K80): its `frames`,
/// in order, at an address of the device's own below `limit`, taken
/// from its window, with `access`: Access::Read leaves the write bit
/// out of every page's entry, so the device's writes there are refused
/// and reported. None without a unit (nothing to confine with), or
/// with no room. (Any other IOMMU added here must express Read as
/// well, or refuse it: DMA_MAP's read-only mapping is given to a driver
/// that holds the memory with READ only.)
pub fn map(address: Address, frames: &[PhysAddr], limit: u64, access: Access) -> Option<u64> {
    let mut held = UNIT.lock();
    let unit = held.as_mut()?;
    let levels = unit.levels;
    let domain = unit.domains.iter_mut().find(|d| d.address == address)?;
    let pages = frames.len() as u64;
    let at = domain.window.take(pages, limit.min(1 << (12 + 9 * levels)))?;
    let top = domain.top;
    let mut mapped = true;
    for (n, frame) in frames.iter().enumerate() {
        mapped &= unit.map(top, at + n as u64 * 4096, frame.as_u64(), 1, access);
    }
    if !mapped {
        unit.unmap(top, at, pages);
        if let Some(domain) = unit.domain(address) {
            domain.window.give(at, pages);
        }
        return None;
    }
    if unit.on {
        unit.invalidate();
    }
    Some(at)
}

/// Takes back what `map` gave: the device reaches those pages no more
/// once this returns (its cached translations dropped, its writes in
/// flight drained - IOTLB_INVALIDATE_ALL asks for both).
pub fn unmap(address: Address, at: u64, pages: u64) {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return };
    let Some(top) = unit.domain(address).map(|d| d.top) else { return };
    unit.unmap(top, at, pages);
    unit.invalidate();
    if let Some(domain) = unit.domain(address) {
        domain.window.give(at, pages);
    }
}

/// Translation on: from now on a device reaches only what is mapped for
/// it. The fault interrupt to the boot CPU's `vector`.
pub fn enable(apic: u8, vector: u8) -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return false };
    let (address, data) = kernel64::pci::msi_message(apic, vector);
    write32(unit.base, 0x3C, data); // FEDATA
    write32(unit.base, 0x40, address as u32); // FEADDR
    write32(unit.base, 0x44, (address >> 32) as u32); // FEUADDR
    write32(unit.base, reg::FAULT_CONTROL, 0); // IM off: faults interrupt
    unit.invalidate();
    unit.on = unit.command(reg::TRANSLATION, reg::TRANSLATION);
    unit.on
}

/// `intremap=off` was on the command line.
pub fn intremap_off() {
    INTREMAP_OFF.store(true, Ordering::Relaxed);
}

/// Interrupt remapping is on.
pub fn remapping() -> bool {
    REMAPPING.load(Ordering::Relaxed)
}

/// The requester id I/O APIC `id`'s messages carry, as the DMAR says.
pub fn io_apic_source(id: u8) -> Option<Source> {
    UNIT.lock().as_ref()?.io_apics.iter().find(|&&(i, _)| i == id).map(|&(_, source)| Source::Exact(source))
}

/// Where the function with requester id `requester` sends its messages
/// from, as the walk at boot found (`pci::interrupt_source`). None for
/// a function the walk did not see.
pub fn device_source(requester: u16) -> Option<Source> {
    UNIT.lock().as_ref()?.sources.iter().find(|&&(r, _)| r == requester).map(|&(_, source)| source)
}

/// Readies interrupt remapping, still off: checks the unit can do it
/// and every I/O APIC (`io_apics`, their ids) is named, then switches
/// queued invalidation on and gives the unit its (empty) table. Why
/// not, if not - and then nothing has changed.
pub fn prepare_remapping(io_apics: &[u8], sources: Vec<(u16, Source)>) -> Result<(), &'static str> {
    let mut held = UNIT.lock();
    let unit = held.as_mut().ok_or("no IOMMU in use")?;
    if INTREMAP_OFF.load(Ordering::Relaxed) {
        return Err("intremap=off on the command line");
    }
    if !reg::remaps_interrupts(unit.ecap) {
        return Err("the unit cannot remap interrupts");
    }
    if !reg::queued(unit.ecap) {
        return Err("the unit has no queued invalidation");
    }
    if let Some(id) = io_apics.iter().find(|&&id| !unit.io_apics.iter().any(|&(i, _)| i == id)) {
        kprintln!("[iommu] the DMAR does not name I/O APIC {id}: its interrupts could not be given entries");
        return Err("the DMAR does not name every I/O APIC");
    }
    unit.sources = sources;
    let (Some(queue), Some(status), Some(table)) = (table_page(), table_page(), table_page()) else {
        return Err("no memory for its tables");
    };
    // Queued invalidation on: the tail at 0, the queue's address (QS 0,
    // one page), then QIE.
    write64(unit.base, reg::QUEUE_TAIL, 0);
    write64(unit.base, reg::QUEUE_ADDRESS, queue);
    if !unit.command(reg::QUEUED, reg::QUEUED) {
        return Err("it did not start its invalidation queue");
    }
    unit.queue = Some((queue, 0, status));
    // The table, empty: no entry present yet.
    write64(unit.base, reg::INTERRUPT_TABLE, vtd::interrupt_table(table));
    if !unit.command(reg::INTERRUPT_POINTER, reg::INTERRUPT_POINTER) {
        return Err("it did not take its interrupt table");
    }
    unit.interrupt_table = table;
    if !unit.submit(&[vtd::queue::interrupt_entries()]) {
        return Err("it did not do its first invalidation");
    }
    Ok(())
}

/// An entry in the remapping table for interrupts from requester
/// `source` to `vector` on the CPU whose APIC id is `apic`: its index -
/// the same one again for the same interrupt (a driver started again).
/// None before `prepare_remapping`, or with the table full.
pub fn interrupt_entry(source: Source, apic: u8, vector: u8, level: bool) -> Option<u16> {
    let mut held = UNIT.lock();
    let unit = held.as_mut()?;
    if unit.interrupt_table == 0 {
        return None;
    }
    let entry = vtd::interrupt_entry(apic, vector, level, source);
    if let Some(index) = unit.interrupt_entries.iter().position(|&e| e == entry) {
        return u16::try_from(index).ok();
    }
    let index = unit.interrupt_entries.len();
    if index >= 1 << vtd::INTERRUPT_ENTRIES_LOG2 {
        return None;
    }
    // SAFETY: entry `index` of the table's page (16 bytes each, 256):
    // the high half first, the low one - with the present bit - last.
    unsafe {
        entries(unit.interrupt_table).add(2 * index + 1).write_volatile(entry[1]);
        entries(unit.interrupt_table).add(2 * index).write_volatile(entry[0]);
    }
    unit.interrupt_entries.push(entry);
    // A cached "not present" for it forgotten.
    if !unit.submit(&[vtd::queue::interrupt_entries()]) {
        kprintln!("[iommu] the unit did not confirm a new interrupt entry");
    }
    u16::try_from(index).ok()
}

/// Interrupt remapping on (IRE), compatibility-format interrupts left
/// blocked (CFI clear). After `prepare_remapping`, and every source's
/// entry given; the caller rewrites the sources at once.
pub fn start_remapping() -> bool {
    let held = UNIT.lock();
    let Some(unit) = held.as_ref() else { return false };
    if unit.interrupt_table == 0 {
        return false;
    }
    let status = read32(unit.base, reg::STATUS);
    write32(unit.base, reg::COMMAND, reg::command_from(status, reg::INTERRUPT_REMAPPING) & !reg::COMPATIBILITY);
    let on = until(|| read32(unit.base, reg::STATUS) & reg::INTERRUPT_REMAPPING != 0);
    REMAPPING.store(on, Ordering::Relaxed);
    on
}

/// From the fault interrupt: each fault recorded, said, and cleared.
/// No lock: the registers alone.
pub fn faults() {
    let base = REGISTERS.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let (first, count) = reg::fault_records(CAP.load(Ordering::Relaxed));
    let status = read32(base, reg::FAULT_STATUS);
    let mut index = ((status >> 8) & 0xFF) as usize % count;
    if status & reg::FAULT_PENDING != 0 {
        for _ in 0..count {
            let at = first + 16 * index;
            let (low, high) = (read64(base, at), read64(base, at + 8));
            let Some(fault) = Fault::from_words(low, high) else { break };
            if let Some(entry) = fault.interrupt {
                // An interrupt refused (remapping on): who sent it, and
                // which entry it asked for - none for an old-style one.
                if fault.reason == 0x25 {
                    kprintln!(
                        "[iommu] refused: {:02x}:{:02x}.{} an interrupt - {} (reason {:#04x})",
                        fault.bus,
                        fault.device,
                        fault.function,
                        fault.why(),
                        fault.reason
                    );
                } else {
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
