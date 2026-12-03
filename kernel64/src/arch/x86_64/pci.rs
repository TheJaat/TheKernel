//! PCI configuration space on a PC: "configuration mechanism #1".
//!
//! Write the function's address and the register to 0xCF8, then read or
//! write the 32-bit register at 0xCFC. Two accesses per register, so the
//! pair must not be split by another user of the same ports - hence the
//! lock. (PCI Express also maps configuration space into memory - ECAM,
//! found through the ACPI MCFG table - with 4 KiB per function instead
//! of 256 bytes. The kernel needs nothing past the first 256 yet.)
//!
//! Ports 0xCF8-0xCFF stay the kernel's: a process that could write them
//! could reprogram any device's BARs, and with them where it does DMA.

use kernel64::pci::{Address, ConfigSpace};

use super::port::{inl, outl};
use crate::irqlock::IrqLock;

const ADDRESS: u16 = 0xCF8;
const DATA: u16 = 0xCFC;

static LOCK: IrqLock<()> = IrqLock::new(());

/// Configuration space through the two ports.
pub struct Ports;

fn select(address: Address, offset: u8) {
    let value = 1 << 31 // enable
        | u32::from(address.bus) << 16
        | u32::from(address.device & 0x1F) << 11
        | u32::from(address.function & 0x7) << 8
        | u32::from(offset & 0xFC);
    // SAFETY: 0xCF8 is the configuration address register on every PC.
    unsafe { outl(ADDRESS, value) };
}

impl ConfigSpace for Ports {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: reads the register just selected; config reads have no
        // side effects.
        unsafe { inl(DATA) }
    }

    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        let _guard = LOCK.lock();
        select(address, offset);
        // SAFETY: the kernel's own device setup is the only writer.
        unsafe { outl(DATA, value) };
    }
}

/// Writes `width` bytes (1, 2 or 4, aligned) at `offset` of a function's
/// configuration space - that many and no more, through the data port's
/// byte or word at the offset (K13: the firmware's AML writes single
/// registers; a whole double word written back could clear status bits
/// that are cleared by writing 1).
pub fn write_narrow(address: Address, offset: u8, width: u8, value: u32) {
    let _guard = LOCK.lock();
    select(address, offset);
    let port = DATA + u16::from(offset & 3);
    // SAFETY: the data port at the selected register; the caller
    // (firmware.rs) has checked that this register may be written.
    unsafe {
        match width {
            1 => super::port::outb(port, value as u8),
            2 => super::port::outw(port, value as u16),
            _ => outl(DATA, value),
        }
    }
}

/// The name devices.rs uses on every CPU.
pub use self::Ports as Config;

/// Every function on every bus.
pub fn scan(config: &mut Config) -> alloc::vec::Vec<kernel64::pci::Device> {
    kernel64::pci::scan(config)
}

/// A PC's devices see the CPUs' caches (K164).
pub fn coherent() -> bool {
    true
}

/// On a PC a BAR's address is the CPU's: the firmware placed it.
pub fn to_cpu(pci: u64) -> Option<u64> {
    Some(pci)
}

/// Never needed on a PC: the firmware places every BAR.
pub fn place_bar(_size: u64, _wide: bool) -> Option<(u64, u64)> {
    None
}
