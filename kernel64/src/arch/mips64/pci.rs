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
//!
//! loongson3-virt (k173-8) has a generic PCI Express host instead: its
//! configuration space through ECAM, as QEMU's `virt` boards' - so
//! AArch64's code (`super::ecam`) does it, given the host as LEFI's
//! board has it (`host`); each function here hands over to it on that
//! board. Its pins are the LIOINTC's inputs 2-5 (`route`).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::mips64::gt64120 as gt;
use kernel64::mips64::piix4;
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

/// loongson3-virt's PCI Express host (k173-8): 32 buses of ECAM, the
/// memory window (the bus's addresses the CPU's), 64 KiB of ports.
/// Devices coherent: QEMU caches nothing.
pub fn host() -> kernel64::devicetree::PciHost {
    use kernel64::devicetree::{PciHost, PciSpace, PciWindow, Range};
    use kernel64::mips64::loongson as board;
    let mut host = PciHost { ecam: Range { start: board::ECAM, size: board::ECAM_SIZE }, first_bus: 0, last_bus: (board::ECAM_SIZE >> 20) as u8 - 1, coherent: true, ..Default::default() };
    host.windows[0] = PciWindow { space: PciSpace::Memory32, prefetchable: false, pci: board::MEMORY, cpu: board::MEMORY, size: board::MEMORY_SIZE };
    host.windows[1] = PciWindow { space: PciSpace::Io, prefetchable: false, pci: 0, cpu: board::PORTS, size: board::PORTS_SIZE };
    host.window_count = 2;
    host
}

/// Opens the controller's memory window and starts using its
/// configuration registers. Always true: Malta always has the bus. On
/// loongson3-virt: the ECAM host's start (`super::ecam::init`).
pub fn init() -> bool {
    if super::loongson::on() {
        return super::ecam::init(&host());
    }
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
    route_pins();
    kprintln!(
        "[pci] the GT-64120's bus 0: configuration through its registers at {:#x}; memory window {:#x}+{:#x} opened, ports at {:#x}; devices coherent (QEMU)",
        gt::REGISTERS,
        gt::MEMORY_START,
        gt::MEMORY_SIZE,
        gt::PORT_ZERO
    );
    true
}

/// The PCI pins to the i8259 pair (k173-6): PIRQA-D routed by the
/// PIIX4 to IRQ 10 and 11 (kernel64::mips64::piix4), which the ELCR makes
/// level-triggered. QEMU's boot code routes them so too, as YAMON does;
/// the kernel sets them itself rather than count on it.
fn route_pins() {
    let piix4 = Address { bus: 0, device: piix4::DEVICE, function: 0 };
    for (n, irq) in piix4::ROUTE.iter().enumerate() {
        Config.write8(piix4, piix4::PIRQ_ROUTE + n as u8, *irq);
    }
    let port = |at: u64| (kernel64::mips64::UNCACHED_WINDOW + kernel64::mips64::ISA_IO + at) as *mut u8;
    // SAFETY: the PIIX4's two ELCR ports, through the ISA window,
    // uncached; the kernel is their only user.
    unsafe {
        let (master, slave) = piix4::elcr(port(piix4::ELCR_MASTER).read_volatile(), port(piix4::ELCR_SLAVE).read_volatile());
        port(piix4::ELCR_MASTER).write_volatile(master);
        port(piix4::ELCR_SLAVE).write_volatile(slave);
    }
    kprintln!(
        "[pci] the PIIX4's PIRQA-D to IRQ {}, {}, {}, {}, level-triggered (ELCR {:#04x} {:#04x})",
        piix4::ROUTE[0],
        piix4::ROUTE[1],
        piix4::ROUTE[2],
        piix4::ROUTE[3],
        // SAFETY: as above; a read has no side effect.
        unsafe { port(piix4::ELCR_MASTER).read_volatile() },
        unsafe { port(piix4::ELCR_SLAVE).read_volatile() }
    );
}

/// Where a function's pin arrives (K14's route, as `abi::device::route`
/// says it): its slot's PIRQ's IRQ, level-triggered, active low. None
/// for a function with no pin.
pub fn route(config: &mut Config, address: Address) -> Option<(u32, bool, bool)> {
    if super::loongson::on() {
        // GPEX's swizzle over the LIOINTC's inputs 2-5 (k173-8): by the
        // slot on the first bus; behind a bridge, by the bridge's slot
        // and the pin swizzled through it - not met on QEMU's board
        // without a bridge, so None there.
        if address.bus != 0 {
            return None;
        }
        let pin = config.read8(address, pci::INTERRUPT_PIN);
        return kernel64::mips64::loongson::pci_line(address.device, pin).map(|line| (line, true, true));
    }
    if address.bus != 0 {
        return None;
    }
    let pin = config.read8(address, pci::INTERRUPT_PIN);
    piix4::irq(address.device, pin).map(|irq| (u32::from(irq), true, true))
}

/// Whether the bus's devices see the CPU's caches: QEMU's do, on both
/// boards.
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
        if super::loongson::on() {
            return super::ecam::Config.read32(address, offset);
        }
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return u32::MAX;
        }
        let _one = CONFIG.lock();
        // SAFETY: the data register; a configuration read.
        unsafe { Self::data(registers, address, offset).read_volatile() }
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        if super::loongson::on() {
            return super::ecam::Config.write32(address, offset, value);
        }
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        // SAFETY: the data register; the kernel's device setup and
        // device.rs's checked windows are the only writers.
        unsafe { Self::data(registers, address, offset).write_volatile(value) };
    }

    // The narrow writes (k173-6): the data register takes only whole
    // words (a byte or half-word store is a bus error - QEMU's
    // controller says so, and the GT-64120's manual), so the word is
    // read, the lanes changed, and written back - as Linux does for
    // this controller. A write-1-to-clear bit elsewhere in the word is
    // written with what it read: the trait's warning holds here, as on
    // Linux's Malta. Under one hold of the lock, so that nothing comes
    // between the read and the write.
    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        if super::loongson::on() {
            return super::ecam::Config.write8(address, offset, value);
        }
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        let data = Self::data(registers, address, offset);
        // SAFETY: the data register, a word at a time.
        unsafe { data.write_volatile(gt::merge(data.read_volatile(), offset, 1, u32::from(value))) };
    }

    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        if super::loongson::on() {
            return super::ecam::Config.write16(address, offset, value);
        }
        let registers = REGISTERS.load(Ordering::Acquire);
        if registers == 0 || address.bus != 0 {
            return;
        }
        let _one = CONFIG.lock();
        let data = Self::data(registers, address, offset);
        // SAFETY: as write8; `offset` is even (device.rs checks).
        unsafe { data.write_volatile(gt::merge(data.read_volatile(), offset, 2, u32::from(value))) };
    }
}

/// The functions on bus 0, but the board's own.
pub fn scan(config: &mut Config) -> Vec<Device> {
    if super::loongson::on() {
        return super::ecam::scan(&mut super::ecam::Config);
    }
    if REGISTERS.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut found = pci::scan_buses(config, 0..=0);
    found.retain(|device| !gt::is_board_device(device.address.device));
    found
}

/// The CPU's address for a BAR at `pci` on the bus, if the window has it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    if super::loongson::on() {
        return super::ecam::to_cpu(pci);
    }
    MEMORY.lock().as_ref().and_then(|window| window.to_cpu(pci))
}

/// The port an I/O BAR is to have: a page of ports of its own, always -
/// its driver is given its ports by the page (`ports_page`). None if
/// there is no room, or it wants more than a page.
pub fn place_io_bar(bus: u8, base: u64, size: u32) -> Option<u64> {
    if super::loongson::on() {
        return super::ecam::place_io_bar(bus, base, size);
    }
    if u64::from(size) > pci::IO_SLOT {
        return None;
    }
    IO.lock().as_mut()?.place(pci::IO_SLOT)
}

/// The CPU's address of the page of ports holding `port`: what a process
/// given that port maps. Only the ports BARs are given.
pub fn ports_page(port: u32) -> Option<u64> {
    if super::loongson::on() {
        return super::ecam::ports_page(port);
    }
    let page = u64::from(port) & !(kernel64::memory::addr::PAGE_SIZE - 1);
    (page >= gt::FIRST_PORT && page < gt::LAST_PORT && REGISTERS.load(Ordering::Acquire) != 0).then_some(gt::PORT_ZERO + page)
}

/// A place for a memory BAR of `size` bytes, at least a page of its own:
/// (bus, CPU) addresses, the same here. No 64-bit window: a 64-bit BAR
/// goes below 4 GiB too.
pub fn place_bar(size: u64, wide: bool) -> Option<(u64, u64)> {
    if super::loongson::on() {
        return super::ecam::place_bar(size, wide);
    }
    let size = size.max(kernel64::memory::addr::PAGE_SIZE);
    let mut memory = MEMORY.lock();
    let window = memory.as_mut()?;
    let at = window.place(size)?;
    window.to_cpu(at).map(|cpu| (at, cpu))
}
