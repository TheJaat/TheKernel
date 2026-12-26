//! SPARC64's interrupt controller and timer, as `arch::irq` asks for
//! them (K173). No device interrupts yet: sun4u's come as interrupt
//! vectors from the PCI bridge (Sabre's mapping registers), which is
//! k173-5's - so no line is wired, and none is ever sent.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct NoLines;
pub struct TickCompare;

pub static CONTROLLER: NoLines = NoLines;
pub static TIMER: TickCompare = TickCompare;

impl InterruptController for NoLines {
    fn name(&self) -> &'static str {
        "none yet (sun4u's interrupt vectors: k173-5)"
    }

    fn wired(&self, _number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        None
    }

    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, _source: u32) {}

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
