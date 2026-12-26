//! The PC's interrupt controller and timer, as `arch::irq` asks for them
//! (TheTaaJ K165): the local APIC, which every interrupt reaches a CPU
//! through, and the time-stamp counter with the local APIC's timer.

use super::{platform, smp};
use crate::arch::irq::{CrossCpu, InterruptController, Timer};
use crate::interrupts::{self, InterruptLine};
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

pub struct LocalApic;
pub struct TscAndApicTimer;

pub static CONTROLLER: LocalApic = LocalApic;

/// Device messages made for each CPU as their home (K256): counted up
/// only - a line is not given back when its driver ends.
pub static MESSAGES: [AtomicU32; kernel64::smp::MAX_CPUS] = [const { AtomicU32::new(0) }; kernel64::smp::MAX_CPUS];

/// Each device line's home (k256-offline-1): the CPU its message was
/// made for (K79), plus one; 0 for a line no message was made for (a
/// wired one, routed to the boot CPU - whose home is CPU 0).
static HOMES: [AtomicU16; interrupts::DEVICE_LINES] = [const { AtomicU16::new(0) }; interrupts::DEVICE_LINES];

/// The CPUs no device interrupt may go to (k256-offline-1): those taken
/// offline, from the moment their interrupts start moving away until
/// they are back. Changed only under `devices::PLACING`, which every
/// message's making and writing holds too - so a message is either made
/// knowing a CPU is away, or there to be moved when it goes.
static AWAY: kernel64::smp::AtomicCpuSet = kernel64::smp::AtomicCpuSet::new();

/// The home of the device line vector `vector` raises (None for a vector
/// that is no device line's): `kernel64::irqmove::plan`'s question.
pub fn home_of_vector(vector: u8) -> Option<usize> {
    let line = platform::device_line(vector)?;
    Some(usize::from(HOMES[line].load(Ordering::Relaxed)).saturating_sub(1))
}

/// Device line `n`'s home, if a message was made for it (`cpuoff=cycle`).
pub fn home_of_line(n: usize) -> Option<usize> {
    usize::from(HOMES.get(n)?.load(Ordering::Relaxed)).checked_sub(1)
}

/// The CPUs device interrupts may go to now: those started, less those
/// away.
pub fn taking_interrupts() -> kernel64::smp::CpuSet {
    let started = smp::started_cpus();
    kernel64::smp::CpuSet::first(started).difference(&AWAY.get())
}

/// CPU `cpu`'s APIC id, as a message names it (8 bits: xAPIC format).
pub fn apic_u8(cpu: usize) -> Option<u8> {
    smp::apic_id_of(cpu).and_then(|id| u8::try_from(id).ok())
}

/// Moves every device interrupt to where `kernel64::irqmove::target`
/// says it goes now - in the IOMMU's remapping entries where remapping
/// is on, else in the MSI and MSI-X entries the kernel wrote - with the
/// CPU `cpu` away (`away`) or back. Holds `devices::PLACING` throughout.
/// How many moved, or why not all could be.
fn moved(cpu: usize, away: bool) -> Result<usize, &'static str> {
    let _placing = crate::devices::PLACING.lock();
    if away {
        AWAY.insert(cpu);
    } else {
        AWAY.remove(cpu);
    }
    let online = taking_interrupts();
    let mut plan = |found: &[kernel64::irqmove::Found]| kernel64::irqmove::plan(found, home_of_vector, &online, apic_u8);
    if crate::iommu::remapping() {
        crate::iommu::retarget(&mut plan)
    } else {
        Ok(crate::devices::retarget_messages(&mut plan))
    }
}

/// Before CPU `cpu` is switched off (K256): every device interrupt
/// naming it moved to a CPU online, with what each needs to be sure the
/// moves are in force and what was sent before them delivered (an
/// invalidation and its wait on the IOMMU; on a device, the entry masked
/// meanwhile, and read back). How many moved; Err if some could not be,
/// or a wired line still names it - then it is not switched off.
pub fn leaving(cpu: usize) -> Result<usize, &'static str> {
    let moved = moved(cpu, true)?;
    match apic_u8(cpu).map(platform::io_apic_entries_naming) {
        Some(0) => Ok(moved),
        Some(_) => Err("an I/O APIC input is routed to it"),
        None => Err("its APIC id is not known"),
    }
}

/// CPU `cpu` takes interrupts again (K256): those whose home it is go
/// home. How many moved.
pub fn back(cpu: usize) -> Result<usize, &'static str> {
    moved(cpu, false)
}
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
        // Its home, and where it goes now: home, unless that CPU is
        // offline (k256-offline-1) - the caller holds `devices::PLACING`.
        let home = smp::message_cpu(cpu).unwrap_or(0);
        HOMES[n].store(home as u16 + 1, Ordering::Relaxed);
        if let Some(count) = MESSAGES.get(home) {
            count.fetch_add(1, Ordering::Relaxed);
        }
        let now = kernel64::irqmove::target(home, &taking_interrupts());
        let apic = apic_u8(now).unwrap_or(boot);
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
