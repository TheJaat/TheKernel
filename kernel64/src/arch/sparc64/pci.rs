//! PCI on sun4u (k173-6): the Sabre bridge's bus, configured through
//! its configuration space at a physical address (kernel64::sparc64::
//! sabre says where), little-endian through the CPU's little-endian
//! physical ASI.
//!
//! Bus 0 holds the bridge itself and the two Simba bridges. Bus A (the
//! Simba at 00:01.1) is the board's own: the EBus with the console, the
//! power switch and the NVRAM, the NIC, the IDE, the VGA - OpenBIOS's
//! and the kernel's, never offered to init. Bus B (00:01.0) has the
//! slots for cards (QEMU's `bus=pciB`): its functions go to init, as a
//! PC's do.
//!
//! OpenBIOS numbers the buses and places every BAR of the functions it
//! finds, inside the Simbas' windows, before the kernel starts; the
//! kernel keeps what it placed (devices.rs keeps a BAR the window has)
//! and places none itself (`place_bar`: there is no room it knows is
//! free inside a Simba's window). A function's pin arrives on Sabre's
//! line for its slot (`sabre::bus_b_line`), which is what OpenBIOS's
//! interrupt-map says too: the route is the kernel's (`route`), as
//! there is no ACPI to tell it.
//!
//! DMA: OpenBIOS leaves the IOMMU translating (its DVMA window); the
//! kernel turns translation off, so that a device's address for a frame
//! is the frame's physical address, as on every other CPU here. QEMU
//! passes such accesses through; a real Sabre with its IOMMU off does
//! the same for the low 2 GiB only (the journal says so). Coherent: QEMU
//! caches nothing (a real Sabre's streaming cache is not used: OpenBIOS
//! says `no-streaming-cache`).

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicU8, Ordering};

use kernel64::pci::{self, Address, ConfigSpace, Device};
use kernel64::sparc64::{asi, sabre};

use crate::irqlock::IrqLock;

/// Bus B's number, as OpenBIOS gave it; 0 until `init` finds it.
static BUS_B: AtomicU8 = AtomicU8::new(0);
/// One configuration access at a time (the bridge needs no pair of
/// registers, but a narrow write must not interleave with a reader's
/// view of the same word).
static CONFIG: IrqLock<()> = IrqLock::new(());

/// No port is given to a driver: the bus's ports are the EBus's (the
/// console's) and OpenBIOS's; bus B's cards are driven through memory.
pub const FIRST_PORT: u64 = kernel64::memory::addr::PAGE_SIZE;

fn read64(physical: u64) -> u64 {
    let value: u64;
    // SAFETY: a register of the bridge, physical, uncached.
    unsafe { asm!("ldxa [{a}] {asi}, {v}", a = in(reg) physical, v = out(reg) value, asi = const asi::PHYS_BYPASS_EC_E, options(nostack, preserves_flags)) };
    value
}

fn write64(physical: u64, value: u64) {
    // SAFETY: as `read64`.
    unsafe { asm!("stxa {v}, [{a}] {asi}", "membar #Sync", a = in(reg) physical, v = in(reg) value, asi = const asi::PHYS_BYPASS_EC_E, options(nostack, preserves_flags)) };
}

/// Finds bus B and turns the IOMMU's translation off. False if bus B's
/// Simba is not there (not a sun4u QEMU knows).
pub fn init() -> bool {
    let simba = Address { bus: 0, device: sabre::SIMBA_DEVICE, function: sabre::SIMBA_B };
    if Config.read32(simba, 0) != sabre::SIMBA_IDS {
        kprintln!("[pci] Sabre's bus: no Simba bridge at {simba} - no cards");
        return false;
    }
    let bus = Config.read8(simba, sabre::SECONDARY_BUS);
    if bus == 0 {
        kprintln!("[pci] Sabre's bus: OpenBIOS did not number bus B - no cards");
        return false;
    }
    let control = read64(sabre::REGISTERS + sabre::IOMMU_CONTROL);
    if control & sabre::IOMMU_ENABLE != 0 {
        write64(sabre::REGISTERS + sabre::IOMMU_CONTROL, control & !sabre::IOMMU_ENABLE);
    }
    BUS_B.store(bus, Ordering::Release);
    kprintln!(
        "[pci] Sabre's bus: configuration at {:#x}, memory at {:#x}; cards on bus B ({bus}, behind {simba}), BARs where OpenBIOS put them; the IOMMU's translation {} - devices see physical addresses, coherent (QEMU)",
        sabre::CONFIG,
        sabre::MEMORY,
        if control & sabre::IOMMU_ENABLE != 0 { "turned off" } else { "off" }
    );
    true
}

/// Whether the bus's devices see the CPU's caches: QEMU's do.
pub fn coherent() -> bool {
    true
}

/// Configuration space through the bridge.
pub struct Config;

fn at(address: Address, offset: u8) -> u64 {
    sabre::CONFIG + sabre::config_offset(address, offset)
}

impl ConfigSpace for Config {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        let value: u32;
        let _one = CONFIG.lock();
        // SAFETY: a word of configuration space, physical, little-endian;
        // a function not there reads as all ones (the bridge's master
        // abort, which QEMU answers so).
        unsafe { asm!("lduwa [{a}] {asi}, {v}", a = in(reg) at(address, offset & 0xFC), v = out(reg) value, asi = const sabre::ASI_PHYS_LITTLE, options(nostack, preserves_flags)) };
        value
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        let _one = CONFIG.lock();
        // SAFETY: as read32; the kernel's device setup and device.rs's
        // checked windows are the only writers.
        unsafe { asm!("stwa {v}, [{a}] {asi}", "membar #Sync", a = in(reg) at(address, offset & 0xFC), v = in(reg) value, asi = const sabre::ASI_PHYS_LITTLE, options(nostack, preserves_flags)) };
    }

    // The narrow writes: a byte or half-word at its own address, which
    // the bridge carries with its byte enables.
    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        let _one = CONFIG.lock();
        // SAFETY: as write32.
        unsafe { asm!("stba {v}, [{a}] {asi}", "membar #Sync", a = in(reg) at(address, offset), v = in(reg) value, asi = const sabre::ASI_PHYS_LITTLE, options(nostack, preserves_flags)) };
    }

    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        let _one = CONFIG.lock();
        // SAFETY: as write32; `offset` is even (devices.rs checks).
        unsafe { asm!("stha {v}, [{a}] {asi}", "membar #Sync", a = in(reg) at(address, offset & 0xFE), v = in(reg) value, asi = const sabre::ASI_PHYS_LITTLE, options(nostack, preserves_flags)) };
    }
}

/// Bus B's functions: the cards'.
pub fn scan(config: &mut Config) -> Vec<Device> {
    match BUS_B.load(Ordering::Acquire) {
        0 => Vec::new(),
        bus => pci::scan_buses(config, bus..=bus),
    }
}

/// The CPU's address for a BAR at `pci` on the bus: the bridge's 32-bit
/// memory space.
pub fn to_cpu(pci: u64) -> Option<u64> {
    (pci < sabre::MEMORY_SIZE && BUS_B.load(Ordering::Acquire) != 0).then_some(sabre::MEMORY + pci)
}

/// No port is given to a card (FIRST_PORT).
pub fn place_io_bar(_bus: u8, _base: u64, _size: u32) -> Option<u64> {
    None
}

pub fn ports_page(_port: u32) -> Option<u64> {
    None
}

/// OpenBIOS has placed every BAR; the kernel places none.
pub fn place_bar(_size: u64, _wide: bool) -> Option<(u64, u64)> {
    None
}

/// Where a function's pin arrives (K14's route, as `abi::device::route`
/// says it): its slot's line on bus B, level-triggered, active low.
/// None for a function with no pin, or not on bus B.
pub fn route(config: &mut Config, address: Address) -> Option<(u32, bool, bool)> {
    if address.bus != BUS_B.load(Ordering::Acquire) {
        return None;
    }
    let pin = config.read8(address, pci::INTERRUPT_PIN);
    sabre::bus_b_line(address.device, pin).map(|line| (line, true, true))
}
