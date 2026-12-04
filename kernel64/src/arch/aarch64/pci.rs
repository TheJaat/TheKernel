//! PCI Express on AArch64 (K167): its configuration space in memory
//! (ECAM), where the device tree's host bridge says, and the windows
//! its devices' registers are put in.
//!
//! A PC's firmware gives every device's BARs their addresses before the
//! kernel starts. A machine started without firmware (QEMU's `virt`
//! with `-kernel`) leaves them all at zero, so the kernel places them
//! itself, in the bridge's windows - below 4 GiB first, as a 32-bit BAR
//! must be and as most devices' are. A BAR firmware did place, inside a
//! window, is left where it is.
//!
//! Buses behind a bridge (a PCI Express root port, a switch) are
//! numbered by the kernel too, and each bridge given a window with its
//! devices' BARs inside (K207, `pci::assign_bridges`). Each bus's
//! configuration space is mapped as the numbering reaches it - a MiB a
//! bus, only the buses there are - and a bus never numbered reads as
//! empty.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use kernel64::devicetree::{PciHost, PciSpace};
use kernel64::pci::{self, Address, ConfigSpace, Device, Window};
use kernel64::sync::SpinLock;

use crate::mm;

/// The ECAM's physical address (its first bus's); 0 if there is no bus.
static ECAM: AtomicU64 = AtomicU64::new(0);
static FIRST_BUS: AtomicU8 = AtomicU8::new(0);
/// The highest bus the ECAM has (the tree's bus-range).
static LAST_BUS: AtomicU8 = AtomicU8::new(0);
/// Each bus's configuration space, mapped (0: not mapped). Mapped only
/// at boot, while the buses are numbered (`init`).
static BUSES: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
/// The highest bus numbered: the scan stops there.
static NUMBERED: AtomicU8 = AtomicU8::new(0);
/// Whether the bridge's devices see the CPUs' caches (K164).
static COHERENT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The windows for memory BARs: (above 4 GiB, the window).
static WINDOWS: SpinLock<Vec<(bool, Window)>> = SpinLock::new(Vec::new());

/// Maps the host bridge's first bus and keeps its windows. False if
/// there is no memory window to place devices in.
pub fn init(host: &PciHost) -> bool {
    let mut windows = WINDOWS.lock();
    for window in host.windows() {
        match window.space {
            PciSpace::Memory32 => windows.push((false, Window::new(window.pci, window.cpu, window.size))),
            PciSpace::Memory64 => windows.push((true, Window::new(window.pci, window.cpu, window.size))),
            PciSpace::Io => {} // ports: no instruction reaches them here
        }
    }
    if windows.is_empty() {
        return false;
    }
    drop(windows);
    FIRST_BUS.store(host.first_bus, Ordering::Relaxed);
    LAST_BUS.store(host.last_bus, Ordering::Relaxed);
    NUMBERED.store(host.first_bus, Ordering::Relaxed);
    COHERENT.store(host.coherent, Ordering::Relaxed);
    ECAM.store(host.ecam.start, Ordering::Release);
    map_bus(host.first_bus);
    // The bridges numbered and given windows, from the first window
    // below 4 GiB, before any device on the first bus is placed in it.
    let done = {
        let mut windows = WINDOWS.lock();
        windows.iter_mut().find(|(above, _)| !above).map(|(_, window)| pci::assign_bridges(&mut Numbering, host.first_bus, host.last_bus, window))
    };
    kprintln!(
        "[pci] PCI Express: configuration space at {:#x}, bus {}{}; {}",
        host.ecam.start,
        host.first_bus,
        match done {
            Some(done) if done.bridges > 0 => alloc::format!(
                "; {} bridge{} numbered, buses {} to {}, {} BAR{} behind them placed{}",
                done.bridges,
                if done.bridges == 1 { "" } else { "s" },
                host.first_bus,
                done.last_bus,
                done.placed,
                if done.placed == 1 { "" } else { "s" },
                if done.dropped > 0 { alloc::format!(", {} with no room", done.dropped) } else { alloc::string::String::new() }
            ),
            _ => alloc::string::String::new(),
        },
        // Not coherent: each driver's DMA memory is mapped uncached
        // (K206, `device.rs`'s `uncached_for_device`).
        if host.coherent { "device memory coherent with the caches" } else { "devices do NOT see the caches: their DMA memory uncached" }
    );
    if let Some(done) = done {
        NUMBERED.store(done.last_bus, Ordering::Relaxed);
    }
    true
}

/// Maps `bus`'s MiB of configuration space, if it is in the ECAM and not
/// mapped yet. At boot only (`init`): a map in an interrupt could not.
fn map_bus(bus: u8) {
    let (first, last) = (FIRST_BUS.load(Ordering::Relaxed), LAST_BUS.load(Ordering::Relaxed));
    let ecam = ECAM.load(Ordering::Acquire);
    if ecam == 0 || bus < first || bus > last || BUSES[usize::from(bus)].load(Ordering::Acquire) != 0 {
        return;
    }
    let mapped = mm::map_mmio(ecam + (u64::from(bus - first) << 20), 1 << 20);
    BUSES[usize::from(bus)].store(mapped, Ordering::Release);
}

/// Configuration space while the bridges are numbered: each bus mapped
/// as it is first touched.
struct Numbering;

impl ConfigSpace for Numbering {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        map_bus(address.bus);
        Config.read32(address, offset)
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        map_bus(address.bus);
        Config.write32(address, offset, value)
    }
}

/// Whether the bus's devices see the CPUs' caches: the tree's
/// "dma-coherent" on the bridge (K164).
pub fn coherent() -> bool {
    COHERENT.load(Ordering::Relaxed)
}

/// Configuration space through the ECAM.
pub struct Config;

/// The mapped address of a function's register, if it is on the bus.
fn register(address: Address, offset: u8) -> Option<*mut u32> {
    let base = BUSES[usize::from(address.bus)].load(Ordering::Acquire);
    (base != 0).then(|| (base + pci::ecam_offset(address, address.bus, u16::from(offset & 0xFC))) as *mut u32)
}

impl ConfigSpace for Config {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        // Nothing there reads as all ones, as on a bus.
        // SAFETY: a register in the mapped bus's configuration space;
        // a read has no side effect there.
        register(address, offset).map_or(u32::MAX, |at| unsafe { at.read_volatile() })
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        if let Some(at) = register(address, offset) {
            // SAFETY: as above; the kernel's own device setup is the
            // only writer.
            unsafe { at.write_volatile(value) };
        }
    }
}

/// The functions on the bus (none if there is no bus).
pub fn scan(config: &mut Config) -> Vec<Device> {
    if ECAM.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let first = FIRST_BUS.load(Ordering::Relaxed);
    pci::scan_buses(config, first..=NUMBERED.load(Ordering::Relaxed))
}

/// The CPU's address for a BAR at `pci` on the bus, if a window holds it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    WINDOWS.lock().iter().find_map(|(_, window)| window.to_cpu(pci))
}

/// A place for a memory BAR of `size` bytes: in a window below 4 GiB,
/// or, for a 64-bit BAR, above it if that is full. (bus, CPU) addresses.
pub fn place_bar(size: u64, wide: bool) -> Option<(u64, u64)> {
    let mut windows = WINDOWS.lock();
    for high in [false, true] {
        if high && !wide {
            break;
        }
        for (_, window) in windows.iter_mut().filter(|(above, _)| *above == high) {
            if let Some(at) = window.place(size) {
                return window.to_cpu(at).map(|cpu| (at, cpu));
            }
        }
    }
    None
}
