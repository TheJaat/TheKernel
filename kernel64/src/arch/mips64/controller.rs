//! MIPS64's interrupt controller and timer, as `arch::irq` asks for
//! them (K173). This step drives no device by interrupt: Malta's i8259
//! pair (on the CPU's line IP2, through the GT-64120) is the next
//! step's. Until then every device line and message is refused - a
//! driver that asks polls, or gives up, as it does on a machine without
//! that line - and the controller says so in its name. LoongArch's
//! first step, the same way.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct NoDevices;
pub struct CountCompare;

pub static CONTROLLER: NoDevices = NoDevices;
pub static TIMER: CountCompare = CountCompare;

impl InterruptController for NoDevices {
    fn name(&self) -> &'static str {
        "none yet (the CPU's own lines only)"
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
