//! The PC's interrupt controller and timer, as `arch::irq` asks for them
//! (TheTaaJ K165): the local APIC, which every interrupt reaches a CPU
//! through, and the time-stamp counter with the local APIC's timer.

use super::{platform, smp};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};

pub struct LocalApic;
pub struct TscAndApicTimer;

pub static CONTROLLER: LocalApic = LocalApic;
pub static TIMER: TscAndApicTimer = TscAndApicTimer;

impl InterruptController for LocalApic {
    fn name(&self) -> &'static str {
        "local APIC"
    }

    /// An I/O APIC input, `number` its global system interrupt (k165-1):
    /// signalled as the MADT says where it says (an ISA override), else
    /// an edge active high or a level active low (`platform::
    /// wire_described`). A GSI already wired gives the line it has.
    /// None for the kernel's own inputs (the PS/2 keyboard and mouse,
    /// COM1), one no I/O APIC has, or no line left. PCI pins, whose
    /// polarity the firmware's routing gives, still come through
    /// `arch::wire_pci`, and the SCI through `platform::wire_isa` - all
    /// three end in `platform::wire_gsi`.
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine> {
        platform::wire_described(number, edge)
    }

    /// A device line, its vector, and the message that raises it on
    /// CPU `cpu` (round the CPUs there are; MSI and MSI-X write the
    /// same). A device's several queues each on a CPU of its own (K79):
    /// their interrupts taken, and their waiters woken, in parallel.
    /// With interrupt remapping on (K27), the message names an entry of
    /// the IOMMU's table instead, made for this vector and CPU and for
    /// `requester` alone: another device's message naming it is refused.
    /// None if no entry can be had (the driver then has no interrupt).
    fn message(&self, cpu: usize, requester: u16) -> Option<(&'static InterruptLine, u64, u32)> {
        let (n, line) = interrupts::allocate_device_line()?;
        let (vector, boot) = platform::device_vector(n);
        let apic = smp::apic_id_of(cpu).map_or(boot, |id| id as u8);
        if crate::iommu::remapping() {
            // Its own requester id, or the alias a bridge to
            // conventional PCI gives it (found at boot).
            let source = crate::iommu::device_source(requester).unwrap_or(kernel64::vtd::Source::Exact(requester));
            let Some(index) = crate::iommu::interrupt_entry(None, source, apic, vector, false) else {
                kprintln!("[iommu] {requester:#06x}: no interrupt entry left - its message not given");
                return None;
            };
            let (address, data) = crate::iommu::remapped_message(index, apic, vector);
            return Some((line, address, data));
        }
        let (address, data) = kernel64::pci::msi_message(apic, vector);
        Some((line, address, data))
    }

    /// A message is one event, and needs no switching off: nothing. A
    /// wired line (`platform::wire_gsi`, source = its GSI + 1) is
    /// switched on again at the I/O APIC.
    fn rearm(&self, source: u32) {
        if source != 0 {
            platform::set_masked(source - 1, false);
        }
    }

    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu) {
        match what {
            CrossCpu::Reschedule => smp::poke(cpus),
            CrossCpu::FlushTlb => smp::send_tlb_flush(cpus),
        }
    }
}

impl Timer for TscAndApicTimer {
    fn name(&self) -> &'static str {
        "TSC and local APIC timer"
    }

    fn now(&self) -> u64 {
        super::tsc()
    }

    fn hz(&self) -> u64 {
        platform::tsc_hz()
    }

    fn wake_by(&self, at: u64) {
        platform::timer_wake_by(at);
    }

    fn stop_ticks(&self) {
        platform::stop_ticks();
    }

    fn resume_ticks(&self) {
        platform::resume_ticks();
    }
}
