//! AArch64's IOMMU, Arm's SMMUv3 (K27): each PCI function's DMA confined
//! to the memory the kernel gave it - as `iommu.rs` does with VT-d on
//! the PC, behind the same functions (`attach`, `map_own`, `map`,
//! `unmap`, `enable`, `faults`), so that devices.rs and device.rs do not
//! know which unit they have.
//!
//! How (kernel64::smmu has the shapes, host-tested):
//!
//!   - a two-level stream table: a device's stream ID (the tree's
//!     `iommu-map` of its requester ID) picks its entry; a bus's table
//!     of 256 entries is made when its first device is attached. An
//!     entry not made, or not valid, aborts the device's DMA;
//!   - each attached function: a stream table entry for stage-1
//!     translation, one context descriptor, an address space ID and
//!     page tables of its own, empty but for the MSI doorbell (below);
//!   - what it may reach put in its tables as it is given out: its DMA
//!     memory one to one (`map_own`), and memory of its driver's at an
//!     address of its own, read-write or read-only (`map`: K80's
//!     DMA_MAP; Access::Read leaves AP[2] set, so its writes there
//!     fault);
//!   - the interrupt controller's doorbell - the GICv2m frame or the
//!     ITS's translation register, which a device's MSI writes to - one
//!     to one in every domain: through an SMMU a message is a DMA write
//!     like any other, and without it no device's interrupt arrives;
//!   - commands (configuration and translations forgotten, then a sync
//!     waited for) through its command queue; faults read from its
//!     event queue, from its interrupt, and said as VT-d's are:
//!     "[iommu] refused: ...".
//!
//! Translation is off until `enable` (CR0.SMMUEN): before it, DMA goes
//! by as the firmware left GBPA (QEMU's: bypass). Only a unit whose
//! table walks see the CPUs' caches (IDR0.COHACC) is used: the tables
//! are written through the cache, with no cleaning.
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicU64, Ordering};

use kernel64::devicetree::{Machine, PciHost};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, PAGE_SIZE};
use kernel64::pci::Address;
use kernel64::smmu::{self, command, reg, Event, GRANULE};
use kernel64::vtd::{Tables, Window};

pub use kernel64::vtd::Access;

use crate::irqlock::IrqLock;
use crate::mm;

/// Where programs' memory goes in a device's addresses (K80), as on the
/// PC: 16 MiB up to 4 GiB.
const WINDOW: (u64, u64) = (0x100_0000, 0x1_0000_0000);

/// The command queue: 2^8 commands of 16 bytes (4 KiB); the event
/// queue: 2^7 records of 32 (4 KiB). Smaller if the unit's are.
const COMMANDS_LOG2: u32 = 8;
const EVENTS_LOG2: u32 = 7;

/// One function's domain.
struct Domain {
    address: Address,
    asid: u16,
    top: u64,
    window: Window,
}

struct Unit {
    base: u64,
    host: PciHost,
    /// The top level of the stream table (physical), and the buses'
    /// tables made: (stream ID >> SPLIT, physical).
    level1: u64,
    level2: Vec<(u32, u64)>,
    commands: u64,
    commands_log2: u32,
    producer: u32,
    /// IDR5.OAS, as the context descriptors' IPS.
    output: u64,
    /// The MSI doorbell pages (physical, GRANULE-aligned).
    doorbells: Vec<u64>,
    domains: Vec<Domain>,
    on: bool,
}

static UNIT: IrqLock<Option<Unit>> = IrqLock::new(None);
/// For the fault interrupt: the registers, the event queue (physical)
/// and its size; the interrupt's number.
static REGISTERS: AtomicU64 = AtomicU64::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);
static EVENTS_LOG2_NOW: AtomicU64 = AtomicU64::new(0);
static FAULT_LINE: AtomicU64 = AtomicU64::new(u64::MAX);
static ERROR_LINE: AtomicU64 = AtomicU64::new(u64::MAX);
/// The stream IDs attached and their functions, for the fault lines
/// (read without the unit's lock): stream << 16 | requester.
static NAMES: IrqLock<Vec<u64>> = IrqLock::new(Vec::new());

fn read32(base: u64, register: usize) -> u32 {
    // SAFETY: a register of the unit, inside its two mapped pages.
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

/// Everything written to memory seen by the unit before what follows
/// (a register write): the tables and queues are in normal memory.
fn barrier() {
    fence(Ordering::SeqCst);
    // SAFETY: a barrier instruction, nothing else.
    unsafe { core::arch::asm!("dsb ish", options(nostack, preserves_flags)) };
}

/// `bytes` of zeroed, contiguous memory, naturally aligned (the frame
/// allocator's blocks are): the unit's for good.
fn zeroed(bytes: u64) -> Option<u64> {
    let frames = bytes.div_ceil(PAGE_SIZE) as usize;
    let start = mm::with_frames(|frames_| frames_.allocate_contiguous(frames))?;
    // SAFETY: fresh frames, through the direct map.
    unsafe { phys_to_virt(start).as_mut_ptr::<u8>().write_bytes(0, frames * PAGE_SIZE as usize) };
    Some(start.as_u64())
}

fn words(physical: u64) -> *mut u64 {
    phys_to_virt(PhysAddr::new(physical)).as_mut_ptr::<u64>()
}

/// The page tables, in the kernel's frames: one table per frame (its
/// first 4 KiB, if a kernel page is bigger).
struct Frames;

impl Tables for Frames {
    fn read(&self, table: u64, index: usize) -> u64 {
        // SAFETY: an entry of a table of the unit's (index < 512).
        unsafe { words(table).add(index).read_volatile() }
    }
    fn write(&mut self, table: u64, index: usize, value: u64) {
        // SAFETY: as above.
        unsafe { words(table).add(index).write_volatile(value) }
    }
    fn new_table(&mut self) -> Option<u64> {
        zeroed(GRANULE)
    }
}

impl Unit {
    /// Puts `commands` on the queue, then a sync, and waits for the unit
    /// to have done them. False if it did not, or said a command was
    /// wrong (GERROR.CMDQ_ERR).
    fn run(&mut self, commands: &[[u64; 2]]) -> bool {
        for entry in commands.iter().chain(core::iter::once(&command::sync())) {
            let consumer = read32(self.base, reg::CMDQ_CONS);
            if smmu::queue_full(self.producer, consumer & ((2 << self.commands_log2) - 1), self.commands_log2)
                && !until(|| !smmu::queue_full(self.producer, read32(self.base, reg::CMDQ_CONS) & ((2 << self.commands_log2) - 1), self.commands_log2))
            {
                return false;
            }
            let slot = smmu::queue_slot(self.producer, self.commands_log2);
            // SAFETY: an entry of the command queue (2 words each).
            unsafe {
                words(self.commands).add(2 * slot).write_volatile(entry[0]);
                words(self.commands).add(2 * slot + 1).write_volatile(entry[1]);
            }
            self.producer = smmu::queue_next(self.producer, self.commands_log2);
        }
        barrier();
        write32(self.base, reg::CMDQ_PROD, self.producer);
        let producer = self.producer;
        let mask = (2 << self.commands_log2) - 1;
        let done = until(|| read32(self.base, reg::CMDQ_CONS) & mask == producer);
        let error = (read32(self.base, reg::GERROR) ^ read32(self.base, reg::GERRORN)) & 1 != 0;
        done && !error
    }

    /// Maps `granules` 4 KiB pages at `at` to `physical` on.
    fn map(&self, top: u64, at: u64, physical: u64, granules: u64, access: Access) -> bool {
        (0..granules).all(|n| smmu::map_page(&mut Frames, top, at + n * GRANULE, physical + n * GRANULE, access))
    }

    fn domain(&mut self, address: Address) -> Option<&mut Domain> {
        self.domains.iter_mut().find(|d| d.address == address)
    }
}

/// What `init` found, for the boot log.
pub enum Found {
    Nothing,
    Unused(&'static str),
    Unit { registers: u64, streams: u32 },
}

/// Sets the SMMU the tree describes up, translation still off: devices
/// are given domains (`attach`) as they are found, and then `enable`.
pub fn init(machine: &Machine) -> Found {
    let (Some(found), Some(host)) = (machine.smmu, machine.pci) else {
        return Found::Nothing;
    };
    if host.iommu_map_count == 0 {
        return Found::Unused("the PCI bus is not behind it (no iommu-map)");
    }
    if found.registers.size < reg::SIZE {
        return Found::Unused("its registers are smaller than an SMMUv3's");
    }
    let base = mm::map_mmio(found.registers.start, reg::SIZE);
    let (idr0, idr1, idr5) = (read32(base, reg::IDR0), read32(base, reg::IDR1), read32(base, reg::IDR5));
    if !reg::stage1(idr0) || !reg::granule_4k(idr5) {
        return Found::Unused("it has no stage-1 translation with AArch64 tables and 4 KiB pages");
    }
    if !smmu::two_level(idr0) {
        return Found::Unused("it has no two-level stream table");
    }
    if !smmu::coherent(idr0) {
        return Found::Unused("its table walks do not see the CPUs' caches");
    }
    let streams = reg::stream_bits(idr1).min(16);
    let commands_log2 = COMMANDS_LOG2.min(reg::command_queue_bits(idr1));
    let events_log2 = EVENTS_LOG2.min(reg::event_queue_bits(idr1));
    let level1_entries = 1u64 << streams.saturating_sub(smmu::SPLIT);
    let (Some(level1), Some(commands), Some(events)) =
        (zeroed(8 * level1_entries), zeroed(16 << commands_log2), zeroed(32 << events_log2))
    else {
        return Found::Unused("no memory for its tables");
    };
    // Off, if the firmware left it on, before anything changes.
    write32(base, reg::CR0, 0);
    if !until(|| read32(base, reg::CR0ACK) == 0) {
        return Found::Unused("it would not stop");
    }
    write32(base, reg::CR1, reg::CR1_CACHED);
    write32(base, reg::CR2, reg::CR2_RECORD_BAD_STREAM);
    write64(base, reg::STRTAB_BASE, smmu::stream_table_base(level1));
    write32(base, reg::STRTAB_BASE_CFG, smmu::stream_table_config(streams));
    write64(base, reg::CMDQ_BASE, smmu::queue_base(commands, commands_log2));
    write32(base, reg::CMDQ_PROD, 0);
    write32(base, reg::CMDQ_CONS, 0);
    write64(base, reg::EVENTQ_BASE, smmu::queue_base(events, events_log2));
    write32(base, reg::EVENTQ_PROD, 0);
    write32(base, reg::EVENTQ_CONS, 0);
    barrier();
    let queues = reg::CR0_CMDQEN | reg::CR0_EVENTQEN;
    write32(base, reg::CR0, queues);
    if !until(|| read32(base, reg::CR0ACK) == queues) {
        return Found::Unused("its queues would not start");
    }
    // The MSI doorbells: whichever the interrupt controller has.
    let mut doorbells = Vec::new();
    if let Some(frame) = machine.msi_frame {
        doorbells.push(frame.start & !(GRANULE - 1));
        // The v2m frame takes any SPI number from any writer: mapped for
        // every device, it lets a device raise any of the frame's
        // interrupts, not only its own - another driver's included. The
        // ITS does not: it looks the writer's DeviceID up, and an event
        // the device was not given goes nowhere.
        kprintln!("[iommu] MSIs through GICv2m: a device can raise any of the frame's interrupts, not only its own (an ITS would tell devices apart)");
    }
    if let Some(its) = machine.its {
        // GITS_TRANSLATER, in the ITS's second 64 KiB page.
        doorbells.push((its.start + 0x1_0040) & !(GRANULE - 1));
    }
    let mut unit = Unit {
        base,
        host,
        level1,
        level2: Vec::new(),
        commands,
        commands_log2,
        producer: 0,
        output: reg::output_size(idr5),
        doorbells,
        domains: Vec::new(),
        on: false,
    };
    if !unit.run(&[command::forget_configuration(), command::forget_all_translations()]) {
        return Found::Unused("it did not do its first commands");
    }
    REGISTERS.store(base, Ordering::Relaxed);
    EVENTS.store(events, Ordering::Relaxed);
    EVENTS_LOG2_NOW.store(u64::from(events_log2), Ordering::Relaxed);
    if let Some((line, _)) = found.events {
        FAULT_LINE.store(u64::from(line), Ordering::Relaxed);
    }
    if let Some((line, _)) = found.errors {
        ERROR_LINE.store(u64::from(line), Ordering::Relaxed);
    }
    *UNIT.lock() = Some(unit);
    Found::Unit { registers: found.registers.start, streams }
}

/// Gives function `address` a domain of its own: a stream table entry,
/// a context descriptor, tables with only the MSI doorbell in them.
/// True without a unit, or for a function not behind it; false if
/// there was no memory.
pub fn attach(address: Address) -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return true };
    let Some(stream) = unit.host.stream_id(address.requester()) else { return true };
    if unit.domain(address).is_some() {
        return true;
    }
    let Ok(asid) = u16::try_from(unit.domains.len() + 1) else { return false };
    // The bus's table of stream entries, made the first time.
    let group = stream >> smmu::SPLIT;
    let level2 = match unit.level2.iter().find(|&&(g, _)| g == group) {
        Some(&(_, table)) => table,
        None => {
            let Some(table) = zeroed(64 << smmu::SPLIT) else { return false };
            // SAFETY: the top level's descriptor for this group (8
            // bytes each, `level1_entries` of them: stream IDs are
            // below 2^streams).
            unsafe { words(unit.level1).add(group as usize).write_volatile(smmu::level1_descriptor(table)) };
            unit.level2.push((group, table));
            table
        }
    };
    let (Some(top), Some(descriptor)) = (zeroed(GRANULE), zeroed(64)) else { return false };
    let doorbells = unit.doorbells.clone();
    for &doorbell in &doorbells {
        if !unit.map(top, doorbell, doorbell, 1, Access::Both) {
            return false;
        }
    }
    let cd = smmu::context_descriptor(top, asid, unit.output);
    let ste = smmu::stream_entry(descriptor);
    let entry = level2 + 64 * u64::from(stream & ((1 << smmu::SPLIT) - 1));
    // SAFETY: the descriptor (64 bytes, its own) and the stream's entry
    // in its bus's table; the entry's first word, with its valid bit,
    // last.
    unsafe {
        for (n, &word) in cd.iter().enumerate() {
            words(descriptor).add(n).write_volatile(word);
        }
        for n in (1..8).rev() {
            words(entry).add(n).write_volatile(ste[n]);
        }
        barrier();
        words(entry).write_volatile(ste[0]);
    }
    let mut window = Window::new(WINDOW.0, WINDOW.1);
    for &doorbell in &doorbells {
        window.remove(doorbell, doorbell + GRANULE);
    }
    unit.domains.push(Domain { address, asid, top, window });
    NAMES.lock().push(u64::from(stream) << 16 | u64::from(address.requester()));
    unit.run(&[command::stream_changed(stream)])
}

/// Function `address`'s own DMA memory (`Device::dma`): `pages` kernel
/// pages, mapped one to one, for good.
pub fn map_own(address: Address, physical: u64, pages: u64) -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return true };
    let granules = pages * (PAGE_SIZE / GRANULE);
    let Some(domain) = unit.domain(address) else {
        // Not behind the unit: nothing to map.
        return unit.host.stream_id(address.requester()).is_none();
    };
    // One to one: only memory below the tables' reach (2^39) can be.
    if physical + granules * GRANULE > 1 << smmu::INPUT_BITS {
        return false;
    }
    domain.window.remove(physical, physical + granules * GRANULE);
    let top = domain.top;
    unit.map(top, physical, physical, granules, Access::Both)
}

/// Memory of a program's for function `address` (K80): its `frames`,
/// in order, one run at an address of the device's own below `limit`,
/// with `access` - Access::Read sets AP[2] in every page's entry, so
/// the device's writes there fault and are said. None without a unit,
/// for a function not behind it, or with no room.
pub fn map(address: Address, frames: &[PhysAddr], limit: u64, access: Access) -> Option<u64> {
    let mut held = UNIT.lock();
    let unit = held.as_mut()?;
    let per = PAGE_SIZE / GRANULE;
    let granules = frames.len() as u64 * per;
    let domain = unit.domain(address)?;
    let at = domain.window.take(granules, limit.min(1 << smmu::INPUT_BITS))?;
    let top = domain.top;
    let mut mapped = true;
    for (n, frame) in frames.iter().enumerate() {
        mapped &= unit.map(top, at + n as u64 * PAGE_SIZE, frame.as_u64(), per, access);
    }
    if !mapped {
        for n in 0..granules {
            smmu::unmap_page(&mut Frames, top, at + n * GRANULE);
        }
        if let Some(domain) = unit.domain(address) {
            domain.window.give(at, granules);
        }
        return None;
    }
    Some(at)
}

/// Takes back what `map` gave (`pages` kernel pages at `at`): the device
/// reaches them no more once this returns - its address space's cached
/// translations forgotten, and the sync waited for.
pub fn unmap(address: Address, at: u64, pages: u64) {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return };
    let granules = pages * (PAGE_SIZE / GRANULE);
    let Some((top, asid)) = unit.domain(address).map(|d| (d.top, d.asid)) else { return };
    for n in 0..granules {
        smmu::unmap_page(&mut Frames, top, at + n * GRANULE);
    }
    barrier();
    if !unit.run(&[command::forget_asid(asid)]) {
        kprintln!("[iommu] the SMMU did not confirm a mapping's end ({address})");
    }
    if let Some(domain) = unit.domain(address) {
        domain.window.give(at, granules);
    }
}

/// Translation on: from now on a device behind the unit reaches only
/// what is mapped for it, and a stream with no domain nothing. Faults
/// interrupt (the caller enables the lines: `fault_lines`).
pub fn enable() -> bool {
    let mut held = UNIT.lock();
    let Some(unit) = held.as_mut() else { return false };
    let base = unit.base;
    let wanted = reg::IRQ_EVENTQ | reg::IRQ_GERROR;
    write32(base, reg::IRQ_CTRL, wanted);
    until(|| read32(base, reg::IRQ_CTRLACK) == wanted);
    let on = reg::CR0_CMDQEN | reg::CR0_EVENTQEN | reg::CR0_SMMUEN;
    barrier();
    write32(base, reg::CR0, on);
    unit.on = until(|| read32(base, reg::CR0ACK) == on);
    // Whatever was cached while it was off, forgotten.
    unit.on && unit.run(&[command::forget_configuration(), command::forget_all_translations()])
}

/// The unit's interrupt lines the tree names, for the caller to enable
/// at the interrupt controller: the event queue's, the global error's.
pub fn fault_lines() -> [Option<u32>; 2] {
    let line = |at: &AtomicU64| u32::try_from(at.load(Ordering::Relaxed)).ok();
    [line(&FAULT_LINE), line(&ERROR_LINE)]
}

/// Whether interrupt `id` is the unit's.
pub fn is_fault_line(id: u32) -> bool {
    fault_lines().contains(&Some(id))
}

/// From the fault interrupt: each event recorded, said, and taken off
/// the queue; a global error said and acknowledged. No unit lock: the
/// registers and the event queue alone.
pub fn faults() {
    let base = REGISTERS.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let events = EVENTS.load(Ordering::Relaxed);
    let log2 = EVENTS_LOG2_NOW.load(Ordering::Relaxed) as u32;
    let mask = (2u32 << log2) - 1;
    let mut consumer = read32(base, reg::EVENTQ_CONS) & mask;
    let producer = read32(base, reg::EVENTQ_PROD);
    if producer & 1 << 31 != 0 {
        kprintln!("[iommu] more faults than its event queue holds: some not said");
    }
    while consumer != producer & mask {
        let slot = smmu::queue_slot(consumer, log2);
        // SAFETY: an entry of the event queue (4 words each), written by
        // the unit before it moved the producer index past it.
        let record: [u64; 4] = core::array::from_fn(|n| unsafe { words(events).add(4 * slot + n).read_volatile() });
        say(Event::from_words(record));
        consumer = smmu::queue_next(consumer, log2);
    }
    write32(base, reg::EVENTQ_CONS, consumer | (producer & 1 << 31));
    let (errors, acknowledged) = (read32(base, reg::GERROR), read32(base, reg::GERRORN));
    if errors ^ acknowledged != 0 {
        kprintln!("[iommu] the SMMU reports an error of its own: GERROR {errors:#x}");
        write32(base, reg::GERRORN, errors);
    }
}

/// One event, said as VT-d's faults are. (In the interrupt: nothing
/// allocated - the heap's lock may be held by what it interrupted.)
fn say(event: Event) {
    let named = NAMES.lock().iter().find(|&&n| (n >> 16) as u32 == event.stream).map(|&n| n as u16);
    let doing = if event.write { "writing" } else { "reading" };
    let page = event.address & !(GRANULE - 1);
    match (named, event.has_address()) {
        (Some(r), true) => kprintln!(
            "[iommu] refused: {:02x}:{:02x}.{} {doing} {page:#x} - {} (event {:#04x})",
            r >> 8,
            (r >> 3) & 0x1F,
            r & 7,
            event.why(),
            event.kind
        ),
        (Some(r), false) => kprintln!("[iommu] refused: {:02x}:{:02x}.{} - {} (event {:#04x})", r >> 8, (r >> 3) & 0x1F, r & 7, event.why(), event.kind),
        (None, true) => kprintln!("[iommu] refused: stream {:#x} {doing} {page:#x} - {} (event {:#04x})", event.stream, event.why(), event.kind),
        (None, false) => kprintln!("[iommu] refused: stream {:#x} - {} (event {:#04x})", event.stream, event.why(), event.kind),
    }
}
