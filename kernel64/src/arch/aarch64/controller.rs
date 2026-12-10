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
        // The serial port's, which the kernel has taken (K22): the
        // driver's line, told of what arrives; the GIC's line left on
        // (`arch::take_console_line`), and the port's receive half the
        // thing switched instead.
        if super::pl011::line() == Some(number) {
            return interrupts::allocate_device_line_for(number);
        }
        let line = interrupts::allocate_device_line_for(number)?;
        gic::enable_shared(number, edge);
        gic::disable(number);
        Some(line)
    }

    /// Through the v2m frame (K167), if the machine has one: a shared
    /// interrupt of its own, edge-triggered - a message is one event -
    /// and the frame's address and that number as the message. Else
    /// through GICv3's ITS (K207): an LPI of its own, and the ITS's
    /// address and the device's event number as the message - the ITS
    /// tells devices apart by `requester`. None with neither.
    /// Every one to the boot CPU still: the GIC's distributor routes
    /// shared interrupts, and it is told to send them all there; the
    /// ITS's one collection is that CPU's.
    fn message(&self, _cpu: usize, requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        if let Some((number, address)) = gic::v2m_message() {
            let line = interrupts::allocate_device_line_for(number)?;
            gic::enable_shared(number, true);
            gic::disable(number);
            return Some((line, address, number));
        }
        let (lpi, address, event) = gic::its_message(requester)?;
        let line = interrupts::allocate_device_line_for(lpi)?;
        Some((line, address, event))
    }

    fn rearm(&self, source: u32) {
        // The serial port's: its receive half on again (K22) - also for
        // a driver started again after one that ended while told.
        if super::pl011::line() == Some(source) {
            super::pl011::receive_interrupt(true);
            return;
        }
        // (An LPI: nothing - `gic::enable` knows.)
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
