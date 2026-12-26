//! MIPS64's interrupt controller and timer, as `arch::irq` asks for
//! them (K173). The controller is Malta's i8259 pair (k173-4; on the
//! CPU's line IP2, i8259.rs): wired lines, numbered as the PC's ISA
//! IRQs - the serial port's is 4, the PCI pins' 10 and 11 (k173-6). No
//! messages: the GT-64120 has no MSI.
//!
//! On loongson3-virt (k173-8) the controller is the LIOINTC, its inputs
//! numbered as QEMU wires them - the 16550 0, the clock 1, PCI's four
//! pins 2-5 - each a level, held from when it fires until its driver
//! waits; and other CPUs are interrupted through their IPI registers
//! (`send`, smp.rs).

use super::{i8259, loongson, smp, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct I8259Pair;
pub struct CountCompare;

pub static CONTROLLER: I8259Pair = I8259Pair;
pub static TIMER: CountCompare = CountCompare;

impl InterruptController for I8259Pair {
    fn name(&self) -> &'static str {
        if loongson::on() { "LIOINTC (on IP2; IPIs on IP6)" } else { "i8259 pair (the PIIX4's, on IP2)" }
    }

    /// A device line: masked until its driver waits (`rearm`). The pair
    /// is edge-triggered; a level device (the 16550 is one) works all
    /// the same, since its line is masked from when it fires until its
    /// driver has read the device. Not IRQ 0 (the timer the kernel
    /// measures with) nor 2 (the cascade).
    fn wired(&self, number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        if loongson::on() {
            if number >= kernel64::mips64::loongson::liointc::LINES {
                return None;
            }
            if let Some(line) = interrupts::wired_line(number) {
                return Some(line);
            }
            let line = interrupts::allocate_device_line_for(number)?;
            loongson::liointc_set(number, false);
            return Some(line);
        }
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
        if loongson::on() {
            loongson::liointc_set(source, true);
            return;
        }
        if kernel64::mips64::i8259::is_device_line(source) {
            i8259::set(source as u8, true);
        }
    }

    /// To other CPUs (k173-8): loongson3-virt's IPIs. Malta has one CPU,
    /// so nobody to send to there. A TLB's forgetting is not sent here:
    /// mmu.rs asks for it itself, and waits (`smp::forget_on`).
    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => smp::poke(cpus),
            CrossCpu::FlushTlb => {}
        }
    }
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
