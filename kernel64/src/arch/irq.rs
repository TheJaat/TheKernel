//! Interrupt controllers and timers, behind one interface (TheTaaJ
//! K165).
//!
//! The kernel asks each CPU's `arch/` for its controller and its timer
//! through these two traits, and never for the GIC, the local APIC or
//! the generic timer by name. A new controller - RISC-V's PLIC or AIA,
//! LoongArch's, POWER's XIVE - is then one file that implements
//! `InterruptController`, and a new timer one that implements `Timer`;
//! nothing outside `arch/` changes. What each method must do is said
//! here; `docs/port-contract.md` (K160) says where each is called.
//!
//! Interrupts reach the kernel two ways, and a controller may do either
//! or both:
//!
//!   wired     a device raises a line of the controller's, numbered by
//!             it (the GIC's shared interrupts; an I/O APIC's inputs,
//!             a PLIC's sources). The line is switched off when it
//!             fires - the driver is a program, and will not have dealt
//!             with the device when the handler returns - and on again
//!             when the driver waits (`rearm`).
//!   message   a device writes a word to an address the controller
//!             gave (PCI's MSI and MSI-X; the GIC's ITS, AIA's IMSIC).
//!             Nothing needs switching off.
//!
//! Either way the device's interrupt is an `InterruptLine` (interrupts.rs),
//! which the driver waits on.

use crate::interrupts::InterruptLine;

/// What one CPU asks of another, by interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossCpu {
    /// There is a thread in the queue for you: look (interrupts::poked).
    Reschedule,
    /// A translation you may remember is gone: flush it (tlb::answer).
    FlushTlb,
}

/// A CPU's interrupt controller.
pub trait InterruptController: Sync {
    /// Its name, for the boot log: "GICv3", "local APIC".
    fn name(&self) -> &'static str;

    /// A line for the wired interrupt the controller numbers `number`,
    /// signalled by an edge or by a level (`edge`), as the machine's
    /// description says. It is set up, and off until the driver first
    /// waits (`rearm`). None if the controller has no such input, or
    /// takes no wired interrupts, or no line is left.
    #[allow(dead_code)] // a CPU whose devices all interrupt by message (the PC) does not ask
    fn wired(&self, number: u32, edge: bool) -> Option<&'static InterruptLine>;

    /// A line for a device that interrupts by message: the line, and the
    /// address and the data the device must write to raise it, on CPU
    /// `cpu` where the controller can. `requester` is the PCI function's
    /// requester ID (bus << 8 | device << 3 | function): GICv3's ITS
    /// tells devices apart by it (K207); the PC does not need it. None if
    /// the controller takes no messages, or no line is left.
    fn message(&self, cpu: usize, requester: u16) -> Option<(&'static InterruptLine, u64, u32)>;

    /// Lets wired interrupt `source` (`wired`'s number) through again:
    /// its driver waits. Nothing for a controller whose interrupts all
    /// come by message.
    fn rearm(&self, source: u32);

    /// Interrupts the CPUs in `cpus` to ask `what`.
    fn send(&self, cpus: kernel64::smp::CpuSet, what: CrossCpu);
}

/// A CPU's clock and timer: a counter that only grows, the same on every
/// CPU, and a one-shot interrupt on this CPU when it reaches a value.
pub trait Timer: Sync {
    /// Its name, for the boot log: "TSC and local APIC timer".
    fn name(&self) -> &'static str;

    /// The counter now. Everything timed in the kernel is in its steps.
    fn now(&self) -> u64;

    /// How many steps make a second.
    fn hz(&self) -> u64;

    /// An interrupt on this CPU no later than when the counter reads
    /// `at`, if it is set for later. With interrupts masked.
    fn wake_by(&self, at: u64);

    /// This CPU idles (K72): its ticks stop, and its timer interrupts
    /// only for what `wake_by` asks after this. With interrupts off.
    fn stop_ticks(&self);

    /// This CPU has work again: its ticks start, the next a tick from
    /// now. Nothing if they were not stopped. With interrupts off.
    fn resume_ticks(&self);
}
