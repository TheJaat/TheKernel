//! PCI on Malta (k173-5): bus 0 behind the GT-64120, its configuration
//! space through the controller's address and data registers (as a
//! PC's 0xCF8 and 0xCFC), its ports and memory through the controller's
//! windows (kernel64::mips64::gt64120 says where).
//!
//! No firmware places a BAR here: QEMU's boot code sets the controller
//! up and jumps to the kernel. So the kernel places them (devices.rs,
//! `size_bars`), as on AArch64 without firmware: memory BARs in the
//! memory window, which it opens itself; I/O BARs a page of ports each,
//! between the PIIX4's own (`FIRST_PORT` to `LAST_PORT`). A driver's
//! ports are memory, as on every CPU but the PC's: the page at
//! ISA_IO + port (`ports_page`).
//!
//! The board's own devices - the GT-64120 and the PIIX4's functions -
//! are not offered to init: the serial port, the interrupt controller
//! and the timer behind the PIIX4 are the kernel's.
//!
//! DMA: QEMU's controller passes a device's accesses to memory as they
//! are, so a device's address for a frame is its physical address. And
//! coherent: nothing in QEMU caches. (A real Malta's core cards are not
//! all coherent with the bus - Linux maps their DMA uncached - and a
//! real GT-64120's PCI-to-memory windows would need setting; neither
//! is done.)

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::mips64::gt64120 as gt;
use kernel64::pci::{self, Address, ConfigSpace, Device, Window};
use kernel64::sync::SpinLock;

use crate::irqlock::IrqLock;

/// The controller's registers, through ckseg1; 0 until `init`.
static REGISTERS: AtomicU64 = AtomicU64::new(0);
/// The address and data registers are a pair: one access at a time.
static CONFIG: IrqLock<()> = IrqLock::new(());
/// The memory window, and the ports left for BARs.
static MEMORY: SpinLock<Option<Window>> = SpinLock::new(None);
static IO: SpinLock<Option<Window>> = SpinLock::new(None);

/// Ports below this are the board's; never given to a BAR, never mapped
/// for a driver.
pub const FIRST_PORT: u64 = gt::FIRST_PORT;

/// Opens the controller's memory window and starts using its
/// configuration registers. Always true: Malta always has the bus.
pub fn init() -> bool {
    let registers = super::mmu::map_early_device(gt::REGISTERS) as u64;
    let (low, high) = gt::decode(gt::MEMORY_START, gt::MEMORY_SIZE);
    // SAFETY: the controller's decode registers, through ckseg1; the
    // window opened lies in the physical addresses nothing else uses
    // (below the port window, above the 256 MiB of memory).
    unsafe {
        ((registers + gt::MEMORY_LOW) as *mut u32).write_volatile(low);
        ((registers + gt::MEMORY_HIGH) as *mut u32).write_volatile(high);
    }
    *MEMORY.lock() = Some(Window::new(gt::MEMORY_START, gt::MEMORY_START, gt::MEMORY_SIZE));
    *IO.lock() = Some(Window::new(gt::FIRST_PORT, gt::PORT_ZERO + gt::FIRST_PORT, gt::LAST_PORT - gt::FIRST_PORT));
    REGISTERS.store(registers, Ordering::Release);
    kprintln!(
        "[pci] the GT-64120's bus 0: configuration through its registers at {:#x}; memory window {:#x}+{:#x} opened, ports at {:#x}; devices coherent (QEMU)",
        gt::REGISTERS,
        gt::MEMORY_START,
        gt::MEMORY_SIZE,
        gt::PORT_ZERO
    );
    true
}

/// Whether the bus's devices see the CPU's caches: QEMU's do.
pub fn coherent() -> bool {
    true
}

/// Configuration space through the GT-64120.
pub struct Config;

impl Config {
    /// The data register, with the address register pointed at `offset`'s
    /// word of `address` - under the lock, which the caller holds.
    fn data(registers: u64, address: Address, offset: u8) -> *mut u32 {
        // SAFETY: the controller's address register, through ckseg1.
        unsafe { ((registers + gt::CONFIG_ADDRESS) as *mut u32).write_volatile(gt::config_address(address, offset)) };
        (registers + gt::CONFIG_DATA) as *mut u32
    }
}

impl ConfigSpace for Config {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return u32::MAX;
        }
        let _one = CONFIG.lock();
        // SAFETY: the data register; a configuration read.
        unsafe { Self::data(registers, address, offset).read_volatile() }
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        // SAFETY: the data register; the kernel's device setup and
        // device.rs's checked windows are the only writers.
        unsafe { Self::data(registers, address, offset).write_volatile(value) };
    }

    // The narrow writes: a byte or half-word at its own lane of the data
    // register, which the controller carries with its byte enables.
    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        // SAFETY: inside the data register.
        unsafe { (Self::data(registers, address, offset) as *mut u8).add(usize::from(offset & 3)).write_volatile(value) };
    }

    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        // SAFETY: as write8; `offset` is even (device.rs checks).
        unsafe { (Self::data(registers, address, offset) as *mut u8).add(usize::from(offset & 2)).cast::<u16>().write_volatile(value) };
    }
}

/// The functions on bus 0, but the board's own.
pub fn scan(config: &mut Config) -> Vec<Device> {
    if REGISTERS.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut found = pci::scan_buses(config, 0..=0);
    found.retain(|device| !gt::is_board_device(device.address.device));
    found
}

/// The CPU's address for a BAR at `pci` on the bus, if the window has it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    MEMORY.lock().as_ref().and_then(|window| window.to_cpu(pci))
}

/// The port an I/O BAR is to have: a page of ports of its own, always -
/// its driver is given its ports by the page (`ports_page`). None if
/// there is no room, or it wants more than a page.
pub fn place_io_bar(_bus: u8, _base: u64, size: u32) -> Option<u64> {
    if u64::from(size) > pci::IO_SLOT {
        return None;
    }
    IO.lock().as_mut()?.place(pci::IO_SLOT)
}

/// The CPU's address of the page of ports holding `port`: what a process
/// given that port maps. Only the ports BARs are given.
pub fn ports_page(port: u32) -> Option<u64> {
    let page = u64::from(port) & !(kernel64::memory::addr::PAGE_SIZE - 1);
    (page >= gt::FIRST_PORT && page < gt::LAST_PORT && REGISTERS.load(Ordering::Acquire) != 0).then_some(gt::PORT_ZERO + page)
}

/// A place for a memory BAR of `size` bytes, at least a page of its own:
/// (bus, CPU) addresses, the same here. No 64-bit window: a 64-bit BAR
/// goes below 4 GiB too.
pub fn place_bar(size: u64, _wide: bool) -> Option<(u64, u64)> {
    let size = size.max(kernel64::memory::addr::PAGE_SIZE);
    let mut memory = MEMORY.lock();
    let window = memory.as_mut()?;
    let at = window.place(size)?;
    window.to_cpu(at).map(|cpu| (at, cpu))
}
