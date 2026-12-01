//! AArch64's interrupt controller and timer, as `arch::irq` asks for
//! them (TheTaaJ K165): the GIC (version 2 or 3, whichever the device
//! tree describes) and the generic timer.

use super::{gic, smp, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct Gic;
pub struct GenericTimer;

pub static CONTROLLER: Gic = Gic;
pub static TIMER: GenericTimer = GenericTimer;

impl InterruptController for Gic {
    fn name(&self) -> &'static str {
        match gic::version() {
            2 => "GICv2",
            3 => "GICv3",
            _ => "GIC",
        }
    }

    /// A shared interrupt: set up - how it is read, where it goes - and
    /// then off again until the driver waits.
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine> {
        if !gic::has_shared(number) {
            return None;
        }
        let line = interrupts::allocate_device_line_for(number)?;
        gic::enable_shared(number, edge);
        gic::disable(number);
        Some(line)
    }

    /// None: messages need the GIC's ITS (version 3) or a v2m frame,
    /// which TheTaaJ does not set up yet; its devices on AArch64 are
    /// virtio's, wired.
    fn message(&self) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, source: u32) {
        gic::enable(source);
    }

    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => smp::poke(cpus),
            // The "inner shareable" TLB instructions reach every CPU
            // already (tlb.rs): no CPU needs telling.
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
