//! PCI on pseries (k171-2): the partition's PCI host bridge (PHB), as
//! PAPR gives it - which is not as a PC or an ECAM bridge does:
//!
//!   - **Configuration space** is reached through RTAS, not memory:
//!     `ibm,read-pci-config` and `ibm,write-pci-config`, with the PHB's
//!     BUID (its `reg`) and kernel64::ppc64::phb's configuration address.
//!     Every access is an RTAS call (rtas.rs), so slow - but only the
//!     kernel's setup and a driver's capability reads make them.
//!   - **Its windows** - where its memory BARs are, in the CPU's addresses
//!     - are its `ranges` (firmware.rs). SLOF has placed every BAR it
//!     found already; devices.rs keeps those, and places one SLOF left at
//!     0 above everything SLOF used (`init`).
//!   - **DMA goes through the PHB's TCE table**, always: a device's
//!     address is translated by the table the hypervisor keeps, one entry
//!     per 4 KiB page of the window (`ibm,dma-window`). An empty entry
//!     refuses the access. The kernel empties the whole table at boot
//!     (H_STUFF_TCE: whatever the firmware's own drivers left is gone),
//!     and maps a device's DMA memory into it one to one as it is given
//!     out (`map_own`, from iommu.rs) - so a driver is told the physical
//!     address as on every machine, and its device reaches that memory
//!     and nothing else. The table is the PHB's, shared by every function
//!     behind it (spapr makes the PHB one partitionable endpoint), so
//!     functions are confined from the rest of memory, not from each
//!     other.
//!
//!   - **Interrupts are messages the hypervisor writes** (k171-3): the
//!     partition asks `ibm,change-msi` for a function's MSI-X messages,
//!     all its table has (up to 16) at the first request, and the
//!     hypervisor gives each an XICS source and writes its message into
//!     the table; `ibm,query-interrupt-source-number` names each one's
//!     source. Entry n's source is routed (`ibm,set-xive`, `ibm,int-on`)
//!     to CPU n's server (of those running) when a driver asks for entry
//!     n, with a new device line; devices.rs then only unmasks the entry.
//!     mod.rs's `external` fires the line when the source arrives.
//!
//! I/O BARs are not placed (the PHB's I/O window is not used): virtio's
//! modern interface is in memory. A function with MSI and no MSI-X, or
//! only a pin (its LSI, through `interrupt-map`), is polled still.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::pci::{self, Address, ConfigSpace, Device, Window};
use kernel64::ppc64::phb::{self, Space};
use kernel64::ppc64::{hcall, tce};
use kernel64::sync::SpinLock;

use super::firmware::{said, Bridge};
use super::hv;
use super::rtas::{self, Token};
use crate::irqlock::IrqLock;
use kernel64::ppc64::msi::{self, Granted};

/// The XICS priority a function's message is given: as the vty's, one
/// every CPPR here (0xFF) lets in.
const PRIORITY: u32 = 5;

/// Each function's sources, as `ibm,change-msi` gave them, by entry.
static GIVEN: SpinLock<Vec<(Address, Vec<u32>)>> = SpinLock::new(Vec::new());
/// Each source routed to a device line: (source, the line's number, the
/// line). Read by `external`, in an interrupt.
type Routed = (u32, usize, &'static crate::interrupts::InterruptLine);
static ROUTED: IrqLock<Vec<Routed>> = IrqLock::new(Vec::new());
/// Device lines taken for a source whose routing RTAS refused (k171-3's
/// review): kept for that source's next try - lines are never given
/// back (`interrupts::allocate_device_line`), so a retry must not take
/// another.
static UNROUTED: SpinLock<Vec<(u32, usize, &'static crate::interrupts::InterruptLine)>> = SpinLock::new(Vec::new());
/// Messages taken, all functions together.
static MESSAGES: AtomicU64 = AtomicU64::new(0);

/// Whether `init` found a bridge it can reach.
static PRESENT: AtomicBool = AtomicBool::new(false);
/// Its 32-bit and 64-bit memory windows, past what SLOF placed.
static MEMORY32: SpinLock<Option<Window>> = SpinLock::new(None);
static MEMORY64: SpinLock<Option<Window>> = SpinLock::new(None);
/// The TCE table is empty and ready (`init`), and the pages mapped in it.
static TCE_READY: AtomicBool = AtomicBool::new(false);
static TCE_MAPPED: AtomicU64 = AtomicU64::new(0);

/// Ports: none (no I/O window used). `process.rs`'s port mapping asks.
pub const FIRST_PORT: u64 = 0;

fn bridge() -> Option<Bridge> {
    said().bridge
}

/// What `init` found, for the boot log.
pub struct Found {
    pub bridge: Bridge,
    pub tce_cleared: Result<u64, i64>,
}

/// Starts using the firmware's first PHB: its windows, past the highest
/// BAR SLOF placed in each, and its TCE table emptied. None if there is
/// none, or RTAS has no configuration calls.
pub fn init() -> Option<Found> {
    let bridge = bridge()?;
    if rtas::token(Token::ReadPciConfig) == 0 || rtas::token(Token::WritePciConfig) == 0 {
        return None;
    }
    PRESENT.store(true, Ordering::Release);

    // The windows, each beginning past the BARs SLOF already put there.
    let mut config = Config;
    let found = scan(&mut config);
    let mut highest = [0u64; 2];
    for device in &found {
        for index in 0..6u8 {
            if let Some(pci::Bar::Memory { base, size, .. }) = pci::bar(&mut config, device.address, index) {
                if base != 0 {
                    for (n, space) in [Space::Memory32, Space::Memory64].into_iter().enumerate() {
                        if window_of(&bridge, space).is_some_and(|r| base >= r.pci && base - r.pci < r.size) {
                            highest[n] = highest[n].max(base + size);
                        }
                    }
                }
            }
        }
    }
    for (n, (space, slot)) in [(Space::Memory32, &MEMORY32), (Space::Memory64, &MEMORY64)].into_iter().enumerate() {
        if let Some(range) = window_of(&bridge, space) {
            let start = highest[n].max(range.pci).min(range.pci + range.size);
            *slot.lock() = Some(Window::new(start, range.cpu + (start - range.pci), range.pci + range.size - start));
        }
    }

    // The TCE table: every entry emptied, a run at a time.
    let tce_cleared = match bridge.dma {
        Some(window) => clear(window).map(|()| window.entries()),
        None => Err(-1),
    };
    TCE_READY.store(tce_cleared.is_ok(), Ordering::Release);
    Some(Found { bridge, tce_cleared })
}

fn window_of(bridge: &Bridge, space: Space) -> Option<phb::Range> {
    bridge.ranges.iter().flatten().find(|range| range.space == space).copied()
}

/// Empties every entry of `window`'s table: H_STUFF_TCE with 0, 512
/// entries a call. The hypervisor's answer if it refuses one.
fn clear(window: tce::Window) -> Result<(), i64> {
    let mut at = window.base;
    let end = window.base + window.size;
    while at < end {
        let run = ((end - at) / tce::PAGE).min(512);
        let (result, _) = hv::call(hcall::STUFF_TCE, [u64::from(window.liobn), at, 0, run, 0, 0]);
        if result != hcall::SUCCESS {
            return Err(result);
        }
        at += run * tce::PAGE;
    }
    Ok(())
}

/// Whether a bridge is in use.
pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

/// QEMU's PHB sees the caches (as a real POWER's: its DMA is coherent).
pub fn coherent() -> bool {
    true
}

/// A device's own DMA memory (iommu.rs's `map_own`): `pages` pages from
/// `physical` put in the TCE table one to one, for the device to read
/// and write. False if the table is not ready, the pages are outside the
/// window, or the hypervisor refused an entry (and then none is left).
pub fn map_own(physical: u64, pages: u64) -> bool {
    let Some(window) = bridge().and_then(|b| b.dma).filter(|_| TCE_READY.load(Ordering::Acquire)) else { return false };
    if !window.holds(physical, pages) {
        return false;
    }
    for n in 0..pages {
        let page = physical + n * tce::PAGE;
        let (result, _) = hv::call(hcall::PUT_TCE, [u64::from(window.liobn), page, tce::entry(page, true, true), 0, 0, 0]);
        if result != hcall::SUCCESS {
            for back in 0..n {
                let page = physical + back * tce::PAGE;
                hv::call(hcall::PUT_TCE, [u64::from(window.liobn), page, 0, 0, 0, 0]);
            }
            return false;
        }
    }
    TCE_MAPPED.fetch_add(pages, Ordering::Relaxed);
    true
}

/// Whether DMA is translated: the table is ready.
pub fn translating() -> bool {
    TCE_READY.load(Ordering::Acquire)
}

/// What the table holds for DMA address `at` (H_GET_TCE), for the
/// boot's check.
pub fn tce_at(at: u64) -> Option<u64> {
    let window = bridge()?.dma?;
    let (result, [entry, ..]) = hv::call(hcall::GET_TCE, [u64::from(window.liobn), at, 0, 0, 0, 0]);
    (result == hcall::SUCCESS).then_some(entry)
}

/// The table's check, at boot: an entry written for a page of the
/// kernel's, read back as written (H_GET_TCE), emptied, read back empty.
pub fn selftest_tce() {
    let Some(window) = bridge().and_then(|b| b.dma).filter(|_| translating()) else { return };
    let frame = crate::mm::with_frames(|frames| frames.allocate()).expect("a frame for the TCE check").as_u64();
    let put = window.holds(frame, 1) && map_own(frame, 1);
    let written = tce_at(frame);
    hv::call(hcall::PUT_TCE, [u64::from(window.liobn), frame, 0, 0, 0, 0]);
    let emptied = tce_at(frame);
    TCE_MAPPED.fetch_sub(u64::from(put), Ordering::Relaxed);
    crate::mm::with_frames(|frames| frames.free(kernel64::memory::addr::PhysAddr::new(frame)));
    if !put {
        kprintln!("[selftest] TCE: the page at {frame:#x} is outside the window, or H_PUT_TCE refused it: not checked");
        return;
    }
    assert_eq!(written, Some(tce::entry(frame, true, true)), "the TCE written for {frame:#x} reads back differently");
    assert_eq!(emptied, Some(0), "the TCE emptied for {frame:#x} reads back not empty");
    kprintln!("[selftest] TCE: DMA address {frame:#x} mapped to its own page, read and write, read back through H_GET_TCE; emptied, read back empty");
}

/// The sources the hypervisor gives function `address`'s MSI-X
/// messages, asked once, for as many as its table has (up to
/// msi::MOST); asked again for fewer if it says so. None if it gives
/// none.
fn sources(address: Address, entries: u16) -> Option<Vec<u32>> {
    if let Some((_, given)) = GIVEN.lock().iter().find(|(at, _)| *at == address) {
        return Some(given.clone());
    }
    let bridge = bridge().filter(|_| present())?;
    let config = phb::config_address(address.bus, address.device, address.function, 0);
    let mut wanted = msi::wanted(entries);
    let mut out = [0u32; 4];
    let count = loop {
        let status = rtas::call(Token::ChangeMsi, &msi::change_inputs(config, bridge.buid, msi::FUNCTION_MSIX, wanted), &mut out)?;
        if status != 0 {
            kprintln!("[pci] {address}: ibm,change-msi refused {wanted} MSI-X messages ({status})");
            return None;
        }
        match msi::granted(&out, wanted) {
            Granted::All(count) => break count,
            Granted::AskFor(fewer) if fewer < wanted => {
                // Real PAPR has given the fewer already; QEMU, past the
                // table, none (k171-3's review): given back either way
                // before asking again - QEMU refuses to give back what
                // it never gave, which changes nothing.
                release_messages(config, bridge.buid);
                wanted = fewer;
            }
            _ => {
                kprintln!("[pci] {address}: ibm,change-msi gave {} of {wanted} MSI-X messages", out[1]);
                if out[1] != 0 {
                    release_messages(config, bridge.buid);
                }
                return None;
            }
        }
    };
    let mut given = Vec::with_capacity(usize::from(count));
    for n in 0..count {
        let mut out = [0u32; 3];
        match rtas::call(Token::QueryInterruptSource, &msi::query_inputs(config, bridge.buid, n), &mut out) {
            Some(0) if out[1] != 0 => given.push(out[1]),
            answer => {
                kprintln!("[pci] {address}: ibm,query-interrupt-source-number for message {n} answered {answer:?}");
                // The messages change-msi gave go back (k171-3's review:
                // they were kept, and the function's next try asked for
                // more on top of them).
                release_messages(config, bridge.buid);
                return None;
            }
        }
    }
    kprintln!(
        "[pci] {address}: {count} MSI-X message(s) from the hypervisor (ibm,change-msi), XICS sources {:#x}-{:#x}",
        given[0],
        given[given.len() - 1]
    );
    GIVEN.lock().push((address, given.clone()));
    Some(given)
}

/// A function's messages given back (`ibm,change-msi`'s reset, which
/// releases what it gave). Its answer is not needed: nothing else can be
/// done if it refuses.
fn release_messages(config: u32, buid: u64) {
    let mut out = [0u32; 4];
    let _ = rtas::call(Token::ChangeMsi, &msi::change_inputs(config, buid, msi::FUNCTION_REMOVE, 0), &mut out);
}

/// MSI-X entry `index` of function `address` (with `entries` in its
/// table) on a new device line: its source routed to `msi::entry_cpu`'s
/// server and turned on. The line, and the source. None if the
/// hypervisor gives no messages, no line is left, or RTAS refuses the
/// routing - the device then polls.
///
/// A source is recorded as routed (`ROUTED`, which `message` and the
/// next request read) only once `ibm,set-xive` has said yes, and taken
/// back if `ibm,int-on` then refuses (k171-3's review: recorded first,
/// a refused source was found by the next request and given back as
/// routed, and blk waited on a line that never fires). A refused
/// source's line is kept for its next try (`UNROUTED`).
///
/// An offline CPU (K256) keeps the sources routed to it: PowerPC64 never
/// switches a CPU off (`can_power_off`), and an offline CPU idles with
/// its interrupts let in, so it still takes them and fires their lines;
/// the threads they wake run on the CPUs online.
pub fn msix_line(address: Address, index: u16, entries: u16) -> Option<(&'static crate::interrupts::InterruptLine, u32)> {
    let source = *sources(address, entries)?.get(usize::from(index))?;
    if let Some(&(_, _, line)) = ROUTED.lock().iter().find(|&&(routed, ..)| routed == source) {
        return Some((line, source));
    }
    let kept = {
        let mut unrouted = UNROUTED.lock();
        unrouted.iter().position(|&(kept, ..)| kept == source).map(|at| unrouted.swap_remove(at))
    };
    let (n, line) = match kept {
        Some((_, n, line)) => (n, line),
        None => crate::interrupts::allocate_device_line()?,
    };
    let cpu = msi::entry_cpu(index, super::smp::running());
    let server = super::smp::server(cpu) as u32;
    let mut status = [0u32; 1];
    let routed = rtas::call(Token::SetXive, &[source, server, PRIORITY], &mut status);
    let on = if routed == Some(0) {
        // Recorded before it is turned on, so that its first message is
        // known as the function's (`message`).
        ROUTED.lock().push((source, n, line));
        let on = rtas::call(Token::IntOn, &[source], &mut status);
        if on != Some(0) {
            ROUTED.lock().retain(|&(routed, ..)| routed != source);
        }
        on
    } else {
        None
    };
    if routed != Some(0) || on != Some(0) {
        kprintln!("[pci] {address}: XICS source {source:#x} not turned on (ibm,set-xive {routed:?}, ibm,int-on {on:?})");
        UNROUTED.lock().push((source, n, line));
        return None;
    }
    kprintln!("[pci] {address}: MSI-X entry {index} is XICS source {source:#x}, to CPU {cpu} (server {server})");
    Some((line, source))
}

/// From `external`: whether `source` is a function's message, and if so
/// its line fired.
pub fn message(source: u32) -> bool {
    let Some(n) = ROUTED.lock().iter().find(|&&(routed, ..)| routed == source).map(|&(_, n, _)| n) else { return false };
    let taken = MESSAGES.fetch_add(1, Ordering::Relaxed) + 1;
    crate::interrupts::device_fired(n);
    // Said now and then, so that a log shows they keep coming.
    if taken == 1 || taken == 10 || taken == 100 || taken == 1000 || taken == 10_000 {
        kprintln!("[pci] {taken} interrupt(s) from PCI functions' messages so far, the last from XICS source {source:#x}");
    }
    true
}

/// Pages mapped for devices so far.
pub fn tce_mapped() -> u64 {
    TCE_MAPPED.load(Ordering::Relaxed)
}

/// Configuration space through RTAS.
pub struct Config;

impl Config {
    fn read(address: Address, offset: u8, size: u32) -> u32 {
        let Some(bridge) = bridge().filter(|_| present()) else { return u32::MAX };
        if address.bus < bridge.buses.0 || address.bus > bridge.buses.1.max(bridge.buses.0) {
            return u32::MAX;
        }
        let place = phb::config_address(address.bus, address.device, address.function, u16::from(offset));
        let mut out = [0u32; 2];
        match rtas::call(Token::ReadPciConfig, &[place, (bridge.buid >> 32) as u32, bridge.buid as u32, size], &mut out) {
            Some(0) => out[1],
            _ => u32::MAX,
        }
    }

    fn write(address: Address, offset: u8, size: u32, value: u32) {
        let Some(bridge) = bridge().filter(|_| present()) else { return };
        if address.bus < bridge.buses.0 || address.bus > bridge.buses.1.max(bridge.buses.0) {
            return;
        }
        let place = phb::config_address(address.bus, address.device, address.function, u16::from(offset));
        let mut out = [0u32; 1];
        rtas::call(Token::WritePciConfig, &[place, (bridge.buid >> 32) as u32, bridge.buid as u32, size, value], &mut out);
    }
}

impl ConfigSpace for Config {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        Self::read(address, offset & !3, 4)
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        Self::write(address, offset & !3, 4, value);
    }

    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        Self::write(address, offset, 1, u32::from(value));
    }

    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        Self::write(address, offset & !1, 2, u32::from(value));
    }
}

/// The functions on the bridge's first bus, and (k171-3) on the buses
/// behind the PCI-to-PCI bridges there, as SLOF numbered them.
pub fn scan(config: &mut Config) -> Vec<Device> {
    let Some(bridge) = bridge().filter(|_| present()) else { return Vec::new() };
    let root = bridge.buses.0;
    let last = pci::last_bus_behind(config, root, bridge.buses.1.max(root));
    pci::scan_buses(config, root..=last)
}

/// The CPU's address for a BAR at `pci` on the bus, if a memory window
/// has it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    let bridge = bridge()?;
    bridge
        .ranges
        .iter()
        .flatten()
        .filter(|range| matches!(range.space, Space::Memory32 | Space::Memory64))
        .find(|range| pci >= range.pci && pci - range.pci < range.size)
        .map(|range| range.cpu + (pci - range.pci))
}

/// No I/O window used: an I/O BAR is not placed.
pub fn place_io_bar(_bus: u8, _base: u64, _size: u32) -> Option<u64> {
    None
}

/// No ports.
pub fn ports_page(_port: u32) -> Option<u64> {
    None
}

/// A place for a memory BAR of `size` bytes, at least a page of its
/// own: in the 64-bit window for a 64-bit BAR, else the 32-bit one.
/// (bus, CPU) addresses.
pub fn place_bar(size: u64, wide: bool) -> Option<(u64, u64)> {
    let size = size.max(kernel64::memory::addr::PAGE_SIZE);
    let windows: [&SpinLock<Option<Window>>; 2] = if wide { [&MEMORY64, &MEMORY32] } else { [&MEMORY32, &MEMORY32] };
    for slot in windows {
        let mut held = slot.lock();
        if let Some(window) = held.as_mut() {
            if let Some(at) = window.place(size) {
                return window.to_cpu(at).map(|cpu| (at, cpu));
            }
        }
    }
    None
}
