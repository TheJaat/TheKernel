//! The interrupt controller and the timer, as `arch::irq` asks for them,
//! on i686. The PC's - the 8259 PICs, the local APIC and I/O APIC, the
//! PIT and the TSC - are x86_64's drivers, which k175-5b brings over.
//! Until then every device line and message is refused (a driver that
//! asks polls, or gives up) and the controller says so in its name.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct NoDevices;
pub struct NoTimer;

pub static CONTROLLER: NoDevices = NoDevices;
pub static TIMER: NoTimer = NoTimer;

impl InterruptController for NoDevices {
    fn name(&self) -> &'static str {
        "none yet (k175-5b: the PICs, the APICs)"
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

impl Timer for NoTimer {
    fn name(&self) -> &'static str {
        "none yet (k175-5b: the TSC and the local APIC's timer)"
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
