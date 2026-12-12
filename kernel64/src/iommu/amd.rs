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

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::acpi::Acpi;
use kernel64::amdvi::{self, command, device_id, reg, Event, Ivrs};
use kernel64::iotables::Format;
use kernel64::pci::Address;

use super::{table_page, table_pages, words, Claim, Unit, PAGE};
use crate::mm;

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

struct Amd {
    base: u64,
    features: u64,
    /// The device table, 2 MiB.
    table: u64,
    commands: u64,
    /// Where the next command goes (a byte offset into the ring).
    tail: u64,
    /// The word COMPLETION_WAIT writes, and the last number asked for.
    done: u64,
    sequence: u64,
    ranges: Vec<(u16, u16)>,
    reserved: Vec<(u16, u16, u64, u64)>,
    /// Device IDs attached: told to forget their entries when
    /// translation goes on.
    attached: Vec<u16>,
    on: bool,
}

impl Amd {
    /// One command into the ring. Waits for room: the unit reads from
    /// the head, and a full ring is one entry short of it.
    fn send(&mut self, command: [u64; 2]) {
        let next = (self.tail + 16) % RING_BYTES;
        until(|| read64(self.base, reg::COMMAND_HEAD) != next);
        let at = self.commands + self.tail;
        // SAFETY: an entry of the unit's command ring, through the direct map.
        unsafe {
            words(at).write_volatile(command[0]);
            words(at).add(1).write_volatile(command[1]);
        }
        self.tail = next;
        write64(self.base, reg::COMMAND_TAIL, self.tail);
    }

    /// Everything sent before is done: COMPLETION_WAIT, its word
    /// waited for. False if the unit never wrote it (it is off, or
    /// broken).
    fn wait(&mut self) -> bool {
        self.sequence += 1;
        let (done, sequence) = (self.done, self.sequence);
        self.send(command::completion_wait(done, sequence));
        // SAFETY: the kernel's own word, which the unit writes.
        until(|| unsafe { words(done).read_volatile() } == sequence)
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
        super::write_entry(self.table + 32 * u64::from(id), &amdvi::device_entry(top, 4, domain), true);
        self.attached.push(id);
        if self.on {
            self.send(command::device(id));
            self.wait();
        }
        true
    }

    fn reserved(&self, address: Address) -> Vec<(u64, u64)> {
        let id = id(address);
        self.reserved.iter().filter(|r| (r.0..=r.1).contains(&id)).map(|r| (r.2, r.3)).collect()
    }

    fn flush(&mut self, _address: Address, domain: u16) {
        if self.on {
            self.send(command::pages(domain));
            self.wait();
        }
    }

    fn enable(&mut self) -> bool {
        write64(self.base, reg::CONTROL, reg::ENABLE | reg::EVENT_LOG_ON | reg::COMMANDS_ON);
        self.on = true;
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
        self.on = self.wait();
        self.on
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
    for unit in &ivrs.units {
        if unit.segment != 0 {
            kprintln!("[iommu] the AMD-Vi unit at {:#x} is not for segment 0: its devices reach all of memory", unit.registers);
            continue;
        }
        if units.len() == MOST {
            kprintln!("[iommu] more than {MOST} AMD-Vi units: the one at {:#x} and those after are not used", unit.registers);
            break;
        }
        match start(unit, &ivrs, units.len()) {
            Ok((amd, line)) => {
                units.push(Box::new(amd));
                lines.push(line);
            }
            Err(why) => kprintln!("[iommu] the AMD-Vi unit at {:#x} is not used - {why}: its devices reach all of memory", unit.registers),
        }
    }
    if units.is_empty() {
        return Some(Err("no AMD-Vi unit it can use"));
    }
    Some(Ok((units, lines)))
}

fn start(unit: &amdvi::Unit, ivrs: &Ivrs, slot: usize) -> Result<(Amd, String), &'static str> {
    let base = mm::map_mmio(unit.registers, reg::SIZE);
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
    let amd = Amd {
        base,
        features,
        table,
        commands,
        tail: 0,
        done,
        sequence: 0,
        ranges: unit.ranges.clone(),
        reserved: ivrs.reserved.clone(),
        attached: Vec::new(),
        on: false,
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
