//! RISC-V's IOMMU (K169, rv-iommu-1): kernel64::riscviommu has the
//! hardware's shape, this its registers, its device directory, its
//! MSI page tables and its two queues.
//!
//! As the SMMU's module (arm.rs), whose failure policy this one keeps:
//! a unit that cannot be set up the way this driver needs is not used
//! at all ("not used - why", devices reach all memory); a device it
//! cannot attach reaches nothing; a command the IOMMU refuses stops its
//! queue, and is said.
//!
//! The device directory has two levels: a page of 512 pointers, each
//! to a page of 64 device contexts made when the first of them is
//! attached - 2^15 device IDs, buses 0 to 127. A device beyond that
//! cannot be attached, and reaches nothing (said at boot).
//!
//! Each device's context points to its domain's second-stage tables
//! (`iohgatp`, the domain its GSCID) and to an MSI page table of its
//! own, every entry invalid until a message of its is given on that
//! file (`allow_message`). Commands go into a page-sized queue; each
//! batch ends with IOFENCE.C, waited for until the IOMMU has read it.
//! Refusals are records in the fault queue, read at each tick (`poll`)
//! - its interrupt, wired or a message, is not used.
//!
//! Its walks see the CPUs' caches: RISC-V's `virt` is coherent, and a
//! RISC-V CPU without Zicbom has no way to clean a line to memory
//! anyway.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::iotables::Format;
use kernel64::pci::Address;
use kernel64::riscviommu::{self, command, reg, Fault, Files, MsiTable};

use super::{table_page, table_pages, words, write_entry, Claim, Unit};
use crate::mm;

/// The queues: 256 commands of 16 bytes, 128 faults of 32 - a page each.
const COMMANDS_LOG2: u32 = 8;
const FAULTS_LOG2: u32 = 7;

/// Coherent: see above.
const COHERENT: bool = true;

/// The registers and the fault queue (physical), for `poll` (0: none).
static REGISTERS: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
/// The iommu-map, kept for `poll` to name a device's function.
static MAP: kernel64::sync::SpinLock<Vec<(u32, u32, u32)>> = kernel64::sync::SpinLock::new(Vec::new());

fn read32(base: u64, register: usize) -> u32 {
    // SAFETY: a register of the IOMMU, inside its mapped 4 KiB.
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

struct Riscv {
    base: u64,
    /// The second stage: SV48X4 or SV39X4, and its levels.
    mode: u64,
    levels: u32,
    /// The directory's top table, and each page of contexts below it
    /// (0: not made yet).
    top: u64,
    leaves: Vec<u64>,
    commands: u64,
    /// The command queue's tail: where the next command goes.
    tail: u32,
    /// The IMSIC's files, whose messages the MSI page tables take.
    files: Option<Files>,
    /// Each attached function's MSI page table.
    tables: Vec<(Address, u64)>,
    map: Vec<(u32, u32, u32)>,
    /// Its own requester ID, when it is a PCI function (rv-iommu-2):
    /// never placed behind itself.
    own: Option<u16>,
    on: bool,
}

impl Riscv {
    /// Commands into the queue and an IOFENCE.C after them, waited for.
    /// False if the IOMMU stopped its queue on an error, or never
    /// caught up.
    fn send(&mut self, commands: &[[u64; 2]]) -> bool {
        for &command in commands.iter().chain(core::iter::once(&command::FENCE)) {
            let (base, tail) = (self.base, self.tail);
            if !until(|| !riscviommu::full(tail, read32(base, reg::CQH), COMMANDS_LOG2)) {
                return false;
            }
            write_entry(self.commands + 16 * u64::from(self.tail), &command, COHERENT);
            self.tail = riscviommu::next_index(self.tail, COMMANDS_LOG2);
        }
        write32(self.base, reg::CQT, self.tail);
        let (base, tail) = (self.base, self.tail);
        let caught = until(|| riscviommu::caught_up(tail, read32(base, reg::CQH)) || read32(base, reg::CQCSR) & reg::COMMAND_ERRORS != 0);
        let errors = read32(base, reg::CQCSR) & reg::COMMAND_ERRORS;
        if errors != 0 {
            kprintln!("[iommu] the IOMMU refused a command (cqcsr {errors:#x}): its queue stops");
            return false;
        }
        caught
    }

    /// Device `id`'s context's place, its page of contexts made if
    /// need be.
    fn context(&mut self, id: u32) -> Option<u64> {
        let (pointer, slot) = riscviommu::place(id)?;
        if self.leaves[pointer] == 0 {
            let page = table_page(COHERENT)?;
            write_entry(self.top + 8 * pointer as u64, &[riscviommu::directory_entry(page)], COHERENT);
            self.leaves[pointer] = page;
        }
        Some(self.leaves[pointer] + riscviommu::CONTEXT_BYTES * slot as u64)
    }
}

impl Unit for Riscv {
    fn format(&self) -> Format {
        Format::Riscv
    }
    fn levels(&self) -> u32 {
        self.levels
    }
    fn coherent(&self) -> bool {
        COHERENT
    }
    fn claims(&self, address: Address) -> Claim {
        // Every function behind the host bridge, the map permitting -
        // but itself, when it is one of them.
        if riscviommu::translates(&self.map, self.own, address.requester()) {
            Claim::All
        } else {
            Claim::No
        }
    }
    fn domains(&self) -> u32 {
        // GSCIDs are 16 bits.
        1 << 16
    }
    fn top_pages(&self) -> u64 {
        riscviommu::TOP_PAGES
    }

    fn attach(&mut self, address: Address, domain: u16, top: u64) -> bool {
        if !riscviommu::translates(&self.map, self.own, address.requester()) {
            return false;
        }
        let Some(id) = riscviommu::device_id(&self.map, address.requester()).filter(|&id| riscviommu::place(id).is_some()) else { return false };
        // Its MSI page table, every entry invalid: no message of its
        // reaches any file until one is given (`allow_message`).
        let msi = match self.files {
            Some(files) => match table_pages(files.pages(), COHERENT) {
                Some(table) => Some(MsiTable { table, files }),
                None => return false,
            },
            None => None,
        };
        let Some(context) = self.context(id) else { return false };
        write_entry(context, &riscviommu::context(top, self.mode, domain, msi), COHERENT);
        // The context, as the IOMMU may have read it (invalid) before.
        if !self.send(&[command::device(id)]) {
            // Not confirmed (k221-rest-2's second review): the context
            // invalid again - the function's DMA faults, Blocked - and
            // told, if the queue will still take it. Its GSCID is never
            // given again (`iommu::attach`).
            super::clear_entry(context, (riscviommu::CONTEXT_BYTES / 8) as usize, COHERENT);
            self.send(&[command::device(id)]);
            return false;
        }
        if let Some(msi) = msi {
            self.tables.push((address, msi.table));
        }
        true
    }

    fn reserved(&self, _address: Address) -> Vec<(u64, u64)> {
        Vec::new()
    }

    fn flush(&mut self, _address: Address, domain: u16) -> bool {
        self.send(&[command::domain(domain)])
    }

    fn enable(&mut self) -> bool {
        let base = self.base;
        if !until(|| read64(base, reg::DDTP) & reg::DDTP_BUSY == 0) {
            return false;
        }
        write64(base, reg::DDTP, reg::ddtp(self.top, reg::MODE_TWO_LEVELS));
        let taken = until(|| read64(base, reg::DDTP) & reg::DDTP_BUSY == 0) && reg::ddtp_mode(read64(base, reg::DDTP)) == reg::MODE_TWO_LEVELS;
        // Whatever it read while it passed DMA through, forgotten:
        // translating only once that is confirmed (k221-rest-2's seventh
        // review: before, it may still pass a device's DMA through).
        self.on = taken && self.send(&[command::ALL_DEVICES, command::ALL_DOMAINS]);
        self.on
    }

    fn translating(&self) -> bool {
        self.on
    }

    fn allow_message(&mut self, address: Address, domain: u16, at: u64) -> bool {
        let Some(files) = self.files else { return false };
        let Some(&(_, table)) = self.tables.iter().find(|(function, _)| *function == address) else { return false };
        // Only a supervisor file: anything else is no message, and not
        // let through.
        if !files.matches(at) {
            return false;
        }
        let file = files.file(at);
        write_entry(table + 16 * file, &riscviommu::msi_entry(at), COHERENT);
        // An entry it may have cached as invalid.
        self.send(&[command::domain(domain)])
    }
}

/// The IOMMU at `registers`, set up: its queues on, DMA passed through
/// untranslated until `enable`. `own`: its requester ID, if it is a PCI
/// function (its BAR placed, and its decoding and bus mastering on, by
/// the kernel - devices::keep_iommu).
pub(super) fn find(registers: u64, map: &[(u32, u32, u32)], files: Option<Files>, own: Option<Address>) -> Result<super::Units, &'static str> {
    let base = mm::map_mmio(registers, reg::SIZE);
    let capabilities = read64(base, reg::CAPABILITIES);
    if reg::version(capabilities) != reg::VERSION {
        return Err("the IOMMU is not of version 1.0");
    }
    let (mode, levels, name) = if reg::sv48x4(capabilities) {
        (riscviommu::SV48X4, 4, "Sv48x4")
    } else if reg::sv39x4(capabilities) {
        (riscviommu::SV39X4, 3, "Sv39x4")
    } else {
        return Err("the IOMMU has no second-stage translation (Sv39x4, Sv48x4)");
    };
    // The extended device contexts this driver writes are the ones an
    // IOMMU with MSI page tables reads.
    if !reg::msi_flat(capabilities) {
        return Err("the IOMMU has no MSI page tables");
    }
    if files.is_some_and(|files| files.mask.count_ones() > riscviommu::FILE_BITS_MAX) {
        return Err("the IMSIC has more files than an MSI page table here holds");
    }
    // Its tables and queues read little-endian.
    write32(base, reg::FCTL, read32(base, reg::FCTL) & !reg::FCTL_BIG_ENDIAN);
    if read32(base, reg::FCTL) & reg::FCTL_BIG_ENDIAN != 0 {
        return Err("the IOMMU reads memory big-endian only");
    }
    // DMA passed through while it is set up - "translation off", as the
    // other kinds' - whatever the firmware left (QEMU's starts Off,
    // refusing everything).
    if !until(|| read64(base, reg::DDTP) & reg::DDTP_BUSY == 0) {
        return Err("the IOMMU stayed busy");
    }
    write64(base, reg::DDTP, reg::ddtp(0, reg::MODE_BARE));
    if !until(|| read64(base, reg::DDTP) & reg::DDTP_BUSY == 0) || reg::ddtp_mode(read64(base, reg::DDTP)) != reg::MODE_BARE {
        return Err("the IOMMU would not pass DMA through while it is set up");
    }
    // Its queues off, if the firmware left them on.
    write32(base, reg::CQCSR, 0);
    write32(base, reg::FQCSR, 0);
    if !until(|| reg::settled(read32(base, reg::CQCSR), false) && reg::settled(read32(base, reg::FQCSR), false)) {
        return Err("the IOMMU's queues would not stop");
    }
    let top = table_page(COHERENT).ok_or("no memory for its device directory")?;
    let commands = table_page(COHERENT).ok_or("no memory for its command queue")?;
    let faults = table_page(COHERENT).ok_or("no memory for its fault queue")?;
    write64(base, reg::CQB, reg::queue(commands, COMMANDS_LOG2));
    write32(base, reg::CQT, 0);
    write64(base, reg::FQB, reg::queue(faults, FAULTS_LOG2));
    write32(base, reg::FQH, 0);
    // On, and any error bits left from before cleared (written as 1).
    write32(base, reg::CQCSR, reg::QUEUE_ENABLE | reg::COMMAND_ERRORS);
    write32(base, reg::FQCSR, reg::QUEUE_ENABLE | reg::FAULT_MEMORY | reg::FAULT_OVERFLOW);
    if !until(|| reg::settled(read32(base, reg::CQCSR), true)) {
        return Err("the IOMMU did not start its command queue");
    }
    if !until(|| reg::settled(read32(base, reg::FQCSR), true)) {
        return Err("the IOMMU did not start its fault queue");
    }
    let mut riscv = Riscv {
        base,
        mode,
        levels,
        top,
        leaves: alloc::vec![0; 512],
        commands,
        tail: 0,
        files,
        tables: Vec::new(),
        map: map.to_vec(),
        own: own.map(|own| own.requester()),
        on: false,
    };
    // Anything it read before forgotten.
    if !riscv.send(&[command::ALL_DEVICES, command::ALL_DOMAINS]) {
        return Err("the IOMMU did not take its first commands");
    }
    REGISTERS.store(base, Ordering::Relaxed);
    FAULTS.store(faults, Ordering::Release);
    *MAP.lock() = map.to_vec();
    let messages = match files {
        Some(files) => alloc::format!("messages through MSI page tables of {} files, each device to its own", files.entries()),
        None => alloc::string::String::from("no IMSIC: a device's message reaches nothing"),
    };
    let place = match own {
        Some(own) => alloc::format!("PCI function {own} (BAR 0 at {registers:#x}, kept by the kernel, not behind itself)"),
        None => alloc::format!("{registers:#x}"),
    };
    let line = alloc::format!("RISC-V IOMMU at {place}: {name} second stage, 65536 domains, {}-bit device IDs, {messages}", riscviommu::ID_BITS);
    let units: Vec<Box<dyn Unit>> = alloc::vec![Box::new(riscv)];
    Ok((units, alloc::vec![line]))
}

/// The fault queue read: each record said, the head moved past it.
pub(super) fn poll() {
    let base = REGISTERS.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let queue = FAULTS.load(Ordering::Acquire);
    let tail = read32(base, reg::FQT);
    let mut head = read32(base, reg::FQH);
    let csr = read32(base, reg::FQCSR);
    if tail == head && csr & (reg::FAULT_OVERFLOW | reg::FAULT_MEMORY) == 0 {
        return;
    }
    let Some(map) = MAP.try_lock() else { return };
    while head != tail {
        let at = words(queue + 32 * u64::from(head));
        // SAFETY: a record of the IOMMU's fault queue, through the direct map.
        let record = unsafe { [at.read_volatile(), at.add(1).read_volatile(), at.add(2).read_volatile(), at.add(3).read_volatile()] };
        let fault = Fault::from_words(record);
        let address = Address::from_requester(riscviommu::requester(&map, fault.device));
        if fault.has_address() {
            super::say_refused(address, fault.write(), fault.address & !(super::PAGE - 1), fault.why());
        } else if super::may_say() {
            kprintln!("[iommu] refused: {address} - {} (cause {})", fault.why(), fault.cause);
        }
        head = riscviommu::next_index(head, FAULTS_LOG2);
    }
    write32(base, reg::FQH, head);
    if csr & reg::FAULT_OVERFLOW != 0 {
        kprintln!("[iommu] more faults than the IOMMU's queue: some not said");
    }
    if csr & reg::FAULT_MEMORY != 0 {
        kprintln!("[iommu] the IOMMU could not write its fault queue");
    }
    // The errors (written as 1) and the pending interrupt cleared; the
    // queue stays on.
    if csr & (reg::FAULT_OVERFLOW | reg::FAULT_MEMORY) != 0 {
        write32(base, reg::FQCSR, reg::QUEUE_ENABLE | (csr & (reg::FAULT_OVERFLOW | reg::FAULT_MEMORY)));
    }
    write32(base, reg::IPSR, reg::IPSR_FAULTS);
}
