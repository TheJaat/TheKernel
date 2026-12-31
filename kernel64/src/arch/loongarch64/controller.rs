//! LoongArch's interrupt controller and timer, as `arch::irq` asks for
//! them (K170): the PCH-PIC and EIOINTC (irqchip.rs, k170-loong-1) for
//! the devices' wired lines, and the CPU's constant timer. No messages
//! (PCH-MSI) yet: a driver that asks for one polls, or gives up, as on
//! a machine without them.

use super::{irqchip, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct PchPic;
pub struct ConstantTimer;

pub static CONTROLLER: PchPic = PchPic;
pub static TIMER: ConstantTimer = ConstantTimer;

impl InterruptController for PchPic {
    fn name(&self) -> &'static str {
        if irqchip::on() {
            "PCH-PIC and EIOINTC"
        } else {
            "none (the CPU's own lines only)"
        }
    }

    /// A device line: masked until its driver waits (`rearm`), as on
    /// the other CPUs, and an edge or a level as the tree says.
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine> {
        if !irqchip::has(number) {
            return None;
        }
        // Asked again for the same line: the one already given (as
        // MIPS64's), not a second that would never fire.
        if let Some(line) = interrupts::wired_line(number) {
            return Some(line);
        }
        let line = interrupts::allocate_device_line_for(number)?;
        irqchip::configure(number, edge);
        Some(line)
    }

    /// Device messages (PCH-MSI) are not driven yet.
    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, source: u32) {
        if irqchip::has(source) {
            irqchip::unmask(source);
        }
    }

    /// One CPU only, for now: nobody to send to.
    fn send(&self, _cpus: kernel64::smp::CpuSet, _what: CrossCpu) {}
}

impl Timer for ConstantTimer {
    fn name(&self) -> &'static str {
        "constant timer"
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
