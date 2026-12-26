//! AMD-Vi's units (K221): kernel64::amdvi has the hardware's shape,
//! this its registers, its command buffer and its event log.
//!
//! Each unit gets a device table of its own - all 65536 entries, 2 MiB,
//! every one "valid, reaching nothing" (`amdvi::BLOCKED`) until the
//! kernel attaches the function - a command buffer and an event log of
//! a page each. Changes to the tables are told by commands, and each
//! batch ends with COMPLETION_WAIT: the unit writes a number to a word
//! of the kernel's when every command before it is done, which the
//! kernel waits to see. Refusals are records in the event log, read at
//! each tick (`poll`).
//!
//! Interrupt remapping (K27, `amdvi-ir-1`): each device ID that sends
//! interrupts gets a table of its own (256 entries), named in the third
//! word of its device table entry; every other ID's interrupts are
//! aborted (IV set, IntCtl 00). An entry's index is the interrupt's
//! vector: a device's message (data bits 10:0) and an I/O APIC's
//! redirection entry (its vector field) then stay exactly what they
//! were without remapping - nothing is rewritten when it goes on, and
//! the I/O APIC's EOIs by vector still match - while an entry says the
//! one CPU and vector the interrupt may reach, and an index the device
//! was not given finds no entry. A device's table is made the first
//! time it is given an interrupt; the unit is told (the entry and the
//! table invalidated) once its commands run, at `enable`, and at once
//! after.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::acpi::Acpi;
use kernel64::amdvi::{self, command, device_id, reg, Event, Ivrs};
use kernel64::iotables::Format;
use kernel64::pci::Address;

use super::{table_page, table_pages, words, Claim, Unit, PAGE};
use crate::irqlock::IrqLock;
use crate::mm;
use kernel64::pci::Source;

/// Units whose event logs `poll` reads.
const MOST: usize = 4;
/// Each unit's registers and event log (physical), for `poll` (0:
/// none). Set once, before translation is on.
static REGISTERS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
static EVENTS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

/// Both rings are a page: 256 entries of 16 bytes.
const RING_ENTRIES_LOG2: u32 = 8;
const RING_BYTES: u64 = 16 << RING_ENTRIES_LOG2;

fn read64(base: u64, register: usize) -> u64 {
    // SAFETY: a register of the unit, inside its mapped 16 KiB.
    unsafe { ((base + register as u64) as *const u64).read_volatile() }
}

fn write64(base: u64, register: usize, value: u64) {
    // SAFETY: as `read64`.
    unsafe { ((base + register as u64) as *mut u64).write_volatile(value) }
}

/// A unit's command ring: shared by `Amd` (which the shared code holds,
/// under its lock) and interrupt remapping (`REMAP`), so a driver given
/// an interrupt does not wait on the DMA tables. Lock order: the shared
/// state's, then `REMAP`, then a ring's - never back.
struct Ring {
    base: u64,
    commands: u64,
    /// Where the next command goes (a byte offset into the ring).
    tail: u64,
    /// The word COMPLETION_WAIT writes, and the last number asked for.
    done: u64,
    sequence: u64,
    /// The unit reads its commands (from `enable`): before, nothing
    /// sent would be done, and waiting for it would time out.
    running: bool,
    /// It did not do what it was given (k221-rest-2's fifth review): a
    /// ring that never had room, or a completion wait that never came.
    /// Nothing more is put on its ring - commands behind ones it never
    /// read could lap them - and the shared code's DMA calls refuse it
    /// too (`Amd::flush` false, then `iommu::broke`).
    broken: bool,
}

static RINGS: [IrqLock<Option<Ring>>; MOST] = [const { IrqLock::new(None) }; MOST];

/// Interrupt remapping, per unit (by slot).
struct Remap {
    /// The device table (physical), where each ID's third word goes.
    table: u64,
    ranges: Vec<(u16, u16)>,
    /// The I/O APICs its IVHD names: (id, device ID).
    io_apics: Vec<(u8, u16)>,
    /// Device IDs given a table: (ID, the table, physical).
    tables: Vec<(u16, u64)>,
}

static REMAP: IrqLock<Vec<Remap>> = IrqLock::new(Vec::new());
/// Remapping prepared (`prepare_remapping`): the device table's third
/// words are the kernel's, and `attach` keeps them.
static PREPARED: AtomicBool = AtomicBool::new(false);
/// Remapping on: every device's interrupts through its table.
static REMAPPING: AtomicBool = AtomicBool::new(false);

struct Amd {
    base: u64,
    features: u64,
    /// The device table, 2 MiB.
    table: u64,
    /// Its index in `RINGS`, `REGISTERS`, `REMAP`.
    slot: usize,
    ranges: Vec<(u16, u16)>,
    reserved: Vec<(u16, u16, u64, u64)>,
    /// Device IDs attached: told to forget their entries when
    /// translation goes on.
    attached: Vec<u16>,
    on: bool,
    /// `enable`'s commands confirmed done: until then the unit may still
    /// act on what it read before (k221-rest-2's seventh review: devices
    /// it was never told of may DMA untranslated) - not `translating`.
    confirmed: bool,
}

impl Amd {
    /// False if it was not put on the ring (`Ring::send`).
    fn send(&mut self, command: [u64; 2]) -> bool {
        RINGS[self.slot].lock().as_mut().is_some_and(|ring| ring.send(&[command]))
    }

    fn wait(&mut self) -> bool {
        RINGS[self.slot].lock().as_mut().is_some_and(Ring::wait)
    }

    /// Whether its ring is broken (`Ring::broken`).
    fn is_broken(&self) -> bool {
        RINGS[self.slot].lock().as_ref().is_some_and(|ring| ring.broken)
    }
}

impl Ring {
    /// `commands` into the ring, once it has room for them all: the
    /// unit reads from the head, and the tail never passes it
    /// (`amdvi::ring::room`, k221-rest-2's fifth review: the wait for
    /// room was not checked, and a full ring then looked empty). False,
    /// nothing written, on a broken unit or one that never made room -
    /// which is broken from then on.
    fn send(&mut self, commands: &[[u64; 2]]) -> bool {
        if self.broken {
            return false;
        }
        let (base, tail, needed) = (self.base, self.tail, commands.len() as u64);
        if !until(|| amdvi::ring::room(read64(base, reg::COMMAND_HEAD), tail, RING_BYTES) >= needed) {
            self.broke();
            return false;
        }
        for command in commands {
            let at = self.commands + self.tail;
            // SAFETY: an entry of the unit's command ring, through the direct map.
            unsafe {
                words(at).write_volatile(command[0]);
                words(at).add(1).write_volatile(command[1]);
            }
            self.tail = (self.tail + 16) % RING_BYTES;
        }
        write64(self.base, reg::COMMAND_TAIL, self.tail);
        true
    }

    /// Everything sent before is done: COMPLETION_WAIT, its word
    /// waited for. False if the unit never wrote it (it is off, or
    /// broken) - broken from then on.
    fn wait(&mut self) -> bool {
        self.sequence += 1;
        let (done, sequence) = (self.done, self.sequence);
        if !self.send(&[command::completion_wait(done, sequence)]) {
            return false;
        }
        // SAFETY: the kernel's own word, which the unit writes.
        let done = until(|| unsafe { words(done).read_volatile() } == sequence);
        if !done {
            self.broke();
        }
        done
    }

    /// Broken from now on, said once.
    fn broke(&mut self) {
        if !self.broken {
            self.broken = true;
            kprintln!("[iommu] the AMD-Vi unit at {:#x} did not do what it was given: nothing more is put on its ring", self.base);
        }
    }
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

fn id(address: Address) -> u16 {
    device_id(address.bus, address.device, address.function)
}

impl Unit for Amd {
    fn format(&self) -> Format {
        Format::Amd
    }
    fn levels(&self) -> u32 {
        4
    }
    fn coherent(&self) -> bool {
        // A PC's IOMMU sees the caches: its walks are snooped.
        true
    }
    fn claims(&self, address: Address) -> Claim {
        let id = id(address);
        if self.ranges.iter().any(|&(first, last)| (first..=last).contains(&id)) {
            Claim::All
        } else {
            Claim::No
        }
    }
    fn domains(&self) -> u32 {
        1 << 16
    }

    fn attach(&mut self, address: Address, domain: u16, top: u64) -> bool {
        let id = id(address);
        let mut entry = amdvi::device_entry(top, 4, domain);
        // Its interrupts' word kept (interrupt remapping's, if prepared:
        // its table or "aborted"); `REMAP` held, so that a table given
        // to it meanwhile is not lost.
        let _remap = REMAP.lock();
        // A broken unit is given nothing more (k221-rest-2's fifth
        // review): an entry it is not told of may stay cached as it was.
        if self.is_broken() {
            return false;
        }
        if PREPARED.load(Ordering::Relaxed) {
            // SAFETY: the third word of the ID's entry, through the direct map.
            entry[2] = unsafe { words(self.table + 32 * u64::from(id)).add(2).read_volatile() };
        }
        super::write_entry(self.table + 32 * u64::from(id), &entry, true);
        self.attached.push(id);
        // Not confirmed (k221-rest-2's fifth review: the wait's answer
        // was dropped): false, and the shared code forgets the domain.
        // Its tables are never freed, so the entry the unit may hold
        // still points at tables, which map only the reserved memory.
        if self.on {
            return self.send(command::device(id)) && self.wait();
        }
        true
    }

    fn reserved(&self, address: Address) -> Vec<(u64, u64)> {
        let id = id(address);
        self.reserved.iter().filter(|r| (r.0..=r.1).contains(&id)).map(|r| (r.2, r.3)).collect()
    }

    fn flush(&mut self, _address: Address, domain: u16) -> bool {
        if !self.on {
            return true;
        }
        self.send(command::pages(domain)) && self.wait()
    }

    fn enable(&mut self) -> bool {
        write64(self.base, reg::CONTROL, reg::ENABLE | reg::EVENT_LOG_ON | reg::COMMANDS_ON);
        self.on = true;
        if let Some(ring) = RINGS[self.slot].lock().as_mut() {
            ring.running = true;
        }
        // Whatever the unit read before (the firmware's tables, if it
        // had it on) forgotten: all at once if it can. And each entry
        // the kernel wrote told of, whether or not: a unit may act on an
        // entry only when told of it - QEMU 10's switches a device from
        // untranslated to translated then, and not on INVALIDATE_ALL
        // (bug 3 of iommu-2).
        if reg::invalidates_all(self.features) {
            self.send(command::ALL);
        }
        for n in 0..self.attached.len() {
            let id = self.attached[n];
            self.send(command::device(id));
        }
        if !reg::invalidates_all(self.features) {
            for domain in 1..=self.attached.len() as u16 {
                self.send(command::pages(domain));
            }
        }
        // The interrupt tables given before the commands ran (the I/O
        // APIC's, the first devices'), told of.
        let ids: Vec<u16> = REMAP.lock().get(self.slot).map(|r| r.tables.iter().map(|&(id, _)| id).collect()).unwrap_or_default();
        for id in ids {
            self.send(command::device(id));
            self.send(command::interrupt_table(id));
        }
        // `on` stays true whatever the wait says (k221-rest-2's sixth
        // review): ENABLE is written, the unit translates, and its
        // devices reach only their tables. Not confirmed, the ring is
        // broken - every later command refused - and the shared code
        // marks the unit broken from this false (`iommu::enable`).
        self.confirmed = self.wait();
        self.confirmed
    }

    fn translating(&self) -> bool {
        self.on && self.confirmed
    }

    fn broken(&self) -> bool {
        self.is_broken()
    }
}

/// The IVRS's units, set up, translation off. None if there is no IVRS.
pub(super) fn find(rsdp: u64) -> Option<Result<super::Units, &'static str>> {
    let memory = mm::DirectMap;
    let table = Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"IVRS")).ok()?;
    let ivrs = match Ivrs::parse(&table) {
        Ok(ivrs) => ivrs,
        Err(_) => return Some(Err("its IVRS table is malformed")),
    };
    let mut units: Vec<Box<dyn Unit>> = Vec::new();
    let mut lines = Vec::new();
    // Units that could not be started, after the others (their slots
    // are the started ones'): their devices are refused, not let
    // through (`iommu::Dead`, k221-rest-2's seventh review).
    let mut dead: Vec<Box<dyn Unit>> = Vec::new();
    let dead_unit = |ranges: Vec<(u16, u16)>| -> Box<dyn Unit> {
        Box::new(super::Dead {
            format: Format::Amd,
            claims: Box::new(move |address| if ranges.iter().any(|&(first, last)| (first..=last).contains(&id(address))) { Claim::All } else { Claim::No }),
        })
    };
    for unit in &ivrs.units {
        if unit.segment != 0 {
            kprintln!("[iommu] the AMD-Vi unit at {:#x} is not for segment 0: its devices reach all of memory", unit.registers);
            continue;
        }
        if units.len() == MOST {
            kprintln!("[iommu] more than {MOST} AMD-Vi units: the one at {:#x} is not used - its devices may not master the bus", unit.registers);
            dead.push(dead_unit(unit.ranges.clone()));
            continue;
        }
        match start(unit, &ivrs, units.len()) {
            Ok((amd, line)) => {
                units.push(Box::new(amd));
                lines.push(line);
            }
            Err(why) => {
                kprintln!("[iommu] the AMD-Vi unit at {:#x} is not used - {why}: its devices may not master the bus", unit.registers);
                dead.push(dead_unit(unit.ranges.clone()));
            }
        }
    }
    if units.is_empty() && dead.is_empty() {
        return Some(Err("no AMD-Vi unit it can use"));
    }
    units.extend(dead);
    Some(Ok((units, lines)))
}

fn start(unit: &amdvi::Unit, ivrs: &Ivrs, slot: usize) -> Result<(Amd, String), &'static str> {
    let base = mm::try_map_mmio(unit.registers, reg::SIZE).ok_or("its registers are past this machine's addresses")?;
    // Off, if the firmware left it on, before the tables change.
    write64(base, reg::CONTROL, 0);
    let features = read64(base, reg::EXTENDED_FEATURES);
    let table = table_pages(amdvi::DEVICE_TABLE_PAGES, true).ok_or("no memory for its device table")?;
    // Every device reaches nothing, until it is attached.
    for n in 0..(amdvi::DEVICE_TABLE_PAGES * PAGE / 32) {
        // SAFETY: the device table's entries, through the direct map.
        unsafe { words(table + 32 * n).write_volatile(amdvi::BLOCKED[0]) };
    }
    let commands = table_page(true).ok_or("no memory for its command buffer")?;
    let events = table_page(true).ok_or("no memory for its event log")?;
    let done = table_page(true).ok_or("no memory")?;
    write64(base, reg::DEVICE_TABLE, reg::device_table(table, amdvi::DEVICE_TABLE_PAGES));
    write64(base, reg::COMMAND_BUFFER, reg::ring(commands, RING_ENTRIES_LOG2));
    write64(base, reg::EVENT_LOG, reg::ring(events, RING_ENTRIES_LOG2));
    for register in [reg::COMMAND_HEAD, reg::COMMAND_TAIL, reg::EVENT_HEAD, reg::EVENT_TAIL] {
        write64(base, register, 0);
    }
    write64(base, reg::STATUS, reg::EVENT_OVERFLOW);
    REGISTERS[slot].store(base, Ordering::Relaxed);
    EVENTS[slot].store(events, Ordering::Release);
    *RINGS[slot].lock() = Some(Ring { base, commands, tail: 0, done, sequence: 0, running: false, broken: false });
    {
        let mut remaps = REMAP.lock();
        remaps.truncate(slot);
        remaps.push(Remap { table, ranges: unit.ranges.clone(), io_apics: unit.io_apics.clone(), tables: Vec::new() });
    }
    let amd = Amd {
        base,
        features,
        table,
        slot,
        ranges: unit.ranges.clone(),
        reserved: ivrs.reserved.clone(),
        attached: Vec::new(),
        on: false,
        confirmed: false,
    };
    let line = alloc::format!("AMD-Vi at {:#x}: 4-level tables, 65536 domains, device {}", unit.registers, Address::from_requester(unit.id));
    Ok((amd, line))
}

/// The event logs read: each record said, and the head moved past it.
pub(super) fn poll() {
    for slot in 0..MOST {
        let base = REGISTERS[slot].load(Ordering::Relaxed);
        if base == 0 {
            continue;
        }
        let ring = EVENTS[slot].load(Ordering::Acquire);
        let mut head = read64(base, reg::EVENT_HEAD) % RING_BYTES;
        let tail = read64(base, reg::EVENT_TAIL) % RING_BYTES;
        while head != tail {
            // SAFETY: a record of the unit's event log, through the direct map.
            let (low, high) = unsafe { (words(ring + head).read_volatile(), words(ring + head).add(1).read_volatile()) };
            let event = Event::from_words(low, high);
            if event.interrupt() {
                if super::may_say() {
                    kprintln!("[iommu] refused: {} an interrupt ({:#x}) - {}", Address::from_requester(event.id), event.address, event.why());
                }
                head = (head + 16) % RING_BYTES;
                continue;
            }
            let write = if event.code == 2 { event.write() } else { None };
            super::say_refused(Address::from_requester(event.id), write, event.address & !(PAGE - 1), event.why());
            head = (head + 16) % RING_BYTES;
        }
        write64(base, reg::EVENT_HEAD, head);
        if read64(base, reg::STATUS) & reg::EVENT_OVERFLOW != 0 {
            kprintln!("[iommu] more events than its log: some not said");
            write64(base, reg::STATUS, reg::EVENT_OVERFLOW);
        }
    }
}

use amdvi::source_id;

/// Which unit's IDs hold `id`.
fn unit_of(remaps: &[Remap], id: u16) -> Option<usize> {
    remaps.iter().position(|r| r.ranges.iter().any(|&(first, last)| (first..=last).contains(&id)))
}

/// AMD-Vi units are in use (their remapping is the one to prepare).
pub(super) fn in_use() -> bool {
    !REMAP.lock().is_empty()
}

/// Interrupt remapping is on.
pub(super) fn remapping() -> bool {
    REMAPPING.load(Ordering::Relaxed)
}

/// The device ID I/O APIC `id`'s messages carry, as an IVHD says.
pub(super) fn io_apic_source(id: u8) -> Option<Source> {
    REMAP.lock().iter().flat_map(|r| r.io_apics.iter()).find(|&&(i, _)| i == id).map(|&(_, device)| Source::Exact(device))
}

/// Readies remapping: every I/O APIC (`io_apics`, ids) named by a unit,
/// every device (`sources`) in a unit's IDs - else why not, and nothing
/// changed. Then every ID's interrupts aborted (IV set, no table) until
/// it is given a table. (The unit has no switch for remapping, and no
/// bit saying it can: a unit that cannot ignores IV, and since the
/// indices are the vectors, its interrupts arrive as before - the IVHD
/// naming the I/O APICs is taken as the sign it can.)
pub(super) fn prepare_remapping(io_apics: &[u8], sources: &[(u16, Source)]) -> Result<(), &'static str> {
    let remaps = REMAP.lock();
    if remaps.is_empty() {
        return Err("no AMD-Vi unit in use");
    }
    if remaps.iter().all(|r| r.io_apics.is_empty()) {
        return Err("its IVRS names no I/O APIC (no interrupt remapping)");
    }
    if let Some(id) = io_apics.iter().find(|&&id| !remaps.iter().any(|r| r.io_apics.iter().any(|&(i, _)| i == id))) {
        kprintln!("[iommu] no IVHD names I/O APIC {id}: its interrupts could not be given entries");
        return Err("the IVRS does not name every I/O APIC");
    }
    if let Some(&(requester, source)) = sources.iter().find(|&&(_, source)| unit_of(&remaps, source_id(source)).is_none()) {
        kprintln!("[iommu] {requester:#06x}: no AMD-Vi unit has its ID ({source:?}): its interrupts could not be given entries");
        return Err("a device has no unit");
    }
    for remap in remaps.iter() {
        for n in 0..(amdvi::DEVICE_TABLE_PAGES * PAGE / 32) {
            // SAFETY: the third word of each entry of the unit's device
            // table: IV, IntCtl 00 - fixed interrupts aborted.
            unsafe { words(remap.table + 32 * n).add(2).write_volatile(1) };
        }
    }
    PREPARED.store(true, Ordering::Relaxed);
    Ok(())
}

/// An entry for interrupts from `source` (or I/O APIC `io_apic`) to
/// `vector` on the CPU whose APIC id is `apic`, in the table of the ID
/// they carry, made the first time: its index, which is the vector. None
/// before `prepare_remapping`, with no unit for the ID, or with the
/// vector's entry already another CPU's.
pub(super) fn interrupt_entry(io_apic: Option<u8>, source: Source, apic: u8, vector: u8) -> Option<u16> {
    if !PREPARED.load(Ordering::Relaxed) {
        return None;
    }
    let mut remaps = REMAP.lock();
    // An I/O APIC's unit is the one whose IVHD names it (a special
    // entry); its ID need not be among the unit's devices. QEMU lists
    // each PCI function by itself and the I/O APIC, 00:14.0, only there:
    // looked up among the devices, it had no unit, and remapping was
    // given up (iommu64-amd-test, night-b19).
    let (unit, id) = match io_apic {
        Some(io) => remaps.iter().enumerate().find_map(|(unit, r)| r.io_apics.iter().find(|&&(i, _)| i == io).map(|&(_, id)| (unit, id)))?,
        None => {
            let id = source_id(source);
            (unit_of(&remaps, id)?, id)
        }
    };
    let remap = &mut remaps[unit];
    let (table, new) = match remap.tables.iter().find(|&&(i, _)| i == id) {
        Some(&(_, table)) => (table, false),
        None => {
            let table = table_page(true)?;
            remap.tables.push((id, table));
            (table, true)
        }
    };
    let entry = amdvi::interrupt_entry(apic, vector);
    // SAFETY: entry `vector` of the ID's table (a page; 256 of 4 bytes).
    let slot = unsafe { (words(table) as *mut u32).add(usize::from(vector)) };
    // SAFETY: as above.
    let old = unsafe { slot.read_volatile() };
    if old == entry {
        return Some(u16::from(vector));
    }
    if old != 0 {
        kprintln!("[iommu] {}: vector {vector} is already another CPU's in its interrupt table", Address::from_requester(id));
        return None;
    }
    // SAFETY: as above.
    unsafe { slot.write_volatile(entry) };
    if new {
        // SAFETY: the third word of the ID's device table entry.
        unsafe { words(remap.table + 32 * u64::from(id)).add(2).write_volatile(amdvi::interrupt_word(table)) };
    }
    if let Some(ring) = RINGS[unit].lock().as_mut().filter(|ring| ring.running) {
        // Told, and confirmed, or the entry is not given (k221-rest-2's
        // fifth review: a broken unit was given more, and an entry it
        // never confirmed was handed out as if it had). The entry is
        // cleared again, so that asking again does not find it there
        // and take it for confirmed.
        let sent = if new { ring.send(&[command::device(id), command::interrupt_table(id)]) } else { ring.send(&[command::interrupt_table(id)]) };
        if !(sent && ring.wait()) {
            // SAFETY: as above.
            unsafe { slot.write_volatile(0) };
            kprintln!("[iommu] the AMD-Vi unit did not confirm a new interrupt entry: not given");
            return None;
        }
    }
    Some(u16::from(vector))
}

/// Every entry of every ID's table moved where `plan` says
/// (k256-offline-1): its destination only, one 32-bit store; then
/// INVALIDATE_INTERRUPT_TABLE for each ID changed and a COMPLETION_WAIT
/// waited for - the unit then reads the new entries (AMD IOMMU spec,
/// 2.4.5: the invalidation is complete only once interrupts remapped
/// with the old entries have been delivered). How many moved; Err if a
/// unit did not confirm.
pub(super) fn retarget(plan: &mut dyn FnMut(&[kernel64::irqmove::Found]) -> Vec<(usize, u8)>) -> Result<usize, &'static str> {
    use kernel64::irqmove::{self, Found};
    let remaps = REMAP.lock();
    let mut moved = 0;
    for (unit, remap) in remaps.iter().enumerate() {
        let mut changed = Vec::new();
        for &(id, table) in &remap.tables {
            let slot = |vector: usize| (words(table) as *mut u32).wrapping_add(vector);
            // SAFETY: the ID's table, a page of 256 entries of 4 bytes.
            let entries: Vec<(usize, u32)> = (0..256).map(|v| (v, unsafe { slot(v).read_volatile() })).filter(|&(_, e)| irqmove::amd::present(e)).collect();
            let found: Vec<Found> = entries.iter().map(|&(_, e)| Found { vector: irqmove::amd::vector(e), apic: irqmove::amd::destination(e) }).collect();
            let moves = plan(&found);
            for &(index, apic) in &moves {
                let (vector, entry) = entries[index];
                // SAFETY: as above.
                unsafe { slot(vector).write_volatile(irqmove::amd::with_destination(entry, apic)) };
            }
            if !moves.is_empty() {
                changed.push(id);
                moved += moves.len();
            }
        }
        if changed.is_empty() {
            continue;
        }
        let mut ring = RINGS[unit].lock();
        let Some(ring) = ring.as_mut().filter(|ring| ring.running) else {
            return Err("an AMD-Vi unit's commands are not running");
        };
        for id in changed {
            // k221-rest-2's `send`: a slice, and false on a broken unit
            // or a ring that never made room (stack-night-2).
            if !ring.send(&[command::interrupt_table(id)]) {
                return Err("an AMD-Vi unit's command ring took no more commands");
            }
        }
        if !ring.wait() {
            kprintln!("[iommu] the AMD-Vi unit did not confirm its interrupt entries moved");
            return Err("an AMD-Vi unit did not confirm its interrupt entries moved");
        }
    }
    Ok(moved)
}

/// Remapping on: from here every interrupt is through its ID's table.
/// Nothing to switch on the unit (IV in each entry did it); the flag is
/// for `message` and `route`, which then ask for entries.
pub(super) fn start_remapping() -> bool {
    if !PREPARED.load(Ordering::Relaxed) {
        return false;
    }
    REMAPPING.store(true, Ordering::Relaxed);
    true
}

/// Remapping given up after `prepare_remapping`: every ID's third word
/// back to 0 (interrupts passed as they are), the tables forgotten.
/// Before the unit's commands run (at boot), so nothing to tell it.
pub(super) fn abandon_remapping() {
    let mut remaps = REMAP.lock();
    for remap in remaps.iter_mut() {
        for n in 0..(amdvi::DEVICE_TABLE_PAGES * PAGE / 32) {
            // SAFETY: the third word of each entry of the unit's device table.
            unsafe { words(remap.table + 32 * n).add(2).write_volatile(0) };
        }
        remap.tables.clear();
    }
    PREPARED.store(false, Ordering::Relaxed);
}
