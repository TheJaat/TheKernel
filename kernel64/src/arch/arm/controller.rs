//! ARMv7-A's interrupt controller and timer, as `arch::irq` asks for
//! them (K175, k175-armv7-1): the GICv2 and the generic timer.

use super::{gic, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct Gic;
pub struct GenericTimer;

pub static CONTROLLER: Gic = Gic;
pub static TIMER: GenericTimer = GenericTimer;

impl InterruptController for Gic {
    fn name(&self) -> &'static str {
        "GICv2"
    }

    /// A shared interrupt: how it is read set, then off until the
    /// driver waits (`rearm`).
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine> {
        if !gic::has_shared(number) {
            return None;
        }
        let line = interrupts::allocate_device_line_for(number)?;
        gic::disable(number);
        gic::set_edge(number, edge);
        Some(line)
    }

    /// No message interrupts yet: the v2m frame is a later step.
    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, source: u32) {
        gic::enable(source);
    }

    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => gic::send_software(&cpus, kernel64::gic::SOFTWARE_RESCHEDULE),
            // The inner shareable TLB operations reach every CPU.
            CrossCpu::FlushTlb => {}
        }
    }
}

impl Timer for GenericTimer {
    fn name(&self) -> &'static str {
        "generic timer"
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
