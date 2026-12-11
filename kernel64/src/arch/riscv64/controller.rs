//! RISC-V's interrupt controller and timer, as `arch::irq` asks for them
//! (K165, K169): the PLIC - or, where the machine has one instead, the
//! AIA (aia.rs, rv-aia-1) - and each hart's own timer.

use super::{aia, plic, smp, timer};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct Plic;
pub struct HartTimer;

pub static CONTROLLER: Plic = Plic;
pub static TIMER: HartTimer = HartTimer;

impl InterruptController for Plic {
    fn name(&self) -> &'static str {
        if aia::on() {
            "AIA (APLIC and IMSIC)"
        } else {
            "PLIC"
        }
    }

    /// A device line: off until its driver waits (`rearm`), as on the
    /// other CPUs. The PLIC takes edges and levels alike - its gateway
    /// turns either into one request - so `edge` changes nothing.
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine> {
        if aia::on() {
            return aia::wired(number, edge);
        }
        if !plic::has(number) {
            return None;
        }
        let line = interrupts::allocate_device_line_for(number)?;
        plic::disable(number);
        Some(line)
    }

    /// Device messages (MSI) go to a hart's IMSIC file: only with the
    /// AIA. A PLIC takes none. Behind an IOMMU (rv-iommu-1) the file is
    /// let through for the device first - its MSI page table's entry -
    /// and a file that cannot be is not given: no message rather than
    /// one the IOMMU would refuse.
    fn message(&self, cpu: usize, requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        if !aia::on() {
            return None;
        }
        let function = kernel64::pci::Address::from_requester(requester);
        if !crate::iommu::allow_message(function, aia::file_address(cpu)) {
            kprintln!("[iommu] {function}: its messages to hart {cpu}'s file could not be let through - none given");
            return None;
        }
        aia::message(cpu)
    }

    fn rearm(&self, source: u32) {
        if aia::on() {
            aia::rearm(source);
        } else {
            plic::enable_line(source);
        }
    }

    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => smp::poke(cpus),
            // Not sent on RISC-V: tlb.rs fences the other harts through
            // the firmware instead (`mmu::forget_everywhere`).
            CrossCpu::FlushTlb => {}
        }
    }
}

impl Timer for HartTimer {
    fn name(&self) -> &'static str {
        if timer::sstc() {
            "hart timer (Sstc)"
        } else {
            "hart timer (SBI)"
        }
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
