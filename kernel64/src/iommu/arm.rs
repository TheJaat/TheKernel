//! ARM's SMMUv3 (K221): kernel64::smmuv3 has the hardware's shape,
//! this its registers, its stream table and its two queues.
//!
//! The stream table has two levels: a level-1 descriptor for each 64
//! stream IDs (SPLIT 6), pointing to a page of 64 STEs made when the
//! first of them is attached. A level-2 table of 64 is one page, so
//! every table here is a page, aligned as the SMMU wants, from the
//! ordinary frame allocator; the level-1 table, a page too, covers
//! 512 x 64 = 32768 stream IDs - buses 0 to 127. A device beyond that
//! cannot be attached, and reaches nothing (said at boot).
//!
//! Each device gets a context descriptor of its own (64 bytes, carved
//! from pages) with its domain as its ASID. Commands go into a page-
//! sized queue; each batch ends with CMD_SYNC, waited for until the
//! SMMU has consumed it. Refusals are records in the event queue, read
//! at each tick (`poll`).

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::iotables::Format;
use kernel64::pci::Address;
use kernel64::smmuv3::{self, command, reg, Event};

use super::{table_page, words, write_entry, Claim, Unit, PAGE};
use crate::mm;

/// Stream IDs per level-2 table: 2^6, a page of STEs.
const SPLIT: u32 = 6;
/// Stream ID bits: a page of level-1 descriptors (512 = 2^9).
const STREAM_BITS: u32 = SPLIT + 9;
/// The queues: 256 commands of 16 bytes, 128 events of 32 - a page each.
const COMMANDS_LOG2: u32 = 8;
const EVENTS_LOG2: u32 = 7;

/// The registers and the event queue (physical), for `poll` (0: none).
static REGISTERS: AtomicU64 = AtomicU64::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);
static COHERENT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// The iommu-map, kept for `poll` to name a stream's function.
static MAP: kernel64::sync::SpinLock<Vec<(u32, u32, u32)>> = kernel64::sync::SpinLock::new(Vec::new());

fn read32(base: u64, register: usize) -> u32 {
    // SAFETY: a register of the SMMU, inside its mapped 128 KiB.
    unsafe { ((base + register as u64) as *const u32).read_volatile() }
}

fn write32(base: u64, register: usize, value: u32) {
    // SAFETY: as `read32`.
    unsafe { ((base + register as u64) as *mut u32).write_volatile(value) }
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

struct Arm {
    base: u64,
    coherent: bool,
    asid_bits: u32,
    /// The output address size, as the CD's IPS field says it.
    output: u32,
    level1: u64,
    /// Each level-2 table (0: not made yet).
    level2: Vec<u64>,
    commands: u64,
    /// The producer index, with its wrap bit.
    produce: u32,
    /// Context descriptors are carved from this page; `used` of its 64.
    contexts: u64,
    used: u64,
    /// iommu-map: requester ID to stream ID.
    map: Vec<(u32, u32, u32)>,
    on: bool,
}

/// The stream ID function `address`'s DMA carries, by the map (none:
/// its requester ID). None if the map leaves it out.
fn stream(map: &[(u32, u32, u32)], address: Address) -> Option<u32> {
    let requester = u32::from(address.requester());
    if map.is_empty() {
        return Some(requester);
    }
    map.iter().find(|&&(first, _, count)| requester >= first && requester - first < count).map(|&(first, stream, _)| stream + (requester - first))
}

/// The function whose DMA carries `stream`, for a report.
fn requester(map: &[(u32, u32, u32)], stream: u32) -> u16 {
    let found = map.iter().find(|&&(_, first, count)| stream >= first && stream - first < count);
    found.map_or(stream, |&(requester, first, _)| requester + (stream - first)) as u16
}

impl Arm {
    /// Commands into the queue and a CMD_SYNC after them, waited for.
    /// False if the SMMU stopped on an error, or never caught up.
    fn send(&mut self, commands: &[[u64; 2]]) -> bool {
        for &command in commands.iter().chain(core::iter::once(&command::SYNC)) {
            let base = self.base;
            let produce = self.produce;
            if !until(|| !smmuv3::full(produce, read32(base, reg::COMMAND_CONSUME), COMMANDS_LOG2)) {
                return false;
            }
            let slot = u64::from(self.produce & ((1 << COMMANDS_LOG2) - 1));
            write_entry(self.commands + 16 * slot, &command, self.coherent);
            self.produce = smmuv3::next_index(self.produce, COMMANDS_LOG2);
        }
        write32(self.base, reg::COMMAND_PRODUCE, self.produce);
        let (base, produce) = (self.base, self.produce);
        let caught = until(|| {
            let consume = read32(base, reg::COMMAND_CONSUME);
            smmuv3::caught_up(produce, consume, COMMANDS_LOG2) || consume & 0x7F00_0000 != 0
        });
        let error = (read32(base, reg::COMMAND_CONSUME) >> 24) & 0x7F;
        if error != 0 {
            kprintln!("[iommu] the SMMU refused a command (error {error}): its queue stops");
            return false;
        }
        caught
    }

    /// A context descriptor's place: 64 bytes, from the current page.
    fn context_slot(&mut self) -> Option<u64> {
        if self.contexts == 0 || self.used == PAGE / 64 {
            self.contexts = table_page(self.coherent)?;
            self.used = 0;
        }
        self.used += 1;
        Some(self.contexts + 64 * (self.used - 1))
    }

    /// Stream `id`'s STE's place, its level-2 table made if need be.
    fn entry(&mut self, id: u32) -> Option<u64> {
        let group = (id >> SPLIT) as usize;
        if group >= self.level2.len() {
            return None;
        }
        if self.level2[group] == 0 {
            let table = table_page(self.coherent)?;
            write_entry(self.level1 + 8 * group as u64, &[smmuv3::level1(table, SPLIT)], self.coherent);
            self.level2[group] = table;
        }
        Some(self.level2[group] + 64 * u64::from(id & ((1 << SPLIT) - 1)))
    }
}

impl Unit for Arm {
    fn format(&self) -> Format {
        Format::Arm
    }
    fn levels(&self) -> u32 {
        4
    }
    fn coherent(&self) -> bool {
        self.coherent
    }
    fn claims(&self, address: Address) -> Claim {
        // Every function behind the host bridge, the map permitting.
        if stream(&self.map, address).is_some() {
            Claim::All
        } else {
            Claim::No
        }
    }
    fn domains(&self) -> u32 {
        1 << self.asid_bits
    }

    fn attach(&mut self, address: Address, domain: u16, top: u64) -> bool {
        let Some(id) = stream(&self.map, address).filter(|&id| id < 1 << STREAM_BITS) else { return false };
        let Some(context) = self.context_slot() else { return false };
        write_entry(context, &smmuv3::context(top, domain, self.output), self.coherent);
        let Some(entry) = self.entry(id) else { return false };
        write_entry(entry, &smmuv3::stream_entry(context), self.coherent);
        // The level-1 descriptor and the STE, as the SMMU may have read
        // them (invalid) before.
        if self.send(&[command::stream(id)]) {
            return true;
        }
        // Not confirmed (k221-rest-2's second review): the STE invalid
        // again - the function's DMA aborted, Blocked - and told, if the
        // queue will still take it. Its ASID is never given again
        // (`iommu::attach`).
        super::clear_entry(entry, 8, self.coherent);
        self.send(&[command::stream(id)]);
        false
    }

    fn reserved(&self, _address: Address) -> Vec<(u64, u64)> {
        Vec::new()
    }

    fn flush(&mut self, _address: Address, domain: u16) -> bool {
        self.send(&[command::asid(domain)])
    }

    fn enable(&mut self) -> bool {
        let cr0 = reg::ENABLE | reg::EVENTS_ON | reg::COMMANDS_ON;
        write32(self.base, reg::CR0, cr0);
        let base = self.base;
        self.on = until(|| read32(base, reg::CR0_ACK) == cr0);
        self.on
    }

    fn translating(&self) -> bool {
        self.on
    }
}

/// The SMMU at `registers`, set up: its queues on, translation off.
pub(super) fn find(registers: u64, map: &[(u32, u32, u32)]) -> Result<super::Units, &'static str> {
    let base = mm::map_mmio(registers, reg::SIZE);
    let (idr0, idr1, idr5) = (read32(base, reg::IDR0), read32(base, reg::IDR1), read32(base, reg::IDR5));
    if !reg::stage1(idr0) {
        return Err("the SMMU has no stage 1 translation");
    }
    if !reg::two_level(idr0) {
        return Err("the SMMU has no two-level stream table");
    }
    if !reg::pages_4k(idr5) {
        return Err("the SMMU has no 4 KiB pages");
    }
    if reg::event_queue_max(idr1) < EVENTS_LOG2 || reg::command_queue_max(idr1) < COMMANDS_LOG2 {
        return Err("the SMMU's queues are too small");
    }
    // Off, if the firmware left it on, and its queues with it.
    write32(base, reg::CR0, 0);
    if !until(|| read32(base, reg::CR0_ACK) == 0) {
        return Err("the SMMU would not stop");
    }
    let coherent = reg::coherent(idr0);
    let bits = STREAM_BITS.min(reg::stream_bits(idr1));
    let level1 = table_page(coherent).ok_or("no memory for its stream table")?;
    let commands = table_page(coherent).ok_or("no memory for its command queue")?;
    let events = table_page(coherent).ok_or("no memory for its event queue")?;
    write32(base, reg::CR1, reg::CR1_CACHED);
    write32(base, reg::CR2, reg::CR2_RECORD_INVALID);
    write64(base, reg::STREAM_TABLE, 1 << 62 | level1);
    write32(base, reg::STREAM_TABLE_CONFIG, reg::two_level_config(bits, SPLIT));
    write64(base, reg::COMMAND_QUEUE, reg::queue(commands, COMMANDS_LOG2));
    write32(base, reg::COMMAND_PRODUCE, 0);
    write32(base, reg::COMMAND_CONSUME, 0);
    write64(base, reg::EVENT_QUEUE, reg::queue(events, EVENTS_LOG2));
    write32(base, reg::EVENT_PRODUCE, 0);
    write32(base, reg::EVENT_CONSUME, 0);
    // The queues on, translation still off: the commands below, and
    // each attach's, are read from now on.
    let queues = reg::EVENTS_ON | reg::COMMANDS_ON;
    write32(base, reg::CR0, queues);
    if !until(|| read32(base, reg::CR0_ACK) == queues) {
        return Err("the SMMU did not start its queues");
    }
    let mut arm = Arm {
        base,
        coherent,
        asid_bits: reg::asid_bits(idr0),
        output: reg::output_size(idr5),
        level1,
        level2: alloc::vec![0; 1 << (bits.saturating_sub(SPLIT))],
        commands,
        produce: 0,
        contexts: 0,
        used: 0,
        map: map.to_vec(),
        on: false,
    };
    // Anything it read before forgotten.
    if !arm.send(&[command::CONFIG_ALL, command::ALL]) {
        return Err("the SMMU did not take its first commands");
    }
    REGISTERS.store(base, Ordering::Relaxed);
    COHERENT.store(coherent, Ordering::Relaxed);
    EVENTS.store(events, Ordering::Release);
    *MAP.lock() = map.to_vec();
    let line = alloc::format!(
        "SMMUv3 at {registers:#x}: 4-level tables, {} domains, {bits}-bit stream IDs{}",
        1u32 << reg::asid_bits(idr0),
        if coherent { "" } else { ", its walks not seeing the caches" }
    );
    let units: Vec<Box<dyn Unit>> = alloc::vec![Box::new(arm)];
    Ok((units, alloc::vec![line]))
}

/// The event queue read: each record said, the consumer index moved
/// past it.
pub(super) fn poll() {
    let base = REGISTERS.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let queue = EVENTS.load(Ordering::Acquire);
    let produce = read32(base, reg::EVENT_PRODUCE);
    let read = read32(base, reg::EVENT_CONSUME);
    // Bit 31 of each: the SMMU flips its own at an overflow, and the
    // kernel acknowledges by copying it into its own.
    let overflow = 1u32 << 31;
    let mask = (2u32 << EVENTS_LOG2) - 1;
    let (mut consume, mut acknowledged) = (read & mask, read & overflow);
    if produce & mask == consume && produce & overflow == acknowledged {
        return;
    }
    let Some(map) = MAP.try_lock() else { return };
    let coherent = COHERENT.load(Ordering::Relaxed);
    while produce & mask != consume {
        let slot = u64::from(consume & ((1 << EVENTS_LOG2) - 1));
        let at = words(queue + 32 * slot);
        if !coherent {
            // What the SMMU wrote is in memory; any line of it the CPU
            // holds is old.
            crate::arch::dma_sync(at as u64, 32, false);
        }
        // SAFETY: a record of the SMMU's event queue, through the direct map.
        let record = unsafe { [at.read_volatile(), at.add(1).read_volatile(), at.add(2).read_volatile(), at.add(3).read_volatile()] };
        let event = Event::from_words(record);
        let address = Address::from_requester(requester(&map, event.stream));
        if event.has_address() {
            super::say_refused(address, Some(event.write), event.address & !(PAGE - 1), event.why());
        } else if super::may_say() {
            kprintln!("[iommu] refused: {address} - {} (event {:#04x})", event.why(), event.code);
        }
        consume = smmuv3::next_index(consume, EVENTS_LOG2);
    }
    if produce & overflow != acknowledged {
        kprintln!("[iommu] more events than the SMMU's queue: some not said");
        acknowledged = produce & overflow;
    }
    write32(base, reg::EVENT_CONSUME, consume | acknowledged);
}
