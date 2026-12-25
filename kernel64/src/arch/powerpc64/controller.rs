//! PowerPC64's interrupts and timer, as `arch::irq` asks for them (K171).
//! The interrupt controller is the partition's XICS, reached through
//! hcalls (H_CPPR, H_XIRR, H_EOI, H_IPI: mod.rs's `external`) - `cas`
//! asked for no XIVE. A CPU's IPI is taken (the boot's self-test sends
//! one to itself; since k171-3 one CPU pokes another), and since k171-2
//! the vty's source, turned on through
//! RTAS (vty.rs) for the console's input; since k171-3 a PCI function's
//! MSI-X messages, which the hypervisor writes (pci.rs, through
//! devices.rs's PAPR path) - not `message`, whose address and data the
//! kernel would write itself, so it refuses. A pin is not routed yet,
//! so `wired` refuses too.

use super::timer;
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::InterruptLine;

pub struct Xics;
pub struct Decrementer;

pub static CONTROLLER: Xics = Xics;
pub static TIMER: Decrementer = Decrementer;

impl InterruptController for Xics {
    fn name(&self) -> &'static str {
        "XICS through the hypervisor (the vty's source; PCI functions' MSI-X, given by RTAS)"
    }

    fn wired(&self, _number: u32, _edge: bool) -> Option<&'static InterruptLine> {
        None
    }

    fn message(&self, _cpu: usize, _requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        None
    }

    fn rearm(&self, _source: u32) {}

    /// A poke is an IPI (H_IPI, smp.rs). A translation to forget needs
    /// none: `tlbie` already reached every CPU (mmu.rs).
    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => super::smp::poke(cpus),
            CrossCpu::FlushTlb => {}
        }
    }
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
