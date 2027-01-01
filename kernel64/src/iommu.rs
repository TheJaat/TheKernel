//! The IOMMU (K27, K221): each PCI function's DMA confined to the
//! memory the kernel gave it - on a PC with Intel's VT-d (one unit or
//! several) or AMD-Vi, on an ARM machine with an SMMUv3, and on a
//! RISC-V machine with its IOMMU (rv-iommu-1). On pseries (k171-2) the
//! PCI host bridge's TCE table does it, for all its functions at once
//! (arch/powerpc64/pci.rs): `map_own` and `enable` go there; `map` (K80)
//! answers "none", so drivers use their DMA memory.
//!
//! Without one, a device can write any byte of memory, and its driver -
//! a program in ring 3, which the kernel otherwise confines - can make
//! it: hand it any address as a buffer. K77 switches a device's DMA off
//! when its driver dies; this confines it while the driver runs.
//!
//! How: every function the kernel hands out (devices.rs) gets a domain
//! of its own - its own page tables, empty, and an entry in its unit's
//! tables pointing to them. What the device may reach is put in them as
//! it is given out:
//!
//!   - its DMA memory (`Device::dma`, abi::device::DMA), mapped one to
//!     one: the address its driver is told is the physical one, with an
//!     IOMMU or without, so no driver changes;
//!   - memory of the driver's own that it maps for the device (K80,
//!     abi::device::DMA_MAP), at an address of the device's own, taken
//!     from a window, until the mapping's handle is closed;
//!   - what the firmware says the device's own firmware uses (VT-d's
//!     RMRR, AMD-Vi's IVMD), one to one;
//!   - on ARM, the interrupt controller's doorbell page: there a
//!     device's message (MSI) is an ordinary write, and goes through
//!     the SMMU like any other. (On the PC a write to 0xFEEx_xxxx is an
//!     interrupt, which the units pass untranslated.)
//!   - on RISC-V, the IMSIC files its own messages were given on
//!     (`allow_message`), through the IOMMU's MSI page table: a message
//!     to another hart's file is refused like any other write.
//!
//! Everything else the device writes or reads is refused, and the
//! refusal said on the log ("[iommu] refused: ...").
//!
//! This file is what the four kinds share: the domains, their windows,
//! and the walk of their page tables (kernel64::iotables, one walk for
//! four encodings). Each kind's registers, commands and tables are its
//! own module, behind `Unit`.
//!
//! Interrupt remapping: VT-d's, per unit (iommu/intel.rs), and AMD-Vi's
//! (iommu/amd.rs), through `remap`; the SMMU's is not used (an ARM
//! machine's ITS isolates by itself); on RISC-V the MSI page table is
//! only "this file or none".

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use kernel64::iotables::{self, Format, Tables};
use kernel64::memory::addr::{phys_to_virt, PhysAddr};
use kernel64::pci::Address;
use kernel64::vtd::Space;

use crate::irqlock::IrqLock;
use crate::mm;

#[cfg(target_arch = "x86_64")]
mod amd;
#[cfg(target_arch = "aarch64")]
mod arm;
#[cfg(target_arch = "x86_64")]
mod intel;
#[cfg(target_arch = "riscv64")]
mod riscv;
#[cfg(target_arch = "x86_64")]
pub use intel::{device_source, intremap_off};
#[cfg(target_arch = "x86_64")]
pub use remap::*;

/// Interrupt remapping on the PC (K27): VT-d's (iommu/intel.rs) or
/// AMD-Vi's (iommu/amd.rs), whichever units are in use - the same calls
/// for `platform::remap_interrupts`, `controller::message` and
/// `IoApic::route`.
#[cfg(target_arch = "x86_64")]
mod remap {
    use super::{amd, intel};
    use kernel64::pci::Source;

    pub fn remapping() -> bool {
        intel::remapping() || amd::remapping()
    }

    /// The source I/O APIC `id`'s messages carry, as the firmware says.
    pub fn io_apic_source(id: u8) -> Option<Source> {
        if amd::in_use() {
            amd::io_apic_source(id)
        } else {
            intel::io_apic_source(id)
        }
    }

    /// Readies remapping, still off; why not, if not (then it stays off
    /// on every unit).
    pub fn prepare_remapping(io_apics: &[u8], sources: alloc::vec::Vec<(u16, Source)>) -> Result<(), &'static str> {
        if !amd::in_use() {
            return intel::prepare_remapping(io_apics, sources);
        }
        if intel::intremap_is_off() {
            return Err("intremap=off on the command line");
        }
        amd::prepare_remapping(io_apics, &sources)?;
        intel::set_sources(sources);
        Ok(())
    }

    /// An entry for an interrupt to `vector` on APIC `apic`, from
    /// `source` (I/O APIC `io_apic`'s, if given): its index.
    pub fn interrupt_entry(io_apic: Option<u8>, source: Source, apic: u8, vector: u8, level: bool) -> Option<u16> {
        if amd::in_use() {
            amd::interrupt_entry(io_apic, source, apic, vector)
        } else {
            intel::interrupt_entry(io_apic, source, apic, vector, level)
        }
    }

    /// After `prepare_remapping`, if it is not to go on: AMD-Vi's device
    /// table back to passing interrupts as they are (it aborted every
    /// ID's until given a table). VT-d's switch was never thrown, but
    /// its entries are cleared and its tables forgotten, so that none is
    /// given after (k221-rest-2's seventh review).
    pub fn abandon_remapping() {
        if amd::in_use() {
            amd::abandon_remapping();
        } else {
            intel::abandon_remapping();
        }
    }

    pub fn start_remapping() -> bool {
        if amd::in_use() {
            amd::start_remapping()
        } else {
            intel::start_remapping()
        }
    }

    /// The message a device sends for entry `index` (made for `vector`
    /// on `apic`). AMD-Vi's indices are the vectors, so its message is
    /// the ordinary one (data bits 10:0, the index, are the vector).
    pub fn remapped_message(index: u16, apic: u8, vector: u8) -> (u64, u32) {
        if amd::in_use() {
            debug_assert_eq!(index, u16::from(vector));
            kernel64::pci::msi_message(apic, vector)
        } else {
            kernel64::vtd::remapped_message(index)
        }
    }

    /// Whether the hardware itself says remapping is on: VT-d's GSTS.IRES
    /// does, and `start_remapping` waited for it. AMD-Vi has no such bit
    /// (remapping is IV in each device table entry, and a unit that
    /// cannot remap ignores it), and the kernel has no interrupt it can
    /// raise through the unit at will to see where it lands - so its
    /// tables are set up, but not confirmed, and the log must not say
    /// a device is confined when that is not known.
    pub fn remapping_confirmed() -> bool {
        !amd::in_use() && intel::remapping()
    }

    /// Every remapping entry moved where `plan` says (k256-offline-1:
    /// off a CPU going offline, or home), and the unit told and waited
    /// for: how many moved, or why not.
    pub fn retarget(plan: &mut dyn FnMut(&[kernel64::irqmove::Found]) -> alloc::vec::Vec<(usize, u8)>) -> Result<usize, &'static str> {
        if amd::in_use() {
            amd::retarget(plan)
        } else {
            intel::retarget(plan)
        }
    }

    /// Whether the I/O APICs' entries are rewritten in a remappable
    /// format (VT-d's) - AMD-Vi's are left as they are: their vector
    /// field is the index.
    pub fn rewrites_io_apics() -> bool {
        !amd::in_use()
    }
}

/// i686 (K175, k175-5b-1): no IOMMU driven yet, so no interrupt
/// remapping - the same calls as the PC's, for x86_64's platform.rs and
/// controller.rs by path, each answering "none": nothing is remapped, and
/// a device's message is the ordinary one.
#[cfg(target_arch = "x86")]
mod remap {
    use kernel64::pci::Source;

    pub fn remapping() -> bool {
        false
    }
    pub fn io_apic_source(_id: u8) -> Option<Source> {
        None
    }
    pub fn prepare_remapping(_io_apics: &[u8], _sources: alloc::vec::Vec<(u16, Source)>) -> Result<(), &'static str> {
        Err("no IOMMU on i686 yet")
    }
    pub fn interrupt_entry(_io_apic: Option<u8>, _source: Source, _apic: u8, _vector: u8, _level: bool) -> Option<u16> {
        None
    }
    pub fn abandon_remapping() {}
    pub fn start_remapping() -> bool {
        false
    }
    pub fn remapped_message(_index: u16, apic: u8, vector: u8) -> (u64, u32) {
        kernel64::pci::msi_message(apic, vector)
    }
    pub fn remapping_confirmed() -> bool {
        false
    }
    pub fn rewrites_io_apics() -> bool {
        false
    }
    /// The source a device's messages carry: not known without a unit.
    pub fn device_source(_requester: u16) -> Option<Source> {
        None
    }
    /// Moving remapped interrupts (k256-offline-1's, from controller.rs):
    /// never asked, as `remapping` is false - controller.rs moves the
    /// devices' own messages instead.
    pub fn retarget(_plan: &mut dyn FnMut(&[kernel64::irqmove::Found]) -> alloc::vec::Vec<(usize, u8)>) -> Result<usize, &'static str> {
        Err("no IOMMU on i686 yet")
    }
}
#[cfg(target_arch = "x86")]
pub use remap::*;

/// Where programs' memory goes in a device's addresses (K80): from
/// 16 MiB - above anything an ISA-era limit reaches - up to 4 GiB, so
/// that a device that can make only 32-bit addresses reaches it too.
/// The device's own DMA memory, mapped one to one, is taken out of it.
const WINDOW: (u64, u64) = (0x100_0000, 0x1_0000_0000);

const PAGE: u64 = iotables::PAGE;

/// How well a unit claims a function: VT-d's units name some functions
/// and one may take "all the rest" - the one naming it wins.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Claim {
    No,
    All,
    Named,
}

/// One remapping unit, of whatever kind: what the shared code asks of
/// it. Its page tables are walked here (`Tables`), in its `format`.
pub(crate) trait Unit: Send {
    fn format(&self) -> Format;
    fn levels(&self) -> u32;
    /// Whether its walks see the CPUs' caches: if not, every table
    /// write is cleaned to memory (`Frames`).
    fn coherent(&self) -> bool;
    fn claims(&self, address: Address) -> Claim;
    /// Domain numbers it has: 1 up to this, less one.
    fn domains(&self) -> u32;
    /// Points function `address`'s entry at the tables `top`, as domain
    /// `domain`. False if it could not (no memory, an ID beyond what it
    /// translates).
    fn attach(&mut self, address: Address, domain: u16, top: u64) -> bool;
    /// What the firmware says the function's own firmware uses, to be
    /// mapped one to one: [start, end) runs.
    fn reserved(&self, address: Address) -> Vec<(u64, u64)>;
    /// After `address`'s tables changed, with translation on: forgets
    /// what it cached of them, and waits for that to be done. False if
    /// the unit did not confirm it (k221-rest-2's second review: what it
    /// may still translate is then never handed out again - `broke`).
    /// True, asking nothing, while it does not translate.
    fn flush(&mut self, address: Address, domain: u16) -> bool;
    /// After pages were added to `address`'s tables (none taken away),
    /// with translation on: whatever the unit needs to see them
    /// (k221-rest-2). A flush unless the unit says less will do: one that
    /// never caches an absent entry needs at most the new entries pushed
    /// to memory - and a flush is most of a mapping's cost (a trap to
    /// QEMU; a wait for a real unit).
    fn added(&mut self, address: Address, domain: u16) -> bool {
        self.flush(address, domain)
    }
    /// Translation on. False if it did not turn on, or its unit did not
    /// confirm what it was told (`translating` says which).
    fn enable(&mut self) -> bool;
    /// Whether it translates now: its devices reach only their tables.
    /// False before `enable`, and after one that did not turn
    /// translation on (k221-rest-2's sixth review: `may_master`).
    fn translating(&self) -> bool;
    /// Whether it stopped doing what it is given (VT-d's and AMD-Vi's
    /// own flag: a wait that never came, a queue that never had room).
    fn broken(&self) -> bool {
        false
    }
    /// Whether it was started at all (false for a `Dead` unit).
    fn started(&self) -> bool {
        true
    }
    /// Pages of the top table, aligned to their size: RISC-V's second
    /// stage has four (16 KiB).
    fn top_pages(&self) -> u64 {
        1
    }
    /// Lets function `address` (domain `domain`) send messages to the
    /// interrupt controller's page at `at`. True where messages need
    /// nothing of the unit (the PC's, untranslated; ARM's doorbells,
    /// mapped for everyone); false if it could not.
    #[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))] // (asked only on RISC-V)
    fn allow_message(&mut self, _address: Address, _domain: u16, _at: u64) -> bool {
        true
    }
}

/// The unit that claims function `address`: the one with the strongest
/// claim (one naming it over one taking "all the rest"), the first of
/// those on a tie (k221-rest-2's eighth review: `max_by_key` took the
/// last - a `Dead` unit, appended after the started ones, over a
/// started one - where `amdvi::unit_for`, `Dmar::unit_for` and the
/// interrupt side's `unit_of` and `vtd::remap::unit_of_device` take the
/// first). None if none claims it.
fn claimer(units: &[Box<dyn Unit>], address: Address) -> Option<usize> {
    let mut best: Option<(usize, Claim)> = None;
    for (n, unit) in units.iter().enumerate() {
        let claim = unit.claims(address);
        if claim != Claim::No && best.is_none_or(|(_, b)| claim > b) {
            best = Some((n, claim));
        }
    }
    best.map(|(n, _)| n)
}

/// Whether the firmware reserves memory for function `address` (an
/// RMRR): mapped one to one and writable in its domain for good - so a
/// device that can send with its requester ID reaches it (ddk-2, the
/// code review's B-1: such a sibling is claimed).
pub fn reserves(address: Address) -> bool {
    let held = STATE.lock();
    let Some(state) = held.as_ref() else { return false };
    claimer(&state.units, address).is_some_and(|n| !state.units[n].reserved(address).is_empty())
}

/// Whether the machine has IOMMU units (started or not): ACS is then
/// switched on at enumeration (ddk-2, devices::acs_on).
pub fn has_units() -> bool {
    STATE.lock().is_some()
}

/// Whether any unit translates now: S3 is then refused (k221-rest-2's
/// eighth review, `arch::suspend::sleep`) - the firmware resets the
/// units on the wake, and nothing here sets them up again yet, so the
/// devices' bus mastering, put back with their configuration, would
/// reach all of memory.
pub fn translating_any() -> bool {
    STATE.lock().as_ref().is_some_and(|state| state.units.iter().any(|unit| unit.translating()))
}

/// A unit the firmware names that could not be started (k221-rest-2's
/// seventh review), or one past the most used: kept among the units for
/// what it claims, so that its functions are treated as a unit's that
/// does not translate - no domain, no DMA memory, no bus mastering
/// (`may_master`) - and not as functions no unit claims, whose DMA is
/// allowed (a unit that failed to start no more lenient than one that
/// failed to turn translation on).
pub(crate) struct Dead {
    pub format: Format,
    pub claims: Box<dyn Fn(Address) -> Claim + Send>,
}

impl Unit for Dead {
    fn format(&self) -> Format {
        self.format
    }
    fn levels(&self) -> u32 {
        4
    }
    fn coherent(&self) -> bool {
        true
    }
    fn claims(&self, address: Address) -> Claim {
        (self.claims)(address)
    }
    fn domains(&self) -> u32 {
        0
    }
    fn attach(&mut self, _address: Address, _domain: u16, _top: u64) -> bool {
        false
    }
    fn reserved(&self, _address: Address) -> Vec<(u64, u64)> {
        Vec::new()
    }
    fn flush(&mut self, _address: Address, _domain: u16) -> bool {
        false
    }
    fn enable(&mut self) -> bool {
        false
    }
    fn translating(&self) -> bool {
        false
    }
    fn broken(&self) -> bool {
        true
    }
    fn started(&self) -> bool {
        false
    }
}

/// One function's domain.
struct Domain {
    address: Address,
    unit: usize,
    id: u16,
    tables: Tables,
    /// Its window, and its own DMA memory freed, kept out of the window
    /// until a whole driver has run after (k221-rest-2, `Space`).
    space: Space,
}

struct State {
    units: Vec<Box<dyn Unit>>,
    /// Domains given out on each unit.
    given: Vec<u32>,
    domains: Vec<Domain>,
    /// Pages every domain gets, one to one and writable (ARM's
    /// interrupt doorbells).
    everyone: Vec<u64>,
    /// Units that did not confirm a flush (k221-rest-2's second review):
    /// nothing more is mapped through them (`broke`).
    broken: Vec<bool>,
    /// Functions no unit claims, said once each (`attach`).
    unclaimed: Vec<Address>,
    /// `enable` has run: from then on a function whose unit does not
    /// translate may not master the bus (`may_master`).
    enabled: bool,
}

static STATE: IrqLock<Option<State>> = IrqLock::new(None);

/// Unit `unit` did not confirm a flush: what it may still translate is
/// never handed out again (its addresses kept out of the window), and
/// nothing more is mapped through it (`map`, `map_own` refuse). Said
/// once.
fn broke(broken: &mut [bool], unit: usize) {
    if !broken[unit] {
        broken[unit] = true;
        kprintln!("[iommu] remapping unit {unit} did not confirm an invalidation: nothing more is mapped through it, and what it may still reach - those addresses, and the frames behind them - is never given out again");
    }
}

/// What was found, for the boot log.
pub enum Found {
    Nothing,
    /// Tables the kernel cannot use, and why.
    Unused(&'static str),
    /// The units in use, each said in a line.
    Units(Vec<String>),
}

/// A zeroed page for a unit's tables: the unit's, for good (a function
/// keeps its domain while the machine runs). Cleaned to memory for a
/// unit that does not see the caches.
pub(crate) fn table_page(coherent: bool) -> Option<u64> {
    table_pages(1, coherent)
}

/// `pages` zeroed pages side by side (a device table, a stream table's
/// part), aligned to their size - the frame allocator's blocks are.
pub(crate) fn table_pages(pages: u64, coherent: bool) -> Option<u64> {
    let frame = mm::with_frames(|frames| if pages == 1 { frames.allocate() } else { frames.allocate_contiguous(pages as usize) })?;
    let virt = phys_to_virt(frame);
    // SAFETY: fresh frames, through the direct map.
    unsafe { virt.as_mut_ptr::<u8>().write_bytes(0, (pages * PAGE) as usize) };
    if !coherent {
        crate::arch::dma_sync(virt.as_u64(), pages * PAGE, true);
    }
    Some(frame.as_u64())
}

/// Words at physical `at`, through the direct map.
pub(crate) fn words(at: u64) -> *mut u64 {
    phys_to_virt(PhysAddr::new(at)).as_mut_ptr::<u64>()
}

/// Writes `entry` at physical `at`: the first word last, so that the
/// unit never sees it valid with the rest still old; and to memory,
/// for a unit that does not see the caches.
pub(crate) fn write_entry(at: u64, entry: &[u64], coherent: bool) {
    let to = words(at);
    for n in (0..entry.len()).rev() {
        // SAFETY: an entry of the unit's own tables, through the direct map.
        unsafe { to.add(n).write_volatile(entry[n]) };
    }
    if !coherent {
        crate::arch::dma_sync(to as u64, entry.len() as u64 * 8, true);
    }
}

/// Clears the `count`-word entry at physical `at`, its first word (the
/// valid bit's) first: undoing an attach the unit never confirmed
/// (k221-rest-2's second review).
#[cfg_attr(target_arch = "x86_64", allow(dead_code))] // (the SMMU's and RISC-V's)
pub(crate) fn clear_entry(at: u64, count: usize, coherent: bool) {
    let to = words(at);
    for n in 0..count {
        // SAFETY: as in `write_entry`.
        unsafe { to.add(n).write_volatile(0) };
    }
    if !coherent {
        crate::arch::dma_sync(to as u64, count as u64 * 8, true);
    }
}

/// The page tables' memory, for iotables' walk.
struct Frames {
    coherent: bool,
}

impl iotables::Memory for Frames {
    fn read(&self, table: u64, index: usize) -> u64 {
        // SAFETY: an entry of a table page of a unit's.
        unsafe { words(table).add(index).read_volatile() }
    }
    fn write(&mut self, table: u64, index: usize, value: u64) {
        write_entry(table + index as u64 * 8, &[value], self.coherent);
    }
    fn page(&mut self) -> Option<u64> {
        table_page(self.coherent)
    }
}

impl State {
    fn new(units: Vec<Box<dyn Unit>>, everyone: Vec<u64>) -> State {
        State { given: alloc::vec![0; units.len()], broken: alloc::vec![false; units.len()], units, domains: Vec::new(), everyone, unclaimed: Vec::new(), enabled: false }
    }

    fn domain(&mut self, address: Address) -> Option<&mut Domain> {
        self.domains.iter_mut().find(|d| d.address == address)
    }

}

/// The PC's units, from the firmware's tables, translation still off:
/// devices are given domains (`attach`) as they are found, and then
/// `enable`. Intel's DMAR first; AMD's IVRS if there is none.
#[cfg(target_arch = "x86_64")]
pub fn init(rsdp: u64) -> Found {
    let found = match intel::find(rsdp) {
        None => amd::find(rsdp),
        some => some,
    };
    settle(found, Vec::new())
}

/// An ARM machine's SMMUv3, where the device tree says (`smmu`), its
/// stream IDs the PCI host's `iommu-map` (`map`: first requester ID,
/// first stream ID, how many; empty: the same). `doorbells`: the pages
/// devices' messages are written to.
#[cfg(target_arch = "aarch64")]
pub fn init_tree(smmu: Option<u64>, map: &[(u32, u32, u32)], doorbells: Vec<u64>) -> Found {
    let found = smmu.map(|registers| arm::find(registers, map));
    settle(found, doorbells)
}

/// A RISC-V machine's IOMMU, where the device tree says (`iommu`), its
/// device IDs the PCI host's `iommu-map` (`map`); `files`: the IMSIC's
/// supervisor files, whose messages its MSI page tables take (None: no
/// IMSIC in use, and a device's message is an ordinary write - which
/// reaches nothing). `own`: the IOMMU's own function, when it is a PCI
/// one (rv-iommu-2) - `iommu` is then its BAR 0.
#[cfg(target_arch = "riscv64")]
pub fn init_tree(iommu: Option<u64>, map: &[(u32, u32, u32)], files: Option<kernel64::riscviommu::Files>, own: Option<Address>) -> Found {
    let found = iommu.map(|registers| riscv::find(registers, map, files, own));
    settle(found, Vec::new())
}

/// RV32 (K175, k175-rv32-1): no IOMMU driver yet - its 64-bit
/// registers and tables are RV64's (iommu/riscv.rs); the RV32 `virt` the
/// port boots has none. Devices use physical addresses, as with none.
#[cfg(target_arch = "riscv32")]
pub fn init_tree(_iommu: Option<u64>, _map: &[(u32, u32, u32)], _files: Option<kernel64::riscviommu::Files>, _own: Option<Address>) -> Found {
    settle(None, Vec::new())
}

type Units = (Vec<Box<dyn Unit>>, Vec<String>);

fn settle(found: Option<Result<Units, &'static str>>, everyone: Vec<u64>) -> Found {
    match found {
        // Nothing to wait for: drivers' bus mastering may go on now
        // (devices.rs's gate, which holds it back only where the IOMMU
        // is a PCI function the kernel keeps - and then until `enable`).
        None => {
            crate::devices::iommu_decided();
            Found::Nothing
        }
        Some(Err(why)) => {
            crate::devices::iommu_decided();
            Found::Unused(why)
        }
        Some(Ok((units, lines))) => {
            *STATE.lock() = Some(State::new(units, everyone));
            Found::Units(lines)
        }
    }
}

/// Gives function `address` a domain of its own, empty: from `enable`
/// on it reaches nothing until memory is mapped for it (`map_own`,
/// `map`). With its reserved memory, if the firmware names any. True
/// without a unit, or with none that claims it (it is not translated);
/// false if its unit has no domain or memory left.
pub fn attach(address: Address) -> bool {
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return true };
    if state.domain(address).is_some() {
        return true;
    }
    let Some(unit) = claimer(&state.units, address) else {
        // Units are in use, but none claims this function: a PC whose
        // DMAR has no catch-all unit and does not name it (K27). Its DMA
        // is not translated - it may reach any memory - so that is said,
        // once, as everything else the IOMMU does not confine is. Not
        // refused: firmware leaves out a function no unit sits in front
        // of, and its device must still work. (A unit that could not be
        // started, or one past the most used, is a `Dead` unit, which
        // claims its functions and refuses them: k221-rest-2's seventh
        // review.)
        if !state.unclaimed.contains(&address) {
            state.unclaimed.push(address);
            kprintln!("[iommu] {address}: in no remapping unit's scope - its DMA is not translated (it may reach all of memory)");
        }
        return true;
    };
    // A unit not working (broken, or one that never started: `Dead`)
    // is given nothing, and no tables are made for it.
    if state.units[unit].broken() {
        if !state.broken[unit] {
            state.broken[unit] = true;
            kprintln!("[iommu] remapping unit {unit} is not working: nothing is mapped through it");
        }
        return false;
    }
    // Domain 0 is kept out: VT-d reserves it when it caches entries
    // that are not present (CM), and an ASID of 0 is the CPUs' own.
    let id = state.given[unit] + 1;
    if id >= state.units[unit].domains() || id > u32::from(u16::MAX) {
        return false;
    }
    let coherent = state.units[unit].coherent();
    let Some(top) = table_pages(state.units[unit].top_pages(), coherent) else { return false };
    let tables = Tables { format: state.units[unit].format(), top, levels: state.units[unit].levels() };
    let Some(space) = Space::new(WINDOW.0, WINDOW.1) else { return false };
    let mut domain = Domain { address, unit, id: id as u16, tables, space };
    let mut frames = Frames { coherent };
    let mut one_to_one = state.units[unit].reserved(address);
    one_to_one.extend(state.everyone.iter().map(|&page| (page, page + PAGE)));
    for (start, end) in one_to_one {
        tables.map(&mut frames, start, start, (end - start) / PAGE, true);
        domain.space.window.remove(start, end);
    }
    // Given whether or not the unit confirmed it (k221-rest-2's second
    // review): an entry half made may have been seen with this number,
    // so it is never handed out again.
    state.given[unit] = id;
    if !state.units[unit].attach(address, id as u16, top) {
        // Refused because the unit is broken (k221-rest-2's sixth
        // review): marked here at once, so that `map` and `map_own`
        // refuse it before they map anything more through it.
        if state.units[unit].broken() {
            broke(&mut state.broken, unit);
        }
        return false;
    }
    state.domains.push(domain);
    true
}

/// Function `address`'s messages to the interrupt controller's page
/// `at` (its MSI address): let through where its unit needs telling
/// (RISC-V's MSI page table). True if nothing translates it; false if
/// they could not be let through - and then the message is not given.
#[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))] // (asked only on RISC-V)
pub fn allow_message(address: Address, at: u64) -> bool {
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return true };
    let Some(domain) = state.domain(address) else { return true };
    let (unit, id) = (domain.unit, domain.id);
    state.units[unit].allow_message(address, id, at & !(PAGE - 1))
}

/// What `map_own` did (k221-rest-2: "mapped" and "nothing translates
/// it" were one `true`, so a grant took back - and gave the window -
/// memory that was never taken out of it, had a domain come later).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Own {
    /// Mapped one to one in the function's domain: `unmap_own` it.
    Mapped,
    /// Nothing translates the function: its DMA reaches the memory as it
    /// is, and there is nothing to take back.
    Untranslated,
    /// A unit claims the function but it has no domain there (`attach`
    /// failed: no domain or memory left), so no entry: with translation
    /// on its DMA reaches nothing (k221-rest-2 review: said to be
    /// `Untranslated`, as if it reached all of memory). Nothing to take
    /// back.
    Blocked,
    /// Not mapped, and nothing of it left in the domain.
    Refused,
    /// Refused, and what it mapped part way may still be translated: its
    /// unit did not confirm taking it back (k221-rest-2's third review).
    /// Nothing to take back - but the frames must never be freed.
    Stuck,
}

/// Function `address`'s own DMA memory (`Device::dma`): mapped one to
/// one, until it goes (`unmap_own`).
///
/// Refused, nothing mapped, if any of its pages is mapped for the
/// device already (k221-rest-1): a program's memory given out there
/// (`map`, whose window is in physical memory's addresses) would be
/// written over, the device then reaching these frames where its driver
/// lent others - and `unmap_own` would give back addresses still in use.
/// Nothing does this today (init asks a device's DMA memory before its
/// driver maps anything), so this is a check, not a path.
pub fn map_own(address: Address, physical: u64, pages: u64) -> Own {
    // pseries (k171-2): the PHB's TCE table, which every DMA goes
    // through - one to one, as here (stack-night-2: its answer as an
    // `Own`).
    #[cfg(target_arch = "powerpc64")]
    {
        let _ = address;
        return if crate::arch::pci::map_own(physical, pages) { Own::Mapped } else { Own::Refused };
    }
    #[allow(unreachable_code)]
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return Own::Untranslated };
    let Some(unit) = state.domain(address).map(|domain| domain.unit) else {
        let claimed = state.units.iter().any(|unit| unit.claims(address) != Claim::No);
        return if claimed { Own::Blocked } else { Own::Untranslated };
    };
    if state.broken[unit] {
        return Own::Refused;
    }
    let coherent = state.units[unit].coherent();
    let Some(domain) = state.domain(address) else { return Own::Untranslated };
    if domain.tables.any_mapped(&Frames { coherent }, physical, pages) {
        return Own::Refused;
    }
    let end = physical + pages * PAGE;
    let (id, tables) = (domain.id, domain.tables);
    let device = &mut state.units[unit];
    let mut confirmed = true;
    // Out of the window, and out of `Held` (frames freed earlier, in use
    // again), only once mapped (`Space::own`, k221-rest-2).
    let map = || {
        let mut frames = Frames { coherent };
        // All or none (k225-rest-2's `map_all`): some of it mapped before
        // the unit's table memory ran out is taken back whole (none of
        // it was mapped before, checked above), so that a refusal leaves
        // nothing behind for the memory's grant to miss - and the unit
        // flushed, as it may have cached those (k221-rest-2).
        if tables.map_all(&mut frames, physical, physical, pages, true) {
            // Told each unit as it needs: its own state decides (as
            // `map`'s).
            confirmed = device.added(address, id);
            return true;
        }
        confirmed = device.flush(address, id);
        false
    };
    let Some(domain) = state.domains.iter_mut().find(|d| d.address == address) else { return Own::Refused };
    let mapped = domain.space.own(physical, end, map);
    if !confirmed {
        broke(&mut state.broken, unit);
    }
    match (mapped, confirmed) {
        (true, _) => Own::Mapped,
        (false, true) => Own::Refused,
        (false, false) => Own::Stuck,
    }
}

/// Takes back what `map_own` mapped (`Own::Mapped`), as the memory goes
/// (k221-rest-1: `Device::dma`'s and the screens' grants): the device
/// reaches those frames no more once this returns (flushed as `unmap`
/// is). The part of them inside the window goes back to it at once if
/// `until()` is None (the device never could reach them: bus mastering
/// never on while they were mapped), else once the driver-end count is
/// what it says (`release_held`, k221-rest-2).
///
/// `until` is asked after the flush, under the state lock (k221-rest-2's
/// second review: read by the caller before, a driver ending in between
/// had its `release_held` find nothing held yet, and the memory then
/// went back one driver end early). A driver end now either comes before
/// it, and is counted, or waits for the lock and finds it held.
///
/// False if its unit did not confirm (or is broken, and is not asked):
/// the device may still reach the frames, which must then never be freed
/// (k221-rest-2's third review: the grants freed them all the same).
#[must_use]
pub fn unmap_own(address: Address, physical: u64, pages: u64, until: impl FnOnce() -> Option<u64>) -> bool {
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return true };
    let flushed = take_out_own(state, address, physical, pages);
    if let Some(domain) = state.domain(address) {
        if flushed {
            domain.space.own_freed(physical, physical + pages * PAGE, until());
        } else {
            // Its unit may still translate them: out of the window for
            // good (`broke`).
            domain.space.held.lose();
        }
    }
    flushed
}

/// Function `address`'s driver ended for the `ends`-th time (its bus
/// mastering switched off): its freed DMA memory whose time has come
/// goes back to its window (k221-rest-2).
pub fn release_held(address: Address, ends: u64) {
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return };
    let Some(domain) = state.domain(address) else { return };
    domain.space.release(ends);
}

/// Where function `address`'s DMA to `at` goes, and whether it may write
/// there (None: nothing mapped) - its tables read as its unit reads
/// them. None (outer) if nothing translates it. For the kernel's
/// selftests (k221-rest-2, `Device::dma_selftest`).
pub fn translate(address: Address, at: u64) -> Option<Option<(u64, bool)>> {
    let mut held = STATE.lock();
    let state = held.as_mut()?;
    let unit = state.domain(address)?.unit;
    let coherent = state.units[unit].coherent();
    let domain = state.domain(address)?;
    Some(domain.tables.translate(&Frames { coherent }, at))
}

/// Bytes of function `address`'s freed DMA memory held out of its
/// window now (k221-rest-2), and its window's free bytes. None if
/// nothing translates it. For the selftests.
pub fn held_and_free(address: Address) -> Option<(u64, u64)> {
    let mut held = STATE.lock();
    let domain = held.as_mut()?.domain(address)?;
    Some((domain.space.held.held_bytes(), domain.space.window.free_bytes()))
}

/// Memory mapped one to one taken out of `address`'s tables, flushed:
/// the device reaches it no more once this returns. False if its unit
/// did not confirm the flush (then `broke`).
fn take_out_own(state: &mut State, address: Address, physical: u64, pages: u64) -> bool {
    let Some(domain) = state.domain(address) else { return true };
    let (unit, id, tables) = (domain.unit, domain.id, domain.tables);
    tables.unmap(&mut Frames { coherent: state.units[unit].coherent() }, physical, pages);
    flush(state, unit, address, id)
}

/// Unit `unit`'s flush of `address`'s domain: false if it did not
/// confirm it (then `broke`), or is broken already - and then it is not
/// asked (k221-rest-2's third review: each time a second's spin, with
/// interrupts off).
fn flush(state: &mut State, unit: usize, address: Address, id: u16) -> bool {
    if state.broken[unit] {
        return false;
    }
    let flushed = state.units[unit].flush(address, id);
    if !flushed {
        broke(&mut state.broken, unit);
    }
    flushed
}

/// Memory of a program's for function `address` (K80): its `frames`,
/// in order, at an address of the device's own below `limit`, taken
/// from its window; the device may write them if `write`, else only
/// read. `Unmapped::Refused` without a unit (nothing to confine with),
/// with no room, or refused with nothing left behind; `Unmapped::Stuck`
/// if refused part way and its unit did not confirm forgetting what was
/// mapped: the device may still reach some of `frames`, which must then
/// never be freed (k221-rest-2's fourth review).
pub fn map(address: Address, frames: &[PhysAddr], limit: u64, write: bool) -> Result<u64, Unmapped> {
    let mut held = STATE.lock();
    let state = held.as_mut().ok_or(Unmapped::Refused)?;
    let unit = state.domain(address).ok_or(Unmapped::Refused)?.unit;
    if state.broken[unit] {
        return Err(Unmapped::Refused);
    }
    let domain = state.domain(address).ok_or(Unmapped::Refused)?;
    let pages = frames.len() as u64;
    let at = domain.space.window.take(pages, limit.min(domain.tables.reach())).ok_or(Unmapped::Refused)?;
    let (unit, id, tables) = (domain.unit, domain.id, domain.tables);
    let mut memory = Frames { coherent: state.units[unit].coherent() };
    // Refused part way, what was mapped is taken out and flushed, as
    // `unmap` is (k221-rest-2: the flush had gone with the one after
    // every mapping, and a unit could keep the pages it cached
    // meanwhile). Each unit's own state decides, not the old shared
    // `on` (the second review: it was false if one unit would not
    // translate while others did) - a unit not translating asks for
    // nothing.
    // Not confirmed, the addresses stay out of the window (`broke`).
    let units = &mut state.units;
    let mut flushed = true;
    let flush = || flushed = units[unit].flush(address, id);
    if !tables.map_frames(&mut memory, at, frames.iter().map(|frame| frame.as_u64()), write, flush) {
        if !flushed {
            broke(&mut state.broken, unit);
            return Err(Unmapped::Stuck);
        }
        if let Some(domain) = state.domain(address) {
            domain.space.window.give(at, pages);
        }
        return Err(Unmapped::Refused);
    }
    // A unit that may cache "not there" (VT-d's caching mode) is told of
    // new pages too; one that does not needs only to see them (`added`,
    // k221-rest-2). Each unit's own state decides, as for the flush.
    if !state.units[unit].added(address, id) {
        broke(&mut state.broken, unit);
    }
    Ok(at)
}

/// Why `map` gave no address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmapped {
    /// Nothing of the frames is in the device's tables, or ever was.
    Refused,
    /// Refused part way, and the unit did not confirm that it forgot
    /// what was mapped: the frames must never be freed.
    Stuck,
}

/// Takes back what `map` gave: the device reaches those pages no more
/// once this returns - its unit's cached translations dropped, and its
/// writes in flight drained (each unit's flush waits for both). False if
/// its unit did not confirm (or is broken): the device may still reach
/// the frames, which must then never be freed (k221-rest-2's third
/// review).
#[must_use]
pub fn unmap(address: Address, at: u64, pages: u64) -> bool {
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return true };
    let Some(domain) = state.domain(address) else { return true };
    let (unit, id, tables) = (domain.unit, domain.id, domain.tables);
    tables.unmap(&mut Frames { coherent: state.units[unit].coherent() }, at, pages);
    if !flush(state, unit, address, id) {
        // Its unit may still translate them: out of the window for good.
        return false;
    }
    if let Some(domain) = state.domain(address) {
        domain.space.window.give(at, pages);
    }
    true
}

/// Translation on, on every unit: from now on a device reaches only
/// what is mapped for it. False if there is no unit, or one would not.
pub fn enable() -> bool {
    // pseries (k171-2): the TCE table translates from the start; it was
    // emptied at boot (arch/powerpc64/pci.rs).
    #[cfg(target_arch = "powerpc64")]
    {
        crate::devices::iommu_decided();
        return crate::arch::pci::translating();
    }
    #[allow(unreachable_code)]
    let mut held = STATE.lock();
    let Some(state) = held.as_mut() else { return false };
    let mut all = true;
    let mut started = 0;
    for (n, unit) in state.units.iter_mut().enumerate() {
        // One that never started is named, and does not keep the others'
        // "translation on" from being said (k221-rest-2's eighth review);
        // its functions were refused all along.
        if !unit.started() {
            state.broken[n] = true;
            kprintln!("[iommu] remapping unit {n} never started: its functions get no DMA memory and may not master the bus");
            continue;
        }
        started += 1;
        // A unit that would not translate, or is broken, never has
        // anything mapped through it (k221-rest-2's fifth review: it
        // went on lending its window's addresses, which a device not
        // translated would reach as physical memory).
        if !unit.enable() {
            all = false;
            if !state.broken[n] {
                state.broken[n] = true;
                kprintln!("[iommu] remapping unit {n} did not turn translation on: nothing is mapped through it");
            }
        }
    }
    state.enabled = true;
    let all = all && started > 0;
    // The functions whose bus mastering will be refused, said once
    // here (`may_master`): their unit does not translate. Their bus
    // mastering off now, if anything switched it on (k221-rest-2's
    // seventh review) - but a function the kernel keeps keeps its own
    // (the card for debugging: its DMA then not confined, and said).
    for domain in &state.domains {
        if may_master_in(state, domain.address) {
            continue;
        }
        if crate::devices::kept(domain.address) {
            kprintln!("[iommu] {}: kept by the kernel, behind a unit that does not translate - its DMA is not confined", domain.address);
            continue;
        }
        // Offer switched every endpoint's off but the boot screen's
        // (k221-rest-2's ninth review); the gate kept drivers from
        // switching any on before this.
        if crate::devices::boot_display(domain.address) {
            kprintln!("[iommu] {}: its unit does not translate - its driver's bus mastering will be refused; the firmware's, kept for the boot framebuffer, is not confined", domain.address);
            continue;
        }
        let was_on = crate::devices::clear_bus_master(domain.address);
        kprintln!(
            "[iommu] {}: its unit does not translate - its bus mastering will be refused{}",
            domain.address,
            if was_on { ", and was switched off" } else { "" }
        );
    }
    drop(held);
    // Translating now (or, if a unit would not, never going to be):
    // drivers' bus mastering may go on (devices.rs's gate).
    crate::devices::iommu_decided();
    all
}

/// Whether function `address`'s driver may turn its bus mastering on
/// (k221-rest-2's sixth review): not once translation was asked for,
/// if the unit that claims it does not translate - its DMA would reach
/// all of physical memory. A unit that broke later, translating, still
/// lets it: its devices stay confined to their tables. True with no
/// unit, for a function no unit claims, and before `enable`.
pub fn may_master(address: Address) -> bool {
    let held = STATE.lock();
    held.as_ref().is_none_or(|state| may_master_in(state, address))
}

/// Whether function `address`'s DMA is confined now (ddk-1,
/// abi::device::CONFINED): translation was asked for (`enable` ran), the
/// unit that claims it translates, and the function has a domain on that
/// unit - so what it reaches is what its tables hold. A unit that broke
/// later (a flush not confirmed) still confines: its devices keep to
/// their tables, though nothing new is mapped through it. False with no
/// unit, for a function none claims, and before `enable` - and for a
/// function the firmware reserves memory for (an RMRR: mapped one to one
/// and writable for good, the ddk design's second review - so a driver
/// could write firmware's memory through it; Linux's VFIO refuses such
/// a device too).
pub fn confines(address: Address) -> bool {
    let held = STATE.lock();
    let Some(state) = held.as_ref() else { return false };
    if !state.enabled {
        return false;
    }
    let Some(n) = claimer(&state.units, address) else { return false };
    state.units[n].translating() && state.units[n].reserved(address).is_empty() && state.domains.iter().any(|domain| domain.address == address && domain.unit == n)
}

/// `may_master`, the state held.
fn may_master_in(state: &State, address: Address) -> bool {
    if !state.enabled {
        return true;
    }
    claimer(&state.units, address).is_none_or(|n| state.units[n].translating())
}

/// VT-d's fault interrupt: each fault recorded, said, and cleared.
#[cfg(target_arch = "x86_64")]
pub fn faults() {
    intel::faults();
}

/// No unit on i686 (k175-5b-1): nothing to record.
#[cfg(target_arch = "x86")]
pub fn faults() {}

/// From CPU 0's tick: what AMD-Vi's and the SMMU's event queues hold
/// (and RISC-V's IOMMU's fault queue),
/// said. They are read rather than waited for with an interrupt - the
/// SMMU's may be wired or a message, board by board, and AMD-Vi's is a
/// message from the unit's own PCI function - and a tick is soon
/// enough for a report. No lock: each reads its own queue, on CPU 0
/// only; one register read when there is nothing.
pub fn poll() {
    // A burst of refusals that ended, its count said (`may_say`).
    let hidden = REFUSALS.hidden_after(crate::interrupts::ticks(), crate::interrupts::HZ);
    if hidden > 0 {
        kprintln!("[iommu] {hidden} more refusal(s) not said (at most {SAY_MOST} a second)");
    }
    #[cfg(target_arch = "x86_64")]
    amd::poll();
    #[cfg(target_arch = "aarch64")]
    arm::poll();
    #[cfg(target_arch = "riscv64")]
    riscv::poll();
}

/// Refusals said in a second at most (k221-rest-2's ninth review): a
/// device the firmware left mastering, now switched off from memory,
/// may fault until its driver resets it.
const SAY_MOST: u32 = 20;
static REFUSALS: kernel64::saylimit::SayLimit = kernel64::saylimit::SayLimit::new();

/// Whether a refusal may be said now; the count of those not said
/// before it said first. Every unit's refusal lines ask this.
pub(crate) fn may_say() -> bool {
    match REFUSALS.ask(crate::interrupts::ticks(), crate::interrupts::HZ, SAY_MOST) {
        Some(0) => true,
        Some(hidden) => {
            kprintln!("[iommu] {hidden} more refusal(s) not said (at most {SAY_MOST} a second)");
            true
        }
        None => false,
    }
}

/// A refusal, said the same way by every kind (iommu-test.sh reads it):
/// the function, what it did, the page, why. `write` None: the unit
/// did not say which.
pub(crate) fn say_refused(address: Address, write: Option<bool>, page: u64, why: &str) {
    let what = match write {
        Some(true) => "writing",
        Some(false) => "reading",
        None => "reaching",
    };
    if may_say() {
        kprintln!("[iommu] refused: {address} {what} {page:#x} - {why}");
    }
}
