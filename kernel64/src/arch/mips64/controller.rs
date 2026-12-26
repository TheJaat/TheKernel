//! MIPS64's interrupt controller and timer, as `arch::irq` asks for
//! them (K173). The controller is Malta's i8259 pair (k173-4; on the
//! CPU's line IP2, i8259.rs): wired lines, numbered as the PC's ISA
//! IRQs - the serial port's is 4. No messages: nothing on Malta's PCI
//! is driven yet, and the GT-64120 has no MSI.

use super::{i8259, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct I8259Pair;
pub struct CountCompare;

pub static CONTROLLER: I8259Pair = I8259Pair;
pub static TIMER: CountCompare = CountCompare;

impl InterruptController for I8259Pair {
    fn name(&self) -> &'static str {
        "i8259 pair (the PIIX4's, on IP2)"
    }

    /// A device line: masked until its driver waits (`rearm`). The pair
    /// is edge-triggered; a level device (the 16550 is one) works all
    /// the same, since its line is masked from when it fires until its
    /// driver has read the device. Not IRQ 0 (the timer the kernel
    /// measures with) nor 2 (the cascade).
    fn wired(&self, number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        if !kernel64::mips64::i8259::is_device_line(number) {
            return None;
        }
        if let Some(line) = interrupts::wired_line(number) {
            return Some(line);
        }
        let line = interrupts::allocate_device_line_for(number)?;
        i8259::set(number as u8, false);
        Some(line)
    }

    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, source: u32) {
        if kernel64::mips64::i8259::is_device_line(source) {
            i8259::set(source as u8, true);
        }
    }

    /// One CPU only, for now: nobody to send to.
    fn send(&self, _cpus: kernel64::smp::CpuSet, _what: CrossCpu) {}
}

impl Timer for CountCompare {
    fn name(&self) -> &'static str {
        "CP0 Count/Compare"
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
