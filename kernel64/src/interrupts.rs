//! What interrupts do, independent of the hardware that raises them.
//!
//! Handlers here run with interrupts disabled, on whatever stack was
//! interrupted, so they do the minimum: count a tick, or note that a
//! device interrupted and wake its driver. Device drivers run in user
//! mode; the kernel never touches their hardware.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::irqshare::Sharers;

use crate::threads::WaitQueue;

/// Timer interrupts per second: the one number programs are told, in
/// the ABI.
pub const HZ: u64 = abi::TICKS_PER_SECOND;

static TICKS: AtomicU64 = AtomicU64::new(0);
/// The boot CPU's timer interrupts: how many came, which is not quite
/// how many ticks there have been (clock.rs).
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
/// The tick count at the boot CPU's last timer interrupt: to see when
/// the next one came late.
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
/// A gap past this between two of CPU 0's ticks is said in the log.
const LATE_TICKS: u64 = HZ / 4;

/// A timer interrupt, on whichever CPU it arrived. Every CPU has its
/// own timer, at the same rate, for its own time slices. Time itself -
/// the tick count, and waking sleepers - is kept by the boot CPU alone:
/// four CPUs counting would make a second four times too short.
///
/// The tick count is the counter's (clock::ticks), not the number of
/// interrupts: an interrupt that came late, or two merged into one,
/// moves it on by as many ticks as really passed. It never goes back;
/// an interrupt that comes a hair early leaves it where it was, and the
/// next one catches up. (Before the clock starts, it is the interrupts.)
pub fn timer_tick() {
    // This CPU is alive; and now and then, a look at the others (K223).
    crate::watchdog::beat();
    if crate::arch::cpu() == 0 {
        let interrupts = INTERRUPTS.fetch_add(1, Ordering::Relaxed) + 1;
        let counted = if crate::clock::started() { crate::clock::ticks() } else { interrupts };
        // CPU 0 never stops its ticks (threads.rs, K72): a gap of more
        // than a quarter second between two of them means it did not run
        // - the host did not run the emulated machine, or CPU 0 kept its
        // interrupts off. Said, so that a service that "has not answered"
        // in that time can be told from one that was stuck while the
        // machine ran (K?-watchdog-under-load).
        let before = LAST_TICK.swap(counted, Ordering::Relaxed);
        if crate::clock::started() && before != 0 && counted > before + LATE_TICKS {
            kprintln!("[clock] CPU 0 had no tick for {} ms", (counted - before) * 1000 / HZ);
        }
        // Raised only: `ticks()` on any CPU raises it too.
        TICKS.fetch_max(counted, Ordering::Relaxed);
        // When exactly the tick came, to the counter's step: a little
        // of the unpredictable, for the random numbers.
        crate::random::add(crate::arch::clock());
        crate::threads::on_tick();
        // Memory turning low wakes who waits for it (K86).
        crate::pressure::check();
        // What an IOMMU refused, said (K221: AMD-Vi's and the SMMU's
        // event queues are read, not interrupted for).
        crate::iommu::poll();
        // The card kept for debugging (K225): the host's questions
        // answered, and its MAC asked for while it is not known.
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
        crate::netcons::poll();
        // Programs' output waits in a queue for an idle moment; on a
        // busy machine this is the only moment there is.
        crate::console::write_on_tick();
    } else {
        crate::threads::on_tick_elsewhere();
    }
    // Every CPU's own temperature, once a second (K243).
    crate::thermals::on_tick(ticks());
    // The energy counters once a second, and a new power profile's
    // speed preference on each CPU (K247, K246).
    crate::energies::on_tick(ticks());
}

/// How many times each CPU was interrupted by another to choose again.
/// A count of each CPU's own, on a line of its own (k252-wake-2): one
/// count for all, each interrupt took its line from the CPU poked last,
/// and the woken thread's way waited for the line.
static POKES: [kernel64::smp::Padded<AtomicU64>; kernel64::smp::MAX_CPUS] =
    [const { kernel64::smp::Padded::new(AtomicU64::new(0)) }; kernel64::smp::MAX_CPUS];

/// A "choose again" interrupt arrived on this CPU. Nothing to do but
/// count it: `interrupt_done` does the choosing.
pub fn poked() {
    // What the choice will read first, asked for now: the end of this
    // interrupt goes on meanwhile (k252-wake-2).
    crate::threads::prefetch_for_choice();
    POKES[crate::arch::cpu()].fetch_add(1, Ordering::Relaxed);
    // The other end of a `POKE` (K252, `trace -w`).
    crate::tracing::point(abi::trace::kind::POKED, 0);
}

/// CPUs told to choose again: the interrupts that arrived, and the
/// wake-ups by a watched line that needed none (mwait-poll-1) - so
/// `selftest::wakeups`'s count of CPUs told means the same either way.
pub fn pokes() -> u64 {
    POKES.iter().map(|count| count.load(Ordering::Relaxed)).sum::<u64>() + POLLED.load(Ordering::Relaxed)
}

/// Wake-ups that needed no interrupt (mwait-poll-1): `count` CPUs
/// asleep in MWAIT on the word that asked them.
static POLLED: AtomicU64 = AtomicU64::new(0);

pub fn polled(count: u32) {
    POLLED.fetch_add(u64::from(count), Ordering::Relaxed);
}

/// Of `pokes`, those that needed no interrupt.
pub fn polled_count() -> u64 {
    POLLED.load(Ordering::Relaxed)
}

/// Each CPU's time in interrupt handlers (irq-time-1,
/// `kernel64::irqtime`): left out of the CPU time of the thread an
/// interrupt finds running (`threads::charge`).
pub static IRQ_TIME: [kernel64::irqtime::IrqClock; kernel64::smp::MAX_CPUS] = [const { kernel64::irqtime::IrqClock::new() }; kernel64::smp::MAX_CPUS];

/// A handler begins on this CPU: the first thing each architecture's
/// does, interrupts off. Its time is `source`'s (irq-time-3): the kind
/// x86_64's vector or RISC-V's cause says, or Other until a handler that
/// serves several in one entry names each (`handler_served`).
pub fn handler_entered_for(source: kernel64::irqtime::Source) {
    IRQ_TIME[crate::arch::cpu()].enter_for(source, crate::clock::monotonic());
}

/// Whether this CPU is inside an interrupt handler. Interrupts are off.
pub fn in_handler() -> bool {
    IRQ_TIME[crate::arch::cpu()].inside()
}

/// A handler that serves several interrupts in one entry (AArch64's
/// loop) has served one of `source`: the time since the last is its
/// (irq-time-3). The other architectures know the kind at the entry.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub fn handler_served(source: kernel64::irqtime::Source) {
    IRQ_TIME[crate::arch::cpu()].served(source, crate::clock::monotonic());
}

/// The handler's own work is done: before `interrupt_done`, which may
/// switch threads - the next thread's time is its own - and before
/// anything that waits outside interrupts (S3's park).
pub fn handler_left() {
    IRQ_TIME[crate::arch::cpu()].leave(crate::clock::monotonic());
}

/// All the interrupt time counted on `cpu`, in nanoseconds: what each
/// charge took (`IrqClock::total`), so up to a tick behind - for
/// SYSTEM_INFO's longer reply (`ps`, `top`; K282 step 2).
pub fn irq_ns(cpu: usize) -> u64 {
    IRQ_TIME[cpu].total()
}

/// The time `source` has taken on `cpu`, in nanoseconds (irq-time-3):
/// for SYSTEM_INFO's `IRQ_SOURCES_ASK` reply (`ps`, `top`).
pub fn irq_ns_by_source(cpu: usize, source: kernel64::irqtime::Source) -> u64 {
    IRQ_TIME[cpu].by_source(source)
}

/// The last thing every interrupt does, after acknowledging it: if the
/// interrupt made a thread ready that should run now - a sleeper's time
/// came, a slice ran out, a driver has work - switch.
pub fn interrupt_done() {
    crate::threads::preempt_if_needed();
}

/// The tick count, now. Read from the counter, not left at what the boot
/// CPU's last interrupt wrote: a sleeper woken by its own CPU's timer, a
/// hair before the boot CPU's tick, must not find the count a tick short
/// (K24, journal entry 128). It never goes back, whichever CPU reads it.
pub fn ticks() -> u64 {
    if crate::clock::started() {
        let counted = crate::clock::ticks();
        TICKS.fetch_max(counted, Ordering::Relaxed).max(counted)
    } else {
        TICKS.load(Ordering::Relaxed)
    }
}

/// A timer interrupt that is no tick: this CPU's timer was set for a
/// sleeper due before its next tick (K24).
pub fn timer_early() {
    crate::threads::on_timer_early();
}

/// The boot CPU's timer interrupts so far.
pub fn timer_interrupts() -> u64 {
    INTERRUPTS.load(Ordering::Relaxed)
}

/// A device's interrupt, as a kernel object a driver holds a handle to.
///
/// The handler only counts; the driver waits for the count to become
/// non-zero, then talks to its device. The count is what makes this
/// race-free: an interrupt that arrives while the driver is still busy
/// with the last one is not lost - the next wait returns at once.
///
/// This suits edge-triggered lines, where one interrupt is one event:
/// the ISA keyboard's, and every MSI-X message. A level-triggered line
/// (a PCI device's legacy pin) keeps interrupting until the device is
/// serviced, so it would need masking here and unmasking by the
/// driver's acknowledgement - which is why PCI devices get MSI-X.
///
/// For a line that does need it there is `source`: the interrupt
/// controller's number for the line, or 0. When one is set, the
/// handler switches the line off at the controller before it counts
/// (`source_fired`), and the line is switched on again only when its
/// drivers come back to wait with nothing pending - by which time they
/// have dealt with their devices. The interrupt cannot arrive a second
/// time while the first is being handled in a program, whichever way the
/// wire is read, and the kernel needs to know nothing about the device.
///
/// A wired PCI line may be shared by several devices, each with its own
/// driver (K14). Each handle given for the line is a holder of its own
/// (`hold`, a `LineHold`) with a count of its own (`kernel64::irqshare`,
/// irq-share-1): every firing is counted for every holder, each takes
/// only its own, and the line is let through only when every holder has
/// taken every firing. Before, one count was swapped to 0 by whichever
/// driver woke first, and the other went back to sleep without looking
/// at its device.
pub struct InterruptLine {
    sharers: Sharers,
    waiters: WaitQueue,
    source: AtomicU32,
}

impl InterruptLine {
    const fn new() -> InterruptLine {
        InterruptLine { sharers: Sharers::new(), waiters: WaitQueue::new(), source: AtomicU32::new(0) }
    }

    /// A new holder of the line, for a new handle: None if it has
    /// `irqshare::SHARERS` already.
    pub fn hold(&'static self) -> Option<Arc<LineHold>> {
        let slot = self.sharers.join()?;
        Some(Arc::new(LineHold { line: self, slot }))
    }

    fn leave(&self, slot: usize) {
        if self.sharers.leave(slot) {
            self.rearm();
        }
    }

    /// Lets a line that was switched off when it fired through again,
    /// if every holder has heard every firing.
    ///
    /// Called by a holder about to wait with nothing pending: it has
    /// dealt with its device, or it would not be asking for more. While
    /// any holder still has a firing to hear the line stays off: that
    /// driver has yet to look at its device, and a line still raised
    /// would only fire again.
    fn rearm_if_heard(&self) {
        if self.sharers.all_taken() {
            self.rearm();
        }
    }

    fn rearm(&self) {
        let source = self.source.load(Ordering::Relaxed);
        if source != 0 {
            crate::arch::interrupt_controller().rearm(source);
        }
    }

    /// From the interrupt handler.
    pub fn fire(&self) {
        self.sharers.fire();
        self.waiters.wake_all();
    }
}

/// One holder of an interrupt line: what a handle to it is (irq-share-1).
/// Duplicates of the handle share it; when the last goes (closed, or its
/// process ended) the holder leaves the line, and a firing it never
/// heard no longer keeps the line off for the others.
pub struct LineHold {
    line: &'static InterruptLine,
    slot: usize,
}

impl LineHold {
    /// Fired and not yet waited for, for this holder? Asked by whoever is
    /// about to wait for the line, among other things (`object_wait`) -
    /// so if it has not, it is made sure the line can fire.
    pub fn is_pending(&self) -> bool {
        let pending = self.line.sharers.pending(self.slot);
        if !pending {
            self.line.rearm_if_heard();
        }
        pending
    }

    pub fn waiters(&self) -> &WaitQueue {
        &self.line.waiters
    }

    /// Waits until the line has fired; returns how many times it did
    /// since this holder last waited. None if the wait was cut short: the
    /// waiting process is being killed.
    pub fn wait(&self) -> Option<u64> {
        let sharers = &self.line.sharers;
        loop {
            // About to sleep until the line fires: it must be able to,
            // once the other holders have heard what they had.
            if !sharers.pending(self.slot) {
                self.line.rearm_if_heard();
            }
            if !self.line.waiters.wait_while(|| !sharers.pending(self.slot)) {
                return None;
            }
            let count = sharers.take(self.slot);
            if count > 0 {
                return Some(count); // else a duplicate of this handle took it; wait again
            }
        }
    }
}

impl Drop for LineHold {
    fn drop(&mut self) {
        self.line.leave(self.slot);
    }
}

/// The PC's PS/2 controller: ISA IRQ 1 (the keyboard) and 12 (the
/// mouse), which share a vector.
pub static KEYBOARD: InterruptLine = InterruptLine::new();

/// Lines for devices that interrupt with messages (MSI-X): one per
/// vector, handed out as devices are set up, never reused. 48 (K79):
/// a device may have one per queue now - an NVMe controller one per
/// CPU, up to `nvme::QUEUES_MAX` - and the PC's vectors 0x30..0x60
/// are all free for them.
pub const DEVICE_LINES: usize = 48;
static DEVICES: [InterruptLine; DEVICE_LINES] = [const { InterruptLine::new() }; DEVICE_LINES];
static DEVICES_USED: AtomicUsize = AtomicUsize::new(0);

/// A free device line: its number and the line. None when all are out.
pub fn allocate_device_line() -> Option<(usize, &'static InterruptLine)> {
    let n = DEVICES_USED.fetch_add(1, Ordering::Relaxed);
    DEVICES.get(n).map(|line| (n, line))
}

/// A free device line for the wired interrupt the controller calls
/// `source` (not 0), which is to be switched off each time it fires: for
/// a controller with wired lines (the GIC; arch::irq, K165).
#[allow(dead_code)] // a controller with none (the PC's) has no use for it
pub fn allocate_device_line_for(source: u32) -> Option<&'static InterruptLine> {
    let (_, line) = allocate_device_line()?;
    line.source.store(source, Ordering::Relaxed);
    Some(line)
}

/// From the interrupt handler: the controller's interrupt `source`
/// arrived, and the handler has switched it off. Counts it on its
/// line; false if no line has that source.
#[allow(dead_code)] // as allocate_device_line_for
pub fn source_fired(source: u32) -> bool {
    source_fired_line(source).is_some()
}

/// `source_fired`, saying which device line it counted on (K79's move
/// test counts each line's interrupts, AArch64's `platform`).
#[allow(dead_code)] // as allocate_device_line_for
pub fn source_fired_line(source: u32) -> Option<usize> {
    let n = DEVICES.iter().position(|line| line.source.load(Ordering::Relaxed) == source)?;
    DEVICES[n].fire();
    Some(n)
}

/// Device line `line`'s number (`allocate_device_line`'s first answer).
#[allow(dead_code)] // a controller that keeps the number it was given has no use for it
pub fn device_line_number(line: &InterruptLine) -> Option<usize> {
    DEVICES.iter().position(|other| core::ptr::eq(other, line))
}

/// A free device line for a wired interrupt the controller calls
/// `source` (not 0), switched off each time it fires: its number and
/// the line (x86's I/O APIC inputs, K15).
pub fn allocate_wired_line(source: u32) -> Option<(usize, &'static InterruptLine)> {
    let (n, line) = allocate_device_line()?;
    line.source.store(source, Ordering::Relaxed);
    Some((n, line))
}

/// The line already given for wired source `source`, if any (K14: PCI
/// pins share lines).
pub fn wired_line(source: u32) -> Option<&'static InterruptLine> {
    let used = DEVICES_USED.load(Ordering::Relaxed).min(DEVICES.len());
    DEVICES[..used].iter().find(|line| line.source.load(Ordering::Relaxed) == source)
}

/// Device line `n`'s wired source, or 0 for one that comes by message.
pub fn device_source(n: usize) -> u32 {
    DEVICES.get(n).map_or(0, |line| line.source.load(Ordering::Relaxed))
}

/// From the interrupt handler, for device line `n`.
pub fn device_fired(n: usize) {
    if let Some(line) = DEVICES.get(n) {
        line.fire();
    }
}
