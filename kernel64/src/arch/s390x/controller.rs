//! s390x's interrupts and timer, as `arch::irq` asks for them (K172).
//! There is no interrupt controller to program: a device interrupts
//! through the channel subsystem (an I/O interruption naming its
//! subchannel), and other CPUs by `sigp`. No device is driven by
//! interrupt yet (virtio-ccw is the next step), so every device line and
//! message is refused - a driver that asks polls, or gives up, as on a
//! machine without that line - and the name says so.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct ChannelSubsystem;
pub struct ClockComparator;

pub static CONTROLLER: ChannelSubsystem = ChannelSubsystem;
pub static TIMER: ClockComparator = ClockComparator;

impl InterruptController for ChannelSubsystem {
    fn name(&self) -> &'static str {
        "the channel subsystem (no device lines yet)"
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

impl Timer for ClockComparator {
    fn name(&self) -> &'static str {
        "TOD clock and clock comparator"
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
