//! PowerPC64's interrupts and timer, as `arch::irq` asks for them (K171).
//! The interrupt controller is the partition's XICS, reached through
//! hcalls (H_CPPR, H_XIRR, H_EOI, H_IPI: mod.rs's `external`) - `cas`
//! asked for no XIVE. No device is driven by interrupt yet (no virtio
//! driver for the pseries's VIO or PCI), so every device line and
//! message is refused, and the name says so; a CPU's IPI is what is
//! taken, the boot's self-test sending one to itself.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct Xics;
pub struct Decrementer;

pub static CONTROLLER: Xics = Xics;
pub static TIMER: Decrementer = Decrementer;

impl InterruptController for Xics {
    fn name(&self) -> &'static str {
        "XICS through the hypervisor (no device lines yet)"
    }

    fn wired(&self, _number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        None
    }

    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, _source: u32) {}

    /// One CPU only, for now: nobody to send to.
    fn send(&self, _cpus: kernel64::smp::CpuSet, _what: CrossCpu) {}
}

impl Timer for Decrementer {
    fn name(&self) -> &'static str {
        "timebase and decrementer"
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
