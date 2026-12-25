//! SPARC64's interrupt controller and timer, as `arch::irq` asks for
//! them (K173). Device interrupts (k173-5) come as interrupt vectors
//! from the PCI host bridge, Sabre (kernel64::sparc64::sabre): a wired
//! line is an interrupt number (INO) - the 16550's is 0x2B - turned on
//! and off by its mapping register's valid bit. No messages, and one
//! CPU: nobody to send to.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};
use kernel64::sparc64::{asi, sabre};

pub struct Sabre;
pub struct TickCompare;

pub static CONTROLLER: Sabre = Sabre;
pub static TIMER: TickCompare = TickCompare;

/// A 32-bit store to one of the bridge's registers' low word, physically.
fn write_register(offset: u64, value: u32) {
    // SAFETY: a register of the bridge, reached physically, uncached; the
    // offsets are kernel64::sparc64::sabre's.
    unsafe {
        asm!(
            "stwa {v}, [{a}] {asi}",
            "membar #Sync",
            a = in(reg) sabre::REGISTERS + offset + sabre::LOW_WORD,
            v = in(reg) value,
            asi = const asi::PHYS_BYPASS_EC_E,
            options(nostack, preserves_flags),
        )
    };
}

/// `ino`'s mapping valid (`on`) or not. Not valid also ends a request
/// the bridge has outstanding for it.
pub fn set(ino: u32, on: bool) {
    if let Some(offset) = sabre::mapping(ino) {
        write_register(offset, sabre::mapping_value(on));
    }
}

/// `ino` out of service: the bridge may send its next vector.
pub fn clear(ino: u32) {
    if let Some(offset) = sabre::clear(ino) {
        write_register(offset, 0);
    }
}

/// Vectors taken, for the boot's report.
pub static VECTORS: AtomicU64 = AtomicU64::new(0);

/// The incoming interrupt vector (trap 0x60): its line, read from the
/// CPU's receive registers, which are then let go for the next. None
/// if no vector was there (the busy bit clear).
pub fn take_vector() -> Option<u32> {
    let (status, data): (u64, u64);
    // SAFETY: reads of the CPU's interrupt receive registers, then the
    // write that frees them (any value: the busy bit cleared).
    unsafe {
        asm!(
            "ldxa [%g0] {receive}, {s}",
            "ldxa [{d}] {data}, {v}",
            "stxa %g0, [%g0] {receive}",
            "membar #Sync",
            d = in(reg) sabre::DATA_0,
            s = out(reg) status,
            v = out(reg) data,
            receive = const sabre::ASI_RECEIVE,
            data = const sabre::ASI_DATA,
            options(nostack, preserves_flags),
        )
    };
    if status & sabre::BUSY == 0 {
        return None;
    }
    VECTORS.fetch_add(1, Ordering::Relaxed);
    Some(sabre::ino_of(data))
}

impl InterruptController for Sabre {
    fn name(&self) -> &'static str {
        "Sabre's interrupt mapping (sun4u's PCI bridge)"
    }

    /// A device line: off until its driver waits (`rearm`). A level
    /// device (the 16550) works as on MIPS: its line is off from when it
    /// fires until its driver has read the device.
    fn wired(&self, number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        if !sabre::is_line(number) {
            return None;
        }
        if let Some(line) = interrupts::wired_line(number) {
            return Some(line);
        }
        let line = interrupts::allocate_device_line_for(number)?;
        set(number, false);
        clear(number);
        Some(line)
    }

    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    /// The driver waits again: the line in service is cleared and on.
    fn rearm(&self, source: u32) {
        if sabre::is_line(source) {
            clear(source);
            set(source, true);
        }
    }

    /// One CPU: nobody to send to.
    fn send(&self, _cpus: kernel64::smp::CpuSet, _what: CrossCpu) {}
}

impl Timer for TickCompare {
    fn name(&self) -> &'static str {
        "%tick and TICK_CMPR"
    }
    fn now(&self) -> u64 {
        timer::counter()
    }
    fn hz(&self) -> u64 {
        timer::frequency()
    }
    fn wake_by(&self, at: u64) {
        timer::wake_by(at);
    }
    fn stop_ticks(&self) {
        timer::stop_ticks();
    }
    fn resume_ticks(&self) {
        timer::resume_ticks();
    }
}
