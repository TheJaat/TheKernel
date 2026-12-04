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
//! Only the first bus is looked at: devices on QEMU's `virt` sit on it.
//! Buses behind a bridge would need bus numbers given to the bridge,
//! which, without firmware, nobody has done.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use kernel64::devicetree::{PciHost, PciSpace};
use kernel64::pci::{self, Address, ConfigSpace, Device, Window};
use kernel64::sync::SpinLock;

use crate::mm;

/// The first bus's configuration space, mapped; 0 if there is no bus.
static ECAM: AtomicU64 = AtomicU64::new(0);
static FIRST_BUS: AtomicU8 = AtomicU8::new(0);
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
    let mapped = mm::map_mmio(host.ecam.start, 1 << 20);
    FIRST_BUS.store(host.first_bus, Ordering::Relaxed);
    COHERENT.store(host.coherent, Ordering::Relaxed);
    ECAM.store(mapped, Ordering::Release);
    kprintln!(
        "[pci] PCI Express: configuration space at {:#x}, bus {}; {}",
        host.ecam.start,
        host.first_bus,
        // Not coherent: each driver's DMA memory is mapped uncached
        // (K206, `device.rs`'s `uncached_for_device`).
        if host.coherent { "device memory coherent with the caches" } else { "devices do NOT see the caches: their DMA memory uncached" }
    );
    true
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
    let base = ECAM.load(Ordering::Acquire);
    (base != 0 && address.bus == FIRST_BUS.load(Ordering::Relaxed))
        .then(|| (base + pci::ecam_offset(address, address.bus, u16::from(offset & 0xFC))) as *mut u32)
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
    pci::scan_buses(config, first..=first)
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
