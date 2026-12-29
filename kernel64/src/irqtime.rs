//! Time spent in interrupt handlers, kept apart from threads' CPU time
//! (irq-time-1).
//!
//! A thread's CPU time is the time since its CPU last counted (a switch
//! or a tick, `threads::charge`). Without this, an interrupt taken
//! while a thread runs is counted as that thread's. Most interrupts are
//! short, but the serial port's are not under a hypervisor. Under KVM
//! each byte written to the 16550 is an exit to QEMU (about 14 us on
//! MaK-WSL), and its transmit interrupts come back to back while the
//! log has bytes queued, up to the port's share of each tick
//! (`console::SHARE_NS`, 5 ms of 10). The thread the tick woke was
//! billed for all of it. That was e1000's poll on the PC, which `ps`
//! showed at 150-220 ms a window while 17 KB went to the log, against
//! 20 ms in a quiet window. It sent two investigations after the wrong
//! process (onecpu-1's trap 1, display-present-1's e1000 note).
//!
//! Linux's answer is IRQ_TIME_ACCOUNTING: time from a handler's entry
//! to just before its preemption point is the CPU's interrupt time, and
//! is left out of the task's run time (`rq->clock_task`). The same
//! here. Each architecture's handler opens the clock at its entry and
//! closes it before `interrupts::interrupt_done` (`enter`, `leave`).
//! That function may switch threads, and a clock left open across a
//! switch would charge the next thread's time as interrupt time until
//! it was itself interrupted. `take`, at each charge, gives the time
//! since the last charge, including an interrupt still running (the
//! tick charges from inside its own handler).
//!
//! Per CPU, touched only by that CPU with its interrupts off: relaxed
//! atomics, for the `static` only.
//!
//! **By source (irq-time-3, K282 step 3).** The same time, split by the
//! kind of interrupt that took it (`Source`). By kind, not by device
//! line: the kernel's work for a device's line is a mask and a wake, and
//! the driver's own work is its thread's CPU time already. The kinds
//! that cost the kernel time are the timer (the scheduler's tick), the
//! serial port (it writes the log's bytes inside its handler: K282's
//! first finding) and the answers to other CPUs' TLB shootdowns. A
//! handler names its kind when it knows it (`served`); the time since
//! the clock's last mark is that kind's. x86_64 knows from the vector,
//! once; AArch64 and RISC-V serve several sources in one entry, and mark
//! after each. What is left when the handler ends - the last end of
//! interrupt, the way out - is the last kind named. Only the outermost
//! handler is split, as only it is timed: a nested one's time is the
//! outer one's next kind. The split counts handlers' pieces as they end:
//! no part of one still running, so it can be a handler behind `total`.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The kinds of interrupt whose time is kept apart (irq-time-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Source {
    /// The scheduler's tick, and the one-shot timer.
    Timer,
    /// The serial port: the log's bytes written, what arrived told.
    Serial,
    /// The PS/2 keyboard's line (x86_64).
    Keyboard,
    /// Devices' lines and messages: masked, their drivers woken.
    Device,
    /// Another CPU's poke: a thread made ready for this one.
    Reschedule,
    /// Another CPU's TLB shootdown, answered.
    Tlb,
    /// The rest: spurious, unexpected, the IOMMU's faults, a park for
    /// sleep, and time before any kind was named.
    Other,
}

impl Source {
    pub const COUNT: usize = 7;
    pub const ALL: [Source; Source::COUNT] = [Source::Timer, Source::Serial, Source::Keyboard, Source::Device, Source::Reschedule, Source::Tlb, Source::Other];

    /// Its name, from `abi::irq_source::NAMES` - what SYSTEM_INFO's
    /// `IRQ_SOURCES_ASK` reply is read with - so the two can't drift.
    pub const fn name(self) -> &'static str {
        abi::irq_source::NAMES[self as usize]
    }
}

/// The ABI's list names every kind (its order: the test
/// `the_kinds_are_named_as_the_abi_lists_them`).
const _: () = assert!(abi::irq_source::NAMES.len() == Source::COUNT);

/// One CPU's interrupt clock. On a cache line of its own (K252,
/// k252-wake-2): 104 bytes, it shared lines with its neighbours in the
/// array by CPU, and every interrupt's entry and end on one CPU wrote a
/// line the next CPU's interrupt then missed.
#[repr(align(64))]
pub struct IrqClock {
    /// Handlers running on this CPU now, nested ones too (an exception
    /// in a handler, a non-maskable interrupt). Only the outermost is
    /// timed.
    depth: AtomicU64,
    /// When the time not yet counted began: the outermost handler's
    /// entry, or the last `take` if one came during it. 0: before the
    /// clock started (`clock::monotonic` reads 0 until then - on
    /// LoongArch the self-tests run before it). Such a stretch counts
    /// nothing: counted from 0, a handler that ended after the clock
    /// started would add the whole uptime (TheJat-WSL's review of
    /// irq-time-1, mail 250).
    since: AtomicU64,
    /// Time in handlers that ended since the last `take`.
    spent: AtomicU64,
    /// All the interrupt time `take` has handed out.
    total: AtomicU64,
    /// The outermost handler's time up to here is given to a kind: its
    /// entry, or the last `served`. Kept apart from `since`, which a
    /// `take` moves.
    mark: AtomicU64,
    /// The kind the time since `mark` belongs to, if no other is named
    /// (a `Source` as usize).
    last: AtomicU64,
    /// Each kind's time, in nanoseconds (irq-time-3).
    by_source: [AtomicU64; Source::COUNT],
}

impl IrqClock {
    pub const fn new() -> IrqClock {
        IrqClock {
            depth: AtomicU64::new(0),
            since: AtomicU64::new(0),
            spent: AtomicU64::new(0),
            total: AtomicU64::new(0),
            mark: AtomicU64::new(0),
            last: AtomicU64::new(Source::Other as u64),
            by_source: [const { AtomicU64::new(0) }; Source::COUNT],
        }
    }

    /// Whether a handler is under way (ipc-direct-1: a message sent from
    /// one is not held for its sender, `threads::sends_from_program`).
    pub fn inside(&self) -> bool {
        self.depth.load(Relaxed) != 0
    }

    /// A handler begins, at `now` (`clock::monotonic`).
    pub fn enter(&self, now: u64) {
        self.enter_for(Source::Other, now);
    }

    /// A handler begins, at `now`, for an interrupt of a kind already
    /// known (x86_64's vector says): all its time is that kind's unless
    /// another is named.
    pub fn enter_for(&self, source: Source, now: u64) {
        if self.depth.fetch_add(1, Relaxed) == 0 {
            self.since.store(now, Relaxed);
            self.mark.store(now, Relaxed);
            self.last.store(source as u64, Relaxed);
        }
    }

    /// The outermost handler has served an interrupt of `source`, at
    /// `now`: the time since the last mark is that kind's, and so is
    /// what is left of the handler if nothing else is named. Inside a
    /// nested handler, nothing: its time is the outer one's.
    pub fn served(&self, source: Source, now: u64) {
        if self.depth.load(Relaxed) == 1 {
            self.give(source, now);
        }
    }

    fn give(&self, source: Source, now: u64) {
        // A handler begun before the clock started (mark 0) gives the
        // split nothing at all, though `total` counts it from a `take`
        // after the start: the split may be behind the total, never
        // ahead of it.
        let mark = self.mark.load(Relaxed);
        if mark != 0 {
            self.by_source[source as usize].fetch_add(elapsed(mark, now), Relaxed);
            self.mark.store(now, Relaxed);
        }
        self.last.store(source as u64, Relaxed);
    }

    /// The handler ends, before anything that may switch threads. One
    /// without an `enter` (none should come) is ignored, not counted.
    pub fn leave(&self, now: u64) {
        match self.depth.load(Relaxed) {
            0 => {}
            1 => {
                self.depth.store(0, Relaxed);
                self.spent.fetch_add(elapsed(self.since.load(Relaxed), now), Relaxed);
                let last = Source::ALL.get(self.last.load(Relaxed) as usize).copied().unwrap_or(Source::Other);
                self.give(last, now);
            }
            more => self.depth.store(more - 1, Relaxed),
        }
    }

    /// The interrupt time since the last `take`, at `now`: the handlers
    /// that ended, and the part of one still running. Added to `total`.
    pub fn take(&self, now: u64) -> u64 {
        let mut time = self.spent.swap(0, Relaxed);
        if self.depth.load(Relaxed) > 0 {
            time += elapsed(self.since.swap(now, Relaxed), now);
        }
        self.total.fetch_add(time, Relaxed);
        time
    }

    /// What `take` would give at `now`, taking nothing: for a reader of
    /// a thread's CPU time between two charges (`PROCESS_CPU`), which
    /// must leave out what the next charge will.
    pub fn pending(&self, now: u64) -> u64 {
        let running = if self.depth.load(Relaxed) > 0 { elapsed(self.since.load(Relaxed), now) } else { 0 };
        self.spent.load(Relaxed) + running
    }

    /// All the interrupt time counted on this CPU, in nanoseconds.
    pub fn total(&self) -> u64 {
        self.total.load(Relaxed)
    }

    /// The time `source` has taken on this CPU, in nanoseconds: the
    /// pieces of handlers that have ended (irq-time-3).
    pub fn by_source(&self, source: Source) -> u64 {
        self.by_source[source as usize].load(Relaxed)
    }
}

/// The time from `since` to `now`: nothing if it began before the clock
/// started (0), or if the clock seems to have gone back.
fn elapsed(since: u64, now: u64) -> u64 {
    if since == 0 { 0 } else { now.saturating_sub(since) }
}

impl Default for IrqClock {
    fn default() -> IrqClock {
        IrqClock::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{IrqClock, Source};

    /// k252-wake-2: each CPU's clock starts a cache line, and no two
    /// share one - every interrupt writes its CPU's.
    #[test]
    fn each_cpus_clock_is_on_lines_of_its_own() {
        assert_eq!(core::mem::align_of::<IrqClock>(), 64);
        assert_eq!(core::mem::size_of::<IrqClock>() % 64, 0);
    }

    #[test]
    fn the_kinds_are_named_as_the_abi_lists_them() {
        // irq-time-3: SYSTEM_INFO gives the kinds in `Source::ALL`'s
        // order, and readers name them by abi's NAMES.
        for (i, source) in Source::ALL.into_iter().enumerate() {
            assert_eq!(source as usize, i);
            assert_eq!(source.name(), abi::irq_source::NAMES[i]);
        }
        assert_eq!((Source::Timer.name(), Source::Tlb.name(), Source::Other.name()), ("timer", "tlb", "other"));
    }

    #[test]
    fn handlers_that_ended_are_taken_once() {
        let clock = IrqClock::new();
        clock.enter(100);
        clock.leave(130);
        clock.enter(200);
        clock.leave(205);
        assert_eq!(clock.pending(300), 35);
        assert_eq!(clock.take(300), 35);
        assert_eq!(clock.take(400), 0);
        assert_eq!(clock.total(), 35);
    }

    #[test]
    fn a_take_inside_a_handler_counts_its_part_and_the_rest_later() {
        // The tick charges from inside its own handler.
        let clock = IrqClock::new();
        clock.enter(1_000);
        assert_eq!(clock.pending(1_010), 10);
        assert_eq!(clock.take(1_010), 10);
        clock.leave(1_025);
        assert_eq!(clock.take(2_000), 15);
        assert_eq!(clock.total(), 25);
    }

    #[test]
    fn only_the_outermost_handler_is_timed() {
        let clock = IrqClock::new();
        clock.enter(10);
        clock.enter(12);
        clock.leave(15);
        assert_eq!(clock.pending(16), 6);
        clock.leave(20);
        assert_eq!(clock.take(50), 10);
    }

    #[test]
    fn a_leave_without_an_enter_counts_nothing() {
        let clock = IrqClock::new();
        clock.leave(100);
        assert_eq!(clock.take(200), 0);
        clock.enter(300);
        clock.leave(310);
        assert_eq!(clock.take(400), 10);
    }

    #[test]
    fn a_handler_begun_before_the_clock_started_counts_nothing_of_that_stretch() {
        // LoongArch: an interrupt opened while the clock still read 0,
        // closed 5 s later, is not 5 s of interrupt time.
        let clock = IrqClock::new();
        clock.enter(0);
        assert_eq!(clock.pending(5_000_000_000), 0);
        clock.leave(5_000_000_000);
        assert_eq!(clock.take(5_000_000_100), 0);
        // One begun before, with a take after the clock started: timed
        // from the take on.
        clock.enter(0);
        assert_eq!(clock.take(6_000), 0);
        clock.leave(6_040);
        assert_eq!(clock.take(7_000), 40);
    }

    fn split(clock: &IrqClock) -> [u64; Source::COUNT] {
        Source::ALL.map(|s| clock.by_source(s))
    }

    #[test]
    fn inside_from_the_outermost_entry_to_its_leaving() {
        let clock = IrqClock::new();
        assert!(!clock.inside());
        clock.enter(10);
        clock.enter(20);
        assert!(clock.inside());
        clock.leave(30);
        assert!(clock.inside(), "the nested one left, the outer still under way");
        clock.leave(40);
        assert!(!clock.inside());
        clock.leave(50);
        assert!(!clock.inside(), "a leave with no entry");
    }

    #[test]
    fn a_handler_entered_for_a_kind_gives_it_all_its_time() {
        // x86_64: the vector says the kind at the entry.
        let clock = IrqClock::new();
        clock.enter_for(Source::Serial, 1_000);
        clock.leave(1_400);
        clock.enter_for(Source::Timer, 2_000);
        clock.leave(2_030);
        assert_eq!(clock.by_source(Source::Serial), 400);
        assert_eq!(clock.by_source(Source::Timer), 30);
        assert_eq!(split(&clock).iter().sum::<u64>(), clock.take(3_000), "the split adds up to the time taken");
    }

    #[test]
    fn several_sources_in_one_entry_are_split_and_the_rest_is_the_last() {
        // AArch64's loop: the timer, then a device, then the way out.
        let clock = IrqClock::new();
        clock.enter(100);
        clock.served(Source::Timer, 120);
        clock.served(Source::Device, 125);
        clock.leave(131);
        assert_eq!(clock.by_source(Source::Timer), 20);
        assert_eq!(clock.by_source(Source::Device), 11, "the 6 after the last named are the device's");
        assert_eq!(clock.by_source(Source::Other), 0);
        assert_eq!(clock.take(200), 31);
    }

    #[test]
    fn a_handler_that_names_nothing_is_other() {
        let clock = IrqClock::new();
        clock.enter(10);
        clock.leave(17);
        assert_eq!(clock.by_source(Source::Other), 7);
        // The next handler starts at Other again, not at the last kind.
        clock.enter(20);
        clock.served(Source::Tlb, 22);
        clock.leave(23);
        clock.enter(30);
        clock.leave(34);
        assert_eq!(clock.by_source(Source::Tlb), 3);
        assert_eq!(clock.by_source(Source::Other), 11);
    }

    #[test]
    fn a_nested_handler_is_the_outer_ones_and_a_take_does_not_move_the_split() {
        let clock = IrqClock::new();
        clock.enter_for(Source::Timer, 1_000);
        // The tick charges from inside its handler: `since` moves, the
        // split's mark does not.
        assert_eq!(clock.take(1_010), 10);
        clock.enter(1_020);
        clock.served(Source::Device, 1_025);
        clock.leave(1_030);
        clock.leave(1_050);
        assert_eq!(clock.by_source(Source::Timer), 50);
        assert_eq!(clock.by_source(Source::Device), 0);
        assert_eq!(clock.take(2_000), 40);
        assert_eq!(split(&clock).iter().sum::<u64>(), clock.total());
    }

    #[test]
    fn the_split_of_a_handler_begun_before_the_clock_started_is_nothing() {
        let clock = IrqClock::new();
        clock.enter_for(Source::Serial, 0);
        clock.served(Source::Serial, 5_000);
        clock.leave(5_010);
        assert_eq!(clock.by_source(Source::Serial), 0, "a handler begun at 0 is not split");
        assert_eq!(clock.take(6_000), 0, "nor counted in the total");
        // One begun at 0 with a take after the start: the total counts
        // from the take, the split nothing - behind, never ahead.
        clock.enter_for(Source::Timer, 0);
        assert_eq!(clock.take(7_000), 0);
        clock.leave(7_040);
        assert_eq!(clock.take(8_000), 40);
        assert_eq!(clock.by_source(Source::Timer), 0);
        // The next handler, after the start, is split again.
        clock.enter_for(Source::Timer, 9_000);
        clock.leave(9_005);
        assert_eq!(clock.by_source(Source::Timer), 5);
    }

    #[test]
    fn a_clock_that_seems_to_go_back_counts_nothing() {
        let clock = IrqClock::new();
        clock.enter(500);
        clock.leave(400);
        assert_eq!(clock.take(600), 0);
    }
}
