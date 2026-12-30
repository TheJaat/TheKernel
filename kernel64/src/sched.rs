//! The scheduler's decisions, separate from the mechanism.
//!
//! Which thread runs next is pure bookkeeping: queues and states. How
//! the CPU actually switches from one thread to another - saving
//! registers, changing stacks - is assembly in the kernel binary. Keeping
//! them apart means every scheduling rule here is tested on the host,
//! where a wrong decision is an assertion failure rather than a hang.
//!
//! The policy is round-robin with time slices and priorities, on any
//! number of CPUs:
//!   - each thread has a priority, from HIGHEST (-20) to LOWEST (19),
//!     DEFAULT 0, and an affinity: the CPUs it may run on (journal entry
//!     124). Runnable threads wait in a queue per CPU (K68, journal entry
//!     129), a FIFO per priority in each. A CPU that needs a thread takes
//!     the most important one allowed on it, from any CPU's queue, and of
//!     those the one that joined a queue first: as fair as one queue for
//!     all, and an idle CPU takes work from a busy one.
//!   - each CPU has a running thread, which gets SLICE timer ticks;
//!     when they run out and someone at least as important is waiting,
//!     it goes to the back of its queue. A less important thread never
//!     takes a CPU from a more important one: priorities are strict, so
//!     a busy important thread that never waits leaves nothing for the
//!     less important ones (shares in proportion are K100's).
//!   - a thread made ready that is more important than one running on a
//!     CPU it may use, with no allowed CPU idling, takes that CPU at
//!     once: the CPU is asked to choose again (and interrupted if it is
//!     another), rather than the thread waiting out a slice
//!   - a thread can also give up the CPU early (yield), sleep until a
//!     tick, block until woken, or exit
//!   - each CPU has an idle thread, which runs only when nothing else
//!     may. It never sits in a queue, and never runs on another CPU.
//!
//! One rule exists only because there is more than one CPU. A thread
//! that has said it will block is, for a moment, still running: it has
//! changed its state but not yet left its CPU. If it is woken in that
//! moment it must NOT go into a queue - another CPU would take it from
//! there and run it while the first CPU is still on its stack. It simply
//! becomes runnable again, and when it gets to the switch it finds it
//! has no reason to leave.
//!
//! ## Locks (K193, journal entry 153)
//!
//! Until K193 the caller held one lock around every call here, on every
//! CPU, and across every switch. Now the policy locks for itself, and
//! finely, so that two CPUs share a lock only when they touch the same
//! thing:
//!
//! - **each CPU's lock** covers its queue, the thread on it, its slice,
//!   and `rq` of every thread it runs or queues (below). A switch takes
//!   only its own CPU's lock - unless it takes a thread from another
//!   CPU's queue, and then that one's too, for a moment;
//! - **each CPU's sleepers** have a small lock of their own;
//! - **each thread's settings lock** is taken by whoever changes the
//!   thread from outside - a wake-up, a new priority. Two CPUs waking the
//!   same thread take turns, so it is queued once;
//! - **the directory** (thread number to its record) is locked only for
//!   a look-up, an addition or a removal - never while deciding. Since
//!   K194 (journal entry 249) no wake-up a wait queue or a timer makes
//!   looks there: wait queues keep each waiter's `Waker` (its record),
//!   and the sleeper sets keep the records too. Only a wake by number
//!   (`wake`: a signal, a kill) still looks a thread up.
//!
//! The order, so that no two CPUs ever wait for each other: a thread's
//! settings, then one CPU's lock, then (sleepers aside) nothing. A
//! second CPU's lock is waited for only if its number is higher than the
//! one held; a lower one is only *tried*, a few times, and passed over if
//! busy. Somebody holding a higher-numbered lock never waits for a lower
//! one, so whoever waits for a higher one is waiting for somebody who
//! will finish. A CPU that passes a queue over asks itself to choose
//! again (`reschedule`), and the mechanism does so at once, its own lock
//! let go (threads.rs, `schedule`): kept for a whole new slice instead,
//! a woken thread waited for the one CPU whose queue it was in.
//!
//! **Peeking** (chosen for K193 over taking from a CPU's own queue
//! first, which entry 129 found unfair, and over one lock). Choosing
//! FIFO across every queue used to read every queue under the one lock.
//! Now each queue *publishes* the key of its first thread - its priority
//! level and when it joined - in an atomic, after every change, under its
//! lock. A choosing CPU reads the published keys of the others without
//! their locks, compares them with its own queue's best, and locks only
//! the queue it then takes from, where it checks again. The choice is
//! exact unless two CPUs change queues at the same instant; then it can
//! be one thread off, never one that must not run.
//!
//! **Nobody sleeps with work waiting** - the same race as rule 2 of
//! threads.rs, between CPUs. A CPU about to idle says so (`idling`)
//! *before* it looks at the queues one last time; a thread queued says
//! so (its queue's published key) *before* it looks for an idling CPU to
//! tell. Both are sequentially consistent, so at least one of them sees
//! the other: the idler finds the thread, or the queuer interrupts the
//! idler.
//!
//! **A thread leaves its CPU after it is queued.** A thread that gives
//! way is queued at once, before its CPU has saved its registers; the
//! one lock held across the switch (rule 1) used to stop another CPU
//! from taking it in that moment. Now the mechanism keeps a "leaving"
//! flag per thread, set when it is switched from and cleared once its
//! registers are saved; a CPU that took it waits for the flag before it
//! loads them (threads.rs, `schedule`). The policy needs nothing for it.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
#[cfg(test)]
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::hint;
use core::sync::atomic::{compiler_fence, fence, AtomicBool, AtomicI8, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering::SeqCst};

use crate::smp::{AtomicCpuSet, CpuSet, MAX_CPUS};
use crate::topology::Tier;
use crate::sync::{SpinLock, SpinLockGuard};

pub type ThreadId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Ready,
    /// Until the given tick.
    Sleeping(u64),
    /// Until someone calls `wake`.
    Blocked,
    /// Finished; its resources are freed once it is off the CPU.
    Exited,
}

/// A thread's state as the state dump says it (`state_for_report`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reported {
    /// On this CPU now.
    Running(usize),
    Ready,
    /// Until this instant (nanoseconds of uptime); None if its record's
    /// lock was held, so its time was not read.
    Sleeping(Option<u64>),
    Blocked,
    Exited,
    /// Not in the scheduler's directory.
    Unknown,
    /// The directory's lock was held: not read.
    Busy,
}

/// Written where printed, allocating nothing (K223).
impl core::fmt::Display for Reported {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match *self {
            Reported::Running(cpu) => write!(f, "running on CPU {cpu}"),
            Reported::Ready => f.write_str("ready"),
            // A wait with no time limit is kept as the last instant there
            // is: "for ever", not 18446744073709 ms (seen in the
            // watchdog's record, K223).
            Reported::Sleeping(Some(until)) if until > u64::MAX / 2 => f.write_str("sleeping, with no time to wake"),
            Reported::Sleeping(Some(until)) => write!(f, "sleeping until {} ms after boot", until / 1_000_000),
            Reported::Sleeping(None) => f.write_str("sleeping (its time not read: its record's lock is held)"),
            Reported::Blocked => f.write_str("blocked (waiting)"),
            Reported::Exited => f.write_str("ended"),
            Reported::Unknown => f.write_str("not known to the scheduler"),
            Reported::Busy => f.write_str("not read (the scheduler's lock is held)"),
        }
    }
}

/// How many ticks a thread may run before others get a turn: abi's, so
/// that what libc's `sched_rr_get_interval` says is what this does (K253).
pub const SLICE: u64 = abi::sched::SLICE_TICKS;
/// The same in nanoseconds (abi::TICKS_PER_SECOND ticks a second): a
/// fair thread's slice of virtual time at nice 0 (K99).
const SLICE_NS: u64 = abi::sched::SLICE_NS;
const _: () = assert!(SLICE_NS == SLICE * 10_000_000, "the slice's nanoseconds assume 100 ticks a second, as SLICE_V and the tests do");
/// The same, in the unit of virtual time: microseconds of a nice-0
/// thread's running.
const SLICE_V: u64 = SLICE_NS / 1000;
/// K257's packing without hyper-threads: a thread woken at least this
/// many times, running on average no more than PACK_BURST_NS after
/// each wake-up, is a short waker. 100 us is two of power-2's weighed
/// wake-ups (`WAKEUP_AS_NS`, 50 us): work of about the cost of waking
/// a CPU for it.
const PACK_WAKES: u32 = 8;
const PACK_BURST_NS: u64 = 100_000;
/// The most of one count of a thread's running (`account`) that its
/// fair share is charged: a slice (churn-hang-1). A running thread is
/// counted at every tick and switch - its CPU's ticks stop only while
/// it idles - so more than that since the last count is time the
/// machine did not run: a busy host stopped it. Charged in full, a stop
/// put the thread that ran into it that far ahead of every thread made
/// after it, and choice by deadline made it wait while each of them ran
/// as long - a second's stop and 100 threads yielding to each other at
/// the thread self-test's gate were 100 s, a boot that never finished.
/// Charged a slice, it waits as after any slice of its own.
pub const MOST_COUNTED: u64 = SLICE_NS;

/// `ns` of running, as one count charges it - to a fair share here, and
/// to a budget (K97) in threads.rs: a slice at most (`MOST_COUNTED`).
pub fn charged_at_most(ns: u64) -> u64 {
    ns.min(MOST_COUNTED)
}

/// Priorities: lower is more important, as with `nice`.
pub type Priority = i8;
pub const HIGHEST: Priority = -20;
pub const LOWEST: Priority = 19;
pub const DEFAULT: Priority = 0;
/// The classes (K99), as the levels of a queue, the first served first:
/// - **real time**, priorities -20 to -1: a FIFO per priority, strictly
///   in order - what K20's interactive and watched services run at, and
///   what a scheduling context's budget (K97) keeps in bounds;
/// - **fair** (`FAIR`), priorities 0 to 18: one level, ordered by
///   virtual deadline - each thread gets the CPU in proportion to its
///   nice value's weight (`policy::weight`), and each process the same
///   share, however many threads it has (K100; `account`);
/// - **background** (`BACKGROUND`), priority 19: a FIFO, run only when
///   nothing else wants the CPU.
const FAIR: usize = 20;
const BACKGROUND: usize = 21;
const LEVELS: usize = 22;
/// The low 56 bits of a key: where in its level.
const PLACE: u64 = (1 << 56) - 1;
/// A key past every queued thread's: "anyone at all" (`bound`).
const ANYONE: u64 = ((LEVELS as u64 - 1) << 56) | PLACE;
/// Every CPU, as an affinity.
pub const ANY_CPU: u64 = u64::MAX;

/// The same, as a set (K102).
const ANY: CpuSet = CpuSet::ALL;

/// What an idle thread counts as, against a priority: less important
/// than any, so that anyone ready may take its CPU.
const IDLE_PRIORITY: Priority = LOWEST + 1;

/// `rq` of a thread that is on no CPU and in no queue.
const NOWHERE: usize = usize::MAX;
/// The NUMA nodes whose distances the scheduler keeps (slit-1): a node
/// numbered higher still has its own CPUs preferred, only not a nearest-
/// first order of the others.
const MAX_NODES: usize = 16;
/// No node: the end of a `nearer` list.
const NO_NODE: u8 = u8::MAX;
/// A node not in another's `nearer` list: its rank in `ranks`, after
/// every listed node (which rank 1 up to MAX_NODES - 1).
const UNRANKED: u8 = MAX_NODES as u8;

/// A thread's `kind`: what it is doing as far as choosing is concerned.
/// Ready and Running are one kind, as in Linux: which of the two a thread
/// is depends on where it is (`rq`, the CPU's current thread), which the
/// CPU's lock covers - not on something a waker would have to change
/// under that lock.
const RUNNABLE: u8 = 0;
const BLOCKED: u8 = 1;
const SLEEPING: u8 = 2;
const EXITED: u8 = 3;

/// What only the thread itself, and whoever holds its settings lock,
/// changes.
struct Settings {
    /// What it runs at: `own`, or what is lent to it if that is more
    /// important.
    priority: Priority,
    /// What it was given (set_priority).
    own: Priority,
    /// Lent while it serves a message from a more important thread
    /// (K65, `lend`).
    lent: Option<Priority>,
    /// The CPUs it may run on.
    affinity: CpuSet,
    /// The CPU it last left to wait (K101): where its data may still be
    /// in the cache, and where it is put back when woken, if it may.
    last: usize,
    /// While Sleeping: until when, and the CPU whose set it is in.
    until: u64,
    asleep_on: usize,
}

/// The priority a thread runs at: its own, or a more important one lent
/// to it (K65). (Lower is more important.)
fn running(own: Priority, lent: Option<Priority>) -> Priority {
    lent.map_or(own, |lent| lent.min(own))
}

/// What the scheduler keeps for each thread.
struct Rec {
    id: ThreadId,
    /// An idle thread: never queued, on one CPU only, no settings.
    idle: bool,
    /// What the mechanism gave to find its own record of the thread
    /// without a look-up (threads.rs: the address of its `Thread`). Set
    /// before the thread is first queued, never changed.
    handle: usize,
    /// RUNNABLE, BLOCKED, SLEEPING or EXITED. Changed by the thread
    /// itself (to wait, or to take a wait back), and by a waker holding
    /// `settings` (back to RUNNABLE). The CPU it runs on reads it when
    /// choosing, under that CPU's lock only.
    kind: AtomicU8,
    /// The CPU whose lock covers where the thread is: the one it runs on
    /// or whose queue it waits in; NOWHERE if it is in neither. Changed
    /// only by someone holding that CPU's lock (and, when the thread
    /// moves, the other CPU's too): so a reader that locks the CPU it
    /// read here, and finds the same number again, has it fixed.
    rq: AtomicUsize,
    settings: SpinLock<Settings>,
    /// Its virtual run time (K99), in microseconds of a nice-0 thread's
    /// running: what orders the fair class. Grown only by the CPU
    /// running it (`account`), and set (`place`) only while it is on no
    /// CPU and in no queue, under its settings.
    vruntime: AtomicU64,
    /// What `account` could not yet add to `vruntime`: the part of a
    /// microsecond (scaled by the weight) its counts left over
    /// (churn-hang-1). Kept by the CPU running it, as `vruntime` is.
    /// Dropped, a thread that runs for less than a microsecond at a
    /// time - a switch under KVM takes 0.35 us - had its virtual time
    /// grow by none of it.
    vrest: AtomicU64,
    /// The group whose share it is part of (K100): its process's. None
    /// for the kernel's own threads, and in most host tests.
    group: Option<Arc<Group>>,
    /// SCHED_FIFO (K253, k45-k253-1): in the real-time class, it keeps
    /// its CPU at the end of a slice when only threads of its own
    /// priority wait (`bound`); a more important one still takes it at
    /// once, and a yield still puts it behind its equals. Without it a
    /// real-time thread is SCHED_RR: its equals take turns each slice.
    /// Nothing outside the real-time class. An atomic, not a setting:
    /// `bound` reads it under the CPU's lock, which comes after the
    /// settings' (see "Locks").
    fifo: AtomicBool,
    /// How it wakes (K257, the scheduler's own count beside power-2's
    /// per-process `wakeups`): the nanoseconds run since it was last
    /// woken (grown by `account`), the average of that per wake-up (an
    /// eighth of each new one mixed in), and how many wake-ups it has
    /// had (up to u32::MAX). A thread that wakes often for little work
    /// (`short_waker`) is packed onto a busy CPU under the saver.
    ran_ns: AtomicU64,
    burst_ns: AtomicU64,
    wakes: AtomicU32,
}

impl Rec {
    fn new(id: ThreadId, priority: Priority, affinity: CpuSet, last: usize, handle: usize, group: Option<Arc<Group>>) -> Arc<Rec> {
        let settings = Settings { priority, own: priority, lent: None, affinity, last, until: 0, asleep_on: 0 };
        if let Some(group) = &group {
            group.up(); // born runnable
        }
        Arc::new(Rec {
            id,
            idle: false,
            handle,
            kind: AtomicU8::new(RUNNABLE),
            rq: AtomicUsize::new(NOWHERE),
            settings: SpinLock::new(settings),
            vruntime: AtomicU64::new(0),
            vrest: AtomicU64::new(0),
            group,
            fifo: AtomicBool::new(false),
            ran_ns: AtomicU64::new(0),
            burst_ns: AtomicU64::new(0),
            wakes: AtomicU32::new(0),
        })
    }

    /// Changes `kind`, keeping its group's count of runnable threads.
    fn set_kind(&self, kind: u8) {
        let old = self.kind.swap(kind, SeqCst);
        if let Some(group) = &self.group {
            if old == RUNNABLE && kind != RUNNABLE {
                group.down();
            } else if old != RUNNABLE && kind == RUNNABLE {
                group.up();
            }
        }
    }

    /// A wake-up (K257): the run since the last one becomes part of the
    /// average run per wake-up - the first one whole, then an eighth.
    fn count_wake(&self) {
        let ran = self.ran_ns.swap(0, SeqCst);
        let wakes = self.wakes.load(SeqCst);
        let burst = if wakes == 0 { ran } else { (self.burst_ns.load(SeqCst).saturating_mul(7).saturating_add(ran)) / 8 };
        self.burst_ns.store(burst, SeqCst);
        self.wakes.store(wakes.saturating_add(1), SeqCst);
    }

    /// Whether it wakes often for little work (K257): at least
    /// PACK_WAKES wake-ups, running PACK_BURST_NS or less after each on
    /// average - the threads worth packing onto a busy CPU rather than
    /// waking a sleeping one (a timer's tick, an audio period, a poll).
    fn short_waker(&self) -> bool {
        self.wakes.load(SeqCst) >= PACK_WAKES && self.burst_ns.load(SeqCst) <= PACK_BURST_NS
    }

    fn idle(id: ThreadId, cpu: usize, handle: usize) -> Arc<Rec> {
        let settings =
            Settings { priority: IDLE_PRIORITY, own: IDLE_PRIORITY, lent: None, affinity: CpuSet::one(cpu), last: cpu, until: 0, asleep_on: 0 };
        Arc::new(Rec {
            id,
            idle: true,
            handle,
            kind: AtomicU8::new(RUNNABLE),
            rq: AtomicUsize::new(cpu),
            settings: SpinLock::new(settings),
            vruntime: AtomicU64::new(0),
            vrest: AtomicU64::new(0),
            group: None,
            fifo: AtomicBool::new(false),
            ran_ns: AtomicU64::new(0),
            burst_ns: AtomicU64::new(0),
            wakes: AtomicU32::new(0),
        })
    }
}

/// One queued thread: its record, the priority and affinity it was
/// queued with (so that choosing looks nothing up), and its place in
/// its level - when it joined, or for a fair thread its virtual
/// deadline (K99) - and its virtual run time then.
struct Entry {
    rec: Arc<Rec>,
    priority: Priority,
    affinity: CpuSet,
    joined: u64,
    vruntime: u64,
}

/// A key to compare queued threads by, the smaller first: the priority
/// level in the top byte, when it joined below. What a queue publishes.
fn key(level: usize, joined: u64) -> u64 {
    ((level as u64) << 56) | (joined & PLACE)
}

fn level_of_key(key: u64) -> usize {
    (key >> 56) as usize
}

/// The key of an empty queue: after every other.
const EMPTY: u64 = u64::MAX;
/// Never a key either (its level byte is past every level): in
/// `choose`, a queue not yet looked into.
/// What `choose` has found in other CPUs' queues, by CPU: nothing until
/// looked into. A bit per CPU says which were (32 bytes); the keys are
/// written only for those. It was a word per CPU, all set to "unseen"
/// at every choice: with MAX_CPUS at 256 (K74), 2 KiB written on every
/// switch, whatever the number of CPUs (K254).
struct Seen {
    looked: CpuSet,
    keys: [core::mem::MaybeUninit<u64>; MAX_CPUS],
}

impl Seen {
    fn new() -> Seen {
        Seen { looked: CpuSet::EMPTY, keys: [const { core::mem::MaybeUninit::uninit() }; MAX_CPUS] }
    }

    fn get(&self, cpu: usize) -> Option<u64> {
        // SAFETY: a key is read only once written (`set` marks it).
        self.looked.contains(cpu).then(|| unsafe { self.keys[cpu].assume_init() })
    }

    fn set(&mut self, cpu: usize, key: u64) {
        self.keys[cpu].write(key);
        self.looked.insert(cpu);
    }
}

/// One CPU's runnable threads that are on no CPU: a queue per level
/// (`LEVELS`), the most important first - a FIFO each, but the fair
/// one, which is sorted by virtual deadline.
pub struct Queue {
    levels: [VecDeque<Entry>; LEVELS],
    /// One bit per level that has anyone in it, so that finding the
    /// first is one instruction (trailing_zeros), not forty looks.
    occupied: u64,
    /// How many wait here, all levels together: what `home` compares.
    count: usize,
}

impl Queue {
    fn new() -> Queue {
        Queue { levels: core::array::from_fn(|_| VecDeque::new()), occupied: 0, count: 0 }
    }

    fn push(&mut self, entry: Entry) {
        let level = level(entry.priority);
        let queue = &mut self.levels[level];
        if level == FAIR {
            // After its equals: among the same deadline, the first come.
            let at = queue.partition_point(|e| e.joined <= entry.joined);
            queue.insert(at, entry);
        } else {
            queue.push_back(entry);
        }
        self.occupied |= 1 << level;
        self.count += 1;
    }

    /// The least virtual run time of the fair threads waiting here.
    fn fair_floor(&self) -> u64 {
        self.levels[FAIR].iter().map(|e| e.vruntime).min().unwrap_or(u64::MAX)
    }

    /// One fewer at `level`: clears its bit if it has emptied.
    fn update(&mut self, level: usize) {
        self.count -= 1;
        if self.levels[level].is_empty() {
            self.occupied &= !(1 << level);
        }
    }

    /// Takes `id` out, wherever it is.
    fn remove(&mut self, id: ThreadId) -> Option<Entry> {
        for level in 0..LEVELS {
            if let Some(at) = self.levels[level].iter().position(|entry| entry.rec.id == id) {
                let entry = self.levels[level].remove(at);
                self.update(level);
                return entry;
            }
        }
        None
    }

    /// Where the thread `cpu` would take next is: its level and its
    /// place there - the first allowed on `cpu` in the first level that
    /// has one, if its key is no later than `bound` (a key: the
    /// running thread's, which a waiting one must beat or equal).
    fn best_for(&self, cpu: usize, bound: u64) -> Option<(usize, usize)> {
        let max = level_of_key(bound);
        let mut left = self.occupied & (u64::MAX >> (63 - max));
        while left != 0 {
            let level = left.trailing_zeros() as usize;
            if let Some(at) = self.levels[level].iter().position(|entry| entry.affinity.contains(cpu)) {
                // Each level is in key order: a later one is no earlier.
                return (key(level, self.levels[level][at].joined) <= bound).then_some((level, at));
            }
            left &= left - 1;
        }
        None
    }

    fn key_at(&self, (level, at): (usize, usize)) -> u64 {
        key(level, self.levels[level][at].joined)
    }

    /// The key of the first thread, whoever may run it: what is published.
    fn head(&self) -> u64 {
        if self.occupied == 0 {
            return EMPTY;
        }
        let level = self.occupied.trailing_zeros() as usize;
        key(level, self.levels[level][0].joined)
    }

    /// The first thread's key and the CPUs it may run on, whoever may
    /// run it - what `pick_next_as` offers on when it leaves idle with
    /// threads still waiting here (K252).
    fn first(&self) -> Option<(u64, CpuSet)> {
        if self.occupied == 0 {
            return None;
        }
        let level = self.occupied.trailing_zeros() as usize;
        let entry = &self.levels[level][0];
        Some((key(level, entry.joined), entry.affinity))
    }

    /// Takes the first thread out, whoever may run it (K256: a CPU's
    /// queue emptied as it goes offline).
    fn take_any(&mut self) -> Option<Entry> {
        if self.occupied == 0 {
            return None;
        }
        let level = self.occupied.trailing_zeros() as usize;
        let entry = self.levels[level].pop_front();
        self.update(level);
        entry
    }

    /// Takes the thread at `place` out: it, and its priority.
    fn take(&mut self, (level, at): (usize, usize)) -> (Entry, Priority) {
        let entry = self.levels[level].remove(at).expect("best_for's place");
        self.update(level);
        let priority = entry.priority;
        (entry, priority)
    }

    /// In the order they would be taken: the most important first, and
    /// within a priority the longest waiting first.
    #[cfg(test)]
    fn ids(&self) -> impl Iterator<Item = ThreadId> + '_ {
        self.levels.iter().flatten().map(|entry| entry.rec.id)
    }
}

/// A priority's level (K99): its own for a real-time one, else FAIR or
/// BACKGROUND. (The idle thread's counts as BACKGROUND's: it is never
/// queued, and an idling CPU is offered work before anything else.)
fn level(priority: Priority) -> usize {
    match priority.clamp(HIGHEST, LOWEST) {
        p if p < 0 => (p - HIGHEST) as usize,
        LOWEST => BACKGROUND,
        _ => FAIR,
    }
}

/// A fair thread's slice in virtual time (K99): a nice-0 thread's is
/// SLICE_V; a heavier one's shorter, so that its deadline comes sooner
/// and it is chosen more often.
fn virtual_slice(priority: Priority) -> u64 {
    SLICE_V * u64::from(crate::policy::NICE_0) / u64::from(crate::policy::weight(priority))
}

/// One group of threads sharing a fair share (K100): a process's. How
/// many of them are runnable - each one's time counts that many times
/// over in virtual time (`account`), so the group as a whole moves as
/// one thread does.
///
/// A group may sit in another (`within`): a process's group in its
/// user's, say, or in a terminal's job. The outer one counts its inner
/// groups that have a thread runnable, and a thread's time is scaled
/// by every count on the way out: three busy processes in one group,
/// each of two busy threads, move as one thread does, beside a group
/// of one process of one thread.
///
/// Each group has a weight (K100, k100-weight-1; Linux's cgroup
/// `cpu.weight`): abi::sched::WEIGHT_DEFAULT (100) unless set, from
/// WEIGHT_MIN to WEIGHT_MAX. Groups in one parent share its share in
/// proportion to their weights; at the default the counts above are
/// all there is (`share`).
pub struct Group {
    /// Its runnable count and its weight, in one word: the count in the
    /// low 32 bits (read as signed - a moment's race takes it below
    /// zero, see `up`), the weight above, `weight << 32 + count` with
    /// wrapping arithmetic. One word so that a change of count and a
    /// change of weight are ordered: each carries out to the parent
    /// exactly the weight it changed there (`up`, `down`, `set_weight`),
    /// and since the parent only adds those up, its sum is exact
    /// whatever order they reach it in - as its count is.
    state: AtomicU64,
    /// For a group of groups: the sum of the weights of its members that
    /// have a runnable thread (wrapping, like the count: a moment's race
    /// can leave it off, `share` then weighs that level as 1). Unused in
    /// a process's own group, whose members are threads.
    weights: AtomicU64,
    /// The group this one is part of, if any: fixed when it is made, so
    /// that the chain is read with no lock.
    parent: Option<Arc<Group>>,
    /// Its word at its terminal (K45's SIGTTOU, k45-2), when it is a
    /// shell's job: kept here, not on each process, so that the shell's
    /// one SET covers every member - those started later, and those its
    /// programs start in groups inside it (`within`, `sibling`).
    pub terminal: crate::job::Terminal,
    /// A process group of its own (abi::job_terminal::APART,
    /// round2-fixes-1): a SIGNAL to a group around it does not reach in
    /// (`reached_by`). Set once by its maker, never cleared.
    apart: core::sync::atomic::AtomicBool,
    /// Sealed (abi::job_terminal::SEAL, login-screen-1): no process is
    /// started in it or in a group inside it from now on, and no group is
    /// made inside it. Set once by a holder with KILL, never cleared: a
    /// log-in ending a session seals the session's group, then kills
    /// every process in it, so a start racing the end either landed
    /// before the seal (and is killed with the rest) or is refused.
    sealed: core::sync::atomic::AtomicBool,
    /// Its number (K100, k100-proc-group-1): for showing which group a
    /// process is in (process_list's `group`, /proc/PID/status's
    /// `Group:`), never for reaching it - a group is reached only
    /// through a handle. Given once, from 1 up, never given again while
    /// the machine runs (a u64 does not wrap), so two processes showing
    /// the same number are in the same group.
    id: u64,
}

/// The next group's number (`Group::id`); 0 is never given: it means
/// "in no group" (`Group::outer_id`).
static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(1);

/// A group's weight, from its `state`: the bits above the count, the
/// count read as signed (so that a count a moment below zero, which
/// borrowed from them, gives the weight back unchanged).
fn weight_of(state: u64) -> u64 {
    state.wrapping_add(1 << 31) >> 32
}

/// A group's runnable count, from its `state`: the low 32 bits.
fn count_of(state: u64) -> u32 {
    state as u32
}

/// The fixed point `Group::share`'s weighing is in: 1.0.
pub const WEIGHING_ONE: u64 = 1 << 32;

impl Group {
    pub fn new() -> Arc<Group> {
        Group::made(None)
    }

    /// A group inside `parent`. Made with nothing runnable: the parent
    /// counts it from its first runnable thread on.
    pub fn within(parent: &Arc<Group>) -> Arc<Group> {
        Group::made(Some(parent.clone()))
    }

    fn made(parent: Option<Arc<Group>>) -> Arc<Group> {
        let state = AtomicU64::new(abi::sched::WEIGHT_DEFAULT << 32);
        Arc::new(Group {
            state,
            weights: AtomicU64::new(0),
            parent,
            terminal: Default::default(),
            apart: core::sync::atomic::AtomicBool::new(false),
            sealed: core::sync::atomic::AtomicBool::new(false),
            id: NEXT_GROUP_ID.fetch_add(1, SeqCst),
        })
    }

    /// Its number: unique among the groups made since the machine
    /// started, never 0.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The number of the group this one is in - 0 for none (at the
    /// top, among the sessions). What a process's group is shown as: a
    /// process's own group is its alone (made for it at its start), so
    /// "which group is it in" is the one around that - the job, or the
    /// group libc's posix_spawn made for it - which its fellows share.
    pub fn outer_id(&self) -> u64 {
        self.parent.as_ref().map_or(0, |parent| parent.id)
    }

    /// A new group beside this one: in the same parent, or at the top
    /// if it has none (sched-18). Where a process's child goes when it
    /// is handed no group of its own, and where an exec's new record
    /// goes: so that no program leaves its group by starting another.
    pub fn sibling(&self) -> Arc<Group> {
        match &self.parent {
            Some(parent) => Group::within(parent),
            None => Group::new(),
        }
    }

    /// The group this one is part of, if any.
    pub fn parent(&self) -> Option<&Arc<Group>> {
        self.parent.as_ref()
    }

    /// Whether `group` is this one, or one it is inside (k45-2: a job's
    /// members are the processes whose group is inside the job's).
    pub fn is_in(&self, group: &Group) -> bool {
        let mut at = Some(self);
        while let Some(g) = at {
            if core::ptr::eq(g, group) {
                return true;
            }
            at = g.parent.as_deref();
        }
        false
    }

    /// Makes it a process group of its own (abi::job_terminal::APART).
    pub fn set_apart(&self) {
        self.apart.store(true, SeqCst);
    }

    /// Seals it (abi::job_terminal::SEAL): for good. The caller then
    /// kills its processes; the store is SeqCst and followed by a
    /// SeqCst fence, so that a start that set a process's group before
    /// it is seen by that kill, and one after sees the seal
    /// (`sealed_around`, read after its own fence).
    pub fn seal(&self) {
        self.sealed.store(true, SeqCst);
        core::sync::atomic::fence(SeqCst);
    }

    /// Whether this group, or any group it is inside, is sealed: nothing
    /// may join it.
    pub fn sealed_around(&self) -> bool {
        let mut at = Some(self);
        while let Some(g) = at {
            if g.sealed.load(SeqCst) {
                return true;
            }
            at = g.parent.as_deref();
        }
        false
    }

    /// Whether a job's SIGNAL of `signal` reaches the groups made apart
    /// inside it too (round2-fixes-1's review): SIGCONT and SIGKILL. The
    /// kernel stops the whole job, apart groups included, with SIGTTOU
    /// (no program escapes its job's terminal word), so what it stopped
    /// there must be continued by the shell's `fg`/`bg` and ended by its
    /// `kill` - shell.rs's kill_job sends SIGKILL to the job's group for
    /// exactly that stop; else a debuggee started by `debug prog &`
    /// stays stopped for ever. Every other signal, and signal 0's count,
    /// stops at an apart group, as POSIX's killpg at another process
    /// group.
    pub fn job_signal_reaches_apart(signal: u64) -> bool {
        signal == abi::signal::SIGCONT || signal == abi::signal::SIGKILL
    }

    /// Whether a SIGNAL to `group` reaches a process whose group is this
    /// one (abi::job_terminal::SIGNAL, APART): this is `group` or inside
    /// it, and no group on the way out to it - this one included,
    /// `group` itself not - is apart. `apart_too`: every group inside
    /// `group`, apart or not (SIGCONT's reach, as `is_in`).
    pub fn reached_by(&self, group: &Group, apart_too: bool) -> bool {
        let mut at = Some(self);
        while let Some(g) = at {
            if core::ptr::eq(g, group) {
                return true;
            }
            if !apart_too && g.apart.load(SeqCst) {
                return false;
            }
            at = g.parent.as_deref();
        }
        false
    }

    /// The words at its terminal of this group and those around it that
    /// have one, innermost first (k45-2): what `job::terminal_check`
    /// decides by. With the index of each's group in the chain, for
    /// `nth_out`.
    pub fn terminal_levels(&self) -> alloc::vec::Vec<(usize, crate::job::Level)> {
        let mut levels = alloc::vec::Vec::new();
        let mut at = Some(self);
        let mut n = 0;
        while let Some(g) = at {
            if let Some(level) = g.terminal.level() {
                levels.push((n, level));
            }
            at = g.parent.as_deref();
            n += 1;
        }
        levels
    }

    /// The group `n` steps out from this one (0: itself).
    pub fn nth_out(self: &Arc<Group>, n: usize) -> Option<Arc<Group>> {
        let mut at = self.clone();
        for _ in 0..n {
            at = at.parent.clone()?;
        }
        Some(at)
    }

    /// How many of its threads are runnable - or, for a group of
    /// groups, how many of its groups have one.
    pub fn runnable(&self) -> usize {
        count_of(self.state.load(SeqCst)) as usize
    }

    /// Its weight (k100-weight-1): abi::sched::WEIGHT_DEFAULT unless
    /// set.
    pub fn weight(&self) -> u64 {
        weight_of(self.state.load(SeqCst))
    }

    /// Gives it the weight `weight`, abi::sched::WEIGHT_MIN to
    /// WEIGHT_MAX (the caller checks: call::SCHED_GROUP_WEIGHT), and
    /// returns the one it had. Counted in its parent now, the parent's
    /// sum changes by the difference - decided from the same word as
    /// the count, so a thread going runnable or not at the same moment
    /// carries the old weight or the new one, never a mix (`state`).
    pub fn set_weight(&self, weight: u64) -> u64 {
        let mut old = self.state.load(SeqCst);
        loop {
            let difference = weight.wrapping_sub(weight_of(old));
            let new = old.wrapping_add(difference << 32);
            match self.state.compare_exchange(old, new, SeqCst, SeqCst) {
                Ok(_) => {
                    if (count_of(old) as i32) > 0 {
                        if let Some(parent) = &self.parent {
                            parent.weights.fetch_add(difference, SeqCst);
                        }
                    }
                    return weight_of(old);
                }
                Err(now) => old = now,
            }
        }
    }

    /// One more runnable: from none to one, it takes part in its
    /// parent's share, and its parent counts it - and adds its weight to
    /// the members' sum. Each step out is taken only on that change, so
    /// a parent's count is exactly its members with a count above
    /// zero, once the changes racing with it are done. Between, a parent can
    /// be a moment behind, or even below zero (a member's 1 to 0 carried
    /// out before the 0 to 1 that came first): the count wraps and comes
    /// back, and `scale` takes the wrapped value as MOST_IN_GROUP - one
    /// tick's time scaled wrongly, no more. The wrapped value never goes
    /// further out: only a change from exactly 0 or 1 does. The weights'
    /// sum is carried the same way, the weight read from the same word
    /// the count changed in.
    fn up(&self) {
        let mut group = self;
        loop {
            let old = group.state.fetch_add(1, SeqCst);
            if count_of(old) != 0 {
                break;
            }
            match &group.parent {
                Some(parent) => {
                    parent.weights.fetch_add(weight_of(old), SeqCst);
                    group = parent;
                }
                None => break,
            }
        }
    }

    /// One fewer runnable: down to none, its parent counts it no more,
    /// nor its weight.
    fn down(&self) {
        let mut group = self;
        loop {
            let old = group.state.fetch_sub(1, SeqCst);
            if count_of(old) != 1 {
                break;
            }
            match &group.parent {
                Some(parent) => {
                    parent.weights.fetch_sub(weight_of(old), SeqCst);
                    group = parent;
                }
                None => break,
            }
        }
    }

    /// How many times over a thread of this group has its time counted:
    /// the product of the counts out to the outermost group, each taken
    /// as at least 1 and at most MOST_IN_GROUP, and the product too.
    #[cfg(test)]
    fn scale(&self) -> u64 {
        self.share().0
    }

    /// What `account` scales a thread of this group's time by: the
    /// count's product (`scale`) and the weighing (k100-weight-1), a
    /// fixed-point number (WEIGHING_ONE is 1).
    ///
    /// The weighing is, at each level out, the mean weight of the
    /// parent's runnable members over this group's own: the parent's
    /// share goes to its members in proportion to their weights, and the
    /// parent as a whole still moves as one thread does (the members'
    /// rates, `count × mean / weight` each, add up to the count's). At
    /// the default weights the mean is the default and every factor
    /// exactly 1: nothing changes. A level whose parent's sum is out of
    /// its possible range (a moment's race, `up`) is weighed as 1. A
    /// group at the top is not weighed: no parent shares among it.
    /// Kept within 1/WEIGHING_RANGE to WEIGHING_RANGE.
    fn share(&self) -> (u64, u64) {
        let mut many = 1u64;
        let mut weighing = WEIGHING_ONE;
        let mut group = Some(self);
        while let Some(g) = group {
            let state = g.state.load(SeqCst);
            many = many.saturating_mul((count_of(state) as usize).clamp(1, MOST_IN_GROUP) as u64);
            if let Some(parent) = &g.parent {
                let own = weight_of(state).clamp(abi::sched::WEIGHT_MIN, abi::sched::WEIGHT_MAX);
                let members = u64::from(count_of(parent.state.load(SeqCst)));
                let sum = parent.weights.load(SeqCst);
                let possible = members >= 1 && members <= u64::from(u32::MAX >> 1) && sum >= members * abi::sched::WEIGHT_MIN && sum <= members * abi::sched::WEIGHT_MAX;
                // Skipped when exactly 1 (every default level): the
                // weighing then stays exactly WEIGHING_ONE.
                if possible && sum != members * own {
                    let weighed = u128::from(weighing) * u128::from(sum) / (u128::from(members) * u128::from(own));
                    weighing = (weighed.min(u128::from(u64::MAX)) as u64).clamp(WEIGHING_ONE / WEIGHING_RANGE, WEIGHING_ONE * WEIGHING_RANGE);
                }
            }
            group = g.parent.as_deref();
        }
        (many.min(MOST_IN_GROUP as u64), weighing)
    }
}

/// The most a group's count scales a thread's virtual time by: past it,
/// a process of very many threads gets a little more than one share.
const MOST_IN_GROUP: usize = 64;

/// The most the weighing (`Group::share`) scales a thread's virtual time
/// by, either way: a group's share is in proportion to its weight while
/// the ratios out to the top stay within it. WEIGHT_MAX over WEIGHT_MIN
/// is 10000, so one level of the widest weights fits.
const WEIGHING_RANGE: u64 = 1 << 14;


/// What one CPU's lock covers.
struct Local {
    queue: Queue,
    /// The thread on this CPU now - until the next `pick_next`, even if
    /// it has already said it will sleep, block or exit.
    current: Arc<Rec>,
    idle: Arc<Rec>,
    slice_left: u64,
    /// The current thread's priority (IDLE_PRIORITY for the idle
    /// thread) and affinity, kept here so that a switch looks nothing up.
    priority: Priority,
    affinity: CpuSet,
}

/// What the scheduler keeps for each CPU: what its lock covers, and what
/// it publishes for the other CPUs to read without it.
struct Cpu {
    local: SpinLock<Option<Local>>,
    /// The sleepers that went to sleep on this CPU, sorted by when they
    /// wake (then by number): a tick looks at the first, not at every
    /// thread (K96, journal entry 128), and each CPU can set its timer
    /// for its own first sleeper, so that a sleep costs one interrupt,
    /// not one on every CPU (K24).
    /// Each with its record, so that waking it needs no look-up in the
    /// directory (K194).
    sleepers: SpinLock<BTreeMap<(u64, ThreadId), Arc<Rec>>>,
    /// Published under `local`'s lock, after every change: its queue's
    /// first key (EMPTY if none), and how many wait there.
    head: AtomicU64,
    waiting: AtomicUsize,
    /// Published under the lock at every switch: the thread on it, its
    /// priority, and whether it idles.
    current: AtomicU64,
    priority: AtomicI8,
    idling: AtomicBool,
    /// While it sleeps in an idle state (K157, idle-depth-1): that
    /// state's exit latency in microseconds, as the firmware's table
    /// says; 0 awake, or in a halt with no table. Set by the idle loop
    /// around the sleep (`set_idle_exit`); read when a woken thread is
    /// offered to an idle CPU, the shallowest woken first.
    idle_exit_us: AtomicU32,
    /// Sleeping in MWAIT with `reschedule`'s line watched (K157,
    /// mwait-poll-1): a request written there wakes it with no
    /// interrupt, so the CPU asking it need send none. Set by the idle
    /// loop just before it sleeps, after its last look; cleared when it
    /// wakes. See `needing_interrupt`.
    polling: AtomicBool,
    /// Its idle thread's number (fixed once the CPU is added).
    idle: AtomicU64,
    /// Set when this CPU should choose again as soon as possible - a
    /// wakeup while it idles, or the end of a slice. On an idling CPU
    /// it is also a promise: a queued thread has been offered to this
    /// CPU, so the next one is offered to somebody else. Anyone may set
    /// it; only the CPU clears it.
    ///
    /// On a cache line of its own (idle-loop-1): an idle CPU in `mwait`
    /// watches this line (`IdleCpu::arm`), and wakes when it is written.
    /// The fields beside it change at every offer, from every CPU - on
    /// the same line, each would wake it for nothing.
    reschedule: OwnLine<AtomicBool>,
    /// The thread a sync wake-up put in this CPU's queue (K192), until
    /// its waker has either waited - this CPU then runs it - or left
    /// its system call still running: it is then offered to the other
    /// CPUs as any wake-up's thread is (`sync_release`).
    sync_woken: SpinLock<Option<Arc<Rec>>>,
    /// Published with `head` and `current` (K99): the least virtual run
    /// time of the fair threads in its queue, and of its running thread
    /// if that is fair (u64::MAX for none) - what `reference` reads.
    floor_queued: AtomicU64,
    floor_running: AtomicU64,
    /// Published at every switch: the running thread's key - its level,
    /// and for a fair thread its deadline (K99). A thread made ready
    /// with an earlier key may take the CPU (`offer_from`).
    running_key: AtomicU64,
    /// The core it is a hardware thread of (K256): CPUs with the same
    /// number share one core's execution units (hyper-threads). Until
    /// `set_core` says otherwise, each CPU is a core of its own.
    core: AtomicUsize,
    /// Its NUMA node (K256): where the memory nearest it is. 0 until
    /// `set_node`, as on a machine with one.
    node: AtomicUsize,
    /// Its tier on a CPU with cores of more than one speed (K255,
    /// `topology::Tier` as a number): an efficiency core of a hybrid CPU
    /// (CPUID 0x1A's "Atom") or a little core is Little, a mid core of
    /// a three-tier chip Mid; Prime (0) everywhere else. Set by
    /// `set_tier` (`set_efficiency`).
    tier: AtomicU8,
    /// Taken offline (K256, `offline`): offered nothing, queued nothing,
    /// running only its idle thread, until `online`. Read under `local`'s
    /// lock wherever a thread is put in its queue, and set under it, so
    /// that nothing is queued here once it is set.
    offline: AtomicBool,
    /// Asked at a slice's end to let its thread go to a whole idle core
    /// (K256, smt-spread-1): read and cleared by `pick_next_as`, which
    /// looks again under this CPU's lock before moving anything.
    spread: AtomicBool,
    /// Its core's lowest-numbered CPU (smt-spread-2), `usize::MAX` for
    /// itself: a small number standing for the core, so that a set of
    /// CPUs can stand for a set of cores (`spread_wanted`). Kept by
    /// `set_core`.
    leader: AtomicUsize,
    /// How many counts of its threads' running were over a slice and
    /// charged a slice (`MOST_COUNTED`, churn-hang-1): host stops, or
    /// interrupts kept off over 20 ms, or ticks lost.
    capped: AtomicU64,
}

impl Cpu {
    fn new() -> Cpu {
        Cpu {
            local: SpinLock::new(None),
            sleepers: SpinLock::new(BTreeMap::new()),
            head: AtomicU64::new(EMPTY),
            waiting: AtomicUsize::new(0),
            current: AtomicU64::new(u64::MAX),
            priority: AtomicI8::new(IDLE_PRIORITY),
            idling: AtomicBool::new(false),
            idle_exit_us: AtomicU32::new(0),
            polling: AtomicBool::new(false),
            idle: AtomicU64::new(u64::MAX),
            reschedule: OwnLine(AtomicBool::new(false)),
            sync_woken: SpinLock::new(None),
            floor_queued: AtomicU64::new(u64::MAX),
            floor_running: AtomicU64::new(u64::MAX),
            running_key: AtomicU64::new(ANYONE),
            core: AtomicUsize::new(usize::MAX),
            node: AtomicUsize::new(0),
            tier: AtomicU8::new(Tier::Prime as u8),
            offline: AtomicBool::new(false),
            spread: AtomicBool::new(false),
            leader: AtomicUsize::new(usize::MAX),
            capped: AtomicU64::new(0),
        }
    }
}

type Guard<'a> = SpinLockGuard<'a, Option<Local>>;

fn local<'a>(guard: &'a mut Guard<'_>) -> &'a mut Local {
    guard.as_mut().expect("a CPU that was never added")
}

/// Nothing in the kernel. In the host tests, where two CPUs race -
/// between looking and saying so - a moment's pause, so that the
/// CPUs-at-once tests meet the bad order often rather than once in
/// millions; or, if a test has set one for this `site`, what another CPU
/// does at exactly that moment (`at_race`), once.
#[inline(always)]
fn race_window(site: &'static str) {
    #[cfg(test)]
    {
        let hook = RACE.with(|race| {
            let mut race = race.borrow_mut();
            if race.as_ref().is_some_and(|(at, _)| *at == site) { race.take() } else { None }
        });
        match hook {
            Some((_, act)) => act(),
            None => std::thread::yield_now(),
        }
    }
    #[cfg(not(test))]
    let _ = site;
}

#[cfg(test)]
std::thread_local! {
    static RACE: core::cell::RefCell<Option<(&'static str, Box<dyn FnOnce()>)>> = const { core::cell::RefCell::new(None) };
}

/// For the host tests: `act` is done the next time this host thread
/// reaches `race_window(site)`.
#[cfg(test)]
fn at_race(site: &'static str, act: impl FnOnce() + 'static) {
    RACE.with(|race| *race.borrow_mut() = Some((site, Box::new(act))));
}

/// How often a busy lower-numbered CPU's lock is tried before it is
/// passed over (see "Locks" above).
const TRIES: usize = 64;

/// What `Scheduler::idle_round` does on the CPU it runs on: the
/// mechanism's half of the idle loop. The host tests stand in for it.
pub trait IdleCpu {
    /// Writes some of the debug log's queue; false once it is empty.
    fn write_queued(&mut self) -> bool;
    /// One small step of work done ahead while the CPU has nothing to
    /// run - a frame zeroed for the next page fault (spawn-6); false
    /// when there is none left. Called with interrupts on, as
    /// `write_queued`: an interrupt between steps is taken, and a thread
    /// it wakes runs at once. Nothing, by default.
    fn work_ahead(&mut self) -> bool {
        false
    }
    fn disable_interrupts(&mut self);
    /// Lets interrupts in: one pending is taken at once.
    fn enable_interrupts(&mut self);
    /// Stops this CPU's ticks while it idles (K72). Interrupts masked.
    fn stop_ticks(&mut self);
    /// Arms what will wake this CPU when `watch` (its `reschedule`) is
    /// written, if its halt can be woken by that (x86's `monitor`, for
    /// `mwait`; idle-loop-1, K157). Called with interrupts masked, before
    /// the last look: a write after the look and before the arming would
    /// otherwise not end the sleep. Nothing, by default.
    fn arm(&mut self, _watch: &AtomicBool) {}
    /// Sleeps until an interrupt is pending, interrupts masked - they
    /// may be let in as it ends (x86's `sti; hlt`), or stay masked until
    /// `enable_interrupts` (AArch64's `wfi`). Never sleeps with one
    /// already pending.
    fn halt(&mut self);
    /// Chooses again if asked (`threads::preempt_if_needed`).
    fn preempt(&mut self);
    /// A point at which an interrupt is taken, if they are let in. Nothing
    /// on a CPU, where that may be anywhere; the host tests interrupt here.
    fn between(&mut self) {}
    /// How long to poll before halting, in ns (K252, k252-wake-1): 0 for
    /// no poll - the default, and always where a halt is cheap to wake
    /// (a real PC, AArch64). The mechanism keeps the window, grows and
    /// shrinks it (`kernel64::idle::next_poll_limit`), and notes when
    /// this idle began, for that.
    fn poll_window_ns(&mut self) -> u64 {
        0
    }
    /// Spins, interrupts on, until `done` says so or `window_ns` have
    /// passed (`pause` between looks). Called only with a window from
    /// `poll_window_ns`.
    fn spin(&mut self, _window_ns: u64, _done: &dyn Fn() -> bool) {}
}

/// A value on a cache line of its own (64 bytes, both CPUs' line size):
/// nothing else is written beside it.
#[repr(align(64))]
struct OwnLine<T>(T);

impl<T> core::ops::Deref for OwnLine<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Why `offline` refused (K256).
#[derive(Debug, PartialEq, Eq)]
pub enum Offline {
    /// CPU 0 keeps the time for everyone.
    KeepsTime,
    NoSuchCpu,
    Already,
    /// This thread may run on no other CPU online.
    Pinned(ThreadId),
    /// Another taking offline or bringing back of this CPU is under
    /// way (the mechanism's, `hotplug`).
    Busy,
}

pub struct Scheduler {
    /// MAX_CPUS of them from the start, so that adding a CPU moves
    /// nothing another CPU may be reading; `count` of them in use.
    cpus: Box<[Cpu]>,
    count: AtomicUsize,
    /// Every thread's record, by number.
    threads: SpinLock<BTreeMap<ThreadId, Arc<Rec>>>,
    /// Counts every thread that joins a queue: among equally important
    /// threads, the one that joined first is taken first, whichever
    /// CPU's queue it waits in.
    ///
    /// This and the three below are written by every CPU - at wake-ups,
    /// offers and switches - so each is on a line of its own (K252,
    /// k252-wake-2). Beside `cpus` and `count`, which every look at the
    /// policy reads, each such write made every other CPU's next look
    /// miss in its cache: false sharing on the whole way of a wake-up.
    joined: OwnLine<AtomicU64>,
    /// The last `reference` found (K99): what a thread that becomes
    /// runnable is placed by when no fair thread is runnable anywhere.
    reference: OwnLine<AtomicU64>,
    /// The CPUs that must be interrupted, one bit each: idling CPUs
    /// that were offered a thread by another CPU and cannot know it.
    /// The policy cannot interrupt anyone; the caller collects this
    /// with `take_pokes` and does.
    pokes: OwnLine<AtomicCpuSet>,
    /// The CPUs whose queue has a thread waiting: `head` not EMPTY (K258,
    /// scale-2). Kept by `publish`, under the queue's lock, so it follows
    /// `head`. A CPU choosing looks into the queues named here, not into
    /// every CPU's `head`: one cache line of four words for 256 CPUs,
    /// where the scan read a line of every CPU's at every switch (scale-1:
    /// a yield 1.2 ns slower for each CPU there is). Written only when a
    /// queue goes empty or stops being empty - not at every publish.
    queued: OwnLine<AtomicCpuSet>,
    /// Whether any two CPUs share a core (K256): only then does placing
    /// a thread look at a CPU's siblings.
    smt: AtomicBool,
    /// Whether the CPUs are on more than one NUMA node: only then does
    /// a wake-up look for a CPU near the memory its thread used.
    numa: AtomicBool,
    /// For each NUMA node below `MAX_NODES`, the other nodes nearest
    /// first, from ACPI's SLIT (slit-1), `NO_NODE` after the last: where
    /// a woken thread looks when no CPU of its own node idles, before
    /// the rest. Read on the wake path with atomic loads - no lock -
    /// and written once per node at boot (`set_nearer`), rank by rank
    /// over a row that is all `NO_NODE`: a wake-up meanwhile sees a
    /// shorter list, never a wrong one.
    nearer: [[AtomicU8; MAX_NODES]; MAX_NODES],
    /// The same lists the other way round (slit-balance-2): `ranks[from]
    /// [node]` is 1 + `node`'s place in `from`'s `nearer` list (1 the
    /// nearest), `UNRANKED` (= MAX_NODES) for a node not in it - what
    /// `closer` ranks it, one load where a scan of the list cost up to
    /// MAX_NODES. Written with the list, in its order, at boot
    /// (`set_nearer`): a steal meanwhile sees the ranks of a prefix of
    /// the list and the rest unranked, as the scan of a shorter list
    /// gave.
    ranks: [[AtomicU8; MAX_NODES]; MAX_NODES],
    /// Whether any node has a `nearer` list: only then does a wake-up
    /// read one, so that without a SLIT, or with two nodes (where the
    /// only other node is "the rest" anyway), the search is as before.
    ladders: AtomicBool,
    /// Whether the CPUs are of more than one tier, performance and
    /// efficiency (K255) or prime, mid and little: only then does
    /// placing a thread look at a CPU's tier.
    hybrid: AtomicBool,
    /// The tiers among the CPUs, a bit for each (`1 << Tier as u8`):
    /// a pass for a tier no CPU has is skipped.
    tiers: AtomicU8,
    /// Energy-aware placement (K257): with hyper-threads, a woken thread
    /// takes an idle sibling of a busy CPU first, so that whole idle
    /// cores stay asleep. Off: whole idle cores first, for speed.
    saving: AtomicBool,
    /// Wake-ups packed onto a busy CPU (K257, `pack_onto`).
    packed: AtomicU64,
    /// Whether any CPU has said it sleeps in a state with an exit
    /// latency (`set_idle_exit` above 0: an MWAIT table, K157). Until
    /// then every CPU's is 0 and `offer`'s scan of the idle CPUs for the
    /// shallowest would find them all alike: it is skipped (K258, at 128
    /// CPUs a load of every CPU's state at every wake-up).
    depths: AtomicBool,
}

/// A thread, as a wait queue keeps it to wake it later: its record,
/// so that the wake-up needs no look-up in the directory (K194).
/// Cloning it is one atomic add.
#[derive(Clone)]
pub struct Waker(Arc<Rec>);

impl Waker {
    pub fn id(&self) -> ThreadId {
        self.0.id
    }
}

// For the host tests: how many wake-ups this host thread made by a
// record, and how many look-ups in the directory.
#[cfg(test)]
std::thread_local! {
    static WAKES_BY_RECORD: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static LOOKUPS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// A switch the caller must carry out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    pub from: ThreadId,
    pub to: ThreadId,
}

/// What `hold_by` did with a waiter (K251, the direct switch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// It was not waiting: nothing done (`wake_by`'s false).
    NotWaiting,
    /// Woken as `wake_by_sync` wakes: it could not be held.
    Woken,
    /// Runnable, in no queue and on no CPU: the waker's, to switch to
    /// (`hand_over`) or to queue (`release_held`).
    Held,
}

impl Scheduler {
    /// A scheduler for one CPU whose only thread is `idle`, already
    /// running.
    pub fn new(idle: ThreadId) -> Scheduler {
        Scheduler::with_running(idle, idle)
    }

    /// A scheduler for one CPU with `running` on it now (the boot
    /// thread) and `idle` waiting in the wings for when nothing else
    /// can run.
    pub fn with_running(idle: ThreadId, running: ThreadId) -> Scheduler {
        Scheduler::with_running_handles(idle, 0, running, 0)
    }

    /// `with_running`, with the mechanism's handles of the two threads.
    pub fn with_running_handles(idle: ThreadId, idle_handle: usize, running: ThreadId, running_handle: usize) -> Scheduler {
        let s = Scheduler {
            cpus: (0..MAX_CPUS).map(|_| Cpu::new()).collect(),
            count: AtomicUsize::new(0),
            threads: SpinLock::new(BTreeMap::new()),
            joined: OwnLine(AtomicU64::new(0)),
            reference: OwnLine(AtomicU64::new(0)),
            pokes: OwnLine(AtomicCpuSet::new()),
            queued: OwnLine(AtomicCpuSet::new()),
            smt: AtomicBool::new(false),
            numa: AtomicBool::new(false),
            nearer: [const { [const { AtomicU8::new(NO_NODE) }; MAX_NODES] }; MAX_NODES],
            ranks: [const { [const { AtomicU8::new(UNRANKED) }; MAX_NODES] }; MAX_NODES],
            ladders: AtomicBool::new(false),
            hybrid: AtomicBool::new(false),
            tiers: AtomicU8::new(1 << Tier::Prime as u8),
            saving: AtomicBool::new(false),
            packed: AtomicU64::new(0),
            depths: AtomicBool::new(false),
        };
        let idle_rec = Rec::idle(idle, 0, idle_handle);
        s.threads.lock().insert(idle, idle_rec.clone());
        let (current, priority) = if running == idle {
            (idle_rec.clone(), IDLE_PRIORITY)
        } else {
            let rec = Rec::new(running, DEFAULT, ANY, 0, running_handle, None);
            rec.rq.store(0, SeqCst);
            s.threads.lock().insert(running, rec.clone());
            (rec, DEFAULT)
        };
        let l = Local { queue: Queue::new(), current, idle: idle_rec, slice_left: SLICE, priority, affinity: ANY };
        s.cpus[0].idle.store(idle, SeqCst);
        s.publish_current(0, &l);
        *s.cpus[0].local.lock() = Some(l);
        s.count.store(1, SeqCst);
        s
    }

    /// One more CPU, running its idle thread `idle`. Returns its number:
    /// CPUs are numbered in the order they are added, the first being 0.
    /// Called before the new CPU runs anything; others may be running.
    pub fn add_cpu(&self, idle: ThreadId) -> usize {
        self.add_cpu_handle(idle, 0)
    }

    /// `add_cpu`, with the mechanism's handle of its idle thread.
    pub fn add_cpu_handle(&self, idle: ThreadId, handle: usize) -> usize {
        let cpu = self.count.load(SeqCst);
        assert!(cpu < MAX_CPUS, "more than {MAX_CPUS} CPUs");
        let rec = Rec::idle(idle, cpu, handle);
        assert!(self.threads.lock().insert(idle, rec.clone()).is_none(), "thread {idle} added twice");
        let l = Local { queue: Queue::new(), current: rec.clone(), idle: rec, slice_left: SLICE, priority: IDLE_PRIORITY, affinity: ANY };
        let this = &self.cpus[cpu];
        this.idle.store(idle, SeqCst);
        self.publish_current(cpu, &l);
        *this.local.lock() = Some(l);
        // A CPU that arrives when there is already work takes some at
        // its first chance.
        let work = (0..cpu).any(|c| self.cpus[c].head.load(SeqCst) != EMPTY);
        this.reschedule.store(work, SeqCst);
        self.count.store(cpu + 1, SeqCst);
        cpu
    }

    /// Says CPU `cpu` is a hardware thread of core `core` (K256: read
    /// from the CPU's topology - CPUID leaf 0xB on x86). CPUs given the
    /// same core are siblings: a thread made ready goes to an idle CPU
    /// whose siblings idle too before one whose sibling is busy, as a
    /// whole core runs one thread faster than half of a busy one.
    pub fn set_core(&self, cpu: usize, core: usize) {
        let old = self.core_of(cpu);
        self.cpus[cpu].core.store(core, SeqCst);
        // Both cores' leaders again (smt-spread-2): the one it left and
        // the one it joined. Over every CPU there may be, not only those
        // added: a CPU may be told its core before it is added, and a
        // CPU never told one shares its core with nobody, so it is never
        // counted in another's.
        self.lead(old);
        self.lead(core);
        let count = self.cpu_count();
        if (0..count).any(|other| other != cpu && self.core_of(other) == core) {
            self.smt.store(true, SeqCst);
        }
    }

    /// The placement policy's hook for power (K257): on, a woken thread
    /// is packed onto cores already awake (an idle hyper-thread beside
    /// a busy one) before a whole idle core is woken; off (the
    /// default), spread onto idle cores. On only where CPUs share
    /// cores: elsewhere there is nothing to pack onto. Set from the
    /// power profile in force (energies.rs: on under the saver).
    pub fn set_energy_saving(&self, on: bool) {
        self.saving.store(on, SeqCst);
    }

    /// Whether two CPUs share a core (hyper-threads, K256): where
    /// `set_energy_saving` has something to pack onto.
    pub fn cores_shared(&self) -> bool {
        self.smt.load(SeqCst)
    }

    /// Tells the scheduler CPU `cpu`'s kind on a hybrid CPU (K255: CPUID
    /// 0x1A on x86): an efficiency core, or not. Once both kinds are
    /// among the CPUs, a thread made ready is offered to an idle CPU of
    /// its kind first (`offer_from`): a background one (priority 19) to
    /// an efficiency core, any other to a performance one.
    pub fn set_efficiency(&self, cpu: usize, efficient: bool) {
        self.set_tier(cpu, if efficient { Tier::Little } else { Tier::Prime });
    }

    /// Tells the scheduler CPU `cpu`'s tier (K255): two tiers as
    /// `set_efficiency` says them, or three - prime, mid and little, as
    /// on many phone chips (the device tree's capacities, or ACPI's
    /// GICC efficiency classes). Once more than one tier is among the
    /// CPUs, a thread made ready is offered to an idle CPU of the tier
    /// it wants first: a background thread to a little core, then a mid
    /// one; any other to a prime core, then a mid one; then any.
    pub fn set_tier(&self, cpu: usize, tier: Tier) {
        if cpu >= MAX_CPUS {
            return;
        }
        self.cpus[cpu].tier.store(tier as u8, SeqCst);
        let count = self.cpu_count().max(cpu + 1).min(MAX_CPUS);
        let present = (0..count).fold(0u8, |bits, c| bits | 1 << self.cpus[c].tier.load(SeqCst));
        self.tiers.store(present, SeqCst);
        self.hybrid.store(present.count_ones() > 1, SeqCst);
    }

    /// CPU `cpu`'s tier (K255), Prime unless `set_tier` said otherwise.
    pub fn tier_of(&self, cpu: usize) -> Tier {
        Tier::from_u8(self.cpus[cpu.min(MAX_CPUS - 1)].tier.load(SeqCst))
    }

    /// Tells the scheduler CPU `cpu`'s NUMA node (from ACPI's SRAT).
    pub fn set_node(&self, cpu: usize, node: usize) {
        self.cpus[cpu].node.store(node, SeqCst);
        let count = self.cpu_count();
        if (0..count).any(|other| self.cpus[other].node.load(SeqCst) != node) {
            self.numa.store(true, SeqCst);
        }
    }

    /// Tells the scheduler which nodes are nearest `node`, nearest first
    /// (from ACPI's SLIT, slit-1; `node` itself not among them). Kept
    /// only with two or more of them: with one, the next node is the
    /// only other, which "the rest" already reaches in the same order.
    /// Nodes from `MAX_NODES` up are left out: they come with the rest.
    pub fn set_nearer(&self, node: usize, nearer: &[usize]) {
        if node >= MAX_NODES || nearer.len() < 2 {
            return;
        }
        let kept = nearer.iter().copied().filter(|&n| n < MAX_NODES && n != node);
        let row = &self.nearer[node];
        // The ranks, worked out first: a node listed twice keeps its
        // first place, as the scan of the list found it.
        let mut ranks = [UNRANKED; MAX_NODES];
        let mut order = [0; MAX_NODES];
        let mut rank = 0;
        for n in kept.take(MAX_NODES - 1) {
            row[rank].store(n as u8, SeqCst);
            order[rank] = n;
            rank += 1;
            if ranks[n] == UNRANKED {
                ranks[n] = rank as u8;
            }
        }
        row[rank].store(NO_NODE, SeqCst);
        // Stored in the list's order, then the unlisted ones (only a
        // second call for the node has any to undo): a reader sees the
        // ranks of a prefix, as it sees a prefix of `row`.
        let unlisted = (0..MAX_NODES).filter(|&n| ranks[n] == UNRANKED);
        for n in order[..rank].iter().copied().chain(unlisted) {
            self.ranks[node][n].store(ranks[n], SeqCst);
        }
        self.ladders.store(true, SeqCst);
    }

    /// The `rank`th node nearest `node` (0 the nearest), if its list
    /// is that long. `node` must be below `MAX_NODES`.
    fn nearer(&self, node: usize, rank: usize) -> Option<usize> {
        let n = self.nearer[node].get(rank)?.load(SeqCst);
        (n != NO_NODE).then_some(usize::from(n))
    }

    /// The CPUs of core `core` told their leader: the lowest-numbered of
    /// them. At `set_core` only - at a CPU's start - so its cost
    /// (MAX_CPUS loads, twice) is paid once per CPU, not at a slice's end.
    fn lead(&self, core: usize) {
        let mut members = (0..MAX_CPUS).filter(|&c| self.core_of(c) == core);
        let Some(first) = members.next() else { return };
        self.cpus[first].leader.store(first, SeqCst);
        members.for_each(|c| self.cpus[c].leader.store(first, SeqCst));
    }

    /// CPU `cpu`'s core as a CPU number: its leader (`lead`).
    fn leader_of(&self, cpu: usize) -> usize {
        match self.cpus[cpu].leader.load(SeqCst) {
            usize::MAX => cpu,
            first => first,
        }
    }

    /// CPU `cpu`'s core: its own number's mirror until `set_core`, so
    /// that no two unset CPUs - nor an unset and a set one - share one.
    fn core_of(&self, cpu: usize) -> usize {
        match self.cpus[cpu].core.load(SeqCst) {
            usize::MAX => usize::MAX - 1 - cpu,
            core => core,
        }
    }

    /// Whether CPU `c`'s whole core idles: every sibling idling too.
    /// Always true when no two CPUs share a core.
    fn core_idles(&self, c: usize, count: usize) -> bool {
        if !self.smt.load(SeqCst) {
            return true;
        }
        let core = self.core_of(c);
        (0..count).all(|other| other == c || self.core_of(other) != core || self.cpus[other].idling.load(SeqCst))
    }

    /// Whether the thread running on `cpu` (allowed `affinity`) should
    /// leave for a whole idle core (K256, smt-spread-1): hyper-threads,
    /// not saving energy (K257 packs on purpose), a sibling of `cpu`
    /// busy - running, or claimed to run - and a CPU the thread may run
    /// on, online, whose whole core is free: every CPU there idling and
    /// claimed by nobody. A woken thread already takes a whole idle core
    /// (`offer`'s first pass), but two threads that were placed on one
    /// core's two threads while every core was busy stayed there when a
    /// core freed later: an idle CPU takes queued threads, never running
    /// ones. "Claimed by nobody" keeps two siblings that look at once from
    /// both choosing the same free core, and so from swapping cores for
    /// ever: the first to move claims a CPU of it.
    ///
    /// Its cost (smt-spread-2): two passes over the CPUs - the cores
    /// with a CPU not free marked by their leader (`leader_of`), then the
    /// first allowed free CPU of an unmarked core other than this one.
    /// It was (free CPUs) x (CPUs) loads: each candidate's core checked
    /// across every CPU - 16,000 at 128 CPUs at every slice's end.
    fn spread_wanted(&self, cpu: usize, affinity: CpuSet) -> bool {
        if !self.smt.load(SeqCst) || self.saving.load(SeqCst) {
            return false;
        }
        let count = self.cpu_count().min(MAX_CPUS);
        let own = self.leader_of(cpu);
        let free = |c: usize| self.cpus[c].idling.load(SeqCst) && !self.cpus[c].reschedule.load(SeqCst);
        let mut busy = CpuSet::EMPTY;
        let mut sibling_busy = false;
        for o in 0..count {
            if !free(o) {
                let theirs = self.leader_of(o);
                busy.insert(theirs);
                sibling_busy |= o != cpu && theirs == own;
            }
        }
        sibling_busy
            && (0..count).any(|c| {
                let theirs = self.leader_of(c);
                theirs != own && affinity.contains(c) && !self.cpus[c].offline.load(SeqCst) && free(c) && !busy.contains(theirs)
            })
    }

    /// `spread_wanted` as smt-spread-1 wrote it, by core numbers and
    /// quadratic: the reference the linear one is held equal to.
    #[cfg(test)]
    fn spread_wanted_by_cores(&self, cpu: usize, affinity: CpuSet) -> bool {
        if !self.smt.load(SeqCst) || self.saving.load(SeqCst) {
            return false;
        }
        let count = self.cpu_count();
        let core = self.core_of(cpu);
        let free = |c: usize| self.cpus[c].idling.load(SeqCst) && !self.cpus[c].reschedule.load(SeqCst);
        if !(0..count).any(|o| o != cpu && self.core_of(o) == core && !free(o)) {
            return false;
        }
        (0..count).any(|c| {
            let theirs = self.core_of(c);
            theirs != core
                && affinity.contains(c)
                && !self.cpus[c].offline.load(SeqCst)
                && free(c)
                && (0..count).all(|o| self.core_of(o) != theirs || free(o))
        })
    }

    pub fn cpu_count(&self) -> usize {
        self.count.load(SeqCst)
    }

    /// The thread on `cpu`. Exact on `cpu` itself, with interrupts off:
    /// only `cpu` changes it.
    pub fn current(&self, cpu: usize) -> ThreadId {
        self.cpus[cpu].current.load(SeqCst)
    }

    /// The mechanism's handle of the thread on `cpu` (as exact as
    /// `current`).
    pub fn current_handle(&self, cpu: usize) -> usize {
        local(&mut self.cpus[cpu].local.lock()).current.handle
    }

    /// The CPU `id` is on, if it is on one.
    pub fn cpu_of(&self, id: ThreadId) -> Option<usize> {
        (0..self.cpu_count()).find(|&c| self.cpus[c].current.load(SeqCst) == id)
    }

    /// Whether `cpu` runs its idle thread now (as published at its last
    /// switch): a wake-up for it would need an interrupt.
    /// The idle loop's word (K157, idle-depth-1): CPU `cpu` is about to
    /// sleep in a state with `exit_us` microseconds of exit latency - or
    /// 0, awake again. Only a hint for `offer_from`'s order: a stale word
    /// costs a wake-up from a deeper state than needed, nothing more.
    pub fn set_polling(&self, cpu: usize, on: bool) {
        if cpu < MAX_CPUS {
            self.cpus[cpu].polling.store(on, SeqCst);
        }
    }

    /// Of `cpus` (collected by `take_pokes`), those an interrupt must
    /// still be sent to, and how many need none (K157, mwait-poll-1): a
    /// CPU in MWAIT watching its `reschedule` was woken by the write that
    /// asked it, as Linux's idle loop is by a polled need_resched.
    ///
    /// Why no wake-up is lost - the store-buffer pairing, each side
    /// SeqCst: the asker stores `reschedule`, then (here) loads
    /// `polling`; the idle CPU stores `polling`, re-arms its watch, then
    /// loads `reschedule` before it sleeps - and after it wakes it stores
    /// `polling` false and loads `reschedule` again (`idle_round`). If
    /// this load sees `polling` set, the asker's store came before the
    /// idle CPU cleared it: so either the idle CPU's look before the
    /// sleep saw the request (it does not sleep), or the write came
    /// after the watch was armed (the sleep ends on it), or the look
    /// after waking sees it. If `polling` reads false, the interrupt is
    /// sent, as before.
    pub fn needing_interrupt(&self, mut cpus: CpuSet) -> (CpuSet, u32) {
        let mut polled = 0;
        let asked = cpus;
        for c in asked.iter() {
            if c < MAX_CPUS && self.cpus[c].polling.load(SeqCst) {
                cpus.remove(c);
                polled += 1;
            }
        }
        (cpus, polled)
    }

    pub fn set_idle_exit(&self, cpu: usize, exit_us: u32) {
        if cpu < MAX_CPUS {
            self.cpus[cpu].idle_exit_us.store(exit_us, SeqCst);
            // Once, and read-only after: the shared line is not written
            // at every sleep.
            if exit_us > 0 && !self.depths.load(SeqCst) {
                self.depths.store(true, SeqCst);
            }
        }
    }

    pub fn idling(&self, cpu: usize) -> bool {
        cpu < self.cpu_count() && self.cpus[cpu].idling.load(SeqCst)
    }

    /// Where `cpu`'s record is and how long it is - its lock, its queue,
    /// what it publishes - for the mechanism to ask the CPU's cache for
    /// it ahead of a choice (k252-wake-2). Nothing is read.
    pub fn cpu_record(&self, cpu: usize) -> (*const u8, usize) {
        let cpu = cpu.min(MAX_CPUS - 1);
        ((&raw const self.cpus[cpu]).cast(), core::mem::size_of::<Cpu>())
    }

    /// Whether `id` is some CPU's idle thread.
    pub fn is_idle(&self, id: ThreadId) -> bool {
        (0..self.cpu_count()).any(|c| self.cpus[c].idle.load(SeqCst) == id)
    }

    fn rec(&self, id: ThreadId) -> Option<Arc<Rec>> {
        #[cfg(test)]
        LOOKUPS.with(|n| n.set(n.get() + 1));
        self.threads.lock().get(&id).cloned()
    }

    /// How many of `cpu`'s counts were cut to a slice (`MOST_COUNTED`).
    pub fn capped(&self, cpu: usize) -> u64 {
        self.cpus.get(cpu).map_or(0, |c| c.capped.load(SeqCst))
    }

    pub fn state(&self, id: ThreadId) -> Option<State> {
        let rec = self.rec(id)?;
        Some(match rec.kind.load(SeqCst) {
            RUNNABLE if self.cpu_of(id).is_some() => State::Running,
            RUNNABLE => State::Ready,
            BLOCKED => State::Blocked,
            SLEEPING => State::Sleeping(rec.settings.lock().until),
            _ => State::Exited,
        })
    }

    pub fn thread_count(&self) -> usize {
        self.threads.lock().len()
    }

    /// `state`, for the state dump (K223, k223-arm-2's leftover): no
    /// lock waited for and nothing allocated or counted - the dump is
    /// also the watchdog's report, made in an NMI on a CPU that may hold
    /// the directory's or the thread's lock further up. Only `try_lock`,
    /// and the record read under the directory's guard (no Arc cloned,
    /// so none dropped - a last reference let go here would free).
    pub fn state_for_report(&self, id: ThreadId) -> Reported {
        let Some(threads) = self.threads.try_lock() else { return Reported::Busy };
        let Some(rec) = threads.get(&id) else { return Reported::Unknown };
        match rec.kind.load(SeqCst) {
            RUNNABLE => self.cpu_of(id).map_or(Reported::Ready, Reported::Running),
            BLOCKED => Reported::Blocked,
            SLEEPING => Reported::Sleeping(rec.settings.try_lock().map(|settings| settings.until)),
            _ => Reported::Exited,
        }
    }

    /// A new thread, ready to run, at the default priority on any CPU.
    /// `cpu` is the CPU this is called on: if it is idling, it should
    /// take the thread at once.
    pub fn add(&self, id: ThreadId, cpu: usize) {
        self.add_with(id, cpu, DEFAULT, ANY_CPU);
    }

    /// A new thread, ready to run, with its priority and affinity.
    pub fn add_with(&self, id: ThreadId, cpu: usize, priority: Priority, affinity: u64) {
        self.add_with_handle(id, cpu, priority, affinity, 0);
    }

    /// `add_with`, with the mechanism's handle of the thread: set before
    /// it is queued, since another CPU may take it at once.
    pub fn add_with_handle(&self, id: ThreadId, cpu: usize, priority: Priority, affinity: u64, handle: usize) {
        self.add_in_group(id, cpu, priority, affinity, handle, None);
    }

    /// `add_with_handle`, the thread one of `group` (K100): a process's.
    pub fn add_in_group(&self, id: ThreadId, cpu: usize, priority: Priority, affinity: u64, handle: usize, group: Option<Arc<Group>>) {
        self.add_on(id, cpu, priority, CpuSet::from_mask(affinity), handle, group);
    }

    /// `add_in_group` with its CPUs as a set, which may name CPUs past
    /// the first 64 (K258): a process's own, for its new threads.
    pub fn add_on(&self, id: ThreadId, cpu: usize, priority: Priority, affinity: CpuSet, handle: usize, group: Option<Arc<Group>>) {
        self.add_on_fifo(id, cpu, priority, false, affinity, handle, group);
    }

    /// `add_on`, SCHED_FIFO or not (k45-k253-1): a program's new thread
    /// takes its process's flag, set before it is first queued - so it
    /// never runs a slice as SCHED_RR.
    #[allow(clippy::too_many_arguments)] // add_on's, and the flag
    pub fn add_on_fifo(&self, id: ThreadId, cpu: usize, priority: Priority, fifo: bool, affinity: CpuSet, handle: usize, group: Option<Arc<Group>>) {
        let priority = priority.clamp(HIGHEST, LOWEST);
        let rec = Rec::new(id, priority, affinity, cpu, handle, group);
        rec.fifo.store(fifo, SeqCst);
        // A new thread starts where the fair threads are now: neither
        // owed time nor owing it.
        rec.vruntime.store(self.reference(), SeqCst);
        assert!(self.threads.lock().insert(id, rec.clone()).is_none(), "thread {id} added twice");
        let mut settings = rec.settings.lock();
        // In the directory first, then the CPUs looked at: `offline`
        // sets its flag first, then looks at the directory - one of the
        // two sees the other (K256).
        settings.affinity = self.keep_runnable(settings.affinity);
        self.enqueue(&rec, &settings, cpu);
    }

    /// Where the fair class is in virtual time (K99): the least virtual
    /// run time of the fair threads that are runnable, on any CPU or in
    /// any queue - read from what each CPU publishes, so a moment late
    /// at worst. The last one found if there are none.
    fn reference(&self) -> u64 {
        let least = (0..self.cpu_count())
            .map(|c| self.cpus[c].floor_queued.load(SeqCst).min(self.cpus[c].floor_running.load(SeqCst)))
            .min()
            .unwrap_or(u64::MAX);
        if least == u64::MAX {
            return self.reference.load(SeqCst);
        }
        // Written only when it moved (k252-wake-2): every wake-up comes
        // here, from every CPU, and a store of the same value is a write
        // all the same - the line taken from the CPU that wrote last.
        if self.reference.load(SeqCst) != least {
            self.reference.store(least, SeqCst);
        }
        least
    }

    /// A fair thread that becomes runnable again (K99), its settings
    /// held and it on no CPU: kept within a slice of where the others
    /// are. One that slept long would otherwise come back owed all that
    /// time, and take a CPU for as long; one that ran alone while the
    /// others waited for other CPUs, owing as much.
    fn place(&self, rec: &Rec, priority: Priority) {
        if level(priority) == FAIR {
            let reference = self.reference();
            let v = rec.vruntime.load(SeqCst).clamp(reference.saturating_sub(SLICE_V), reference.saturating_add(SLICE_V));
            rec.vruntime.store(v, SeqCst);
        }
    }

    /// `ns` of running, just done by the thread on `cpu` (K99, K100): a
    /// fair thread's virtual run time grows by it, the more slowly the
    /// heavier its nice value, and the faster the more threads of its
    /// group are runnable - each process's time grows as one thread's
    /// would. Called by the CPU itself, at each tick and switch.
    pub fn account(&self, cpu: usize, ns: u64) {
        let mut guard = self.cpus[cpu].local.lock();
        self.account_locked(cpu, local(&mut guard), ns);
    }

    /// `account`, `cpu`'s lock held.
    fn account_locked(&self, cpu: usize, l: &mut Local, ns: u64) {
        if l.current.idle {
            return;
        }
        l.current.ran_ns.fetch_add(ns, SeqCst);
        if level(l.priority) != FAIR {
            return;
        }
        let (many, weighing) = l.current.group.as_ref().map_or((1, WEIGHING_ONE), |g| g.share());
        let weight = u64::from(crate::policy::weight(l.priority));
        let this = &self.cpus[cpu];
        if ns > MOST_COUNTED {
            this.capped.fetch_add(1, SeqCst);
        }
        let ns = charged_at_most(ns);
        // In microseconds, the part of one left over kept for the next
        // count: rounded down each time, the self-test's 100 yielding
        // threads, switching every 0.35 us, gained 1/26 of the time
        // they ran, and a thread a slice ahead of them waited 26 times
        // as long (churn-hang-1). The rest is kept in the units of the
        // weight it was left at: after a nice change it is read at the
        // new weight, off by less than w_old / w_new virtual
        // microseconds (about 56 from nice 0 to 18) - once, at the
        // change.
        let per = weight * 1000;
        // Its group's weight (k100-weight-1) before the division: at the
        // default weighing, WEIGHING_ONE, exactly the unweighed count, and
        // at any other the part of a microsecond is kept as well.
        let unweighed = ns.saturating_mul(u64::from(crate::policy::NICE_0)).saturating_mul(many);
        let weighed = ((u128::from(unweighed) * u128::from(weighing)) >> 32).min(u128::from(u64::MAX)) as u64;
        let scaled = weighed.saturating_add(l.current.vrest.load(SeqCst));
        let more = scaled / per;
        l.current.vrest.store(scaled % per, SeqCst);
        let v = l.current.vruntime.fetch_add(more, SeqCst) + more;
        this.floor_running.store(v, SeqCst);
        // Its slice used up, its deadline is renewed, as EEVDF's: until
        // then a thread woken with the same or a later one does not
        // take the CPU (`offer_from`).
        if v >= this.running_key.load(SeqCst) & PLACE {
            this.running_key.store(key(FAIR, v + virtual_slice(l.priority)), SeqCst);
        }
    }

    /// The key a waiting thread must beat or equal to take `cpu` from
    /// the thread on it (K99): one of the same real-time priority, or
    /// more important, may; a fair one with a deadline no later than the
    /// running one's would have, queued now - so that a fair thread
    /// keeps the CPU while it is owed it. Anyone may take it from the
    /// idle thread, or from a thread no longer allowed there.
    fn bound(&self, cpu: usize, l: &Local) -> u64 {
        if Arc::ptr_eq(&l.current, &l.idle) || !l.affinity.contains(cpu) {
            return ANYONE;
        }
        match level(l.priority) {
            FAIR => key(FAIR, self.deadline(&l.current, l.priority)),
            // SCHED_FIFO (k45-k253-1): only a more important level - the
            // key just before its own level's first. Level 0 (-20) has
            // none before it: 0, which no queued thread's key is (each
            // `joined` is at least 1), so nobody.
            level if level < FAIR && l.current.fifo.load(SeqCst) => key(level, 0).saturating_sub(1),
            level => key(level, PLACE),
        }
    }

    /// A fair thread's virtual deadline, queued now: the end of its next
    /// slice, in virtual time.
    fn deadline(&self, rec: &Rec, priority: Priority) -> u64 {
        rec.vruntime.load(SeqCst) + virtual_slice(priority)
    }

    /// `id`'s priority; None for an idle thread or one not known.
    /// The priority `id` was given - not one lent to it (K65).
    pub fn priority(&self, id: ThreadId) -> Option<Priority> {
        self.rec(id).filter(|rec| !rec.idle).map(|rec| rec.settings.lock().own)
    }

    /// Whether `id` runs at a priority lent to it, or would (K65).
    pub fn holds_loan(&self, id: ThreadId) -> bool {
        self.rec(id).filter(|rec| !rec.idle).is_some_and(|rec| rec.settings.lock().lent.is_some())
    }

    /// The priority `id` runs at now: its own, or one lent to it.
    pub fn running_priority(&self, id: ThreadId) -> Option<Priority> {
        self.rec(id).filter(|rec| !rec.idle).map(|rec| rec.settings.lock().priority)
    }

    /// Whether `id` is SCHED_FIFO (k45-k253-1); None for an idle thread
    /// or one not known.
    pub fn fifo(&self, id: ThreadId) -> Option<bool> {
        self.rec(id).filter(|rec| !rec.idle).map(|rec| rec.fifo.load(SeqCst))
    }

    /// Makes `id` SCHED_FIFO or not (k45-k253-1). Running, its CPU is
    /// asked to choose again if someone now may take it (SCHED_RR again
    /// with an equal waiting), as `change` does for a new priority;
    /// queued, nothing moves - its place among its equals is the same
    /// either way, and the flag is read only while it runs (`bound`).
    /// False as for set_priority.
    pub fn set_fifo(&self, id: ThreadId, fifo: bool, cpu: usize) -> bool {
        let Some(rec) = self.rec(id).filter(|rec| !rec.idle) else { return false };
        rec.fifo.store(fifo, SeqCst);
        let on = rec.rq.load(SeqCst);
        if on != NOWHERE {
            let mut guard = self.cpus[on].local.lock();
            let l = local(&mut guard);
            if Arc::ptr_eq(&l.current, &rec) && self.someone_waiting_for(on, l) {
                self.ask(on, cpu);
            }
        }
        true
    }

    /// The CPUs `id` may run on, as the 64-bit mask (`CpuSet::to_mask`).
    pub fn affinity(&self, id: ThreadId) -> Option<u64> {
        self.affinity_set(id).map(|set| set.to_mask())
    }

    /// The CPUs `id` may run on, all of them (K258).
    pub fn affinity_set(&self, id: ThreadId) -> Option<CpuSet> {
        self.rec(id).filter(|rec| !rec.idle).map(|rec| rec.settings.lock().affinity)
    }

    /// Gives `id` a new priority. A queued thread is queued again, as
    /// woken (and may take a CPU from a less important one); a running
    /// one that is now less important than someone waiting for its CPU
    /// gives way at once. `cpu` is the CPU this is called on. False if
    /// `id` is not a thread here (or is an idle thread).
    pub fn set_priority(&self, id: ThreadId, priority: Priority, cpu: usize) -> bool {
        self.change(id, cpu, |settings| {
            settings.own = priority.clamp(HIGHEST, LOWEST);
            settings.priority = running(settings.own, settings.lent);
        })
    }

    /// K65: `id` now serves a message from a thread running at `sender`
    /// (None: nothing to serve). If that is more important than `id`'s
    /// own priority it is lent to `id` until the next `lend`, so that a
    /// server works at the priority of the client it answers, and a busy
    /// less important thread cannot hold up a more important one's
    /// request. ipc.rs lends (through `lend_more`) when a call's request
    /// wakes a server and when the server takes it, and gives the loan
    /// back when the server waits with no request left. Never lowers `id`. Nothing is
    /// changed (no queue touched) if the loan stays as it was: the
    /// common case, a server answering clients no more important than
    /// itself, costs a look at its settings.
    /// K65: lends `id` `sender`'s priority unless it holds a more
    /// important loan already - a loan grows with the requests that come,
    /// and is given back (`lend(id, None)`) only when `id` has none left.
    pub fn lend_more(&self, id: ThreadId, sender: Priority, cpu: usize) -> bool {
        let Some(rec) = self.rec(id).filter(|rec| !rec.idle) else { return false };
        self.lend_more_rec(&rec, sender, cpu)
    }

    /// `lend_more`, by the thread's waker: no look-up in the directory,
    /// as `wake_by` (K194). A call's request lends to the server it wakes
    /// on every call; by number that was two look-ups under the lock
    /// every CPU's look-ups share (K251, k251-switch-1). A waker kept
    /// after its thread exited lends nothing, as its look-up found
    /// nothing.
    pub fn lend_more_by(&self, waker: &Waker, sender: Priority, cpu: usize) -> bool {
        if waker.0.kind.load(SeqCst) == EXITED {
            return false;
        }
        self.lend_more_rec(&waker.0, sender, cpu)
    }

    fn lend_more_rec(&self, rec: &Arc<Rec>, sender: Priority, cpu: usize) -> bool {
        let lent = rec.settings.lock().lent;
        self.lend_rec(rec, Some(lent.map_or(sender, |lent| lent.min(sender))), cpu)
    }

    pub fn lend(&self, id: ThreadId, sender: Option<Priority>, cpu: usize) -> bool {
        let Some(rec) = self.rec(id).filter(|rec| !rec.idle) else { return false };
        self.lend_rec(&rec, sender, cpu)
    }

    fn lend_rec(&self, rec: &Arc<Rec>, sender: Option<Priority>, cpu: usize) -> bool {
        let lent = {
            let settings = rec.settings.lock();
            let lent = sender.filter(|&sender| sender < settings.own);
            if lent == settings.lent {
                return true;
            }
            lent
        };
        self.change_rec(rec, cpu, |settings| {
            settings.lent = lent.filter(|&lent| lent < settings.own);
            settings.priority = running(settings.own, settings.lent);
        })
    }

    /// Gives `id` the CPUs it may run on, one bit each. A running thread
    /// on a CPU no longer allowed leaves it at once. The caller checks
    /// that `affinity` names a CPU there is. False as for set_priority.
    pub fn set_affinity(&self, id: ThreadId, affinity: u64, cpu: usize) -> bool {
        self.set_affinity_set(id, CpuSet::from_mask(affinity), cpu)
    }

    /// `set_affinity` with a set, which may name CPUs past the first 64
    /// (K258). The caller checks that it names a CPU there is.
    pub fn set_affinity_set(&self, id: ThreadId, affinity: CpuSet, cpu: usize) -> bool {
        self.change(id, cpu, |settings| settings.affinity = self.keep_runnable(affinity))
    }

    /// Changes `id`'s settings, then puts right where it is: a queued
    /// thread is taken out and queued again; the CPU running it is told
    /// its new priority and affinity, and asked to choose again if it
    /// should.
    fn change(&self, id: ThreadId, cpu: usize, f: impl FnOnce(&mut Settings)) -> bool {
        let Some(rec) = self.rec(id).filter(|rec| !rec.idle) else { return false };
        self.change_rec(&rec, cpu, f)
    }

    /// `change`, the thread's record in hand.
    fn change_rec(&self, rec: &Arc<Rec>, cpu: usize, f: impl FnOnce(&mut Settings)) -> bool {
        let id = rec.id;
        let mut settings = rec.settings.lock();
        f(&mut settings);
        loop {
            let on = rec.rq.load(SeqCst);
            if on == NOWHERE {
                return true; // waiting for something: it is queued with these when woken
            }
            let mut guard = self.cpus[on].local.lock();
            if rec.rq.load(SeqCst) != on {
                continue; // it moved before the lock was had
            }
            let l = local(&mut guard);
            if Arc::ptr_eq(&l.current, rec) {
                l.priority = settings.priority;
                l.affinity = settings.affinity;
                self.publish_current(on, l);
                if !settings.affinity.contains(on) || self.someone_waiting_for(on, l) {
                    self.ask(on, cpu);
                }
            } else if l.queue.remove(id).is_some() {
                self.publish(on, &l.queue);
                rec.rq.store(NOWHERE, SeqCst);
                drop(guard);
                // Into the fair class from another, perhaps (K99): its
                // virtual time brought to where the others' is.
                self.place(rec, settings.priority);
                self.enqueue(rec, &settings, cpu);
            }
            return true;
        }
    }

    /// Whether a waiting thread may take `cpu` from its current one at
    /// the end of a slice: one at least as important that may run there
    /// - or anyone at all, if the current one may no longer run there.
    /// Other CPUs' queues are read by their published keys, which do not
    /// say whom they hold may run here: a yes from one of them is a
    /// reason to choose again, which may then keep the current thread.
    fn someone_waiting_for(&self, cpu: usize, l: &Local) -> bool {
        let bound = self.bound(cpu, l);
        if l.queue.best_for(cpu, bound).is_some() {
            return true;
        }
        // Only the queues with a thread waiting (K258).
        self.queued.get().iter().any(|c| {
            let head = self.cpus[c].head.load(SeqCst);
            c != cpu && head != EMPTY && head <= bound
        })
    }

    /// Asks `cpu` to choose again; interrupted if it is not `from`, the
    /// CPU this is decided on.
    fn ask(&self, cpu: usize, from: usize) {
        self.cpus[cpu].reschedule.store(true, SeqCst);
        if cpu != from {
            self.pokes.insert(cpu);
        }
    }

    /// One timer tick at time `now`, on the CPU that keeps the time:
    /// wakes sleepers whose time has come, and counts down the slice of
    /// the thread on `cpu`.
    pub fn tick(&self, now: u64, cpu: usize) {
        self.wake_sleepers(now, cpu);
        self.tick_slice(cpu);
    }

    /// Wakes every sleeper whose time is `now` or before, whichever CPU
    /// it slept on: the first ones of each sorted set, so this looks at
    /// no thread that is not due. Any CPU's timer interrupt may do it;
    /// `cpu` is the one deciding.
    pub fn wake_sleepers(&self, now: u64, cpu: usize) {
        for on in 0..self.cpu_count() {
            loop {
                // Taken out of the set under its lock, woken after: the
                // waking takes the thread's settings lock, which comes
                // before the sleepers' (see "Locks").
                let due = {
                    let mut set = self.cpus[on].sleepers.lock();
                    match set.first_key_value() {
                        Some((&(until, _), _)) if until <= now => set.pop_first(),
                        _ => None,
                    }
                };
                let Some(((until, _), rec)) = due else { break };
                let settings = rec.settings.lock();
                // Woken early and asleep again since, it is in the set
                // again under its new time: this entry is not it.
                if rec.kind.load(SeqCst) == SLEEPING && settings.until == until {
                    self.make_runnable(&rec, &settings, cpu, false);
                }
            }
        }
    }

    /// When the first sleeper that went to sleep on `cpu` wakes: what
    /// that CPU's one-shot timer is set for, if it is before its tick.
    pub fn first_wake_on(&self, cpu: usize) -> Option<u64> {
        self.cpus[cpu].sleepers.lock().first_key_value().map(|(&(until, _), _)| until)
    }

    /// When the first sleeper of all wakes.
    pub fn first_wake(&self) -> Option<u64> {
        (0..self.cpu_count()).filter_map(|c| self.first_wake_on(c)).min()
    }

    /// One timer tick on a CPU that does not keep the time: only the
    /// slice of the thread on `cpu`.
    pub fn tick_slice(&self, cpu: usize) {
        let mut guard = self.cpus[cpu].local.lock();
        let l = local(&mut guard);
        let waiting = self.someone_waiting_for(cpu, l);
        let reschedule = &self.cpus[cpu].reschedule;
        if Arc::ptr_eq(&l.current, &l.idle) {
            // An idling CPU has no slice to finish: work that arrived
            // from another CPU since its last tick is taken now.
            if waiting {
                reschedule.store(true, SeqCst);
            }
            return;
        }
        l.slice_left = l.slice_left.saturating_sub(1);
        if l.slice_left == 0 {
            if waiting {
                reschedule.store(true, SeqCst);
            } else if self.spread_wanted(cpu, l.affinity) {
                // Its sibling busy and a whole core free (smt-spread-1):
                // asked to choose, and to let this thread go there.
                self.cpus[cpu].spread.store(true, SeqCst);
                reschedule.store(true, SeqCst);
            } else {
                // Nobody waiting: a fresh slice, so a thread that turns
                // up later still finds a full slice ahead of it to wait
                // out - not an exhausted one that hands over at once.
                l.slice_left = SLICE;
            }
        }
    }

    /// Whether `cpu` has been asked to choose again, the request left as
    /// it is.
    pub fn reschedule_pending(&self, cpu: usize) -> bool {
        self.cpus[cpu].reschedule.load(SeqCst)
    }

    /// Whether a yield on `cpu` would leave its thread running there with
    /// nothing changed (ipc-direct-1): no thread waits in any CPU's queue
    /// (`queued`), nothing has asked `cpu` to choose again (`reschedule`:
    /// a wake-up meant for it, a new priority or affinity for its thread,
    /// `change_rec`), nor to spread (`spread`), and `cpu` is online. Then
    /// `pick_next_yielding` would choose nobody: the thread stays, with a
    /// fresh slice nobody waits for. The caller may skip the choice, as
    /// Linux's yield does when nothing else is runnable.
    ///
    /// Read without locks: anything that becomes ready meanwhile asks
    /// whichever CPU it is for (`ask`, `offer`), and this one then
    /// chooses on its way back to the program (`preempt_if_asked`) or at
    /// its next interrupt - as after a yield made a moment earlier.
    pub fn yield_keeps_cpu(&self, cpu: usize) -> bool {
        let this = &self.cpus[cpu];
        self.queued.get().is_empty() && !this.reschedule.load(SeqCst) && !this.spread.load(SeqCst) && !this.offline.load(SeqCst)
    }

    /// Whether `cpu` should choose again; clears the request.
    pub fn take_reschedule(&self, cpu: usize) -> bool {
        self.cpus[cpu].reschedule.swap(false, SeqCst)
    }

    /// One turn of `cpu`'s idle loop (the mechanism's idle thread runs
    /// it for ever): empty the debug log's queue, then look once more for
    /// a request to choose, and halt only if there is none.
    ///
    /// The last look is made with interrupts masked, and the halt keeps
    /// them masked until it ends, so no interrupt runs between the look
    /// and the halt. One used to (K?-cpu2-idle): the look was made with
    /// them on, and an interrupt after it could leave this CPU asked to
    /// choose with nobody left to interrupt it again:
    ///
    /// 1. CPU 1 idles, its ticks stopped (K72), and looks: no request.
    /// 2. CPU 0 offers it thread A (claims it: `reschedule` set) and
    ///    interrupts it; before CPU 1 answers, CPU 0 takes A itself.
    /// 3. CPU 1 takes the interrupt there, after its look. Its
    ///    `schedule` finds nothing, idles again, and finds no request.
    /// 4. CPU 0 offers thread B: CPU 1 idles and is unclaimed, so it is
    ///    claimed again, and marked to be interrupted.
    /// 5. CPU 1's `schedule` ends by collecting that mark - its own, so
    ///    it sends nothing ("it is not halted") - and CPU 0 finds none.
    /// 6. CPU 1 returns from the interrupt past its look, and halts.
    ///
    /// Asked to choose, never to be interrupted, its ticks stopped: and
    /// claimed, so every later offer passes it over (`offer_from`). The
    /// CPU idled while threads waited - until an interrupt of its own
    /// came, if any. The host test `an_idle_cpu_never_halts_claimed`
    /// runs those steps.
    ///
    /// The fix: the look is the last thing before the halt, with nothing
    /// that can run in between. An interrupt that comes meanwhile stays
    /// pending; the halt ends at once, the interrupt is let in, and the
    /// next turn looks again.
    pub fn idle_round(&self, cpu: usize, here: &mut impl IdleCpu) {
        // The log first, then work ahead (spawn-6): a step at a time,
        // interrupts on between, so a woken thread waits for one step.
        while here.write_queued() || here.work_ahead() {
            here.between();
        }
        here.between();
        // A poll before the halt (K252, k252-wake-1): under KVM a halted
        // CPU costs whoever wakes it an interrupt (a VM exit on both
        // sides) and the host's wake-up of the vCPU - 30-47 us here. A
        // CPU that spins on its `reschedule` a while first, saying so in
        // `polling`, is asked by the write alone (`needing_interrupt`).
        if self.poll_before_halt(cpu, here) {
            here.preempt();
            return;
        }
        here.disable_interrupts();
        // The mask is an instruction the compiler knows nothing of: the
        // look must not be moved before it. This fence is all that keeps
        // the order "mask, then look", on both CPUs: `disable_interrupts`
        // is `nomem` asm (x86's `cli`, AArch64's `msr daifset`), which
        // the compiler may otherwise move memory accesses across. The
        // CPUs themselves keep it: an interrupt is taken between
        // instructions, in program order, so one that comes before the
        // mask is handled before the look - the look sees what it did.
        compiler_fence(SeqCst);
        // Armed before the look (idle-loop-1): a request written after
        // it ends the sleep, one before it is seen by the look. (The
        // interrupt that comes with a request ends it anyway: the halt
        // ends on a pending interrupt. The order is right without it.)
        here.arm(&self.cpus[cpu].reschedule);
        compiler_fence(SeqCst);
        if self.reschedule_pending(cpu) {
            here.enable_interrupts();
            here.between();
            here.preempt();
            return;
        }
        here.stop_ticks();
        here.halt();
        here.enable_interrupts();
        here.between();
        // A sleep the watched line ended (mwait-poll-1) came with no
        // interrupt, so nothing chose at its end: chosen here, before
        // the next round's work ahead, as the interrupt would have.
        // (`polling` was cleared before this look: `needing_interrupt`.)
        if self.reschedule_pending(cpu) {
            here.preempt();
        }
    }

    /// The poll before the halt (K252, k252-wake-1), interrupts on: true
    /// if a request to choose came - the caller chooses, and does not
    /// halt. False if there was no window, or it ran out, or an
    /// interrupt ended it (`end_poll`): the masked look and the halt
    /// follow, as without a poll.
    ///
    /// Why no wake-up is lost - the store-buffer pairing of
    /// `needing_interrupt`, each side SeqCst. The asker stores
    /// `reschedule`, then loads `polling`, and sends no interrupt only
    /// if it reads true. This CPU stores `polling` true, then loads
    /// `reschedule` in the spin; it stores `polling` false - here, when
    /// the spin ends, or at an interrupt's entry (`end_poll`) - and only
    /// after that store loads `reschedule` again: below, or in the
    /// masked look that follows, or in the interrupt's end
    /// (`preempt_if_needed`). An asker that read `polling` true made its
    /// store before that clear, so one of those later loads sees it.
    ///
    /// Why the interrupt's entry must end the poll: interrupts are on
    /// while it spins, and an interrupt's end may switch this CPU from
    /// its idle thread to another. Were `polling` still set then, a CPU
    /// asking this one to preempt that thread would send nothing, and
    /// the request would wait for the next tick. Every way off the idle
    /// thread during the spin is an interrupt, so clearing at the entry
    /// covers them all.
    fn poll_before_halt(&self, cpu: usize, here: &mut impl IdleCpu) -> bool {
        let window = here.poll_window_ns();
        if window == 0 {
            return false;
        }
        let c = &self.cpus[cpu];
        c.polling.store(true, SeqCst);
        here.spin(window, &|| c.reschedule.load(SeqCst) || !c.polling.load(SeqCst));
        c.polling.store(false, SeqCst);
        self.reschedule_pending(cpu)
    }

    /// An interrupt entered on `cpu` (K252, k252-wake-1): a poll before
    /// the halt is over - see `poll_before_halt`. A load, and a store
    /// only if it was polling: every interrupt calls this.
    pub fn end_poll(&self, cpu: usize) {
        if cpu < MAX_CPUS && self.cpus[cpu].polling.load(SeqCst) {
            self.cpus[cpu].polling.store(false, SeqCst);
        }
    }

    /// The CPUs to interrupt because of what was done since the last
    /// call, one bit each; clears the set. Never the CPU that did it -
    /// though with several CPUs calling, a CPU may collect a bit another
    /// set, even its own: the caller skips its own.
    pub fn take_pokes(&self) -> CpuSet {
        self.pokes.take()
    }

    /// Publishes what `cpu`'s queue holds: under its lock, after every
    /// change. Sequentially consistent: see "Nobody sleeps with work
    /// waiting".
    fn publish(&self, cpu: usize, queue: &Queue) {
        let head = queue.head();
        self.cpus[cpu].head.store(head, SeqCst);
        // `queued` after `head`, both SeqCst, under this queue's lock. A
        // waker publishes before it looks for an idling CPU to offer to;
        // a CPU about to idle says so, fences, then reads `queued`. So, as
        // with `head` before: either the waker sees it idling, or it sees
        // the bit ("Nobody sleeps with work waiting").
        let waiting = head != EMPTY;
        if self.queued.contains(cpu) != waiting {
            if waiting {
                self.queued.insert(cpu);
            } else {
                self.queued.remove(cpu);
            }
        }
        self.cpus[cpu].waiting.store(queue.count, SeqCst);
        self.cpus[cpu].floor_queued.store(queue.fair_floor(), SeqCst);
    }

    /// Publishes what `cpu` runs: under its lock, at every switch.
    fn publish_current(&self, cpu: usize, l: &Local) {
        let this = &self.cpus[cpu];
        // K254 (sched-34): a value already there is not written again. A
        // SeqCst store is an `xchg` on x86, a full barrier of its own:
        // five of them at every switch, though a thread that keeps the
        // CPU (a yield with nobody else to run) leaves the first three as
        // they were, and `account_locked` has just written the fourth.
        // A store of the value already there is one no reader can tell
        // from none. `running_key` is always written, last as before:
        // it keeps this the full barrier it was for whatever follows.
        // Only this CPU writes these, under its lock (here, in
        // `account_locked` and before idling in `pick_next_as`), so each
        // load reads its own last store. Loads are plain moves on x86.
        let idling = Arc::ptr_eq(&l.current, &l.idle);
        let fair = !idling && level(l.priority) == FAIR;
        let floor = if fair { l.current.vruntime.load(SeqCst) } else { u64::MAX };
        if this.current.load(SeqCst) != l.current.id {
            this.current.store(l.current.id, SeqCst);
        }
        if this.priority.load(SeqCst) != l.priority {
            this.priority.store(l.priority, SeqCst);
        }
        if this.idling.load(SeqCst) != idling {
            this.idling.store(idling, SeqCst);
        }
        if this.floor_running.load(SeqCst) != floor {
            this.floor_running.store(floor, SeqCst);
        }
        this.running_key.store(if idling { ANYONE } else { self.offer_key(&l.current, l.priority) }, SeqCst);
    }

    /// The key a thread is offered a CPU by (K99): its level - and, for
    /// a fair thread, its deadline. A thread of the same real-time
    /// priority as a running one never takes its CPU: that waits for a
    /// slice to end, as it always did.
    fn offer_key(&self, rec: &Rec, priority: Priority) -> u64 {
        match level(priority) {
            FAIR => key(FAIR, self.deadline(rec, priority)),
            level => key(level, PLACE),
        }
    }

    /// Puts `entry` in `cpu`'s queue, its lock held: at the back of its
    /// level - or, fair, by its virtual deadline (K99).
    fn push(&self, cpu: usize, l: &mut Local, rec: Arc<Rec>, priority: Priority, affinity: CpuSet) {
        let fair = level(priority) == FAIR;
        let joined = if fair { self.deadline(&rec, priority) } else { self.joined.fetch_add(1, SeqCst) + 1 };
        let vruntime = rec.vruntime.load(SeqCst);
        rec.rq.store(cpu, SeqCst);
        l.queue.push(Entry { rec, priority, affinity, joined, vruntime });
        self.publish(cpu, &l.queue);
    }

    /// Into a queue - for a runnable thread that is in none and on no
    /// CPU, its settings held. It waits in the queue of the CPU that is
    /// to take it, if one is; else in its home's (`home`). Queued first,
    /// and only then is the CPU asked: asked first, it could look before
    /// the thread is there, find nothing and go back to idling.
    fn enqueue(&self, rec: &Arc<Rec>, settings: &Settings, cpu: usize) {
        let (offered, affinity, last) = (self.offer_key(rec, settings.priority), settings.affinity, settings.last);
        // Packing without hyper-threads (K257): under the saver, a short
        // waker goes first to a busy CPU it may take at once (one running
        // somebody less important: a fair thread with a later deadline) -
        // no sleeping CPU is woken for a moment's work. If there is none
        // it is offered as any other: it never waits while a CPU idles.
        if self.packs(rec) && self.pack_onto(rec, settings, offered, cpu).is_some() {
            return;
        }
        loop {
            let on = self.offer_from(offered, affinity, cpu, last, false).unwrap_or_else(|| self.home(affinity, last));
            race_window("chosen");
            let mut guard = self.cpus[on].local.lock();
            // Taken offline since it was chosen (K256): the flag is set
            // under this lock, so once it is seen clear here, the CPU's
            // queue is drained after this push, not before.
            if on != 0 && self.cpus[on].offline.load(SeqCst) {
                continue;
            }
            self.push(on, local(&mut guard), rec.clone(), settings.priority, affinity);
            break;
        }
        race_window("queued");
        self.offer_from(offered, affinity, cpu, last, true);
    }

    /// Whether `rec`, made ready now, is packed onto a busy CPU (K257):
    /// under the saver profile (`set_energy_saving`), on a machine
    /// without hyper-threads (with them, `offer`'s first pass already
    /// packs onto an awake core's idle sibling), a short waker.
    fn packs(&self, rec: &Rec) -> bool {
        self.saving.load(SeqCst) && !self.smt.load(SeqCst) && rec.short_waker()
    }

    /// Packs `rec` onto a busy CPU running somebody it may take the CPU
    /// from (K257): queued there and that CPU asked, as `offer`'s second
    /// pass asks a victim. None, and nothing done, if no allowed busy
    /// CPU runs anyone less important - the caller then offers it to an
    /// idle one. The CPU is chosen again under its lock: if it went idle
    /// or was claimed meanwhile, the next is tried.
    fn pack_onto(&self, rec: &Arc<Rec>, settings: &Settings, offered: u64, cpu: usize) -> Option<usize> {
        let count = self.cpu_count();
        for _ in 0..count {
            let on = self.busy_victim(offered, settings.affinity, cpu)?;
            let mut guard = self.cpus[on].local.lock();
            let this = &self.cpus[on];
            if this.offline.load(SeqCst) || this.idling.load(SeqCst) || this.running_key.load(SeqCst) <= offered {
                continue;
            }
            self.push(on, local(&mut guard), rec.clone(), settings.priority, settings.affinity);
            drop(guard);
            self.packed.fetch_add(1, SeqCst);
            self.ask(on, cpu);
            return Some(on);
        }
        None
    }

    /// The allowed busy CPU running the least important thread `offered`
    /// beats (`offer`'s victims, idle CPUs left out), this CPU first
    /// among equals.
    fn busy_victim(&self, offered: u64, affinity: CpuSet, cpu: usize) -> Option<usize> {
        let count = self.cpu_count();
        let mut victim: Option<(usize, u64)> = None;
        for c in (0..count).map(|n| (cpu + n) % count) {
            let this = &self.cpus[c];
            if !affinity.contains(c) || this.offline.load(SeqCst) || this.idling.load(SeqCst) || this.reschedule.load(SeqCst) {
                continue;
            }
            let theirs = this.running_key.load(SeqCst);
            if theirs > offered && victim.is_none_or(|(_, worst)| theirs > worst) {
                victim = Some((c, theirs));
            }
        }
        victim.map(|(c, _)| c)
    }

    /// How many wake-ups were packed onto a busy CPU (K257) since boot:
    /// each one a sleeping CPU not woken.
    pub fn packed_wakeups(&self) -> u64 {
        self.packed.load(SeqCst)
    }

    /// A sync wake-up's queueing (K192): on `cpu`, the waker's, offered
    /// to nobody - if the thread may run there. False if not: queued as
    /// any other then.
    fn enqueue_sync(&self, rec: &Arc<Rec>, settings: &Settings, cpu: usize) -> bool {
        if cpu >= self.cpu_count() || !settings.affinity.contains(cpu) {
            return false;
        }
        {
            let mut guard = self.cpus[cpu].local.lock();
            if self.cpus[cpu].offline.load(SeqCst) {
                return false; // leaving (K256): queued elsewhere, as any wake-up
            }
            self.push(cpu, local(&mut guard), rec.clone(), settings.priority, settings.affinity);
        }
        *self.cpus[cpu].sync_woken.lock() = Some(rec.clone());
        true
    }

    /// The end of a system call on `cpu` that made a sync wake-up
    /// (K192): if the thread it woke still waits in a queue - its waker
    /// did not wait after all, or waited and was woken before this CPU
    /// ran it - it is offered to an idling CPU, or to one running
    /// somebody less important, exactly as `enqueue` would have. A
    /// thread already run, or blocked again, needs nothing.
    ///
    /// True if its thread still waited, and was offered: the waker did not
    /// wait in time (ipc-direct-1 counts these for pipes, `threads.rs`'s
    /// `stream_hold_allowed`).
    pub fn sync_release(&self, cpu: usize) -> bool {
        let Some(rec) = self.cpus[cpu].sync_woken.lock().take() else { return false };
        let settings = rec.settings.lock();
        // Still waiting: runnable, in the queue of the CPU `rq` names
        // (a queued thread's `rq` is that queue's CPU), and not that
        // CPU's current thread. Read without that CPU's lock: at worst
        // one offer too many, which finds nothing and idles again.
        let on = rec.rq.load(SeqCst);
        let queued = rec.kind.load(SeqCst) == RUNNABLE && on < self.cpu_count() && self.cpus[on].current.load(SeqCst) != rec.id;
        if queued {
            self.offer_from(self.offer_key(&rec, settings.priority), settings.affinity, cpu, settings.last, true);
        }
        queued
    }

    /// Where a thread waits when no CPU is offered it: the allowed CPU
    /// with the fewest waiting - so that busy threads spread over the
    /// CPUs, and three on two take turns on both - and among those its
    /// last CPU first (its cache), then the lowest number.
    fn home(&self, affinity: CpuSet, last: usize) -> usize {
        let count = self.cpu_count();
        let last = if last < count { last } else { 0 };
        (0..count)
            .map(|n| (last + n) % count)
            .filter(|&c| affinity.contains(c) && !self.cpus[c].offline.load(SeqCst))
            .min_by_key(|&c| self.cpus[c].waiting.load(SeqCst))
            .unwrap_or(0) // none online for it: CPU 0, which never goes (K256)
    }

    /// Finds a CPU to take a thread (of `priority` and `affinity`) put in
    /// a queue by `cpu`, and - if `ask` - asks it. An idling CPU it may
    /// run on first: this one if it idles - it needs no telling - then
    /// its last one (K101: its data may still be in that cache), then
    /// another, which needs an interrupt: it sits halted, and would look
    /// at the queues only at its next timer tick.
    ///
    /// A CPU already offered a thread is passed over, so that two
    /// threads made ready one after the other get two CPUs, not the
    /// same one twice. Claiming one is a compare-and-swap of its
    /// `reschedule`, so two CPUs offering at once claim two.
    ///
    /// If no allowed CPU idles, the thread may still take one from a
    /// less important thread: the allowed CPU running the least
    /// important one, this CPU first among equals (no interrupt). If
    /// none is less important, nothing is done: it waits for a slice to
    /// end, as it always did.
    ///
    /// Without `ask` nothing is changed: it says where to queue the
    /// thread. With it, after the thread is queued, the answer may
    /// differ - another CPU may have claimed that one meanwhile - and
    /// the CPU asked takes the thread from whichever queue it is in.
    fn offer_from(&self, offered: u64, affinity: CpuSet, cpu: usize, last: usize, ask: bool) -> Option<usize> {
        self.offer(offered, affinity, cpu, last, ask, true)
    }

    /// `offer_from`, and whether a CPU running somebody less important
    /// may be asked too (`victims`) - or only an idling one.
    fn offer(&self, offered: u64, affinity: CpuSet, cpu: usize, last: usize, ask: bool, victims: bool) -> Option<usize> {
        let count = self.cpu_count();
        let allowed = |c: usize| c < count && affinity.contains(c) && !self.cpus[c].offline.load(SeqCst);
        let claim = |c: usize| {
            let this = &self.cpus[c];
            allowed(c)
                && this.idling.load(SeqCst)
                && if ask {
                    this.reschedule.compare_exchange(false, true, SeqCst, SeqCst).is_ok()
                } else {
                    !this.reschedule.load(SeqCst)
                }
        };
        // An idle CPU whose whole core idles first (K256) - or, saving
        // energy (K257), one whose core is already awake - then any:
        // with no hyper-threads the first pass takes every idle CPU, and
        // the second finds none. Packing needs cores of more than one
        // CPU: without them every core "idles", and packing would skip
        // every idle CPU in the only pass (sched-29's bug).
        let smt = self.smt.load(SeqCst);
        let pack = smt && self.saving.load(SeqCst);
        // On a hybrid CPU (K255): first only the idle CPUs of the tier
        // the thread wants - a little (efficiency) core for a background
        // thread, a prime (performance) core for any other - then a mid
        // core, on a chip of three tiers; then every idle CPU, as
        // before. A background thread then leaves the fast cores to work
        // someone waits for, and that work starts on a fast core when one
        // idles. A tier no CPU has is skipped, so two tiers make the two
        // passes of before. Not hybrid: one pass, the old one. The
        // tier's pass is the outermost (full-1220, as MaK-WSL's mail 388
        // asked): within it, the shallowest idle state first.
        let wants_little = level_of_key(offered) == BACKGROUND;
        let wanted = if wants_little { Tier::Little } else { Tier::Prime };
        let present = self.tiers.load(SeqCst);
        let passes = [Some(wanted), Some(Tier::Mid), None];
        let kinds: &[Option<Tier>] = if self.hybrid.load(SeqCst) { &passes } else { &[None] };
        for &kind in kinds.iter().filter(|kind| kind.is_none_or(|tier| present & 1 << tier as u8 != 0)) {
            for first in [true, false] {
                // Then, on a NUMA machine, the CPUs on the node where the
                // thread last ran - its memory's (K256) - before the rest.
                let near = self.numa.load(SeqCst).then(|| self.cpus[last.min(MAX_CPUS - 1)].node.load(SeqCst));
                // With a SLIT (slit-1), when none of those idles, the
                // CPUs of the other nodes nearest first - only if `near`
                // has a list (`set_nearer`): otherwise `nodes` is `near`
                // alone and the order is the old one.
                let ladder = near.filter(|&node| node < MAX_NODES && self.ladders.load(SeqCst));
                let rest = || {
                    let nodes = core::iter::once(near).chain((0..MAX_NODES).map_while(move |rank| ladder.and_then(|node| self.nearer(node, rank)).map(Some)));
                    nodes
                        .flat_map(move |node| (0..count).map(move |n| (cpu + n) % count).filter(move |&c| node.is_some_and(|node| self.cpus[c].node.load(SeqCst) == node)))
                        .chain((0..count).map(|n| (cpu + n) % count))
                };
                // Passed over in this pass: a CPU whose core is not the
                // pass's (K256, K257), or not of the kind wanted (K255).
                let passed = |c: usize| {
                    (first && self.core_idles(c, count) == pack)
                        || kind.is_some_and(|tier| c >= count || self.cpus[c].tier.load(SeqCst) != tier as u8)
                };
                // `last` is guarded as above (`node`): any number may come.
                let exit = |c: usize| self.cpus[c.min(MAX_CPUS - 1)].idle_exit_us.load(SeqCst);
                // This CPU, then the thread's last (K101), whatever their
                // state - then the rest, the shallowest idle state first
                // (K157, idle-depth-1): the woken thread starts sooner, and a
                // CPU deep asleep stays so. The least exit latency among
                // them is found first; if all are alike (no table, as in
                // QEMU), one pass in the old order. No CPU has ever said a
                // depth (`depths`): all alike, without looking (K258).
                let (shallow, deep) = if self.depths.load(SeqCst) {
                    rest()
                        .filter(|&c| !passed(c) && allowed(c) && self.cpus[c].idling.load(SeqCst))
                        .map(exit)
                        .fold((u32::MAX, 0), |(low, high), e| (low.min(e), high.max(e)))
                } else {
                    (u32::MAX, 0)
                };
                let bounds: &[u32] = if shallow < deep { &[shallow, u32::MAX] } else { &[u32::MAX] };
                let order = [cpu, last]
                    .into_iter()
                    .map(|c| (c, u32::MAX))
                    .chain(bounds.iter().flat_map(|&bound| rest().map(move |c| (c, bound))));
                for (c, bound) in order {
                    if passed(c) || exit(c) > bound {
                        continue;
                    }
                    if claim(c) {
                        if ask && c != cpu {
                            self.pokes.insert(c);
                        }
                        return Some(c);
                    }
                }
                if !smt {
                    break;
                }
            }
        }
        if !victims {
            return None;
        }
        let mut victim: Option<(usize, u64)> = None;
        for c in (0..count).map(|n| (cpu + n) % count) {
            let this = &self.cpus[c];
            if !allowed(c) || this.idling.load(SeqCst) || this.reschedule.load(SeqCst) {
                continue;
            }
            // By key (K99): a more important class or real-time
            // priority - or, fair against fair, an earlier deadline
            // (EEVDF's wake-up preemption: a thread woken owed time
            // gets it now, not after another's slice).
            let theirs = this.running_key.load(SeqCst);
            if theirs > offered && victim.is_none_or(|(_, worst)| theirs > worst) {
                victim = Some((c, theirs));
            }
        }
        let (chosen, _) = victim?;
        if ask {
            self.ask(chosen, cpu);
        }
        Some(chosen)
    }

    /// Ends the sleep or block of `rec`, its settings held. If it has not
    /// left its CPU yet it stays there, running; otherwise it is queued.
    fn make_runnable(&self, rec: &Arc<Rec>, settings: &Settings, cpu: usize, sync: bool) {
        rec.count_wake();
        if rec.kind.load(SeqCst) == SLEEPING {
            self.cpus[settings.asleep_on].sleepers.lock().remove(&(settings.until, rec.id));
        }
        loop {
            let on = rec.rq.load(SeqCst);
            if on == NOWHERE {
                rec.set_kind(RUNNABLE);
                self.place(rec, settings.priority);
                if sync && self.enqueue_sync(rec, settings, cpu) {
                    return;
                }
                self.enqueue(rec, settings, cpu);
                return;
            }
            // Still on CPU `on` (a waiting thread is never queued): if it
            // still is under that CPU's lock, it stays. Its `pick_next`
            // then finds it runnable, with no reason to leave.
            let _guard = self.cpus[on].local.lock();
            if rec.rq.load(SeqCst) == on {
                rec.set_kind(RUNNABLE);
                return;
            }
        }
    }

    /// Wakes a blocked or sleeping thread. False if it was neither.
    /// `cpu` is the CPU this is called on.
    pub fn wake(&self, id: ThreadId, cpu: usize) -> bool {
        self.rec(id).is_some_and(|rec| self.wake_rec(&rec, cpu))
    }

    /// The running thread's waker: its record, taken from `cpu` itself,
    /// with no look-up in the directory. Only `cpu` changes its current
    /// thread, so this is the caller - with interrupts off.
    pub fn current_waker(&self, cpu: usize) -> Waker {
        Waker(self.current_rec(cpu))
    }

    /// `wake`, by the thread's waker: no look-up in the directory, the
    /// one lock every CPU's wake-ups shared (K194). A waker kept after
    /// its thread was removed wakes nothing: the thread has exited.
    pub fn wake_by(&self, waker: &Waker, cpu: usize) -> bool {
        self.wake_rec(&waker.0, cpu)
    }

    /// Whether a sync wake-up of `waker`'s thread onto `cpu`, lending it
    /// nothing (ipc-direct-1, `WaitQueue::wake_all_placed`: a port's
    /// waiter, a pipe's reader), may wait in `cpu`'s queue for its waker
    /// to wait: not if it is more important than the thread running there
    /// - queued, a sync wake-up asks nobody to choose, where a plain one
    /// asks for a CPU at once (Linux, too, checks a WF_SYNC wake-up for
    /// preemption) - nor if a thread more important than it waits in
    /// `cpu`'s queue already: when the waker waits, the CPU would run that
    /// one, the woken thread left behind it, offered to no idle CPU until
    /// its release. By level (realtime levels, fair, background), as `cpu`
    /// publishes them, read without its lock: a stale read makes one
    /// wake-up plain where sync would have done, or the other way, never
    /// a thread lost.
    ///
    /// `strict`: for a call's request (released at the end of the call,
    /// RELEASE_NOW) - nothing of its own level queued either: every fair
    /// thread is one level, and the CPU may choose a queued fair thread
    /// before it, its caller waiting the while. But it may be more
    /// important than its waker: the caller waits within this very call,
    /// a few microseconds, and then this CPU chooses it first - a
    /// watched service (fs, at -3) called by a fair program. Refused
    /// that, every request to such a server went across CPUs, and
    /// small_stat stayed where it was (ipc-direct-1's second round). A
    /// held wake-up (RELEASE_HELD) waits for a waker that goes on, up to
    /// 10 us: an equal one ahead of it is let be, a more important one
    /// is not held.
    pub fn sync_fits(&self, waker: &Waker, cpu: usize, strict: bool) -> bool {
        if cpu >= self.cpu_count() {
            return false;
        }
        let mine = level(waker.0.settings.lock().priority);
        let running = level(self.cpus[cpu].priority.load(SeqCst));
        let head = self.cpus[cpu].head.load(SeqCst);
        (strict || mine >= running) && (head == EMPTY || level_of_key(head) > mine || (!strict && level_of_key(head) == mine))
    }

    /// `wake_by` for a waker that is about to wait (K192): a call's
    /// request, whose caller waits for the answer next. The woken thread
    /// is queued on the waker's own CPU, and no other CPU is interrupted
    /// for it: when the waker waits, this CPU runs it - on the same
    /// cache, with no interrupt from one CPU to another (25-56 us each
    /// under nested KVM, entry 181). Linux calls this a sync wake-up and
    /// "wake-affine". A waker that does not wait after all - the answer
    /// was there already - hands it on at the end of its system call
    /// (`sync_release`), so the thread waits no slice behind it.
    /// Whether `waker`'s thread is the sync wake-up `cpu` keeps, not yet
    /// released, and still runnable - so that waking it would do nothing
    /// (`wake_rec_with`, read under the same lock) - (ipc-direct-1: a
    /// pipe's second write to a reader already held for it keeps the
    /// hold, `WaitQueue::wake_all_placed`). The record stays kept after
    /// its thread ran: one that has waited again since is not kept, and
    /// is woken. No wake-up is lost to a thread that waits just after the
    /// look (rule 2): it says it waits, under the same lock, before it
    /// looks at what it waits for - which the waker changed before.
    pub fn sync_keeps(&self, waker: &Waker, cpu: usize) -> bool {
        if cpu >= self.cpu_count() || !self.cpus[cpu].sync_woken.lock().as_ref().is_some_and(|rec| Arc::ptr_eq(rec, &waker.0)) {
            return false;
        }
        let _settings = waker.0.settings.lock();
        !matches!(waker.0.kind.load(SeqCst), BLOCKED | SLEEPING)
    }

    pub fn wake_by_sync(&self, waker: &Waker, cpu: usize) -> bool {
        self.wake_rec_with(&waker.0, cpu, true)
    }

    fn wake_rec(&self, rec: &Arc<Rec>, cpu: usize) -> bool {
        self.wake_rec_with(rec, cpu, false)
    }

    fn wake_rec_with(&self, rec: &Arc<Rec>, cpu: usize, sync: bool) -> bool {
        #[cfg(test)]
        WAKES_BY_RECORD.with(|n| n.set(n.get() + 1));
        let settings = rec.settings.lock();
        match rec.kind.load(SeqCst) {
            BLOCKED | SLEEPING => {
                self.make_runnable(&rec, &settings, cpu, sync);
                true
            }
            _ => false,
        }
    }

    /// `wake_by_sync` for a waker about to wait in the same system call
    /// (K251, `threads::wake_and_wait`): the thread made runnable, but put
    /// in no queue, so that when the waker waits this CPU switches
    /// straight to it (`hand_over`) rather than queue it here and take it
    /// from the queue a moment later. Held only if it has left its CPU
    /// and may run on `cpu`, an online one; any other is woken as
    /// `wake_by_sync` wakes it.
    ///
    /// A held thread is in no queue, so no other CPU can take it, and no
    /// other waker can wake it - it is runnable already, and a priority
    /// given to it meanwhile goes into its settings, as for any thread in
    /// no queue (`change`). So the waker must hand it over or release it
    /// (`release_held`) - with its own interrupts off from here until
    /// then, so that it is held for a few microseconds at most and never
    /// across a switch of the waker's.
    pub fn hold_by(&self, waker: &Waker, cpu: usize) -> Hold {
        #[cfg(test)]
        WAKES_BY_RECORD.with(|n| n.set(n.get() + 1));
        let rec = &waker.0;
        let settings = rec.settings.lock();
        let kind = rec.kind.load(SeqCst);
        if kind != BLOCKED && kind != SLEEPING {
            return Hold::NotWaiting;
        }
        // Off its CPU (`rq` NOWHERE) stays so: only a waker holding its
        // settings, as this one does, puts a waiting thread anywhere.
        let here = cpu < self.cpu_count() && settings.affinity.contains(cpu) && !self.cpus[cpu].offline.load(SeqCst);
        if !here || rec.rq.load(SeqCst) != NOWHERE {
            self.make_runnable(rec, &settings, cpu, true);
            return Hold::Woken;
        }
        // As `make_runnable`, but no queue.
        if kind == SLEEPING {
            self.cpus[settings.asleep_on].sleepers.lock().remove(&(settings.until, rec.id));
        }
        rec.set_kind(RUNNABLE);
        self.place(rec, settings.priority);
        Hold::Held
    }

    /// The direct switch (K251): the thread on `cpu`, which has said it
    /// will wait, gives the CPU straight to `held` (`hold_by`) - no look
    /// through the queues, and the rest of its slice goes with it, as
    /// L4's and seL4's IPC donate theirs: a client and its server take
    /// one slice's turn between them, not a fresh one at every message.
    ///
    /// Only when it is the choice `pick_next` would make: nothing in this
    /// CPU's queue that may run here, nor published at the head of
    /// another's, as important as the held thread or more (by key, as
    /// `choose` compares them - a queued equal joined first, and comes
    /// first). And only while the leaving thread still waits (a wake-up
    /// since it said so keeps it here, as `pick_next` would), the held
    /// thread may still run here, and this CPU is online. Otherwise None,
    /// with nothing changed: the caller then releases the held thread
    /// (`release_held`) and chooses as ever.
    ///
    /// `ran`: as `pick_next_charging`'s, counted only if the switch is
    /// made - the caller's choice that follows counts it otherwise.
    pub fn hand_over(&self, cpu: usize, held: &Waker, ran: Option<u64>) -> Option<(Switch, usize, usize)> {
        let to = &held.0;
        // Its settings first, then this CPU's lock: the order of "Locks".
        let settings = to.settings.lock();
        let this = &self.cpus[cpu];
        let mut guard = this.local.lock();
        let l = local(&mut guard);
        let from = l.current.clone();
        let still_held = to.kind.load(SeqCst) == RUNNABLE && to.rq.load(SeqCst) == NOWHERE;
        if !still_held
            || !settings.affinity.contains(cpu)
            || from.idle
            || Arc::ptr_eq(&from, to)
            || from.kind.load(SeqCst) == RUNNABLE
            || this.offline.load(SeqCst)
        {
            return None;
        }
        let offered = self.offer_key(to, settings.priority);
        if l.queue.best_for(cpu, offered).is_some() {
            return None;
        }
        // Another queue's head is read as `choose` reads it, without its
        // lock: whether it may run here is not known, so any earlier key
        // sends this to the full choice, which looks.
        let count = self.cpu_count();
        if self.queued.get().iter().any(|c| c != cpu && c < count && self.cpus[c].head.load(SeqCst) < offered) {
            return None;
        }
        if let Some(ns) = ran {
            self.account_locked(cpu, l, ns);
        }
        // Chosen: what a request to choose asked for (`pick_next_as`).
        this.reschedule.store(false, SeqCst);
        this.spread.store(false, SeqCst);
        let left = l.slice_left;
        let switch = self.switch_to(cpu, l, to.clone(), settings.priority, settings.affinity);
        l.slice_left = left.max(1);
        from.rq.store(NOWHERE, SeqCst);
        switch.map(|s| (s, from.handle, to.handle))
    }

    /// A held thread (`hold_by`) that its waker did not switch to - it
    /// did not wait after all, or something more important was ready:
    /// queued now as `wake_by_sync` would have queued it when it was
    /// woken, on `cpu` if it may run there, offered to nobody (its
    /// waker's system call releases it, `sync_release`, as it would
    /// have), or else as any woken thread. False if it was not held.
    pub fn release_held(&self, held: &Waker, cpu: usize) -> bool {
        let rec = &held.0;
        let settings = rec.settings.lock();
        let still_held = rec.kind.load(SeqCst) == RUNNABLE && rec.rq.load(SeqCst) == NOWHERE;
        debug_assert!(still_held, "a held thread was moved by somebody else");
        if !still_held {
            return false;
        }
        if !self.enqueue_sync(rec, &settings, cpu) {
            self.enqueue(rec, &settings, cpu);
        }
        true
    }

    fn current_rec(&self, cpu: usize) -> Arc<Rec> {
        local(&mut self.cpus[cpu].local.lock()).current.clone()
    }

    /// Says that the thread on `cpu` will leave it at the next
    /// `pick_next`, into `state` (Sleeping, Blocked or Exited). Until
    /// then it is still there, and can still be woken. Called by that
    /// thread itself.
    pub fn suspend_current(&self, cpu: usize, state: State) {
        self.suspend_current_waker(cpu, state);
    }

    /// `suspend_current`, and the thread's waker, for the wait queue it
    /// waits in (K251, `threads::wake_and_wait`): one look at this CPU's
    /// lock for both, where `current_waker` and `suspend_current` took it
    /// once each.
    pub fn suspend_current_waker(&self, cpu: usize, state: State) -> Waker {
        let rec = self.current_rec(cpu);
        // The idle thread is what runs when nothing else can, so it can
        // never wait for anything: pick_next would simply choose it again.
        assert!(!rec.idle, "the idle thread cannot sleep, block or exit");
        let mut settings = rec.settings.lock();
        settings.last = cpu;
        // Said "sleep" already and not yet left (then, say, killed: now
        // Exited): the old sleep's entry goes, or a tick would find it.
        if rec.kind.load(SeqCst) == SLEEPING {
            self.cpus[settings.asleep_on].sleepers.lock().remove(&(settings.until, rec.id));
        }
        let kind = match state {
            State::Sleeping(until) => {
                settings.until = until;
                settings.asleep_on = cpu;
                self.cpus[cpu].sleepers.lock().insert((until, rec.id), rec.clone());
                SLEEPING
            }
            State::Blocked => BLOCKED,
            State::Exited => EXITED,
            _ => panic!("suspend into {state:?}"),
        };
        rec.set_kind(kind);
        drop(settings);
        Waker(rec)
    }

    /// Takes back a `suspend_current` into Sleeping or Blocked: the
    /// thread looked again and found it has nothing to wait for. (Not
    /// Exited: that cannot be taken back.)
    pub fn resume_current(&self, cpu: usize) {
        let rec = self.current_rec(cpu);
        let settings = rec.settings.lock();
        match rec.kind.load(SeqCst) {
            SLEEPING => {
                self.cpus[settings.asleep_on].sleepers.lock().remove(&(settings.until, rec.id));
                rec.set_kind(RUNNABLE);
            }
            BLOCKED => rec.set_kind(RUNNABLE),
            _ => {}
        }
    }

    /// Chooses who runs next on `cpu`. The current thread, if still
    /// running, goes to the back of the queue (unless it is the idle
    /// thread). Returns the switch to make, or None to keep running the
    /// current thread.
    pub fn pick_next(&self, cpu: usize) -> Option<Switch> {
        self.pick_next_with_handles(cpu).map(|(switch, _, _)| switch)
    }

    /// `pick_next`, with the mechanism's handles of the two threads.
    pub fn pick_next_with_handles(&self, cpu: usize) -> Option<(Switch, usize, usize)> {
        self.pick_next_as(cpu, false, None)
    }

    /// `pick_next` for a thread that yields: it goes to the back of its
    /// level's queue (the rules at the top), so any waiting thread of
    /// its level or a more important one takes the CPU. A fair thread
    /// does not keep it for an earlier deadline, as it does at a tick
    /// (`bound`): it asked to give it up. (Linux's EEVDF does the same
    /// by moving a yielding task's deadline a slice on.) Its virtual
    /// time is not changed: the next choice is as fair as before.
    pub fn pick_next_yielding(&self, cpu: usize) -> Option<(Switch, usize, usize)> {
        self.pick_next_as(cpu, true, None)
    }

    /// As `pick_next_with_handles` (or `_yielding`), the running thread's
    /// `ran` nanoseconds counted first, as `account` counts them - under
    /// the lock taken to choose, not a lock of their own just before
    /// (K254, sched-34: the switch's two lock round trips made one).
    pub fn pick_next_charging(&self, cpu: usize, yielding: bool, ran: Option<u64>) -> Option<(Switch, usize, usize)> {
        self.pick_next_as(cpu, yielding, ran)
    }

    fn pick_next_as(&self, cpu: usize, yielding: bool, ran: Option<u64>) -> Option<(Switch, usize, usize)> {
        let this = &self.cpus[cpu];
        let mut guard = this.local.lock();
        let l = local(&mut guard);
        if let Some(ns) = ran {
            self.account_locked(cpu, l, ns);
        }
        // Choosing is what a request to choose asks for. Left set, it
        // would follow the CPU into idling and read there as an offer
        // nobody made.
        this.reschedule.store(false, SeqCst);
        if this.offline.load(SeqCst) {
            return self.leave_cpu(cpu, guard);
        }
        let from = l.current.clone();
        let still_running = from.kind.load(SeqCst) == RUNNABLE;
        // A running thread may stay only on a CPU it is allowed - and,
        // asked at its slice's end to spread (smt-spread-1, K256), not
        // while its sibling is busy and a whole core is free: looked at
        // again here, under this CPU's lock, as the tick's look may be
        // stale. Not staying, it is requeued below and offered on, and
        // `offer`'s first pass passes over this half-busy core for the
        // free one.
        let (mine, my_affinity) = (l.priority, l.affinity);
        let spread = this.spread.swap(false, SeqCst);
        let may_stay = still_running && my_affinity.contains(cpu) && !(spread && !from.idle && self.spread_wanted(cpu, my_affinity));

        // The best waiting thread - unless the one running comes before
        // it (`bound`: a more important class or priority, or a fair
        // thread with the earlier deadline), and keeps the CPU.
        let bound = match (may_stay && !from.idle, yielding) {
            (false, _) => ANYONE,
            (true, false) => self.bound(cpu, l),
            // Yielding: the end of its own level, whatever its deadline.
            (true, true) => key(level(l.priority), PLACE),
        };
        let (mut chosen, mut missed) = self.choose(cpu, l, bound);
        if chosen.is_none() && !may_stay && !from.idle {
            // The host tests widen the race this closes (see `race_window`).
            race_window("before idling");
            // About to idle: say so, then look once more ("Nobody sleeps
            // with work waiting").
            this.idling.store(true, SeqCst);
            this.priority.store(IDLE_PRIORITY, SeqCst);
            fence(SeqCst);
            (chosen, missed) = self.choose(cpu, l, ANYONE);
        }
        if chosen.is_none() && missed {
            // Work in a queue whose lock was busy: look again soon.
            this.reschedule.store(true, SeqCst);
        }
        let Some((to, priority, affinity, own)) = chosen else {
            if may_stay {
                l.slice_left = SLICE;
                self.publish_current(cpu, l);
                return None; // nobody else may have the CPU
            }
            let idle = l.idle.clone();
            let switch = self.switch_to(cpu, l, idle, IDLE_PRIORITY, ANY);
            if still_running && !from.idle {
                // No longer allowed here, or spreading to a free core
                // (smt-spread-1): back in a queue, for a CPU it may run
                // on.
                self.requeue(cpu, l, from.clone(), mine, my_affinity);
            } else if !from.idle {
                from.rq.store(NOWHERE, SeqCst);
            }
            return switch.map(|s| (s, from.handle, l.current.handle));
        };
        let to_handle = to.handle;
        // Taken from this CPU's queue: published now - unless the thread
        // that gave way goes back into it below, whose `push` publishes
        // the queue as it ends up (k252-wake-2). Until then, under this
        // lock, other CPUs see it as it was: a thread there that is not,
        // which they look for under the lock and do not find - never a
        // queue that seems empty with a thread in it.
        let requeue = still_running && !from.idle;
        if own && !requeue {
            self.publish(cpu, &l.queue);
        }
        // The switch comes first: `from` is on no CPU from here on, and
        // only then may it be queued.
        let switch = self.switch_to(cpu, l, to, priority, affinity);
        // Leaving idle with others still waiting here (K252): this CPU
        // was claimed for one of them while it idled, then took another -
        // woken here, or more important - before it answered. Claimed, it
        // was passed over by every other offer, so the one left would wait
        // a whole slice behind the one taken while a CPU stood idle (round
        // 39 of vconsole-1's measurements: the woken `sh` behind `shell`).
        // The first left is offered on, to an idling CPU only - which
        // takes it from this queue. Only when leaving idle: a busy CPU's
        // every switch does not look.
        //
        // This relies on `switch_to` above having run first: its
        // `publish_current` cleared this CPU's `idling` (its current is no
        // longer the idle thread), so `offer`, whose search starts at
        // `cpu` itself, cannot claim this CPU and quietly ask nobody
        // (TheJat-WSL's review, mailbox 284). Moved above the switch, it
        // would.
        if from.idle {
            if let Some((offered, affinity)) = l.queue.first() {
                self.offer(offered, affinity, cpu, cpu, true, false);
            }
        }
        if still_running {
            if !from.idle && self.packs(&l.current) {
                // It gave way to a short waker packed here (K257): it
                // waits here for that moment's work, rather than wake a
                // sleeping CPU - which would undo the packing. This CPU
                // is busy, so it is not left behind an idle one unasked.
                self.push(cpu, l, from.clone(), mine, my_affinity);
            } else if !from.idle {
                // It gave way on this CPU; another may be idling, or
                // running someone less important.
                self.requeue(cpu, l, from.clone(), mine, my_affinity);
            }
        } else {
            from.rq.store(NOWHERE, SeqCst);
        }
        switch.map(|s| (s, from.handle, to_handle))
    }

    /// An offline CPU chooses (K256): its idle thread, always. A thread
    /// still running here goes to another CPU's queue - put there after
    /// this CPU's lock is let go, as a thread woken is, since the lock
    /// order puts its settings first. Its `leaving` flag (the
    /// mechanism's, set before this) keeps whoever takes it from loading
    /// it before this CPU has saved it.
    fn leave_cpu(&self, cpu: usize, mut guard: Guard<'_>) -> Option<(Switch, usize, usize)> {
        let l = local(&mut guard);
        let from = l.current.clone();
        if from.idle {
            return None;
        }
        let idle = l.idle.clone();
        let switch = self.switch_to(cpu, l, idle, IDLE_PRIORITY, ANY);
        let to = l.current.handle;
        from.rq.store(NOWHERE, SeqCst);
        drop(guard);
        let settings = from.settings.lock();
        // Still runnable, and in no queue (nobody else queues a running
        // thread): queued as it gave way, its virtual time as it was.
        if from.kind.load(SeqCst) == RUNNABLE && from.rq.load(SeqCst) == NOWHERE {
            self.enqueue(&from, &settings, cpu);
        }
        switch.map(|s| (s, from.handle, to))
    }

    /// The CPUs online now (K256).
    pub fn online(&self) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for c in (0..self.cpu_count()).filter(|&c| !self.cpus[c].offline.load(SeqCst)) {
            set.insert(c);
        }
        set
    }

    pub fn is_offline(&self, cpu: usize) -> bool {
        cpu < self.cpu_count() && self.cpus[cpu].offline.load(SeqCst)
    }

    /// `affinity`, if it names a CPU online; else every CPU online, as
    /// Linux does when a thread's last CPU goes ("no longer affine"): a
    /// thread is never left with nowhere to run. Only for a race with
    /// `offline`, which refuses a CPU some thread needs (K256).
    fn keep_runnable(&self, affinity: CpuSet) -> CpuSet {
        let online = self.online();
        if affinity.intersection(&online).is_empty() {
            online
        } else {
            affinity
        }
    }

    /// Takes `cpu` offline (K256): from now on it is offered no thread
    /// and queued none; what waits in its queue is put in others'; the
    /// thread running on it leaves at its next choice, which it is asked
    /// to make (`take_pokes` says whom to interrupt). The mechanism then
    /// sees it idle (`idling`) before it stops its interrupts.
    ///
    /// Refused: CPU 0 (it keeps the time, and wakes every CPU's
    /// sleepers - `wake_sleepers` - so those on `cpu` are still woken),
    /// a CPU that is not there or is offline already, and a CPU that
    /// some thread may run on alone: the caller must widen its affinity
    /// first, rather than have it changed behind its back.
    pub fn offline(&self, cpu: usize, from: usize) -> Result<(), Offline> {
        if cpu == 0 {
            return Err(Offline::KeepsTime);
        }
        if cpu >= self.cpu_count() {
            return Err(Offline::NoSuchCpu);
        }
        let others = self.online().without(cpu);
        // The directory's lock let go before any settings' are taken.
        let threads: Vec<Arc<Rec>> = self.threads.lock().values().filter(|rec| !rec.idle).cloned().collect();
        let pinned = threads.iter().find_map(|rec| {
            let settings = rec.settings.lock();
            (rec.kind.load(SeqCst) != EXITED && settings.affinity.intersection(&others).is_empty()).then_some(rec.id)
        });
        if let Some(id) = pinned {
            return Err(Offline::Pinned(id));
        }
        let drained: Vec<Arc<Rec>> = {
            let mut guard = self.cpus[cpu].local.lock();
            if self.cpus[cpu].offline.swap(true, SeqCst) {
                return Err(Offline::Already);
            }
            let l = local(&mut guard);
            let mut drained = Vec::new();
            while let Some(entry) = l.queue.take_any() {
                entry.rec.rq.store(NOWHERE, SeqCst);
                drained.push(entry.rec);
            }
            self.publish(cpu, &l.queue);
            drained
        };
        // A thread whose affinity was set between the look above and the
        // flag: kept runnable all the same (`keep_runnable`, read after
        // the flag by every setter).
        let stragglers: Vec<Arc<Rec>> = self.threads.lock().values().filter(|rec| !rec.idle).cloned().collect();
        for rec in stragglers {
            let mut settings = rec.settings.lock();
            settings.affinity = self.keep_runnable(settings.affinity);
        }
        // The drained threads, each into an online CPU's queue - their
        // settings first, as the lock order asks.
        for rec in drained {
            let settings = rec.settings.lock();
            if rec.kind.load(SeqCst) == RUNNABLE && rec.rq.load(SeqCst) == NOWHERE {
                self.enqueue(&rec, &settings, from);
            }
        }
        if self.cpus[cpu].current.load(SeqCst) != self.cpus[cpu].idle.load(SeqCst) {
            self.ask(cpu, from);
        }
        Ok(())
    }

    /// Brings `cpu` back (K256): offered threads again from now on.
    /// Threads that were kept runnable elsewhere keep the affinity they
    /// were given; nothing else changes.
    pub fn bring_online(&self, cpu: usize) -> bool {
        if cpu == 0 || cpu >= self.cpu_count() {
            return false;
        }
        let _guard = self.cpus[cpu].local.lock();
        let was = self.cpus[cpu].offline.swap(false, SeqCst);
        // Work waiting anywhere: it may take some at once.
        if was && (0..self.cpu_count()).any(|c| self.cpus[c].head.load(SeqCst) != EMPTY) {
            self.cpus[cpu].reschedule.store(true, SeqCst);
            self.pokes.insert(cpu);
        }
        was
    }

    /// The thread `cpu` should take: the most important it may run, no
    /// less important than `max`, of those the one that joined first,
    /// from its own queue or any other. Taken out of its queue, and
    /// `rq` set to `cpu`. Also whether a queue was passed over because
    /// its lock was busy.
    ///
    /// Another queue is judged by its published key until it has been
    /// looked into, and by what was found there after: its first thread
    /// may be one this CPU may not run, and then what it has for this CPU
    /// is further back - possibly behind another queue's first (the bug
    /// this way of looking fixes: journal entry 153, bug 2). A queue is
    /// taken from only when what it has for this CPU beats every other
    /// queue's, as far as is known; otherwise the next is looked into,
    /// and a queue seen and let go is locked again only if it is then
    /// the best. Each queue is looked into once, so this ends - in a few
    /// rounds more if other CPUs change the queues meanwhile; after
    /// 2 rounds per CPU it takes its own best rather than go on, and
    /// says so (`missed`), so that it chooses again soon.
    ///
    /// Of queues with equal keys, the one on the nearest NUMA node when
    /// ACPI's SLIT gave the distances (`closer`), else the lowest CPU.
    ///
    /// The thread's last field says whether it was taken from this CPU's
    /// own queue: if so, that queue is not yet published - the caller
    /// must, before it lets the lock go (`publish`).
    fn choose(&self, cpu: usize, l: &mut Local, bound: u64) -> (Option<(Arc<Rec>, Priority, CpuSet, bool)>, bool) {
        let count = self.cpu_count();
        // What each other queue has for this CPU, once looked into.
        let mut seen = Seen::new();
        let mut missed = false;
        let judged = |seen: &Seen, c: usize| {
            if let Some(key) = seen.get(c) {
                return key;
            }
            let head = self.cpus[c].head.load(SeqCst);
            if head <= bound { head } else { EMPTY }
        };
        // Among queues whose best for this CPU is equal - the same key,
        // which only fair threads of the same virtual deadline share
        // (the other levels number their threads in order) - the one on
        // the nearest NUMA node (slit-balance-1, K256), as `offer` does
        // for a woken thread: its memory is the least far from here.
        // Asked only on a tie, so the common path loads nothing more;
        // without a SLIT (or with two nodes, or one: `ladders` false)
        // never closer, so ties go by CPU order as before.
        let closer = |a: usize, b: usize| self.closer(cpu, a, b);
        // This CPU's own best, looked at once (sched-31, K252): its queue
        // is under the lock held throughout and nothing below changes it
        // - a thread is taken from another queue and returned at once, or
        // from this one after the loop - so neither each round nor the
        // end needs to look again. It was looked at in every round and
        // once more at the end: two looks per switch at least.
        let own = l.queue.best_for(cpu, bound);
        let own_key = own.map_or(EMPTY, |place| l.queue.key_at(place));
        let mut rounds = 0;
        loop {
            rounds += 1;
            if rounds > 2 * count + 2 {
                missed = true; // queues changing under it: look again soon
                break;
            }
            // The queues worth judging (K258, scale-2): those with a
            // thread waiting now, and those already looked into this
            // time, whose finding stands. A queue not named is EMPTY, as
            // its `head` would have said: `queued` follows it.
            let mut worth = self.queued.get();
            for c in seen.looked.iter() {
                worth.insert(c);
            }
            let mut other: Option<(usize, u64)> = None;
            for c in worth.iter().filter(|&c| c != cpu && c < count) {
                let key = judged(&seen, c);
                if key < own_key && other.is_none_or(|(o, best)| key < best || (key == best && closer(c, o))) {
                    other = Some((c, key));
                }
            }
            let Some((c, _)) = other else { break };
            let Some(mut guard) = self.lock_second(cpu, c) else {
                missed = true;
                seen.set(c, EMPTY); // busy: passed over this time
                continue;
            };
            let theirs = local(&mut guard);
            let found = theirs.queue.best_for(cpu, bound);
            let key = found.map_or(EMPTY, |place| theirs.queue.key_at(place));
            seen.set(c, key);
            // Beaten by a lower key - or an equal one nearer (`closer`),
            // which would have been looked into first.
            let beaten = key >= own_key
                || worth.iter().any(|o| {
                    // (`key` is below EMPTY here: below `own_key`.)
                    let other_key = if o != cpu && o != c && o < count { judged(&seen, o) } else { EMPTY };
                    other_key < key || (other_key == key && closer(o, c))
                });
            if let (Some(place), false) = (found, beaten) {
                let (entry, priority) = theirs.queue.take(place);
                self.publish(c, &theirs.queue);
                entry.rec.rq.store(cpu, SeqCst); // both locks held
                return (Some((entry.rec, priority, entry.affinity, false)), missed);
            }
        }
        // Not published here (k252-wake-2): the caller does, once it is
        // done with this queue under the lock still held - a thread that
        // gave way is put back in it straight after (`requeue`), and two
        // publishes were twice the stores other CPUs then missed on.
        let taken = own.map(|place| {
            let (entry, priority) = l.queue.take(place);
            (entry.rec, priority, entry.affinity, true)
        });
        (taken, missed)
    }

    /// Whether CPU `a`'s NUMA node is nearer CPU `cpu`'s than CPU `b`'s
    /// is (slit-balance-1, K256): `cpu`'s own node first, then the nodes
    /// of its `nearer` list in turn, then any other, all as far. Never,
    /// without a SLIT's lists (`ladders` false) or for a node past the
    /// table: `choose` then breaks ties by CPU order, as before.
    fn closer(&self, cpu: usize, a: usize, b: usize) -> bool {
        if !self.ladders.load(SeqCst) {
            return false;
        }
        let from = self.cpus[cpu].node.load(SeqCst);
        if from >= MAX_NODES {
            return false;
        }
        let rank = |c: usize| self.rank(from, self.cpus[c].node.load(SeqCst));
        rank(a) < rank(b)
    }

    /// How near node `node` is to node `from` (below MAX_NODES): 0 for
    /// `from` itself, 1 up for the nodes of its `nearer` list in turn,
    /// MAX_NODES for any other - one load of `ranks` (slit-balance-2),
    /// not a scan of the list for each queue `closer` compares.
    fn rank(&self, from: usize, node: usize) -> usize {
        if node == from {
            return 0;
        }
        self.ranks[from].get(node).map_or(MAX_NODES, |r| usize::from(r.load(SeqCst)))
    }

    /// CPU `other`'s lock, taken while `held`'s is held: waited for if
    /// `other` is the higher number, else only tried (see "Locks").
    fn lock_second(&self, held: usize, other: usize) -> Option<Guard<'_>> {
        let lock = &self.cpus[other].local;
        if other > held {
            return Some(lock.lock());
        }
        for _ in 0..TRIES {
            if let Some(guard) = lock.try_lock() {
                return Some(guard);
            }
            hint::spin_loop();
        }
        None
    }

    /// The thread `from`, which just left `cpu` still runnable, at the
    /// back of `cpu`'s own queue - the one lock held - and offered to an
    /// idling CPU or one running somebody less important, which takes it
    /// from there.
    fn requeue(&self, cpu: usize, l: &mut Local, from: Arc<Rec>, priority: Priority, affinity: CpuSet) {
        let offered = self.offer_key(&from, priority);
        self.push(cpu, l, from, priority, affinity);
        self.offer_from(offered, affinity, cpu, cpu, true);
    }

    fn switch_to(&self, cpu: usize, l: &mut Local, to: Arc<Rec>, priority: Priority, affinity: CpuSet) -> Option<Switch> {
        let from = l.current.id;
        let to_id = to.id;
        // An interactive thread chosen on a CPU coming out of idle: the
        // CPU's speed goes up at once (K157, perf::governor's boost), not
        // after the windows the load rule takes to climb. Chosen, not
        // woken: a woken thread another CPU takes boosts that one.
        // Not for a thread that wakes periodically (the sound services):
        // `perf::governor::Recent`.
        if l.current.idle && i64::from(priority) <= abi::sched::INTERACTIVE {
            crate::perf::GOVERNOR.ask_boost(cpu, to_id);
        }
        to.rq.store(cpu, SeqCst);
        l.current = to;
        l.priority = priority;
        l.affinity = affinity;
        l.slice_left = SLICE;
        self.publish_current(cpu, l);
        (from != to_id).then_some(Switch { from, to: to_id })
    }

    /// Whether `remove` would forget `id` now: exited, and on no CPU and
    /// in no queue. Nothing is changed - the mechanism frees the thread's
    /// stack first and only then forgets it, so that whoever waits for
    /// it to be gone (`join`) finds the stack already back (journal
    /// entry 153, bug 9).
    pub fn removable(&self, id: ThreadId) -> bool {
        self.rec(id).is_some_and(|rec| rec.kind.load(SeqCst) == EXITED && rec.rq.load(SeqCst) == NOWHERE)
    }

    /// Whether an exited thread's stack may be freed now (threads.rs's
    /// `reap`): `removable`, and only then its `leaving` flag clear -
    /// `leaving` reads it (Acquire).
    ///
    /// The order is the point (aa64-stack-slot-1). A running thread's
    /// flag is clear too, before its CPU's `schedule` sets it. Read
    /// first, a clear flag could be that one: the reaper reads it, the
    /// thread's CPU then sets it and switches away (`rq` NOWHERE), and
    /// the reaper's `removable` - a moment later, perhaps after waiting
    /// for that CPU's lock - says yes. The stack was freed while its
    /// CPU was still saving onto it, and handed to the next new thread:
    /// two CPUs on one stack slot (MaK-WSL's aarch64-libmake, round 2).
    ///
    /// Read second, a clear flag can only be the one `switched` clears:
    /// `removable` read `rq` NOWHERE with SeqCst, and the store it read
    /// (`pick_next`, SeqCst) comes after the CPU set the flag (SeqCst)
    /// - so this read sees that store or a later one, and the only later
    /// one is `switched`'s, a Release after the switch saved the thread.
    pub fn reapable(&self, id: ThreadId, leaving: impl FnOnce() -> bool) -> bool {
        self.removable(id) && !leaving()
    }

    /// Forgets an exited thread, once it is off every CPU. Returns
    /// whether it was there to forget.
    pub fn remove(&self, id: ThreadId) -> bool {
        let mut threads = self.threads.lock();
        let Some(rec) = threads.get(&id) else { return false };
        if rec.kind.load(SeqCst) != EXITED || rec.rq.load(SeqCst) != NOWHERE {
            return false;
        }
        threads.remove(&id);
        true
    }

    // ---- for the tests: what is queued, and where --------------------

    /// Every queued thread: CPU 0's queue in its order, then CPU 1's...
    #[cfg(test)]
    fn queued(&self) -> Vec<ThreadId> {
        (0..self.cpu_count()).flat_map(|c| self.queued_on(c)).collect()
    }

    /// A new fair thread `id`, of virtual run time `vruntime`, put
    /// straight into `cpu`'s queue - offered to no CPU - and its key
    /// there: work waiting on a chosen node, for `choose` to find.
    #[cfg(test)]
    fn queue_at(&self, id: ThreadId, cpu: usize, vruntime: u64) -> u64 {
        let rec = Rec::new(id, DEFAULT, ANY, cpu, 0, None);
        rec.vruntime.store(vruntime, SeqCst);
        assert!(self.threads.lock().insert(id, rec.clone()).is_none(), "thread {id} added twice");
        let mut guard = self.cpus[cpu].local.lock();
        let l = local(&mut guard);
        self.push(cpu, l, rec, DEFAULT, ANY);
        l.queue.head()
    }

    #[cfg(test)]
    fn slice_left_on(&self, cpu: usize) -> u64 {
        local(&mut self.cpus[cpu].local.lock()).slice_left
    }

    #[cfg(test)]
    fn queued_on(&self, cpu: usize) -> Vec<ThreadId> {
        local(&mut self.cpus[cpu].local.lock()).queue.ids().collect()
    }

    /// Each CPU's sleepers, in order.
    #[cfg(test)]
    fn sleepers_on(&self, cpu: usize) -> Vec<(u64, ThreadId)> {
        self.cpus[cpu].sleepers.lock().keys().copied().collect()
    }

    /// Whether `id` may run on `cpu`. An idle thread runs only on its
    /// own CPU.
    #[cfg(test)]
    fn allowed(&self, id: ThreadId, cpu: usize) -> bool {
        self.rec(id).is_none_or(|rec| rec.idle || rec.settings.lock().affinity.contains(cpu))
    }

    /// The thread `cpu` would take next: the most important allowed on
    /// it, the longest waiting of those, from any queue.
    #[cfg(test)]
    fn best_for(&self, cpu: usize) -> Option<ThreadId> {
        let mut best: Option<(u64, ThreadId)> = None;
        for c in 0..self.cpu_count() {
            let guard = self.cpus[c].local.lock();
            let queue = &guard.as_ref().unwrap().queue;
            if let Some(place) = queue.best_for(cpu, ANYONE) {
                let candidate = (queue.key_at(place), queue.levels[place.0][place.1].rec.id);
                if best.is_none_or(|b| candidate.0 < b.0) {
                    best = Some(candidate);
                }
            }
        }
        best.map(|(_, id)| id)
    }

    /// Every CPU's lock at once (in order), and everything checked
    /// against everything: each runnable thread that is not an idle one
    /// is on exactly one CPU or queued exactly once, and its `rq` says
    /// where; a thread that waits is nowhere; the sleeper sets hold
    /// exactly the sleepers. For the tests that run CPUs at once: a lost
    /// thread - runnable, yet in no queue and on no CPU - fails here.
    #[cfg(test)]
    fn check_consistent(&self) {
        let count = self.cpu_count();
        let guards: Vec<_> = (0..count).map(|c| self.cpus[c].local.lock()).collect();
        let mut place: BTreeMap<ThreadId, usize> = BTreeMap::new();
        for (c, guard) in guards.iter().enumerate() {
            let l = guard.as_ref().unwrap();
            assert_eq!(self.cpus[c].current.load(SeqCst), l.current.id, "CPU {c} publishes another current");
            assert_eq!(l.current.rq.load(SeqCst), c, "thread {} runs on CPU {c} but its rq says otherwise", l.current.id);
            if !l.current.idle {
                assert!(place.insert(l.current.id, c).is_none(), "thread {} on two CPUs", l.current.id);
                // A thread whose affinity was changed while it ran stays
                // until its CPU chooses again - which it has been asked to.
                let allowed = l.current.settings.lock().affinity.contains(c);
                assert!(allowed || self.cpus[c].reschedule.load(SeqCst), "CPU {c} runs thread {}, not allowed there, and was not asked to choose", l.current.id);
            }
            assert_eq!(self.cpus[c].head.load(SeqCst), l.queue.head(), "CPU {c} publishes an old key");
            assert_eq!(self.queued.contains(c), l.queue.head() != EMPTY, "CPU {c}'s bit in `queued` does not follow its queue (K258)");
            for id in l.queue.ids() {
                assert!(place.insert(id, c).is_none(), "thread {id} in two places");
            }
            for entry in l.queue.levels.iter().flatten() {
                assert_eq!(entry.rec.rq.load(SeqCst), c, "thread {} queued on CPU {c} but its rq says otherwise", entry.rec.id);
                assert_eq!(entry.rec.kind.load(SeqCst), RUNNABLE, "thread {} queued while waiting", entry.rec.id);
            }
        }
        // Nobody sleeps with work waiting: each queued thread has a CPU
        // it may run on that is busy (its slice will end) or has been
        // asked to choose. Not "every idling CPU is asked": an idling CPU
        // offered one thread is passed over for the next (`offer_from`),
        // so a second may wait for that CPU, or for an idle one's tick.
        // A thread whose allowed CPUs all idle, unasked, is the lost
        // wake-up "Nobody sleeps with work waiting" exists to prevent.
        for guard in &guards {
            for entry in guard.as_ref().unwrap().queue.levels.iter().flatten() {
                let served = (0..count).any(|c| {
                    let l = guards[c].as_ref().unwrap();
                    entry.affinity.contains(c) && (!Arc::ptr_eq(&l.current, &l.idle) || self.cpus[c].reschedule.load(SeqCst))
                });
                assert!(served, "thread {} waits, and every CPU it may run on idles unasked", entry.rec.id);
            }
        }
        for (&id, rec) in self.threads.lock().iter() {
            if rec.idle {
                continue;
            }
            match rec.kind.load(SeqCst) {
                RUNNABLE => assert!(place.contains_key(&id), "thread {id} is runnable but in no queue and on no CPU: lost"),
                _ if place.contains_key(&id) => {
                    // Waiting, but not yet left its CPU: allowed only there.
                    let c = place[&id];
                    assert_eq!(guards[c].as_ref().unwrap().current.id, id, "thread {id} waits but is queued");
                }
                _ => assert_eq!(rec.rq.load(SeqCst), NOWHERE, "thread {id} waits but its rq names a CPU"),
            }
            let asleep = (0..count).filter(|&c| self.cpus[c].sleepers.lock().keys().any(|&(_, other)| other == id)).count();
            let sleeping = rec.kind.load(SeqCst) == SLEEPING;
            assert_eq!(asleep, usize::from(sleeping), "thread {id}: sleeping {sleeping}, in {asleep} sleeper sets");
        }
    }

    /// Every thread's number.
    #[cfg(test)]
    fn ids(&self) -> Vec<ThreadId> {
        self.threads.lock().keys().copied().collect()
    }

    /// The queued thread that joined first, in any queue.
    #[cfg(test)]
    fn first_joined(&self) -> Option<ThreadId> {
        let mut first: Option<(u64, ThreadId)> = None;
        for c in 0..self.cpu_count() {
            let guard = self.cpus[c].local.lock();
            for entry in guard.as_ref().unwrap().queue.levels.iter().flatten() {
                if first.is_none_or(|(joined, _)| entry.joined < joined) {
                    first = Some((entry.joined, entry.rec.id));
                }
            }
        }
        first.map(|(_, id)| id)
    }

    #[cfg(test)]
    fn reschedule_of(&self, cpu: usize) -> bool {
        self.cpus[cpu].reschedule.load(SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;

    const IDLE: ThreadId = 0;

    /// Runs `pick_next` and returns who is running afterwards.
    fn next(s: &Scheduler) -> ThreadId {
        s.pick_next(0);
        s.current(0)
    }

    #[test]
    fn idle_runs_when_nothing_else_can() {
        let s = Scheduler::new(IDLE);
        assert_eq!(s.pick_next(0), None);
        assert_eq!(s.current(0), IDLE);
    }

    #[test]
    fn round_robin_in_order_and_idle_never_queued() {
        let s = Scheduler::new(IDLE);
        for id in 1..=3 {
            s.add(id, 0);
        }
        assert!(s.take_reschedule(0), "new work while idle asks for a switch");
        let order: Vec<_> = (0..7).map(|_| next(&s)).collect();
        assert_eq!(order, vec![1, 2, 3, 1, 2, 3, 1]);
    }

    #[test]
    fn a_slice_runs_out_only_when_someone_is_waiting() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        next(&s);
        s.take_reschedule(0);
        for t in 1..=10 {
            s.tick(t, 0);
        }
        assert!(!s.take_reschedule(0), "alone: keeps the CPU");

        s.add(2, 0);
        s.tick(11, 0);
        assert!(!s.take_reschedule(0), "slice not over yet");
        s.tick(12, 0);
        assert!(s.take_reschedule(0), "slice over, 2 is waiting");
        assert_eq!(next(&s), 2);
    }

    #[test]
    fn sleepers_wake_on_their_tick() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        next(&s);
        s.suspend_current(0, State::Sleeping(5));
        assert_eq!(next(&s), IDLE);
        s.take_reschedule(0);

        s.tick(4, 0);
        assert_eq!(s.state(1), Some(State::Sleeping(5)));
        assert!(!s.take_reschedule(0));
        s.tick(5, 0);
        assert_eq!(s.state(1), Some(State::Ready));
        assert!(s.take_reschedule(0), "the idle CPU should switch at once");
        assert_eq!(next(&s), 1);
    }

    /// K223: the dump's reading of a state - the same as `state`'s, but
    /// nothing waited for: a lock held gives "not read", and no Arc is
    /// cloned (nor a look-up counted).
    #[test]
    fn the_dumps_state_waits_for_no_lock() {
        let s = Scheduler::new(IDLE);
        for id in 1..=4 {
            s.add(id, 0);
        }
        assert_eq!(next(&s), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        s.suspend_current(0, State::Sleeping(7_000_000));
        assert_eq!(next(&s), 3);
        s.suspend_current(0, State::Sleeping(u64::MAX));
        assert_eq!(next(&s), 4);
        let lookups = || LOOKUPS.with(|n| n.get());
        let before = lookups();
        assert_eq!(s.state_for_report(1), Reported::Blocked);
        assert_eq!(s.state_for_report(2), Reported::Sleeping(Some(7_000_000)));
        assert_eq!(s.state_for_report(4), Reported::Running(0));
        assert_eq!(s.state_for_report(99), Reported::Unknown);
        assert_eq!(lookups(), before, "the dump's reading looked up (cloned) a record");
        // The texts the dump prints.
        let text = |r: Reported| std::format!("{r}");
        assert_eq!(text(s.state_for_report(2)), "sleeping until 7 ms after boot");
        assert_eq!(text(s.state_for_report(3)), "sleeping, with no time to wake");
        // A wait of "forever" from now: a time just short of the end
        // (a deadline saturated from now), not a time to print.
        assert_eq!(text(Reported::Sleeping(Some(u64::MAX - 1000))), "sleeping, with no time to wake");
        assert_eq!(text(Reported::Sleeping(Some(u64::MAX / 2))), std::format!("sleeping until {} ms after boot", u64::MAX / 2 / 1_000_000));
        assert_eq!(text(s.state_for_report(4)), "running on CPU 0");
        assert_eq!(text(s.state_for_report(1)), "blocked (waiting)");
        // A record's lock held: its time not read, the rest read.
        {
            let rec = s.rec(2).unwrap();
            let _held = rec.settings.lock();
            assert_eq!(s.state_for_report(2), Reported::Sleeping(None));
            assert_eq!(s.state_for_report(1), Reported::Blocked);
        }
        // The directory's lock held (by this CPU, further up): not read,
        // at once.
        {
            let _held = s.threads.lock();
            for id in [1, 2, 4, 99] {
                assert_eq!(s.state_for_report(id), Reported::Busy);
            }
        }
        assert_eq!(s.state_for_report(2), Reported::Sleeping(Some(7_000_000)));
        // Ready: runnable, on no CPU.
        s.wake(1, 0);
        assert_eq!(s.state_for_report(1), Reported::Ready);
    }

    /// K194: a wake-up by a waker, and a sleeper's at its tick, look
    /// nothing up in the directory - the lock every CPU's wake-ups
    /// shared. Before K194 this counted one look-up for each.
    #[test]
    fn wakes_by_waker_and_by_the_clock_need_no_directory() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.add(2, 0);
        assert_eq!(next(&s), 1);
        let one = s.current_waker(0);
        assert_eq!(one.id(), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        s.suspend_current(0, State::Sleeping(5));
        assert_eq!(next(&s), IDLE);

        let lookups = || LOOKUPS.with(|n| n.get());
        let before = lookups();
        assert!(s.wake_by(&one, 0));
        assert!(!s.wake_by(&one, 0), "already awake");
        s.tick(5, 0);
        assert_eq!(lookups(), before, "a wake-up looked a thread up in the directory");
        assert_eq!(s.state(1), Some(State::Ready));
        assert_eq!(s.state(2), Some(State::Ready));
    }

    /// A waker kept after its thread exited and was removed - a wait
    /// queue that has not yet dropped it - wakes nothing.
    #[test]
    fn a_waker_outliving_its_thread_wakes_nothing() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        assert_eq!(next(&s), 1);
        let one = s.current_waker(0);
        s.suspend_current(0, State::Exited);
        assert_eq!(next(&s), IDLE);
        assert!(s.remove(1));
        assert!(!s.wake_by(&one, 0));
        assert_eq!(next(&s), IDLE, "nothing was queued");
        assert_eq!(s.thread_count(), 1);
    }

    #[test]
    fn blocked_threads_are_skipped_until_woken() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.add(2, 0);
        assert_eq!(next(&s), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        assert_eq!(next(&s), 2, "1 is blocked; 2 keeps going");

        assert!(s.wake(1, 0));
        assert!(!s.wake(1, 0), "already awake");
        assert_eq!(next(&s), 1);
    }

    #[test]
    fn a_thread_that_blocks_and_is_woken_before_switching_keeps_running() {
        // The race a wait queue must survive: block, then the wakeup
        // arrives before the switch happens.
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        next(&s);
        s.suspend_current(0, State::Blocked);
        s.wake(1, 0);
        assert_eq!(next(&s), 1);
        assert_eq!(s.state(1), Some(State::Running));
    }

    #[test]
    fn exited_threads_leave_and_are_removed_once_off_the_cpu() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        next(&s);
        s.suspend_current(0, State::Exited);
        assert!(!s.remove(1), "still on the CPU");
        assert_eq!(s.pick_next(0), Some(Switch { from: 1, to: IDLE }));
        assert!(s.remove(1));
        assert_eq!(s.thread_count(), 1);
        assert!(!s.wake(1, 0), "gone");
    }

    #[test]
    #[should_panic(expected = "idle thread cannot sleep")]
    fn the_idle_thread_cannot_sleep() {
        let s = Scheduler::new(IDLE);
        s.suspend_current(0, State::Sleeping(10));
    }

    #[test]
    fn a_boot_thread_can_sleep_and_exit_leaving_idle() {
        const BOOT: ThreadId = 1;
        let s = Scheduler::with_running(IDLE, BOOT);
        s.suspend_current(0, State::Sleeping(3));
        assert_eq!(s.pick_next(0), Some(Switch { from: BOOT, to: IDLE }));
        s.tick(3, 0);
        assert!(s.take_reschedule(0));
        assert_eq!(next(&s), BOOT);
        s.suspend_current(0, State::Exited);
        assert_eq!(next(&s), IDLE);
        assert!(s.remove(BOOT));
        assert_eq!(s.thread_count(), 1);
    }

    /// Many threads, random operations: every thread that is ready is
    /// eventually run, nobody runs twice in a row while others wait, and
    /// the idle thread is never queued.
    /// The sorted set holds exactly the Sleeping threads, at their times.
    fn sleepers_match(s: &Scheduler) {
        let sleeping: BTreeSet<(u64, ThreadId)> = s
            .ids()
            .into_iter()
            .filter_map(|id| match s.state(id) {
                Some(State::Sleeping(until)) => Some((until, id)),
                _ => None,
            })
            .collect();
        let sets: BTreeSet<(u64, ThreadId)> = (0..s.cpu_count()).flat_map(|c| s.sleepers_on(c)).collect();
        assert_eq!(sets, sleeping, "the sleeper sets and the states disagree");
        let total: usize = (0..s.cpu_count()).map(|c| s.sleepers_on(c).len()).sum();
        assert_eq!(total, sleeping.len(), "a sleeper in two sets");
    }

    #[test]
    fn sleepers_wake_in_their_order_and_leave_the_set_when_woken_early() {
        let s = Scheduler::new(IDLE);
        for id in 1..=4 {
            s.add(id, 0);
        }
        // Threads 1-4 go to sleep, in turn, until 30, 10, 10 and 20.
        for (id, until) in [(1, 30), (2, 10), (3, 10), (4, 20)] {
            assert_eq!(next(&s), id);
            s.suspend_current(0, State::Sleeping(until));
        }
        assert_eq!(next(&s), IDLE);
        assert_eq!(s.first_wake(), Some(10));
        sleepers_match(&s);
        // Thread 4 is woken early, as a futex or a message would.
        assert!(s.wake(4, 0));
        assert_eq!(s.sleepers_on(0).len(), 3);
        sleepers_match(&s);
        // At 9 nobody is due; at 10 both of that time are, not thread 1.
        s.tick(9, 0);
        assert_eq!(s.sleepers_on(0).len(), 3);
        s.tick(10, 0);
        assert_eq!(s.state(2), Some(State::Ready));
        assert_eq!(s.state(3), Some(State::Ready));
        assert_eq!(s.state(1), Some(State::Sleeping(30)));
        assert_eq!(s.first_wake(), Some(30));
        sleepers_match(&s);
        // A sleep taken back (the thread had nothing to wait for).
        let current = next(&s);
        assert_ne!(current, IDLE);
        s.suspend_current(0, State::Sleeping(5));
        assert_eq!(s.first_wake(), Some(5));
        s.resume_current(0);
        assert_eq!(s.state(current), Some(State::Running));
        assert_eq!(s.first_wake(), Some(30));
        sleepers_match(&s);
        s.tick(1_000, 0);
        assert_eq!(s.first_wake(), None);
        sleepers_match(&s);
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn randomized_fairness() {
        let s = Scheduler::new(IDLE);
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for id in 1..=20 {
            s.add(id, 0);
        }
        let mut now = 0;
        let mut ran = BTreeMap::new();
        for _ in 0..10_000 {
            now += 1;
            s.tick(now, 0);
            match random() % 10 {
                0 if s.current(0) != IDLE => s.suspend_current(0, State::Sleeping(now + random() % 5)),
                1 if s.current(0) != IDLE => s.suspend_current(0, State::Blocked),
                2 => {
                    let id = 1 + random() % 20;
                    s.wake(id, 0);
                }
                _ => {}
            }
            let before = s.current(0);
            s.pick_next(0);
            let after = s.current(0);
            *ran.entry(after).or_insert(0u32) += 1;
            assert!(!s.queued().contains(&IDLE));
            if before == after && after != IDLE {
                assert!(s.queued().is_empty(), "kept the CPU while others waited");
            }
        }
        for id in 1..=20 {
            assert!(ran.get(&id).copied().unwrap_or(0) > 50, "thread {id} starved");
        }
    }

    // ---- more than one CPU ------------------------------------------------

    /// Two CPUs: idle threads 0 and 100.
    fn two_cpus() -> Scheduler {
        let s = Scheduler::new(IDLE);
        assert_eq!(s.add_cpu(100), 1);
        s
    }

    // ---- A run queue per CPU (K68, K101; journal entry 129) ----------

    /// Runs `cpu`'s slice out: SLICE ticks, then it chooses if asked.
    fn end_slice(s: &Scheduler, cpu: usize) {
        for _ in 0..SLICE {
            // Its time accounted at each tick, as the kernel does (K99).
            s.account(cpu, 10_000_000);
            s.tick_slice(cpu);
        }
        if s.take_reschedule(cpu) {
            s.pick_next(cpu);
        }
    }

    #[test]
    fn among_equals_the_longest_waiting_goes_first_and_an_idle_cpu_takes_work_from_a_busy_one() {
        let s = two_cpus();
        // Four threads, both CPUs busy: two wait, one in each queue. Of
        // one real-time priority: FIFO among equals is theirs (K99) - the
        // fair class goes by deadline (the test after the next).
        for id in 1..=4 {
            s.add_with(id, 0, -1, ANY_CPU);
            s.pick_next(0);
            s.pick_next(1);
        }
        assert_eq!(s.queued_on(0).len(), 1, "each waits in a queue of its own");
        assert_eq!(s.queued_on(1).len(), 1);
        let first = s.first_joined().unwrap();
        // CPU 1's slice ends: it takes the one that joined first, even if
        // it waits in CPU 0's queue - as fair as one queue for all.
        end_slice(&s, 1);
        assert_eq!(s.current(1), first);
        // CPU 0's thread blocks, then the next: CPU 0 takes from any
        // queue rather than idle.
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_ne!(s.current(0), IDLE);
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_ne!(s.current(0), IDLE, "an idle CPU takes work from a busy one's queue");
        assert!(s.queued().is_empty());
        sleepers_match(&s);
    }

    #[test]
    fn a_fifo_thread_keeps_its_cpu_from_its_equals_but_not_from_a_more_important_one() {
        // K253, k45-k253-1: SCHED_FIFO among equals. One CPU, two threads
        // of one real-time priority.
        let s = Scheduler::new(IDLE);
        s.add_on_fifo(1, 0, -3, true, ANY, 0, None);
        s.pick_next(0);
        assert_eq!(s.current(0), 1);
        assert_eq!(s.fifo(1), Some(true));
        s.add_with(2, 0, -3, ANY_CPU);
        assert_eq!(s.fifo(2), Some(false), "SCHED_RR unless asked");
        // Slice after slice, the FIFO thread keeps the CPU: its equal waits.
        for _ in 0..5 {
            end_slice(&s, 0);
            assert_eq!(s.current(0), 1, "a SCHED_FIFO thread is not turned over at its slice's end");
        }
        // A yield puts it behind its equals, as POSIX's sched_yield.
        s.pick_next_yielding(0);
        assert_eq!(s.current(0), 2, "a yield gives its equal the CPU");
        // Thread 2 is SCHED_RR: at its slice's end, its equal (1) waiting
        // takes the CPU - round robin.
        end_slice(&s, 0);
        assert_eq!(s.current(0), 1, "a SCHED_RR thread gives way to an equal at its slice's end");
        // A more important thread takes the CPU from a FIFO one at once.
        s.add_with(3, 0, -10, ANY_CPU);
        if s.take_reschedule(0) {
            s.pick_next(0);
        }
        assert_eq!(s.current(0), 3, "a more important thread takes a SCHED_FIFO thread's CPU");
        // Made SCHED_RR again (set_fifo), it takes turns again.
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        let (running, waiting) = (s.current(0), if s.current(0) == 1 { 2 } else { 1 });
        assert!(s.set_fifo(1, false, 0));
        assert_eq!(s.fifo(1), Some(false));
        end_slice(&s, 0);
        assert_eq!(s.current(0), waiting, "SCHED_RR: turns again (was {running})");
        assert!(!s.set_fifo(99, true, 0), "no such thread");
        sleepers_match(&s);
    }

    #[test]
    fn a_jobs_word_covers_the_groups_inside_it() {
        // k45-2 (TheJat-WSL's review, mail 449, risk 4): the word on the
        // job's group, read by every member - a pipeline's programs
        // (`within` the job), and a program one of them starts (a group
        // `sibling` to its starter's, and the child `within` that).
        use crate::job::Level;
        use abi::job_terminal::{BACKGROUND, TOSTOP};
        let job = Group::new();
        job.terminal.set(BACKGROUND | TOSTOP, 5);
        let member = Group::within(&job);
        let made = member.sibling();
        let grandchild = Group::within(&made);
        let elsewhere = job.sibling();
        assert!(member.is_in(&job) && grandchild.is_in(&job) && job.is_in(&job));
        assert!(!elsewhere.is_in(&job) && !job.is_in(&member));
        let behind = Level { word: BACKGROUND | TOSTOP, orphaned: false };
        assert_eq!(member.terminal_levels(), alloc::vec![(1, behind)]);
        assert_eq!(grandchild.terminal_levels(), alloc::vec![(2, behind)]);
        assert!(Arc::ptr_eq(&grandchild.nth_out(2).unwrap(), &job));
        assert!(grandchild.nth_out(3).is_none(), "past the outermost");
        assert!(elsewhere.terminal_levels().is_empty(), "no job's group around it");
        // Set later (the shell's `fg`): every member reads it at once.
        job.terminal.set(TOSTOP, 5);
        assert_eq!(grandchild.terminal_levels(), alloc::vec![(2, Level { word: TOSTOP, orphaned: false })]);
        // An inner shell's job inside: innermost first.
        let inner = Group::within(&grandchild);
        inner.terminal.set(BACKGROUND, 6);
        let theirs = Group::within(&inner);
        assert_eq!(
            theirs.terminal_levels(),
            alloc::vec![(1, Level { word: BACKGROUND, orphaned: false }), (4, Level { word: TOSTOP, orphaned: false })]
        );
    }

    #[test]
    fn a_sealed_group_takes_nobody_in_nor_inside() {
        // login-screen-1: a session's group sealed at its log off.
        let session = Group::new();
        let shell = Group::within(&session);
        let job = shell.sibling();
        let deep = Group::within(&Group::within(&job));
        let next_door = session.sibling();
        assert!(!session.sealed_around() && !deep.sealed_around());
        session.seal();
        for g in [&session, &shell, &job, &deep] {
            assert!(g.sealed_around(), "inside the sealed group");
        }
        assert!(!next_door.sealed_around(), "beside it: not");
        assert!(!Group::new().sealed_around());
        // What a start would be put in - inside, or beside a member - is
        // sealed too: no way out by a sibling.
        assert!(Group::within(&deep).sealed_around() && deep.sibling().sealed_around());
        // Sealing an inner group leaves the outer open.
        let outer = Group::new();
        let inner = Group::within(&outer);
        inner.seal();
        assert!(inner.sealed_around() && !outer.sealed_around());
        // Apart groups inside are sealed too.
        let apart = Group::within(&session);
        apart.set_apart();
        assert!(apart.sealed_around());
    }

    #[test]
    fn a_start_racing_the_seal_lands_before_it_or_is_refused() {
        // login-screen-1: the start's side (ipc.rs's spawn) sets the new
        // process's group, fences, then reads the seal; the seal's side
        // (job_terminal SEAL) sets the seal, fences, then reads every
        // process's group and kills those inside. Each start here is a
        // slot that gets its group and then either runs or is refused;
        // whatever the interleaving, no start runs inside the sealed
        // group unseen by the sweep.
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        use std::sync::{Arc as StdArc, Mutex};
        for round in 0..200 {
            let session = Group::new();
            let all: StdArc<Mutex<Vec<StdArc<Mutex<Option<Arc<Group>>>>>>> = StdArc::new(Mutex::new(Vec::new()));
            let started: StdArc<Mutex<Vec<(StdArc<Mutex<Option<Arc<Group>>>>, StdArc<AtomicBool>)>>> = StdArc::new(Mutex::new(Vec::new()));
            let starters: Vec<_> = (0..4)
                .map(|_| {
                    let (session, all, started) = (session.clone(), all.clone(), started.clone());
                    std::thread::spawn(move || {
                        for _ in 0..8 {
                            // Listed first (process.rs: ALL at the load),
                            // its group set after (`set_sched_group`).
                            let slot = StdArc::new(Mutex::new(None));
                            all.lock().unwrap().push(slot.clone());
                            let group = Group::within(&session);
                            *slot.lock().unwrap() = Some(group.clone());
                            core::sync::atomic::fence(SeqCst);
                            if group.sealed_around() {
                                continue; // refused
                            }
                            started.lock().unwrap().push((slot, StdArc::new(AtomicBool::new(false))));
                        }
                    })
                })
                .collect();
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            session.seal();
            // The sweep: every listed process whose group is inside.
            let swept: Vec<*const Group> = all
                .lock()
                .unwrap()
                .iter()
                .filter_map(|slot| slot.lock().unwrap().clone())
                .filter(|group| group.is_in(&session))
                .map(|group| Arc::as_ptr(&group))
                .collect();
            for starter in starters {
                starter.join().unwrap();
            }
            // Every start that ran was either seen by the sweep, or ... none
            // other: a start that set its group after the sweep read it
            // would have seen the seal and been refused.
            for (slot, _) in started.lock().unwrap().iter() {
                let group = slot.lock().unwrap().clone().unwrap();
                assert!(swept.contains(&Arc::as_ptr(&group)), "round {round}: a start ran unseen by the seal's sweep");
            }
        }
    }

    #[test]
    fn a_group_made_apart_is_not_reached_by_the_jobs_signal() {
        // round2-fixes-1 (debug64): `debug` starts its debuggee in a group
        // beside itself, made apart - the job's Ctrl+C must not reach it.
        use crate::job::Level;
        use abi::job_terminal::BACKGROUND;
        let job = Group::new();
        job.terminal.set(BACKGROUND, 5);
        let debugger = Group::within(&job);
        let debuggee = debugger.sibling();
        let its_child = Group::within(&debuggee).sibling();
        let plain = debugger.sibling();
        // Before APART, every group inside the job is reached.
        for g in [&debugger, &debuggee, &its_child, &plain] {
            assert!(g.reached_by(&job, false) && g.reached_by(&job, true));
        }
        debuggee.set_apart();
        assert!(debugger.reached_by(&job, false) && plain.reached_by(&job, false), "its fellows still");
        assert!(!debuggee.reached_by(&job, false), "the apart group is not");
        assert!(!its_child.reached_by(&job, false), "nor what it started, inside it");
        // SIGCONT's reach: all of them, as is_in.
        assert!(debuggee.reached_by(&job, true) && its_child.reached_by(&job, true));
        // A signal to the apart group itself reaches it and its inside
        // (libc's killpg of a group it made).
        assert!(debuggee.reached_by(&debuggee, false) && its_child.reached_by(&debuggee, false));
        // Never a group outside the target.
        assert!(!job.reached_by(&debuggee, false) && !job.reached_by(&debuggee, true));
        assert!(!job.sibling().reached_by(&job, true));
        // Still in the job for its terminal word: no escape from SIGTTOU.
        assert!(debuggee.is_in(&job));
        assert_eq!(its_child.terminal_levels().last().map(|&(_, level)| level), Some(Level { word: BACKGROUND, orphaned: false }));
    }

    #[test]
    fn a_jobs_continue_and_kill_reach_its_apart_groups_and_nothing_else_does() {
        // round2-fixes-1's review: `debug prog &` with tostop - the kernel
        // stops the debuggee's apart group with the job (SIGTTOU); the
        // shell's `fg` (SIGCONT) and `kill %1` (SIGKILL to the job's group)
        // must reach it, or it stays stopped for ever.
        use abi::signal::*;
        let job = Group::new();
        let debugger = Group::within(&job);
        let debuggee = debugger.sibling();
        debuggee.set_apart();
        for signal in [SIGCONT, SIGKILL] {
            assert!(Group::job_signal_reaches_apart(signal), "signal {signal}");
            assert!(debuggee.reached_by(&job, Group::job_signal_reaches_apart(signal)));
        }
        for signal in [0, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGTTOU, SIGSTOP, SIGUSR1] {
            assert!(!Group::job_signal_reaches_apart(signal), "signal {signal}");
            assert!(!debuggee.reached_by(&job, Group::job_signal_reaches_apart(signal)));
            assert!(debugger.reached_by(&job, Group::job_signal_reaches_apart(signal)));
        }
    }

    #[test]
    fn a_fifo_thread_of_the_highest_priority_is_never_turned_over() {
        // Level 0 has no level before it (`bound`'s saturating 0).
        let s = Scheduler::new(IDLE);
        s.add_on_fifo(1, 0, HIGHEST, true, ANY, 0, None);
        s.pick_next(0);
        s.add_with(2, 0, HIGHEST, ANY_CPU);
        s.add_with(3, 0, -1, ANY_CPU);
        for _ in 0..3 {
            end_slice(&s, 0);
            assert_eq!(s.current(0), 1);
        }
        // SCHED_FIFO means nothing in the fair class: a fair thread with the
        // flag takes turns by its deadline as ever.
        // The same turns with the flag as without.
        let turns = |fifo: bool| {
            let f = Scheduler::new(IDLE);
            f.add_on_fifo(1, 0, DEFAULT, fifo, ANY, 0, None);
            f.pick_next(0);
            f.add_with(2, 0, DEFAULT, ANY_CPU);
            (0..6)
                .map(|_| {
                    end_slice(&f, 0);
                    f.current(0)
                })
                .collect::<Vec<_>>()
        };
        let fair = turns(false);
        assert!(fair.contains(&2), "fair threads take turns: {fair:?}");
        assert_eq!(turns(true), fair, "the flag is nothing to a fair thread");
    }

    #[test]
    fn a_thread_left_waiting_by_a_cpu_that_woke_for_another_goes_to_an_idle_one() {
        // K252, round 39's race: a woken thread's CPU is claimed while it
        // idles, then takes another thread before it answers - and the
        // woken one waited there a whole slice while a CPU stood idle.
        let s = Scheduler::new(IDLE);
        for cpu in 0..3 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0); // CPU 0 busy; CPUs 1 and 2 idle
        s.take_pokes();
        // Thread 2 woken by CPU 0: CPU 1 claimed, thread 2 in its queue.
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(1), [2]);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
        // Before CPU 1 answers, thread 3 - more important, and allowed
        // on CPU 1 alone - joins its queue (claimed CPUs are passed over).
        s.add_with(3, 0, -3, 1 << 1);
        assert_eq!(s.queued_on(1).len(), 2);
        s.take_pokes();
        // CPU 1 leaves idle with thread 3. Thread 2 is not left behind it:
        // idle CPU 2 is asked, and takes it from CPU 1's queue.
        s.pick_next(1);
        assert_eq!(s.current(1), 3);
        assert_eq!(s.take_pokes().to_mask(), 1 << 2, "the idle CPU 2 asked to take thread 2");
        s.pick_next(2);
        assert_eq!(s.current(2), 2);
        assert!(s.queued().is_empty());
        // A CPU that was busy before its choice does not look: a busy
        // machine's every switch stays as it was.
        s.add_with(4, 2, DEFAULT, 1 << 2);
        s.add_with(5, 2, DEFAULT, ANY_CPU);
        s.take_pokes();
        end_slice(&s, 2);
        assert_eq!(s.take_pokes().to_mask() & !(1 << 2), 0, "no idle CPU to ask, and none asked");
        sleepers_match(&s);
    }

    #[test]
    fn a_more_important_thread_in_another_queue_comes_before_this_cpus_own() {
        let s = two_cpus();
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        // Thread 3, at 0, made by CPU 1: no CPU runs anyone less
        // important, so it waits - in CPU 1's queue (its home).
        s.add_with(3, 1, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(1).len(), 1);
        // Thread 4, at -3, made by CPU 0: it takes CPU 0 (this CPU first
        // among equals), so it waits in CPU 0's queue, CPU 0 asked.
        s.add_with(4, 0, -3, ANY_CPU);
        assert_eq!(s.queued_on(0).len(), 1);
        // CPU 1 chooses first: thread 4, from CPU 0's queue, before its
        // own thread 3 - priorities are strict across the queues.
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert_eq!(s.current(1), 4);
        assert_eq!(s.queued_on(1).len(), 1, "thread 3 still waits");
    }

    #[test]
    fn a_woken_thread_goes_back_to_the_cpu_it_last_ran_on_when_that_one_idles() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_cpu(200);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let (a, b) = (s.current(0), s.current(1));
        // b runs on CPU 1 and blocks there; CPU 1 idles.
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert_eq!(s.current(1), 100);
        s.take_pokes();
        // Woken by CPU 0, which is busy (with a): CPU 2 idles too, but b
        // goes back to CPU 1, where it last ran.
        assert!(s.wake(b, 0));
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "CPU 1 interrupted, not CPU 2");
        assert!(s.take_reschedule(1));
        s.pick_next(1);
        assert_eq!(s.current(1), b);
        assert_eq!(s.current(0), a);
    }

    /// K256: four CPUs, two cores of two threads ({0, 1}, {2, 3}). a
    /// runs on CPU 0; b last ran on CPU 1, its sibling, and blocked
    /// there. Woken, b goes to the idle core (CPU 2 or 3), not back to
    /// CPU 1, whose core is half busy.
    #[test]
    fn a_woken_thread_takes_a_whole_idle_core_before_a_busy_cores_sibling() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_cpu(200);
        s.add_cpu(300);
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            s.set_core(cpu, core);
        }
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let (a, b) = (s.current(0), s.current(1));
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert_eq!(s.current(1), 100);
        for cpu in 2..4 {
            s.take_reschedule(cpu);
            s.pick_next(cpu);
        }
        s.take_pokes();
        assert!(s.wake(b, 0));
        let poked = s.take_pokes().to_mask();
        assert!(poked == 1 << 2 || poked == 1 << 3, "an idle core's CPU interrupted, not CPU 1: {poked:#b}");
        assert_eq!(s.current(0), a);
    }

    /// smt-spread-1 (K256): two cores of two threads ({0, 1}, {2, 3}).
    /// a and b are placed on CPUs 0 and 1 - one core's two threads -
    /// before CPUs 2 and 3 arrive, so core 1 frees later. At the end of
    /// a's slice, nobody waiting, CPU 0 lets a go: it is offered to the
    /// free core, taken there, and b keeps CPU 1. With a's core then
    /// half idle, b is left where it is at the end of its own slice.
    fn two_busy_siblings_and_a_free_core(saving: bool) -> (Scheduler, ThreadId, ThreadId) {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        s.add_cpu(200);
        s.add_cpu(300);
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            s.set_core(cpu, core);
        }
        s.set_energy_saving(saving);
        for cpu in 2..4 {
            s.take_reschedule(cpu);
            s.pick_next(cpu);
            assert_eq!(s.current(cpu), [200, 300][cpu - 2], "CPU {cpu} idles");
        }
        s.take_pokes();
        let (a, b) = (s.current(0), s.current(1));
        assert!(a != IDLE && b != 100);
        (s, a, b)
    }

    /// smt-spread-2: the linear `spread_wanted` answers as smt-spread-1's
    /// quadratic one, on 64 CPUs in 32 cores (core numbers anything,
    /// some CPUs never told theirs, some moved), in thousands of random
    /// states of idling, claimed, offline, affinity and saving.
    #[test]
    fn the_linear_free_core_check_answers_as_the_quadratic_one() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..64u64 {
            s.add_cpu(1000 + cpu);
        }
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // Cores told in a random order; a few CPUs never told (cores of
        // their own), a few told twice (moved to another core).
        let mut order: Vec<usize> = (0..64).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, (next() % (i as u64 + 1)) as usize);
        }
        for &cpu in &order {
            if next() % 10 == 0 {
                continue;
            }
            s.set_core(cpu, 7 * (cpu / 2) + 3);
            if next() % 12 == 0 {
                s.set_core(cpu, 7 * ((next() % 32) as usize) + 3);
            }
        }
        assert!(s.smt.load(SeqCst));
        for c in 0..64 {
            let first = (0..64).find(|&o| s.core_of(o) == s.core_of(c)).unwrap();
            assert_eq!(s.leader_of(c), first, "CPU {c}'s leader");
        }
        let mut yes = 0;
        for round in 0..4000 {
            let busy_share = next() % 8;
            for c in 0..64 {
                s.cpus[c].idling.store(next() % 8 >= busy_share, SeqCst);
                s.cpus[c].reschedule.store(next() % 16 == 0, SeqCst);
                s.cpus[c].offline.store(next() % 32 == 0, SeqCst);
            }
            s.saving.store(next() % 16 == 0, SeqCst);
            let mut affinity = CpuSet::EMPTY;
            for c in 0..64 {
                if next() % 4 != 0 {
                    affinity.insert(c);
                }
            }
            let cpu = (next() % 64) as usize;
            let linear = s.spread_wanted(cpu, affinity);
            assert_eq!(linear, s.spread_wanted_by_cores(cpu, affinity), "round {round}, CPU {cpu}");
            yes += usize::from(linear);
        }
        assert!(yes > 200 && yes < 3800, "both answers met often: {yes} of 4000 said yes");
        for c in 0..64 {
            s.cpus[c].offline.store(false, SeqCst);
            s.cpus[c].reschedule.store(false, SeqCst);
        }
    }

    #[test]
    fn busy_siblings_spread_to_a_free_core_at_a_slice_end() {
        let (s, a, b) = two_busy_siblings_and_a_free_core(false);
        for _ in 0..SLICE {
            s.tick_slice(0);
        }
        assert!(s.take_reschedule(0), "CPU 0 asked to choose");
        s.pick_next(0);
        assert_eq!(s.current(0), IDLE, "a let go");
        let poked = s.take_pokes().to_mask();
        let to = match poked {
            0b0100 => 2,
            0b1000 => 3,
            _ => panic!("a free core's CPU interrupted: {poked:#b}"),
        };
        assert!(s.take_reschedule(to));
        s.pick_next(to);
        assert_eq!(s.current(to), a, "a taken on the free core");
        assert_eq!(s.current(1), b, "b kept its CPU");
        s.check_consistent();
        // b's slice ends: its sibling now idles - nothing to do.
        for _ in 0..SLICE {
            s.tick_slice(1);
        }
        assert!(!s.take_reschedule(1), "b left where it is");
        assert_eq!(s.current(1), b);
    }

    #[test]
    fn busy_siblings_stay_when_saving_energy_or_no_core_is_free() {
        // Saving energy (K257): packing is the point.
        let (s, a, _) = two_busy_siblings_and_a_free_core(true);
        for _ in 0..SLICE {
            s.tick_slice(0);
        }
        assert!(!s.take_reschedule(0));
        assert_eq!(s.current(0), a);
        // A free core's CPU claimed (a thread offered to it): not free.
        let (s, a, _) = two_busy_siblings_and_a_free_core(false);
        s.cpus[3].reschedule.store(true, SeqCst);
        for _ in 0..SLICE {
            s.tick_slice(0);
        }
        assert!(!s.take_reschedule(0), "core 1 is claimed");
        assert_eq!(s.current(0), a);
        // a may not run on core 1: it stays.
        let (s, a, _) = two_busy_siblings_and_a_free_core(false);
        assert!(s.set_affinity(a, 0b0011, 0));
        s.take_pokes();
        for _ in 0..SLICE {
            s.tick_slice(0);
        }
        assert!(!s.take_reschedule(0), "a is allowed only core 0");
        // Stale ask: the tick asked, but core 1 was taken before CPU 0
        // chose - looked at again under the lock, a stays.
        let (s, a, _) = two_busy_siblings_and_a_free_core(false);
        for _ in 0..SLICE {
            s.tick_slice(0);
        }
        assert!(s.take_reschedule(0));
        s.cpus[2].reschedule.store(true, SeqCst);
        s.pick_next(0);
        assert_eq!(s.current(0), a, "the ask was stale: a stays");
        s.check_consistent();
    }

    /// Saving energy (K257), the same wake-up as above goes to CPU 1, the
    /// idle sibling of busy CPU 0, and leaves core 1 asleep.
    #[test]
    fn saving_energy_a_woken_thread_takes_a_busy_cores_idle_sibling() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_cpu(200);
        s.add_cpu(300);
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            s.set_core(cpu, core);
        }
        s.set_energy_saving(true);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let (a, b) = (s.current(0), s.current(1));
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        for cpu in 2..4 {
            s.take_reschedule(cpu);
            s.pick_next(cpu);
        }
        s.take_pokes();
        assert!(s.wake(b, 0));
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
        assert_eq!(s.current(0), a);
    }

    /// Saving energy on CPUs that share no core (no hyper-threads, as
    /// QEMU's and most ARM machines): there is no awake core's sibling
    /// to pack onto, so a woken thread still takes an idle CPU. Before
    /// sched-29 the first pass skipped every idle CPU (each one's "core"
    /// idles) and the loop ended there, so the thread was never given
    /// the idle CPU 1, and waited for CPU 0.
    #[test]
    fn saving_energy_without_hyper_threads_a_woken_thread_still_takes_an_idle_cpu() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.set_energy_saving(true);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let (a, b) = (s.current(0), s.current(1));
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert_eq!(s.current(1), 100);
        s.take_pokes();
        assert!(s.wake(b, 0));
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "the idle CPU 1 interrupted");
        assert_eq!(s.current(0), a);
    }

    /// K257 without hyper-threads: a thread that wakes often for little
    /// work, woken while CPU 0 runs a long fair thread and CPUs 1-3
    /// sleep. Saving energy, after PACK_WAKES wake-ups it is packed onto
    /// CPU 0 - no sleeping CPU interrupted - and the long thread waits
    /// there for it, then runs again; not saving, every wake-up wakes
    /// CPU 1. Returns the idle CPUs interrupted in `rounds` wake-ups,
    /// and the wake-ups packed.
    fn short_waker_rounds(saving: bool, run_ns: u64, rounds: usize) -> (u32, u64) {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.set_energy_saving(saving);
        s.add(1, 0);
        s.pick_next(0);
        assert_eq!(s.current(0), 1);
        s.add_with(2, 1, DEFAULT, ANY_CPU);
        s.take_reschedule(1);
        s.pick_next(1);
        assert_eq!(s.current(1), 2);
        s.take_pokes();
        let mut interrupted = 0;
        for _ in 0..rounds {
            let on = s.cpu_of(2).expect("the short waker runs");
            s.account(on, run_ns);
            s.suspend_current(on, State::Blocked);
            s.take_reschedule(on);
            s.pick_next(on);
            assert_eq!(s.current(0), 1, "the long thread runs again after the short one");
            // The long thread runs on: its deadline far behind the woken
            // one's.
            s.account(0, 20_000_000);
            s.take_pokes();
            assert!(s.wake(2, 0));
            let pokes = s.take_pokes();
            interrupted += pokes.to_mask().count_ones();
            // Whichever CPU was asked takes it - and the thread it
            // takes the CPU from (packed) is not sent to a sleeping one.
            let asked = (0..4).find(|&c| s.take_reschedule(c)).expect("some CPU asked to take the woken thread");
            s.pick_next(asked);
            assert_eq!(s.current(asked), 2);
            interrupted += s.take_pokes().to_mask().count_ones();
            s.check_consistent();
        }
        (interrupted, s.packed_wakeups())
    }

    #[test]
    fn saving_without_hyper_threads_a_short_waker_is_packed_onto_a_busy_cpu() {
        // 40 wake-ups of 20 us each.
        let (spread, none) = short_waker_rounds(false, 20_000, 40);
        assert_eq!((spread, none), (40, 0), "not saving: every wake-up wakes a sleeping CPU");
        let (packed_pokes, packed) = short_waker_rounds(true, 20_000, 40);
        // The first PACK_WAKES - 1 wake-ups (the average not yet known)
        // wake CPU 1, as before; every later one is packed onto CPU 0,
        // the waker's own (no interrupt at all).
        assert_eq!(packed_pokes, PACK_WAKES - 1);
        assert_eq!(packed, 40 - u64::from(PACK_WAKES - 1));
        // A thread that runs long after each wake-up is never packed.
        let (long_pokes, long_packed) = short_waker_rounds(true, 2_000_000, 40);
        assert_eq!((long_pokes, long_packed), (40, 0), "2 ms a wake-up: not a short waker");
    }

    /// K257's average: the first wake-up's run counts whole, each later
    /// one an eighth.
    #[test]
    fn the_run_per_wake_up_is_averaged() {
        let rec = Rec::new(9, DEFAULT, ANY, 0, 0, None);
        rec.ran_ns.store(800_000, SeqCst);
        rec.count_wake();
        assert_eq!(rec.burst_ns.load(SeqCst), 800_000, "the first counts whole");
        rec.count_wake(); // ran nothing since
        assert_eq!(rec.burst_ns.load(SeqCst), 700_000);
        assert_eq!(rec.ran_ns.load(SeqCst), 0);
        assert_eq!(rec.wakes.load(SeqCst), 2);
        assert!(!rec.short_waker());
    }

    /// Saving, but nobody busy it may take a CPU from (the busy CPU runs
    /// a real-time thread): the short waker goes to an idle CPU at once,
    /// never waiting behind the busy one.
    #[test]
    fn a_short_waker_never_waits_while_a_cpu_idles() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(200);
        s.set_energy_saving(true);
        s.add_with(1, 0, -1, ANY_CPU);
        s.pick_next(0);
        s.add_with(2, 1, DEFAULT, ANY_CPU);
        s.take_reschedule(1);
        s.pick_next(1);
        for _ in 0..PACK_WAKES + 2 {
            s.account(1, 10_000);
            s.suspend_current(1, State::Blocked);
            s.pick_next(1);
            s.take_pokes();
            assert!(s.wake(2, 0));
            assert_eq!(s.take_pokes().to_mask(), 1 << 1, "the idle CPU, not a wait behind the real-time thread");
            s.take_reschedule(1);
            s.pick_next(1);
            assert_eq!(s.current(1), 2);
        }
        assert_eq!(s.packed_wakeups(), 0);
        s.check_consistent();
    }

    /// On two NUMA nodes, a thread woken goes to an idle CPU on the node
    /// where it last ran (its memory's), not the first idle one; on one
    /// node, the first idle one, as before.
    #[test]
    fn a_woken_thread_stays_on_its_numa_node() {
        let poked = |nodes: bool| {
            let s = Scheduler::new(IDLE);
            s.add_cpu(100);
            s.add_cpu(200);
            s.add_cpu(300);
            if nodes {
                for (cpu, node) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
                    s.set_node(cpu, node);
                }
            }
            s.add(1, 0);
            s.add(2, 2);
            s.pick_next(0);
            s.pick_next(2);
            let b = s.current(2);
            for cpu in [1, 3] {
                s.take_reschedule(cpu);
                s.pick_next(cpu);
            }
            s.suspend_current(2, State::Blocked);
            // Another thread, held to CPU 2, takes it: b's own CPU is busy.
            s.add_with(3, 2, DEFAULT, 1 << 2);
            s.take_reschedule(2);
            s.pick_next(2);
            assert_eq!(s.current(2), 3);
            s.take_pokes();
            assert!(s.wake(b, 0));
            s.take_pokes().to_mask()
        };
        assert_eq!(poked(true), 1 << 3, "the idle CPU on b's node");
        assert_eq!(poked(false), 1 << 1, "the first idle CPU");
    }

    /// With a SLIT (slit-1): four nodes in a ring, distances 10/20/30/20
    /// from node 0. b last ran on CPU 2 of node 0, both of whose CPUs are
    /// busy; CPU 1 (node 2, across the ring) and CPU 3 (node 1, a
    /// neighbour) idle. The nearer node's CPU is taken, though CPU 1
    /// comes first in CPU order; without the distances - or with only
    /// two nodes, where `set_nearer` keeps nothing - CPU 1, as before.
    #[test]
    fn a_woken_thread_tries_the_nearest_node_next() {
        let poked = |slit: bool| {
            let s = Scheduler::new(IDLE);
            s.add_cpu(100);
            s.add_cpu(200);
            s.add_cpu(300);
            for (cpu, node) in [(0, 0), (1, 2), (2, 0), (3, 1)] {
                s.set_node(cpu, node);
            }
            if slit {
                // `Slit::nearest_first` of the ring, for each node.
                for (node, nearer) in [(0, [1, 3, 2]), (1, [0, 2, 3]), (2, [1, 3, 0]), (3, [0, 2, 1])] {
                    s.set_nearer(node, &nearer);
                }
            }
            s.add(1, 0);
            s.add(2, 2);
            s.pick_next(0);
            s.pick_next(2);
            let b = s.current(2);
            for cpu in [1, 3] {
                s.take_reschedule(cpu);
                s.pick_next(cpu);
            }
            s.suspend_current(2, State::Blocked);
            s.add_with(3, 2, DEFAULT, 1 << 2);
            s.take_reschedule(2);
            s.pick_next(2);
            assert_eq!(s.current(2), 3);
            s.take_pokes();
            assert!(s.wake(b, 0));
            s.take_pokes().to_mask()
        };
        assert_eq!(poked(true), 1 << 3, "the idle CPU of the nearest node");
        assert_eq!(poked(false), 1 << 1, "without a SLIT: the first idle CPU in CPU order");
        // Two nodes: one other node is no order to keep.
        let s = Scheduler::new(IDLE);
        s.set_nearer(0, &[1]);
        s.set_nearer(1, &[0]);
        assert!(!s.ladders.load(SeqCst));
        assert_eq!(s.nearer(0, 0), None);
        // A node past the table, and nodes past it in a list, are left
        // out; a list keeps at most MAX_NODES - 1 nodes.
        s.set_nearer(MAX_NODES, &[0, 1]);
        assert!(!s.ladders.load(SeqCst));
        s.set_nearer(0, &[MAX_NODES + 3, 2, 1]);
        assert_eq!((s.nearer(0, 0), s.nearer(0, 1), s.nearer(0, 2)), (Some(2), Some(1), None));
        let all: Vec<usize> = (0..40).collect();
        s.set_nearer(1, &all);
        assert_eq!(s.nearer(1, 0), Some(0));
        assert_eq!(s.nearer(1, MAX_NODES - 2), Some(MAX_NODES - 1));
        assert_eq!(s.nearer(1, MAX_NODES - 1), None);
    }

    /// `rank` by the `ranks` table (slit-balance-2) gives what the scan
    /// of the `nearer` list gave in slit-balance-1 (`scanned`, its code
    /// kept here), for every pair of nodes and for nodes past the table,
    /// on lists from several SLITs: none, two nodes, a ring, asymmetric
    /// distances, ties, an unreachable node, more nodes than the table,
    /// a list that keeps one node, one with a node twice, and a node
    /// told twice, the second list shorter.
    #[test]
    fn the_rank_table_ranks_as_the_scan_of_the_list_did() {
        let scanned = |s: &Scheduler, from: usize, node: usize| {
            if node == from {
                return 0;
            }
            (0..MAX_NODES).map_while(|r| s.nearer(from, r)).position(|n| n == node).map_or(MAX_NODES, |r| r + 1)
        };
        let same = |s: &Scheduler, what: &str| {
            for from in 0..MAX_NODES {
                for node in (0..MAX_NODES + 2).chain([usize::MAX]) {
                    assert_eq!(s.rank(from, node), scanned(s, from, node), "{what}: node {node} from node {from}");
                }
            }
        };
        // `Slit::nearest_first`'s order: by distance, ties in node order,
        // unreachable (255) left out.
        let lists = |slit: &[&[u8]]| -> Vec<Vec<usize>> {
            (0..slit.len())
                .map(|from| {
                    let mut near: Vec<(u8, usize)> = (0..slit.len()).filter(|&to| to != from && slit[from][to] != 255).map(|to| (slit[from][to], to)).collect();
                    near.sort_by_key(|&(d, _)| d);
                    near.into_iter().map(|(_, to)| to).collect()
                })
                .collect()
        };
        let told = |slit: &[&[u8]], what: &str| {
            let s = Scheduler::new(IDLE);
            for (node, nearer) in lists(slit).iter().enumerate() {
                s.set_nearer(node, nearer);
            }
            same(&s, what);
            s
        };
        same(&Scheduler::new(IDLE), "no SLIT");
        let s = told(&[&[10, 20], &[20, 10]], "two nodes");
        assert!(!s.ladders.load(SeqCst));
        told(&[&[10, 20, 30, 20], &[20, 10, 20, 30], &[30, 20, 10, 20], &[20, 30, 20, 10]], "a ring");
        let s = told(&[&[10, 12, 40, 25, 31], &[50, 10, 13, 22, 17], &[21, 33, 10, 16, 40], &[17, 29, 44, 10, 11], &[60, 14, 20, 35, 10]], "asymmetric");
        assert_eq!((s.rank(0, 1), s.rank(0, 3), s.rank(0, 4), s.rank(0, 2)), (1, 2, 3, 4));
        assert_eq!((s.rank(1, 2), s.rank(1, 4), s.rank(1, 0)), (1, 2, 4), "node 1's own row, not node 0's read backwards");
        told(&[&[10, 20, 20, 30], &[20, 10, 30, 20], &[20, 30, 10, 20], &[30, 20, 20, 10]], "ties");
        let s = told(&[&[10, 20, 255], &[20, 10, 30], &[255, 30, 10]], "an unreachable node");
        assert_eq!(s.rank(0, 2), MAX_NODES);
        // Twenty nodes, distances from a fixed sequence: lists longer than
        // the table, with nodes past it.
        let mut x = 7u32;
        let rows: Vec<Vec<u8>> = (0..20)
            .map(|from| {
                (0..20)
                    .map(|to| {
                        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                        if from == to { 10 } else { 11 + (x >> 16) as u8 % 90 }
                    })
                    .collect()
            })
            .collect();
        let rows: Vec<&[u8]> = rows.iter().map(|r| r.as_slice()).collect();
        told(&rows, "twenty nodes");
        let s = Scheduler::new(IDLE);
        s.set_nearer(0, &[MAX_NODES + 3, 2]);
        assert_eq!((s.nearer(0, 0), s.nearer(0, 1)), (Some(2), None));
        same(&s, "a list keeping one node");
        s.set_nearer(1, &[3, 2, 3, 0]);
        same(&s, "a node twice");
        assert_eq!(s.rank(1, 3), 1);
        s.set_nearer(2, &[5, 4, 3, 1, 0]);
        s.set_nearer(2, &[0, 3]);
        same(&s, "a node told twice");
        assert_eq!((s.rank(2, 0), s.rank(2, 3), s.rank(2, 5)), (1, 2, MAX_NODES));
    }

    /// An idle CPU taking work from other CPUs' queues (slit-balance-1):
    /// the ring of four nodes again, CPU 0 on node 0 idle, CPU 1 on node
    /// 2 (across the ring), CPU 2 on node 1 (next door), CPU 3 on node 3.
    /// Fair threads of the same deadline - the same key - wait on CPUs 1
    /// and 2. With the distances CPU 0 takes the one next door, though
    /// CPU 1 comes first in CPU order; without them, CPU 1's, as before;
    /// and a lower key across the ring still wins - distance only breaks
    /// ties.
    #[test]
    fn an_idle_cpu_takes_equal_work_from_the_nearest_node() {
        // (slit, far's virtual run time below near's) -> what CPU 0 runs.
        let taken = |slit: bool, earlier_far: u64| {
            let s = Scheduler::new(IDLE);
            s.add_cpu(100);
            s.add_cpu(200);
            s.add_cpu(300);
            for (cpu, node) in [(0, 0), (1, 2), (2, 1), (3, 3)] {
                s.set_node(cpu, node);
            }
            if slit {
                for (node, nearer) in [(0, [1, 3, 2]), (1, [0, 2, 3]), (2, [1, 3, 0]), (3, [0, 2, 1])] {
                    s.set_nearer(node, &nearer);
                }
            }
            let far = s.queue_at(1, 1, 1000 - earlier_far);
            let near = s.queue_at(2, 2, 1000);
            assert_eq!(far + earlier_far, near, "the keys differ by what was asked");
            s.take_reschedule(0);
            s.pick_next(0);
            let current = s.current(0);
            s.check_consistent();
            current
        };
        assert_eq!(taken(true, 0), 2, "with a SLIT: the equal work on the nearer node");
        assert_eq!(taken(false, 0), 1, "without: the first CPU's, as before");
        assert_eq!(taken(true, 1), 1, "a lower key across the ring still comes first");
        assert_eq!(taken(false, 1), 1);
        // The CPU's own node before any other, also before its list's
        // first: CPU 3 on node 0 too, and equal work there and on node 1.
        let s = Scheduler::new(IDLE);
        for idle in [100, 200, 300] {
            s.add_cpu(idle);
        }
        for (cpu, node) in [(0, 0), (1, 2), (2, 1), (3, 0)] {
            s.set_node(cpu, node);
        }
        for (node, nearer) in [(0, [1, 3, 2]), (1, [0, 2, 3]), (2, [1, 3, 0])] {
            s.set_nearer(node, &nearer);
        }
        let near = s.queue_at(2, 2, 1000);
        assert_eq!(s.queue_at(3, 3, 1000), near);
        s.pick_next(0);
        assert_eq!(s.current(0), 3, "the CPU's own node first");
        s.check_consistent();
    }

    /// Without cores set (or with every CPU its own core), the same
    /// wake-up goes back to CPU 1, as before K256.
    #[test]
    fn without_hyper_threads_a_woken_thread_still_goes_back_where_it_ran() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_cpu(200);
        s.add_cpu(300);
        for cpu in 0..4 {
            s.set_core(cpu, cpu);
        }
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let b = s.current(1);
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        for cpu in 2..4 {
            s.take_reschedule(cpu);
            s.pick_next(cpu);
        }
        s.take_pokes();
        assert!(s.wake(b, 0));
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
    }

    /// K192: two CPUs, a busy on CPU 0 and b blocked after running on
    /// CPU 1, which then idles. The waker for b, taken while b ran.
    fn sync_setup() -> (Scheduler, ThreadId, ThreadId, Waker) {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let (a, b) = (s.current(0), s.current(1));
        let waker = s.current_waker(1);
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert_eq!(s.current(1), 100, "CPU 1 idles");
        s.take_pokes();
        (s, a, b, waker)
    }

    #[test]
    fn a_sync_wake_up_queues_the_thread_on_the_wakers_cpu_and_interrupts_nobody() {
        let (s, a, b, waker) = sync_setup();
        assert!(s.wake_by_sync(&waker, 0));
        assert_eq!(s.take_pokes().to_mask(), 0, "the idling CPU 1 was interrupted");
        assert!(!s.take_reschedule(1));
        assert_eq!(s.queued_on(0), [b]);
        // The waker waits: CPU 0 runs b - no interrupt between CPUs.
        assert_eq!(s.current(0), a);
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_eq!(s.current(0), b);
        // Its release then finds it run: nothing more.
        assert!(!s.sync_release(0), "a thread that ran said to wait still");
        assert_eq!(s.take_pokes().to_mask(), 0);
    }

    #[test]
    fn a_sync_wake_ups_thread_goes_to_an_idling_cpu_if_its_waker_does_not_wait() {
        let (s, a, b, waker) = sync_setup();
        assert!(s.wake_by_sync(&waker, 0));
        // The waker's call ends with a still running (its answer was
        // there): b is offered as any woken thread - to CPU 1, where it
        // ran last, which takes it from CPU 0's queue.
        s.sync_release(0);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "CPU 1 not told");
        assert!(s.take_reschedule(1));
        s.pick_next(1);
        assert_eq!(s.current(1), b);
        assert_eq!(s.current(0), a);
        assert!(s.queued_on(0).is_empty());
    }

    /// ipc-direct-1: a sync wake-up that lends nothing (a port's waiter,
    /// a pipe's reader) waits behind its waker only if it is no more
    /// important than the thread running there, and nothing more
    /// important than it waits in that CPU's queue: else it is woken
    /// plain, which asks for a CPU at once.
    #[test]
    fn a_sync_wake_up_lending_nothing_fits_where_nothing_more_important_is_kept_waiting() {
        let (s, a, b, waker) = sync_setup();
        assert!(s.sync_fits(&waker, 0, true), "both fair, nobody queued: it may wait for its waker");
        assert!(s.sync_fits(&waker, 0, false));
        // More important than the waker: a held wake-up (not strict) is
        // not kept behind it; a call's request (strict) is, below.
        assert!(s.set_priority(b, -5, 1));
        assert!(!s.sync_fits(&waker, 0, false), "a realtime reader held behind a fair writer");
        assert!(s.set_priority(b, 0, 1));
        // A more important thread queued on CPU 0 would run first.
        s.add_with(7, 0, -5, 1 << 0);
        assert!(!s.sync_fits(&waker, 0, false), "behind a realtime thread queued on CPU 0, offered to nobody");
        // A less important one does not stand in its way.
        let (s, _a, _b, waker) = sync_setup();
        s.add_with(8, 0, LOWEST, 1 << 0);
        assert!(s.sync_fits(&waker, 0, true), "a background thread queued does not keep it off");
        assert!(!s.sync_fits(&waker, 9, false), "no CPU 9");
        // More important than the waker, nothing queued: a call's request
        // fits (its caller waits now), a held one does not.
        let (s, _a, b, waker) = sync_setup();
        assert!(s.set_priority(b, -3, 1));
        assert!(s.sync_fits(&waker, 0, true), "a watched server called by a fair program sent across CPUs");
        assert!(!s.sync_fits(&waker, 0, false));
        // One of its own level queued: a held wake-up may wait behind it,
        // a call's request (strict) may not - the CPU may choose that one
        // first, its caller waiting.
        let (s, _a, _b, waker) = sync_setup();
        s.add_with(9, 0, 0, 1 << 0);
        assert!(s.sync_fits(&waker, 0, false), "a held wake-up kept off by an equal one");
        assert!(!s.sync_fits(&waker, 0, true), "a call's request queued behind an equal one");
        let _ = a;
    }

    /// ipc-direct-1: a sync wake-up replaced by a second on the same CPU
    /// is released first (threads.rs's `release_previous_sync`): its
    /// thread, still queued there, is offered to the idling CPU - never
    /// left in the waker's queue unoffered.
    #[test]
    fn a_sync_wake_up_released_before_the_next_is_offered_to_an_idle_cpu() {
        let (s, a, b, waker) = sync_setup();
        assert!(s.wake_by_sync(&waker, 0));
        assert_eq!(s.queued_on(0), [b]);
        assert!(s.sync_keeps(&waker, 0));
        assert!(!s.sync_keeps(&waker, 1), "kept by the other CPU");
        // A second sync wake-up on CPU 0 releases the first before it.
        assert!(s.sync_release(0), "a thread still queued not said to be");
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "the first thread was offered to nobody");
        s.pick_next(1);
        assert_eq!(s.current(1), b);
        assert_eq!(s.current(0), a);
        // With nothing kept, a release does nothing.
        assert!(!s.sync_keeps(&waker, 0), "released, still said to be kept");
        assert!(!s.sync_release(0));
        assert_eq!(s.take_pokes().to_mask(), 0);
    }

    /// ipc-direct-1: a kept sync wake-up whose thread has run and waits
    /// again is not "kept" any more - a pipe's next write must wake it,
    /// though the CPU's record of it is not yet released.
    #[test]
    fn a_kept_sync_wake_up_that_ran_and_waits_again_is_not_kept() {
        let (s, a, b, waker) = sync_setup();
        assert!(s.wake_by_sync(&waker, 0));
        assert!(s.sync_keeps(&waker, 0), "queued and kept");
        // The waker waits; CPU 0 runs b, which then waits again.
        assert_eq!(s.current(0), a);
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_eq!(s.current(0), b);
        assert!(s.sync_keeps(&waker, 0), "running, its wake-up would do nothing");
        s.suspend_current(0, State::Blocked);
        assert!(!s.sync_keeps(&waker, 0), "a waiting thread said kept: its wake-up would be lost");
        assert!(s.wake_by_sync(&waker, 0), "and its wake-up wakes it");
    }

    #[test]
    fn a_sync_wake_up_to_a_cpu_the_thread_may_not_run_on_is_an_ordinary_one() {
        let (s, _a, b, waker) = sync_setup();
        assert!(s.set_affinity(b, 1 << 1, 0));
        s.take_pokes();
        assert!(s.wake_by_sync(&waker, 0));
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "CPU 1 not told");
        assert!(s.queued_on(0).is_empty());
    }

    /// K251: one CPU, 1 running, and 2 waiting off the CPU, after a turn
    /// of its own (its waker kept), in `state`.
    fn hand_over_setup(state: State) -> (Scheduler, Waker) {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.add(2, 0);
        assert_eq!(next(&s), 1);
        assert_eq!(next(&s), 2);
        let two = s.current_waker(0);
        s.suspend_current(0, state);
        assert_eq!(next(&s), 1);
        s.take_reschedule(0);
        (s, two)
    }

    #[test]
    fn a_held_thread_is_switched_to_straight_with_the_rest_of_the_slice() {
        let (s, two) = hand_over_setup(State::Blocked);
        s.tick(1, 0);
        assert_eq!(s.slice_left_on(0), SLICE - 1, "1 has used a tick of its slice");
        let one = s.current_waker(0);
        assert_eq!(s.hold_by(&one, 0), Hold::NotWaiting, "1 runs: nothing to hold");
        assert_eq!(s.hold_by(&two, 0), Hold::Held);
        assert_eq!(s.state(2), Some(State::Ready));
        assert!(s.queued_on(0).is_empty(), "held: in no queue");
        assert!(!s.wake_by(&two, 0), "held: runnable already, so no other waker queues it");
        assert!(s.queued_on(0).is_empty());
        s.suspend_current(0, State::Blocked);
        let (switch, _, _) = s.hand_over(0, &two, None).expect("handed over");
        assert_eq!(switch, Switch { from: 1, to: 2 });
        assert_eq!(s.current(0), 2);
        assert_eq!(s.state(1), Some(State::Blocked));
        assert_eq!(s.slice_left_on(0), SLICE - 1, "the rest of the slice handed over, not a fresh one");
        s.check_consistent();
        // And it runs as any thread chosen: its waker woken, it gives
        // way when the slice it was handed ends.
        assert!(s.wake_by(&one, 0));
        s.tick(2, 0);
        assert!(s.take_reschedule(0), "the handed slice ran out with 1 waiting");
        assert_eq!(next(&s), 1);
    }

    #[test]
    fn a_sleeper_held_leaves_its_sleepers_set() {
        let (s, two) = hand_over_setup(State::Sleeping(50));
        assert_eq!(s.sleepers_on(0), [(50, 2)]);
        assert_eq!(s.hold_by(&two, 0), Hold::Held);
        assert!(s.sleepers_on(0).is_empty(), "its time would wake it again");
        s.suspend_current(0, State::Blocked);
        assert!(s.hand_over(0, &two, None).is_some());
        assert_eq!(s.current(0), 2);
        s.check_consistent();
    }

    #[test]
    fn a_held_thread_waits_behind_a_more_important_one() {
        let (s, two) = hand_over_setup(State::Blocked);
        assert_eq!(s.hold_by(&two, 0), Hold::Held);
        s.add_with(3, 0, -5, ANY_CPU);
        s.suspend_current(0, State::Blocked);
        assert_eq!(s.hand_over(0, &two, None), None);
        assert_eq!(s.current(0), 1, "nothing changed");
        assert!(s.release_held(&two, 0));
        assert_eq!(s.queued_on(0), [3, 2]);
        assert_eq!(next(&s), 3, "the choice pick_next makes");
        assert_eq!(s.queued_on(0), [2]);
        s.check_consistent();
    }

    #[test]
    fn a_held_thread_waits_behind_an_equal_that_came_first() {
        // Real-time threads of one priority: first come, first served.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, -5, ANY_CPU);
        s.add_with(2, 0, -5, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert_eq!(next(&s), 2);
        let two = s.current_waker(0);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 1);
        s.add_with(3, 0, -5, ANY_CPU);
        assert_eq!(s.hold_by(&two, 0), Hold::Held);
        s.suspend_current(0, State::Blocked);
        assert_eq!(s.hand_over(0, &two, None), None, "3 was ready first");
        assert!(s.release_held(&two, 0));
        assert_eq!(next(&s), 3, "3 came first");
        assert_eq!(s.queued_on(0), [2]);
        s.check_consistent();
    }

    #[test]
    fn a_waker_woken_before_its_switch_keeps_its_cpu_and_hands_nothing_over() {
        let (s, two) = hand_over_setup(State::Blocked);
        assert_eq!(s.hold_by(&two, 0), Hold::Held);
        s.suspend_current(0, State::Blocked);
        assert!(s.wake(1, 0), "its own wake-up came before the switch");
        assert_eq!(s.hand_over(0, &two, None), None);
        assert_eq!(s.current(0), 1);
        assert!(s.release_held(&two, 0));
        assert_eq!(s.queued_on(0), [2]);
        s.check_consistent();
    }

    #[test]
    fn a_thread_held_on_two_cpus_is_offered_to_nobody_and_run_here() {
        let (s, a, b, waker) = sync_setup();
        assert_eq!(s.hold_by(&waker, 0), Hold::Held);
        assert_eq!(s.take_pokes().to_mask(), 0, "the idling CPU 1 was interrupted");
        assert!(!s.take_reschedule(1));
        assert!(s.queued_on(0).is_empty() && s.queued_on(1).is_empty());
        s.suspend_current(0, State::Blocked);
        assert!(s.hand_over(0, &waker, None).is_some());
        assert_eq!(s.current(0), b);
        assert_eq!(s.state(a), Some(State::Blocked));
        assert_eq!(s.current(1), 100, "CPU 1 still idles");
        s.check_consistent();
    }

    #[test]
    fn a_thread_that_may_not_run_here_is_woken_not_held() {
        let (s, _a, b, waker) = sync_setup();
        assert!(s.set_affinity(b, 1 << 1, 0));
        s.take_pokes();
        assert_eq!(s.hold_by(&waker, 0), Hold::Woken);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "CPU 1 not told");
        assert_eq!(s.state(b), Some(State::Ready));
        assert!(s.queued_on(0).is_empty());
        s.check_consistent();
    }

    #[test]
    fn a_thread_not_yet_off_its_cpu_is_woken_not_held() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        let b = s.current(1);
        let waker = s.current_waker(1);
        s.suspend_current(1, State::Blocked);
        // CPU 1 has not switched away from b yet.
        assert_eq!(s.hold_by(&waker, 0), Hold::Woken);
        assert_eq!(s.state(b), Some(State::Running));
        assert_eq!(s.pick_next(1), None, "it stays, as any thread woken before it left");
        s.check_consistent();
    }

    #[test]
    fn lending_by_waker_needs_no_directory() {
        let (s, two) = hand_over_setup(State::Blocked);
        let lookups = || LOOKUPS.with(|n| n.get());
        let before = lookups();
        assert!(s.lend_more_by(&two, -3, 0));
        assert!(s.lend_more_by(&two, -1, 0), "a loan only grows");
        assert_eq!(lookups(), before, "a loan by waker looked a thread up");
        assert_eq!(s.running_priority(2), Some(-3));
        assert_eq!(s.priority(2), Some(DEFAULT));
    }

    #[test]
    fn busy_threads_share_the_cpus_fairly_whatever_order_slices_end_in() {
        for (threads, cpus) in [(4u64, 2usize), (3, 2), (5, 2), (6, 4), (5, 4)] {
            let s = Scheduler::new(IDLE);
            for n in 1..cpus {
                s.add_cpu(100 * n as u64);
            }
            for id in 1..=threads {
                s.add(id, 0);
            }
            for cpu in 0..cpus {
                s.pick_next(cpu);
            }
            let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
            let mut ran = alloc::vec![0u32; threads as usize + 1];
            for _ in 0..4000 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let cpu = (seed % cpus as u64) as usize;
                let current = s.current(cpu);
                if current <= threads {
                    ran[current as usize] += 1;
                }
                s.tick_slice(cpu);
                if s.take_reschedule(cpu) {
                    s.pick_next(cpu);
                }
            }
            let total: u32 = ran.iter().sum();
            let fair = total / threads as u32;
            for id in 1..=threads as usize {
                assert!(
                    ran[id] * 10 >= fair * 7 && ran[id] * 10 <= fair * 13,
                    "{threads} threads on {cpus} CPUs: thread {id} had {} ticks, fair is {fair}: {ran:?}",
                    ran[id]
                );
            }
        }
    }

    /// Entry 129's bug 1, as `schedbench`'s "fair" met it (found with
    /// counters in the kernel, K101's entry): four busy threads on two
    /// CPUs, three on CPU 1 and one on CPU 0, where services - threads
    /// that CPU 0 wakes at every tick and that block as soon as they run
    /// - keep CPU 0's queue from ever being empty. A CPU that took from
    /// its own queue first among equals never looked at the other's: CPU
    /// 0 kept its busy thread nearly to itself (1956 ms of CPU in 2 s)
    /// while the three took turns on CPU 1 (about 660 each). Taking the
    /// one that joined first, from any queue, they share: 1000 ticks
    /// each here. (That rule failed this test with 2000, 667, 667, 666.)
    #[test]
    fn busy_threads_share_the_cpus_though_services_keep_one_queue_never_empty() {
        let s = two_cpus();
        let (busy, services) = ([1u64, 2, 3, 4], [10u64, 11]);
        s.add(1, 0);
        s.pick_next(0);
        s.add(2, 1);
        s.pick_next(1);
        // 3 and 4 wait on CPU 1: pinned there until they first run.
        for id in [3, 4] {
            s.add_with(id, 1, DEFAULT, 1 << 1);
        }
        for id in services {
            s.add(id, 0);
        }
        // A service chosen runs for a moment and blocks again: no time
        // passes. A pinned busy thread is set free once it runs.
        let settle = |cpu: usize| loop {
            let id = s.current(cpu);
            if services.contains(&id) {
                s.suspend_current(cpu, State::Blocked);
                s.pick_next(cpu);
            } else {
                if s.affinity(id) == Some(1 << 1) {
                    s.set_affinity(id, ANY_CPU, cpu);
                }
                break;
            }
        };
        let mut ran = [0u32; 5];
        for t in 0..2100u64 {
            s.wake(services[(t % 2) as usize], 0);
            // Each CPU's time accounted at its tick, as the kernel does
            // (K99): what makes a thread that kept CPU 0 wait its turn.
            s.account(0, 10_000_000);
            s.account(1, 10_000_000);
            s.tick(t, 0);
            s.tick_slice(1);
            s.take_pokes();
            for cpu in 0..2 {
                if s.take_reschedule(cpu) {
                    s.pick_next(cpu);
                }
                settle(cpu);
                let id = s.current(cpu);
                if t >= 100 && busy.contains(&id) {
                    ran[id as usize] += 1;
                }
            }
        }
        let total: u32 = ran.iter().sum();
        let fair = total / 4;
        for id in busy {
            let got = ran[id as usize];
            assert!(got * 10 >= fair * 7 && got * 10 <= fair * 13, "thread {id} ran {got} ticks, fair is {fair}: {ran:?}");
        }
        s.check_consistent();
    }

    #[test]
    fn three_busy_threads_on_two_cpus_share_them_fairly() {
        let s = two_cpus();
        for id in 1..=3 {
            s.add(id, 0);
        }
        s.pick_next(0);
        s.pick_next(1);
        let mut ran = [0u32; 4];
        for _ in 0..300 {
            for cpu in 0..2 {
                ran[s.current(cpu) as usize] += 1;
                end_slice(&s, cpu);
            }
        }
        // 600 slices among three: 200 each, if fair. Each gets most of
        // that, not 300 for one and 150 for the others.
        for id in 1..=3 {
            assert!((170..=230).contains(&ran[id]), "thread {id} ran {} slices of 600: {ran:?}", ran[id]);
        }
        sleepers_match(&s);
    }

    // ---- CPUs offline and back (K256) ---------------------------------

    /// Four CPUs, idle threads 0, 101, 102, 103.
    fn four_cpus() -> Scheduler {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            assert_eq!(s.add_cpu(100 + cpu as u64), cpu);
        }
        s
    }

    /// Every CPU chooses, `rounds` times over: what each ran.
    fn run_rounds(s: &Scheduler, rounds: usize) -> Vec<BTreeSet<ThreadId>> {
        let mut ran = alloc::vec![BTreeSet::new(); s.cpu_count()];
        for _ in 0..rounds {
            for cpu in 0..s.cpu_count() {
                s.pick_next_yielding(cpu);
                if !s.is_idle(s.current(cpu)) {
                    ran[cpu].insert(s.current(cpu));
                }
            }
        }
        ran
    }

    #[test]
    fn an_offline_cpu_runs_nothing_and_its_threads_run_elsewhere() {
        let s = four_cpus();
        for id in 1..=8 {
            s.add(id, 2); // made ready on CPU 2: offered there first
        }
        run_rounds(&s, 2);
        assert!(!s.is_idle(s.current(2)), "CPU 2 runs a thread before it goes");
        s.take_pokes();
        assert_eq!(s.offline(2, 0), Ok(()));
        assert!(s.queued_on(2).is_empty(), "its queue moved: {:?}", s.queued());
        assert!(s.take_pokes().contains(2) || s.reschedule_of(2), "CPU 2 not asked to give up its thread");
        s.check_consistent();
        let ran = run_rounds(&s, 20);
        assert!(s.is_idle(s.current(2)), "CPU 2 runs {} offline", s.current(2));
        assert!(ran[2].is_empty(), "CPU 2 ran {:?} offline", ran[2]);
        let elsewhere: BTreeSet<ThreadId> = ran.iter().flatten().copied().collect();
        assert_eq!(elsewhere, (1..=8).collect(), "every thread still runs, on the other three");
        assert!(!s.online().contains(2));
        s.check_consistent();
        // Back: it takes threads again.
        assert!(s.bring_online(2));
        let ran = run_rounds(&s, 20);
        assert!(!ran[2].is_empty(), "CPU 2 ran nothing after it came back");
        s.check_consistent();
    }

    #[test]
    fn offline_is_refused_for_cpu_0_a_pinned_thread_and_twice() {
        let s = four_cpus();
        assert_eq!(s.offline(0, 0), Err(Offline::KeepsTime));
        assert_eq!(s.offline(4, 0), Err(Offline::NoSuchCpu));
        s.add_with(7, 0, 0, 1 << 2);
        assert_eq!(s.offline(2, 0), Err(Offline::Pinned(7)), "thread 7 may run on CPU 2 alone");
        assert!(s.online().contains(2), "refused: nothing changed");
        // Allowed on 2 and 3: 3 stays.
        assert!(s.set_affinity(7, 0b1100, 0));
        assert_eq!(s.offline(2, 0), Ok(()));
        assert_eq!(s.offline(2, 0), Err(Offline::Already));
        // Now 3 is the last of its CPUs: refused.
        assert_eq!(s.offline(3, 0), Err(Offline::Pinned(7)));
        assert!(!s.bring_online(0), "CPU 0 was never offline");
        assert!(s.bring_online(2));
        assert!(!s.bring_online(2), "brought back twice");
    }

    #[test]
    fn a_thread_kept_to_offline_cpus_only_is_kept_runnable() {
        let s = four_cpus();
        s.add(1, 0);
        assert_eq!(s.offline(3, 0), Ok(()));
        // Set after: its only CPU is offline - every online one, as
        // Linux's "no longer affine".
        assert!(s.set_affinity(1, 1 << 3, 0));
        assert_eq!(s.affinity(1), Some(s.online().to_mask()));
        // Made after: the same.
        s.add_with(2, 0, 0, 1 << 3);
        assert_eq!(s.affinity(2), Some(0b0111));
        let ran = run_rounds(&s, 10);
        assert!(ran[3].is_empty());
        assert!(ran.iter().flatten().any(|&t| t == 2), "thread 2 never ran");
        s.check_consistent();
    }

    #[test]
    fn a_thread_woken_after_its_cpu_left_is_queued_elsewhere() {
        let s = four_cpus();
        s.add(5, 2);
        run_rounds(&s, 1);
        let on = (0..4).find(|&c| s.current(c) == 5).expect("thread 5 runs");
        s.suspend_current(on, State::Blocked);
        s.pick_next(on); // it last ran on `on`
        if on != 0 {
            assert_eq!(s.offline(on, 0), Ok(()));
        }
        s.take_pokes();
        assert!(s.wake(5, on));
        if on != 0 {
            assert!(s.queued_on(on).is_empty(), "woken into an offline CPU's queue");
            assert!(!s.take_pokes().contains(on), "an offline CPU offered a thread");
        }
        let ran = run_rounds(&s, 3);
        assert!(ran.iter().flatten().any(|&t| t == 5));
        s.check_consistent();
    }

    /// The race the lock closes: a thread made ready chooses CPU 2's
    /// queue, and CPU 2 goes offline before the thread is pushed there.
    /// The push sees the flag under the lock and chooses again.
    #[test]
    fn a_cpu_going_offline_between_choice_and_push_gets_nothing() {
        let s = std::sync::Arc::new(four_cpus());
        // CPUs 0, 1, 3 busy: an idle CPU 2 is the one offered.
        for (id, cpu) in [(10, 0), (11, 1), (13, 3)] {
            s.add_with(id, cpu, 0, 1 << cpu);
            s.pick_next(cpu);
        }
        assert!(s.idling(2));
        // `offline`'s first step, at that moment: the flag, under CPU 2's
        // lock. (All of `offline` here would wait for thread 20's
        // settings, which this same thread holds as it pushes; on two
        // CPUs it waits for the push to end, and drains it after.)
        let other = s.clone();
        at_race("chosen", move || {
            let _guard = other.cpus[2].local.lock();
            other.cpus[2].offline.store(true, SeqCst);
        });
        s.add(20, 0);
        assert!(s.queued_on(2).is_empty(), "pushed into CPU 2's queue after it went: {:?}", s.queued());
        assert!(s.queued().contains(&20), "thread 20 lost");
        s.check_consistent();
    }

    /// CPUs going offline and back while others make threads ready and
    /// choose, on real threads: no thread lost, the queues consistent.
    #[test]
    #[cfg_attr(miri, ignore = "real threads for seconds")]
    fn offline_and_back_while_threads_are_made_ready_on_every_cpu() {
        use std::sync::atomic::AtomicBool as Flag;
        let s = std::sync::Arc::new(four_cpus());
        for id in 1..=12 {
            s.add(id, (id % 4) as usize);
        }
        let stop = std::sync::Arc::new(Flag::new(false));
        let cpus: Vec<_> = (0..4)
            .map(|cpu| {
                let (s, stop) = (s.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut n = 0u64;
                    while !stop.load(SeqCst) {
                        s.pick_next_yielding(cpu);
                        let me = s.current(cpu);
                        // (Whether an offline CPU ran something is the
                        // tests above: here a CPU may be taken offline
                        // and back between any two of its steps.)
                        if !s.is_idle(me) {
                            n += 1;
                            if n % 3 == 0 {
                                // Blocks, and is woken from here at once.
                                s.suspend_current(cpu, State::Blocked);
                                s.pick_next(cpu);
                                s.wake(me, cpu);
                            }
                        }
                    }
                })
            })
            .collect();
        for round in 0..300 {
            let cpu = 1 + round % 3;
            let _ = s.offline(cpu, 0);
            std::thread::yield_now();
            s.bring_online(cpu);
        }
        stop.store(true, SeqCst);
        for cpu in cpus {
            cpu.join().unwrap();
        }
        // Every thread is still somewhere: running or queued.
        let mut found: BTreeSet<ThreadId> = s.queued().into_iter().collect();
        for cpu in 0..4 {
            if !s.is_idle(s.current(cpu)) {
                found.insert(s.current(cpu));
            }
        }
        assert_eq!(found, (1..=12).collect(), "threads lost");
        s.check_consistent();
    }

    #[test]
    fn two_cpus_take_different_threads_from_the_one_queue() {
        let s = two_cpus();
        s.add(1, 0);
        s.add(2, 0);
        assert_eq!(s.pick_next(0), Some(Switch { from: IDLE, to: 1 }));
        assert_eq!(s.pick_next(1), Some(Switch { from: 100, to: 2 }));
        assert_eq!((s.current(0), s.current(1)), (1, 2));
        assert_eq!(s.cpu_of(2), Some(1));
        // Nobody else is waiting: each keeps its CPU.
        assert_eq!(s.pick_next(0), None);
        assert_eq!(s.pick_next(1), None);
    }

    #[test]
    fn a_thread_runs_on_whichever_cpu_is_free() {
        let s = two_cpus();
        s.add(1, 0);
        s.pick_next(0);
        assert_eq!(s.cpu_of(1), Some(0));
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_eq!(s.cpu_of(1), None);
        // Woken by something that happened on CPU 1, which is idle and
        // so takes it: the thread has moved.
        assert!(s.wake(1, 1));
        assert!(s.take_reschedule(1));
        s.pick_next(1);
        assert_eq!(s.cpu_of(1), Some(1));
    }

    #[test]
    fn each_cpu_falls_back_to_its_own_idle_thread() {
        let s = two_cpus();
        s.add(1, 0);
        s.add(2, 0);
        s.pick_next(0);
        s.pick_next(1);
        s.suspend_current(0, State::Blocked);
        s.suspend_current(1, State::Blocked);
        assert_eq!(s.pick_next(1), Some(Switch { from: 2, to: 100 }));
        assert_eq!(s.pick_next(0), Some(Switch { from: 1, to: IDLE }));
        assert!(!s.queued().contains(&IDLE) && !s.queued().contains(&100));
        assert!(s.is_idle(100) && s.is_idle(IDLE) && !s.is_idle(1));
    }

    #[test]
    fn woken_before_leaving_its_cpu_a_thread_is_not_put_in_the_queue() {
        // The race that only exists with two CPUs. Thread 1, on CPU 0,
        // says it will block. Before it has switched away, CPU 1 wakes
        // it. In the queue, CPU 1 could take it and run it - on a stack
        // CPU 0 is still using.
        let s = two_cpus();
        s.add(1, 0);
        s.pick_next(0);
        s.suspend_current(0, State::Blocked);
        assert!(s.wake(1, 1));
        assert!(s.queued().is_empty(), "a thread still on a CPU was queued");
        assert!(!s.take_reschedule(1), "there is nothing for CPU 1 to take");
        assert_eq!(s.pick_next(1), None);
        assert_eq!(s.state(1), Some(State::Running));
        // And CPU 0, reaching the switch, finds no reason to leave.
        assert_eq!(s.pick_next(0), None);
        assert_eq!(s.current(0), 1);
    }

    #[test]
    fn a_sleeper_whose_time_comes_before_it_left_its_cpu_stays_too() {
        let s = two_cpus();
        s.add(1, 1);
        s.pick_next(1);
        s.suspend_current(1, State::Sleeping(5));
        s.tick(5, 0); // the time is kept on CPU 0
        assert!(s.queued().is_empty());
        assert_eq!(s.state(1), Some(State::Running));
        assert_eq!(s.pick_next(1), None);
    }

    #[test]
    fn a_wait_can_be_taken_back() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.pick_next(0);
        s.suspend_current(0, State::Blocked);
        s.resume_current(0);
        assert_eq!(s.state(1), Some(State::Running));
        assert_eq!(s.pick_next(0), None);
        // Taking back what was not there changes nothing.
        s.resume_current(0);
        assert_eq!(s.state(1), Some(State::Running));
        // Exiting cannot be taken back.
        s.suspend_current(0, State::Exited);
        s.resume_current(0);
        assert_eq!(s.state(1), Some(State::Exited));
    }

    #[test]
    fn an_exited_thread_is_not_forgotten_while_any_cpu_is_on_it() {
        let s = two_cpus();
        s.add(1, 0);
        s.pick_next(1); // CPU 1 takes it
        s.suspend_current(1, State::Exited);
        assert!(!s.remove(1), "CPU 1 is still on its stack");
        s.pick_next(1);
        assert!(s.remove(1));
    }

    #[test]
    fn an_idle_cpu_takes_work_at_its_tick_and_a_busy_one_at_the_end_of_its_slice() {
        let s = two_cpus();
        s.add(1, 0);
        s.pick_next(0);
        s.take_reschedule(0);
        // Thread 2 is made on CPU 0, which is busy; CPU 1 idles, and is
        // to be interrupted. Suppose that interrupt never comes:
        s.add(2, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b10);
        assert!(s.take_reschedule(1));
        assert!(!s.take_reschedule(1));
        s.tick_slice(1);
        assert!(s.take_reschedule(1), "the idle CPU's tick still finds the work");
        s.pick_next(1);
        assert_eq!(s.current(1), 2);
        // With both busy and nobody waiting, slices never end.
        for _ in 0..10 {
            s.tick_slice(0);
            s.tick_slice(1);
        }
        assert!(!s.take_reschedule(0) && !s.take_reschedule(1));
        s.add(3, 0);
        s.tick_slice(1);
        assert!(!s.take_reschedule(1));
        s.tick_slice(1);
        assert!(s.take_reschedule(1));
    }

    // ---- The idle loop's last look (K?-cpu2-idle) ---------------------

    /// CPU 1's mechanism under `idle_round`, with CPU 0's moves (steps 2
    /// to 5 of `idle_round`'s comment) played at the `at`th point at
    /// which CPU 1 lets interrupts in - or, if it halts first, while it
    /// is halted, as the interrupt that wakes it.
    struct IdleModel<'a> {
        s: &'a Scheduler,
        enabled: bool,
        at: usize,
        points: usize,
        played: bool,
        /// An interrupt sent to CPU 1 and not yet taken.
        pending: bool,
        /// Halted with nothing pending, and nothing more to come.
        asleep: bool,
    }

    impl IdleModel<'_> {
        /// Step 2: CPU 0 offers thread 2 to CPU 1 and interrupts it, then
        /// takes thread 2 itself (its own thread 1 blocks).
        fn play(&mut self) {
            let s = self.s;
            self.played = true;
            s.add(2, 0);
            assert!(s.take_pokes().contains(1), "CPU 1 claimed, and to be interrupted");
            s.suspend_current(0, State::Blocked);
            s.pick_next(0);
            assert_eq!(s.current(0), 2, "CPU 0 took thread 2 back");
            self.pending = true;
        }

        /// Steps 3 to 5: CPU 1 takes the interrupt - `preempt_if_needed`,
        /// then `schedule` - and CPU 0 offers thread 3 between CPU 1's
        /// choosing and its `tell_idle_cpus`.
        fn take_interrupt(&mut self) {
            let s = self.s;
            self.pending = false;
            if !s.take_reschedule(1) {
                return;
            }
            assert_eq!(s.pick_next(1), None, "thread 2 is gone: CPU 1 idles on");
            assert!(!s.take_reschedule(1), "`schedule` looks once more: nothing yet");
            s.add(3, 0);
            let collected = s.take_pokes();
            assert!(collected.contains(1) && collected.without(1).is_empty(), "CPU 1 collects its own mark, and sends nothing");
            assert!(s.take_pokes().is_empty(), "CPU 0 finds nothing to send");
        }
    }

    impl IdleCpu for IdleModel<'_> {
        fn write_queued(&mut self) -> bool {
            false
        }
        fn disable_interrupts(&mut self) {
            self.enabled = false;
        }
        fn enable_interrupts(&mut self) {
            self.enabled = true;
            if self.pending {
                self.take_interrupt();
            }
        }
        fn stop_ticks(&mut self) {}
        fn halt(&mut self) {
            if !self.pending && !self.played {
                self.play(); // what wakes it
            }
            if self.pending {
                if self.enabled {
                    self.take_interrupt();
                }
                return;
            }
            self.asleep = true;
        }
        fn preempt(&mut self) {
            if self.s.take_reschedule(1) {
                self.s.pick_next(1);
            }
        }
        fn between(&mut self) {
            if self.enabled && !self.played {
                self.points += 1;
                if self.points == self.at {
                    self.play();
                }
            }
            if self.enabled && self.pending {
                self.take_interrupt();
            }
        }
    }

    /// The idle loop as it was: the look made with interrupts on, then
    /// `stop_ticks_while_idle`, then the old `wait_for_interrupt` (since
    /// removed; on AArch64 `msr daifclr` and `wfi`: an interrupt between
    /// the two returns to the `wfi`).
    fn old_idle_round(s: &Scheduler, cpu: usize, here: &mut IdleModel) {
        while here.write_queued() {
            here.between();
        }
        here.between();
        if s.reschedule_pending(cpu) {
            here.between();
            here.preempt();
            return;
        }
        here.between();
        here.disable_interrupts();
        here.stop_ticks();
        here.enable_interrupts();
        here.between();
        here.enable_interrupts();
        here.between();
        here.halt();
    }

    /// CPU 0 runs thread 1; CPU 1 idles, interrupts on (as they are in
    /// its loop after its first interrupt). CPU 0's moves come at point
    /// `at`. Whether CPU 1 ends up running thread 3, and whether it went
    /// to sleep for ever still claimed.
    fn idle_cpu_after_moves_at(at: usize, old: bool) -> (bool, bool) {
        let s = two_cpus();
        s.add(1, 0);
        s.pick_next(0);
        s.take_reschedule(0);
        s.take_pokes();
        let mut m = IdleModel { s: &s, enabled: true, at, points: 0, played: false, pending: false, asleep: false };
        for _ in 0..8 {
            if old {
                old_idle_round(&s, 1, &mut m);
            } else {
                s.idle_round(1, &mut m);
            }
            if m.asleep || s.current(1) == 3 {
                break;
            }
        }
        (s.current(1) == 3, m.asleep && s.reschedule_pending(1))
    }

    #[test]
    fn an_idle_cpu_never_halts_claimed() {
        // The old order loses CPU 1 when the moves come after its look.
        assert_eq!(idle_cpu_after_moves_at(2, true), (false, true), "the old idle loop: asleep, claimed, thread 3 waiting");
        // `idle_round`: wherever they come, CPU 1 runs thread 3.
        for at in 1..=8 {
            assert_eq!(idle_cpu_after_moves_at(at, false), (true, false), "moves at point {at}");
        }
    }

    /// idle-loop-1: a CPU whose halt is woken by a write to its
    /// `reschedule` (x86's mwait) arms it before the last look, with
    /// interrupts masked. A request made just after the arming - another
    /// CPU's, which in `mwait` only the monitor would see - is found by
    /// the look, and the CPU does not halt. Were it armed after the look,
    /// the CPU would sleep through it.
    struct ArmModel<'a> {
        s: &'a Scheduler,
        enabled: bool,
        armed: bool,
        halted: bool,
        preempted: bool,
    }

    impl IdleCpu for ArmModel<'_> {
        fn write_queued(&mut self) -> bool {
            false
        }
        fn disable_interrupts(&mut self) {
            self.enabled = false;
        }
        fn enable_interrupts(&mut self) {
            self.enabled = true;
        }
        fn stop_ticks(&mut self) {}
        fn arm(&mut self, watch: &AtomicBool) {
            assert!(!self.enabled, "armed with interrupts masked");
            assert!(core::ptr::eq(watch, &*self.s.cpus[1].reschedule), "armed on this CPU's own word");
            self.armed = true;
            // Another CPU asks CPU 1 to choose, just now.
            self.s.cpus[1].reschedule.store(true, SeqCst);
        }
        fn halt(&mut self) {
            assert!(self.armed, "armed before the halt");
            self.halted = true;
        }
        fn preempt(&mut self) {
            self.preempted = true;
        }
    }

    #[test]
    fn a_request_just_after_the_arming_is_seen() {
        let s = one_busy_one_idle();
        let mut m = ArmModel { s: &s, enabled: true, armed: false, halted: false, preempted: false };
        s.idle_round(1, &mut m);
        assert!(m.armed && !m.halted && m.preempted, "seen by the look: CPU 1 chose again, and never halted");
    }

    /// mwait-poll-1: a CPU asleep in MWAIT on its `reschedule` needs no
    /// interrupt - the write that asks it wakes it - and, woken so, it
    /// chooses at once, though no interrupt's end did.
    struct PollModel<'a> {
        s: &'a Scheduler,
        sent: Option<(CpuSet, u32)>,
        preempted: bool,
    }

    impl IdleCpu for PollModel<'_> {
        fn write_queued(&mut self) -> bool {
            false
        }
        fn disable_interrupts(&mut self) {}
        fn enable_interrupts(&mut self) {}
        fn stop_ticks(&mut self) {}
        fn halt(&mut self) {
            // As x86's halt does with an mwait state: polling said, then
            // asleep. CPU 0 asks CPU 1 now and collects its pokes.
            self.s.set_polling(1, true);
            self.s.ask(1, 0);
            self.sent = Some(self.s.needing_interrupt(self.s.take_pokes()));
            // The write to the watched line ended the sleep.
            self.s.set_polling(1, false);
        }
        fn preempt(&mut self) {
            self.preempted = true;
        }
    }

    #[test]
    fn a_cpu_polling_in_mwait_is_woken_by_the_asking_with_no_interrupt() {
        let s = one_busy_one_idle();
        s.take_pokes();
        let mut m = PollModel { s: &s, sent: None, preempted: false };
        s.idle_round(1, &mut m);
        let (left, polled) = m.sent.expect("asked while asleep");
        assert!(left.is_empty() && polled == 1, "no interrupt for the polling CPU, counted as told");
        assert!(m.preempted, "woken by the line, it chose at once");
        // Not polling: the interrupt is sent, as before.
        s.ask(1, 0);
        let (left, polled) = s.needing_interrupt(s.take_pokes());
        assert_eq!((left.to_mask(), polled), (1 << 1, 0));
    }

    /// k252-wake-1: an idle CPU polling before its halt. What happens
    /// during the spin is `during`'s: another CPU asking it, an
    /// interrupt, or nothing (the window runs out).
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum DuringPoll {
        Asked,
        Interrupted,
        Nothing,
        /// An interrupt, then CPU 0 asks CPU 1 (after the interrupt's
        /// entry cleared `polling`, before the masked look).
        InterruptedThenAsked,
    }

    struct HaltPollModel<'a> {
        s: &'a Scheduler,
        window: u64,
        during: DuringPoll,
        enabled: bool,
        /// Interrupts masked at some point: the look before the halt.
        masked: bool,
        spun: bool,
        /// What CPU 0's ask left to send, and how many it counted as
        /// told with no interrupt.
        sent: Option<(CpuSet, u32)>,
        halted: bool,
        preempted: bool,
    }

    impl HaltPollModel<'_> {
        fn ask_from_0(&mut self) {
            self.s.ask(1, 0);
            self.sent = Some(self.s.needing_interrupt(self.s.take_pokes()));
        }
    }

    impl IdleCpu for HaltPollModel<'_> {
        fn write_queued(&mut self) -> bool {
            false
        }
        fn disable_interrupts(&mut self) {
            self.enabled = false;
            self.masked = true;
        }
        fn enable_interrupts(&mut self) {
            self.enabled = true;
        }
        fn stop_ticks(&mut self) {}
        fn halt(&mut self) {
            assert!(!self.s.cpus[1].polling.load(SeqCst), "never halted still saying it polls");
            self.halted = true;
        }
        fn preempt(&mut self) {
            assert!(!self.s.cpus[1].polling.load(SeqCst), "never chooses still saying it polls");
            self.preempted = self.s.take_reschedule(1);
        }
        fn poll_window_ns(&mut self) -> u64 {
            self.window
        }
        fn spin(&mut self, window_ns: u64, done: &dyn Fn() -> bool) {
            assert!(self.enabled && window_ns == self.window, "spins with interrupts on, for its window");
            assert!(self.s.cpus[1].polling.load(SeqCst), "says it polls while it spins");
            self.spun = true;
            assert!(!done(), "nothing yet");
            match self.during {
                DuringPoll::Asked => self.ask_from_0(),
                // The interrupt's entry (x86's `handle_interrupt`).
                DuringPoll::Interrupted => self.s.end_poll(1),
                DuringPoll::InterruptedThenAsked => {
                    self.s.end_poll(1);
                    self.ask_from_0();
                }
                DuringPoll::Nothing => return, // the window ran out
            }
            assert!(done(), "the spin ends on it");
        }
    }

    fn halt_poll_round(window: u64, during: DuringPoll) -> HaltPollModel<'static> {
        let s: &'static Scheduler = Box::leak(Box::new(one_busy_one_idle()));
        s.take_pokes();
        let mut m = HaltPollModel { s, window, during, enabled: true, masked: false, spun: false, sent: None, halted: false, preempted: false };
        s.idle_round(1, &mut m);
        m
    }

    #[test]
    fn a_cpu_polling_before_its_halt_is_asked_with_no_interrupt() {
        let m = halt_poll_round(50_000, DuringPoll::Asked);
        let (left, polled) = m.sent.expect("asked during the poll");
        assert!(left.is_empty() && polled == 1, "no interrupt for the polling CPU, counted as told");
        assert!(m.spun && m.preempted && !m.halted, "it chose at once, without halting");
        assert!(!m.masked, "straight from the poll: no masked look, no arming");
        assert!(!m.s.cpus[1].polling.load(SeqCst));
    }

    #[test]
    fn an_interrupt_ends_the_poll_and_asking_then_interrupts() {
        // The interrupt alone: the poll ends, the masked look finds
        // nothing, and the CPU halts.
        let m = halt_poll_round(50_000, DuringPoll::Interrupted);
        assert!(m.spun && m.halted && !m.preempted);
        // An ask after the interrupt's entry: polling is over, so the
        // interrupt is sent - and the CPU, which may have been switched
        // to another thread by that interrupt's end, hears it. Here it
        // stayed idle: the request is seen before the halt.
        let m = halt_poll_round(50_000, DuringPoll::InterruptedThenAsked);
        assert_eq!(m.sent.map(|(left, polled)| (left.to_mask(), polled)), Some((1 << 1, 0)), "interrupted, not counted as polled");
        assert!(m.preempted && !m.halted, "the look after the poll found it");
    }

    #[test]
    fn a_poll_whose_window_runs_out_halts_as_before() {
        let m = halt_poll_round(50_000, DuringPoll::Nothing);
        assert!(m.spun && m.halted && !m.preempted);
        assert!(!m.s.cpus[1].polling.load(SeqCst));
        // Asked while halted: the interrupt is sent.
        m.s.ask(1, 0);
        assert_eq!(m.s.needing_interrupt(m.s.take_pokes()).0.to_mask(), 1 << 1);
        // No window (no KVM, AArch64): no spin at all.
        let m = halt_poll_round(0, DuringPoll::Asked);
        assert!(!m.spun && m.halted && m.sent.is_none());
    }

    /// The end of a poll by an interrupt is only a clear of this CPU's
    /// word, and only when it was set.
    #[test]
    fn end_poll_clears_only_its_own_cpu() {
        let s = one_busy_one_idle();
        s.set_polling(0, true);
        s.set_polling(1, true);
        s.end_poll(1);
        assert!(s.cpus[0].polling.load(SeqCst) && !s.cpus[1].polling.load(SeqCst));
        s.end_poll(1);
        s.end_poll(MAX_CPUS); // out of range: nothing
        assert!(!s.cpus[1].polling.load(SeqCst));
    }

    /// spawn-6: the idle loop's work ahead runs with interrupts on, a
    /// step at a time, until there is none; and a request to choose that
    /// comes between two steps is answered before the next.
    struct AheadModel<'a> {
        s: &'a Scheduler,
        enabled: bool,
        steps: usize,
        left: usize,
        ask_at: usize,
        preempted_after: Option<usize>,
    }

    impl IdleCpu for AheadModel<'_> {
        fn write_queued(&mut self) -> bool {
            false
        }
        fn work_ahead(&mut self) -> bool {
            assert!(self.enabled, "work ahead with interrupts on");
            if self.left == 0 {
                return false;
            }
            self.left -= 1;
            self.steps += 1;
            if self.steps == self.ask_at {
                // A thread for CPU 1: its interrupt is taken at the next
                // point, and the switch with it.
                self.s.cpus[1].reschedule.store(true, SeqCst);
            }
            true
        }
        fn disable_interrupts(&mut self) {
            self.enabled = false;
        }
        fn enable_interrupts(&mut self) {
            self.enabled = true;
        }
        fn stop_ticks(&mut self) {}
        fn halt(&mut self) {}
        fn preempt(&mut self) {}
        fn between(&mut self) {
            if self.enabled && self.preempted_after.is_none() && self.s.take_reschedule(1) {
                self.preempted_after = Some(self.steps);
            }
        }
    }

    #[test]
    fn work_ahead_yields_to_a_woken_thread_at_once() {
        let s = one_busy_one_idle();
        let mut m = AheadModel { s: &s, enabled: true, steps: 0, left: 10, ask_at: 3, preempted_after: None };
        s.idle_round(1, &mut m);
        assert_eq!(m.preempted_after, Some(3), "taken right after the step it came in");
        assert_eq!(m.steps, 10, "the rest done after");
    }

    #[test]
    fn reschedule_has_a_cache_line_of_its_own() {
        let s = one_busy_one_idle();
        let word = &*s.cpus[1].reschedule as *const AtomicBool as usize;
        assert_eq!(word % 64, 0);
        assert_eq!(core::mem::size_of::<OwnLine<AtomicBool>>(), 64, "nothing after it on its line");
    }

    #[test]
    fn a_cpu_that_joins_late_takes_waiting_work() {
        let s = Scheduler::new(IDLE);
        for id in 1..=3 {
            s.add(id, 0);
        }
        s.pick_next(0);
        let cpu = s.add_cpu(100);
        assert!(s.take_reschedule(cpu));
        s.pick_next(cpu);
        assert_eq!(s.current(cpu), 2);
        assert_eq!(s.cpu_count(), 2);
    }

    /// Four CPUs, many threads, random operations in a random order of
    /// CPUs. After every step: no thread is on two CPUs, no thread on a
    /// CPU is in the queue, nothing is queued twice, no idle thread is
    /// queued or on another CPU, and what is on a CPU is Running or
    /// about to leave. And nobody starves.
    /// Two CPUs, CPU 0 running thread 1 and CPU 1 idling.
    fn one_busy_one_idle() -> Scheduler {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.pick_next(0);
        s.add_cpu(100);
        assert_eq!(s.take_pokes().to_mask(), 0);
        s
    }

    #[test]
    fn a_thread_made_ready_on_a_busy_cpu_is_offered_to_an_idling_one() {
        let s = one_busy_one_idle();
        s.add(2, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b10, "CPU 1 idles and was not told");
        assert_eq!(s.take_pokes().to_mask(), 0, "told twice");
        // Told, it chooses again, and finds the thread.
        assert!(s.take_reschedule(1));
        assert_eq!(s.pick_next(1), Some(Switch { from: 100, to: 2 }));
        // The same for a thread that wakes.
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert!(s.wake(2, 0));
        assert_eq!(s.take_pokes().to_mask(), 0b10);
    }

    #[test]
    fn an_idling_cpu_that_makes_a_thread_ready_takes_it_itself_and_tells_nobody() {
        let s = one_busy_one_idle();
        s.add(2, 1);
        assert_eq!(s.take_pokes().to_mask(), 0);
        assert!(s.take_reschedule(1));
    }

    #[test]
    fn nobody_is_told_when_every_cpu_is_busy() {
        let s = one_busy_one_idle();
        s.add(2, 0);
        s.take_pokes();
        s.take_reschedule(1);
        s.pick_next(1);
        s.add(3, 0);
        assert_eq!(s.take_pokes().to_mask(), 0);
        assert!(!s.take_reschedule(0), "a busy CPU does not drop its thread for a new one");
    }

    #[test]
    fn two_threads_made_ready_at_once_go_to_two_cpus() {
        let s = one_busy_one_idle();
        s.add_cpu(200);
        s.add_cpu(300);
        s.add(2, 0);
        s.add(3, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b0110, "CPUs 1 and 2, one thread each");
        // A third thread gets the third CPU; a fourth has nobody left.
        s.add(4, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b1000);
        s.add(5, 0);
        assert_eq!(s.take_pokes().to_mask(), 0);
    }

    #[test]
    fn a_thread_that_gives_way_is_offered_to_an_idling_cpu() {
        // CPU 0 runs 1 with 2 waiting; CPU 1 arrives idling only now.
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.pick_next(0);
        s.add(2, 0);
        s.add_cpu(100);
        s.take_reschedule(1);
        s.take_pokes();
        // Thread 1 yields to 2 and joins the queue - where CPU 1 could
        // run it at once.
        assert_eq!(s.pick_next(0), Some(Switch { from: 1, to: 2 }));
        assert_eq!(s.take_pokes().to_mask(), 0b10);
    }

    #[test]
    fn a_cpu_told_for_nothing_just_goes_on_idling() {
        let s = one_busy_one_idle();
        s.add(2, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b10);
        // CPU 0 gets there first: its thread blocks and it takes 2.
        s.suspend_current(0, State::Blocked);
        assert_eq!(s.pick_next(0), Some(Switch { from: 1, to: 2 }));
        // CPU 1's interrupt arrives; there is nothing left.
        assert!(s.take_reschedule(1));
        assert_eq!(s.pick_next(1), None);
        assert_eq!(s.current(1), 100);
        // And it can be offered the next one.
        s.wake(1, 0);
        assert_eq!(s.take_pokes().to_mask(), 0b10);
    }

    /// K157 (idle-depth-1): a woken thread is offered to the idle CPU
    /// in the shallowest state first - and, once that one is claimed, to
    /// the deeper ones in the old order.
    #[test]
    fn a_woken_thread_goes_to_the_shallowest_idle_cpu() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0); // CPU 0 busy; CPUs 1-3 idle
        s.take_pokes();
        // CPUs 1 and 3 deep (C6's 200 us), CPU 2 shallow (C1E's 3 us).
        s.set_idle_exit(1, 200);
        s.set_idle_exit(2, 3);
        s.set_idle_exit(3, 200);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(2), [2], "the shallow CPU, not the next in order");
        assert_eq!(s.take_pokes().to_mask(), 1 << 2);
        s.add_with(3, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(1), [3], "CPU 2 claimed: the deep ones, in order");
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
        s.check_consistent();
    }

    /// With every idle CPU in the same state - no table, as in QEMU -
    /// the order is the old one: the next CPU after the waker's.
    #[test]
    fn idle_cpus_alike_keep_the_old_order() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0);
        s.take_pokes();
        for cpu in 1..4 {
            s.set_idle_exit(cpu, 50);
        }
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(1), [2]);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
    }

    /// K258: until a CPU says a depth, no scan for the shallowest; the
    /// first depth said turns it on for good, and a CPU back at 0 (awake)
    /// does not turn it off.
    #[test]
    fn idle_depths_are_looked_at_only_once_a_cpu_has_one() {
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        assert!(!s.depths.load(SeqCst));
        s.set_idle_exit(1, 0);
        assert!(!s.depths.load(SeqCst), "0 is awake, not a depth");
        s.set_idle_exit(1, 3);
        assert!(s.depths.load(SeqCst));
        s.set_idle_exit(1, 0);
        assert!(s.depths.load(SeqCst));
    }

    /// K255: on a hybrid CPU a woken thread goes to an idle core of its
    /// kind first - a background one to an efficiency core, any other to
    /// a performance core - and to any idle CPU once those are taken.
    #[test]
    fn a_hybrid_cpu_places_threads_by_core_kind() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0); // CPU 0 busy; CPUs 1-3 idle
        s.take_pokes();
        // CPUs 0 and 3 performance cores, 1 and 2 efficiency cores.
        s.set_efficiency(1, true);
        s.set_efficiency(2, true);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(3), [2], "a default thread: the idle performance core, not CPU 1 next in order");
        assert_eq!(s.take_pokes().to_mask(), 1 << 3);
        s.add_with(3, 0, LOWEST, ANY_CPU);
        assert_eq!(s.queued_on(1), [3], "a background thread: an efficiency core");
        assert_eq!(s.take_pokes().to_mask(), 1 << 1);
        // No performance core idles now: a default thread takes the
        // remaining efficiency core rather than wait.
        s.add_with(4, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(2), [4], "every fast core taken: any idle CPU");
        assert_eq!(s.take_pokes().to_mask(), 1 << 2);
        s.check_consistent();
    }

    /// K255's third tier: on a chip of prime, mid and little cores, a
    /// default thread goes to the prime core, then a mid one; a
    /// background thread to a little core, then a mid one; then any.
    #[test]
    fn three_tiers_place_threads_fastest_or_slowest_first() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..6 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0); // CPU 0 busy; CPUs 1-5 idle
        s.take_pokes();
        // CPU 0 and 5 prime, 2 and 4 mid, 1 and 3 little: in CPU order
        // a little core comes before each mid one.
        for (cpu, tier) in [(0, Tier::Prime), (1, Tier::Little), (2, Tier::Mid), (3, Tier::Little), (4, Tier::Mid), (5, Tier::Prime)] {
            s.set_tier(cpu, tier);
        }
        assert_eq!(s.tier_of(2), Tier::Mid);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(5), [2], "a default thread: the idle prime core");
        s.add_with(3, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(2), [3], "no prime core idle: a mid core before the little CPU 1");
        s.add_with(4, 0, LOWEST, ANY_CPU);
        assert_eq!(s.queued_on(1), [4], "a background thread: a little core");
        s.add_with(5, 0, LOWEST, ANY_CPU);
        assert_eq!(s.queued_on(3), [5], "the other little core");
        s.add_with(6, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(4), [6], "the last idle CPU, a mid core");
        s.check_consistent();
    }

    /// Two tiers set by `set_tier` (prime and little) behave exactly as
    /// `set_efficiency`'s two kinds; a mid core alone beside prime ones
    /// is a tier of its own.
    #[test]
    fn two_tiers_are_the_two_kinds() {
        let s = Scheduler::new(IDLE);
        for cpu in 1..4 {
            s.add_cpu(100 * (cpu as u64 + 1));
        }
        s.add(1, 0);
        s.pick_next(0);
        s.take_pokes();
        s.set_tier(1, Tier::Mid);
        s.set_tier(2, Tier::Mid);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(s.queued_on(3), [2], "prime and mid: a default thread to the prime core");
        s.add_with(3, 0, LOWEST, ANY_CPU);
        assert_eq!(s.queued_on(1), [3], "no little core: a background thread to a mid one");
        // Back to one tier: the old order.
        for cpu in 0..4 {
            s.set_tier(cpu, Tier::Prime);
        }
        assert!(!s.hybrid.load(SeqCst));
    }

    /// One kind only - every CPU marked efficient, or none, as on every
    /// CPU but a hybrid one - and the order is the old one.
    #[test]
    fn cpus_of_one_kind_keep_the_old_order() {
        for efficient in [false, true] {
            let s = Scheduler::new(IDLE);
            for cpu in 1..4 {
                s.add_cpu(100 * (cpu as u64 + 1));
            }
            s.add(1, 0);
            s.pick_next(0);
            s.take_pokes();
            for cpu in 0..4 {
                s.set_efficiency(cpu, efficient);
            }
            s.add_with(2, 0, DEFAULT, ANY_CPU);
            assert_eq!(s.queued_on(1), [2], "all efficient: {efficient}");
            s.add_with(3, 0, LOWEST, ANY_CPU);
            assert_eq!(s.queued_on(2), [3], "all efficient: {efficient}");
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn randomized_on_four_cpus() {
        // Far more threads than CPUs: nobody starves, and threads move.
        let (moved, _) = randomized(30);
        assert!(moved > 100, "threads did not move between CPUs");
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn randomized_with_cpus_to_spare() {
        // Fewer threads than CPUs: there is nearly always a CPU idling
        // when a thread wakes, and it must be told.
        let (_, poked) = randomized(3);
        assert!(poked > 100, "idling CPUs were hardly ever told of work: {poked} times");
    }

    /// K258 (scale-2): on 130 CPUs - three words of `queued`, the last
    /// partly used - threads doing random things, with everything that
    /// must always be true checked after every step, `queued` following
    /// every queue among it; and the threads still found and spread over
    /// the CPUs, though a choice now looks only into the queues `queued`
    /// names.
    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn randomized_on_130_cpus_with_the_queued_set() {
        const CPUS: usize = 130;
        let s = Scheduler::new(IDLE);
        for cpu in 1..CPUS {
            assert_eq!(s.add_cpu(10_000 + cpu as u64), cpu);
        }
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        const THREADS: u64 = 300;
        for id in 1..=THREADS {
            s.add(id, (random() % CPUS as u64) as usize);
        }
        let mut now = 0;
        let mut ran_on: BTreeMap<usize, u32> = BTreeMap::new();
        // 5000 steps: `check_consistent` looks at all 130 CPUs each time
        // (20 000 took the scheduler's tests from 7 to 60 seconds).
        for step in 0..5_000 {
            let cpu = (random() % CPUS as u64) as usize;
            if step % 64 == 0 {
                now += 1;
                s.tick(now, 0);
            }
            s.take_pokes();
            let on_idle = s.current(cpu) >= 10_000 || s.current(cpu) == IDLE;
            match random() % 10 {
                0 if !on_idle => s.suspend_current(cpu, State::Sleeping(now + random() % 5)),
                1 if !on_idle => s.suspend_current(cpu, State::Blocked),
                2 | 3 => {
                    s.wake(1 + random() % THREADS, cpu);
                }
                _ => {}
            }
            s.take_pokes();
            if random() % 3 != 0 {
                s.pick_next(cpu);
            }
            s.take_pokes();
            if s.current(cpu) < 10_000 && s.current(cpu) != IDLE {
                *ran_on.entry(cpu).or_default() += 1;
            }
            s.check_consistent();
        }
        // Spread: threads ran on CPUs in every word of the set.
        for word in 0..3 {
            let lo = word * 64;
            let hi = (lo + 64).min(CPUS);
            assert!((lo..hi).any(|c| ran_on.contains_key(&c)), "no thread ran on CPUs {lo}..{hi}");
        }
        assert!(ran_on.len() > CPUS / 2, "threads ran on only {} of {CPUS} CPUs", ran_on.len());
    }

    /// Four CPUs and `threads` threads doing random things in a random
    /// order, with everything that must always be true checked after
    /// every step. Returns how often a thread changed CPU, and how
    /// often an idling CPU was to be interrupted.
    fn randomized(threads: u64) -> (u32, u32) {
        const CPUS: usize = 4;
        let idle_of = |cpu: usize| if cpu == 0 { IDLE } else { 1000 + cpu as u64 };
        let s = Scheduler::new(IDLE);
        for cpu in 1..CPUS {
            assert_eq!(s.add_cpu(idle_of(cpu)), cpu);
        }
        // After each thing CPU `by` does: whoever is to be interrupted
        // for it idles, was offered a thread, and is not `by` itself.
        let interrupted = |s: &Scheduler, by: usize| {
            let pokes = s.take_pokes().to_mask();
            for other in 0..CPUS {
                if pokes & (1 << other) != 0 {
                    assert_eq!(s.current(other), idle_of(other), "busy CPU {other} was interrupted");
                    assert!(s.reschedule_of(other), "CPU {other} interrupted without an offer");
                    assert_ne!(other, by, "CPU {other} told itself");
                }
            }
            assert_eq!(pokes >> CPUS, 0, "a CPU that does not exist was interrupted");
            pokes.count_ones()
        };
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for id in 1..=threads {
            s.add(id, 0);
        }
        let mut now = 0;
        let mut ran = BTreeMap::new();
        let mut moved = 0u32;
        let mut poked = 0u32;
        let mut last_cpu: BTreeMap<ThreadId, usize> = BTreeMap::new();
        for step in 0..40_000 {
            let cpu = (random() % CPUS as u64) as usize;
            if step % CPUS == 0 {
                now += 1;
                s.tick(now, 0);
            } else {
                s.tick_slice(cpu);
            }
            poked += interrupted(&s, 0);
            let on_idle = s.current(cpu) == idle_of(cpu);
            match random() % 12 {
                0 if !on_idle => s.suspend_current(cpu, State::Sleeping(now + random() % 5)),
                1 if !on_idle => s.suspend_current(cpu, State::Blocked),
                // Blocks, and thinks better of it.
                2 if !on_idle => {
                    s.suspend_current(cpu, State::Blocked);
                    s.resume_current(cpu);
                }
                3 | 4 => {
                    s.wake(1 + random() % threads, cpu);
                }
                _ => {}
            }
            // Sometimes the switch does not follow at once: another CPU
            // gets in first, which is the whole difficulty.
            poked += interrupted(&s, cpu);
            if random() % 3 != 0 {
                s.pick_next(cpu);
            }
            poked += interrupted(&s, cpu);

            // No thread waits while a CPU idles unasked: if the queue
            // has threads, every idling CPU has been offered one - or
            // there are at least as many offers as threads.
            let offered = (0..CPUS).filter(|&c| s.current(c) == idle_of(c) && s.reschedule_of(c)).count();
            let idling = (0..CPUS).filter(|&c| s.current(c) == idle_of(c)).count();
            assert!(
                offered >= s.queued().len().min(idling),
                "step {step}: {} threads wait, {idling} CPUs idle, only {offered} were offered one",
                s.queued().len()
            );

            for a in 0..CPUS {
                let current = s.current(a);
                for b in a + 1..CPUS {
                    assert_ne!(current, s.current(b), "one thread on CPUs {a} and {b}");
                }
                assert!(!s.queued().contains(&current), "thread {current} is on CPU {a} and in the queue");
                assert!(!s.queued().contains(&idle_of(a)), "an idle thread is queued");
                if s.is_idle(current) {
                    assert_eq!(current, idle_of(a), "CPU {a} runs another CPU's idle thread");
                }
                assert_ne!(s.state(current), Some(State::Ready), "thread {current} is on CPU {a} and Ready");
                *ran.entry(current).or_insert(0u32) += 1;
                if !s.is_idle(current) && last_cpu.insert(current, a).is_some_and(|before| before != a) {
                    moved += 1;
                }
            }
            for (n, id) in s.queued().iter().enumerate() {
                assert!(!s.queued().iter().skip(n + 1).any(|other| other == id), "thread {id} queued twice");
                assert_eq!(s.state(*id), Some(State::Ready));
            }
            sleepers_match(&s);
        }
        for id in 1..=threads {
            assert!(ran.get(&id).copied().unwrap_or(0) > 50, "thread {id} starved");
        }
        (moved, poked)
    }
    // ---- Priorities and affinity (journal entry 124) ----------------------

    #[test]
    fn the_most_important_ready_thread_runs_first() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, 5, ANY_CPU);
        s.add_with(3, 0, -5, ANY_CPU);
        assert_eq!(s.queued(), [3, 1, 2], "the queue's order");
        assert_eq!(next(&s), 3);
    }

    #[test]
    fn a_less_important_thread_never_takes_the_cpu_from_a_more_important_one() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, -5, ANY_CPU);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        assert_eq!(next(&s), 1);
        for _ in 0..10 * SLICE {
            s.tick_slice(0);
            assert!(!s.take_reschedule(0), "a slice ended for a less important thread");
        }
        assert_eq!(next(&s), 1, "a yield gave the CPU to a less important thread");
        // Equals still take turns: round-robin within a priority.
        s.add_with(3, 0, -5, ANY_CPU);
        assert_eq!(next(&s), 3);
        assert_eq!(next(&s), 1);
    }

    #[test]
    fn a_woken_important_thread_takes_this_cpu_at_once() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, -5, ANY_CPU);
        assert_eq!(next(&s), 2);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 1);
        assert!(!s.take_reschedule(0));
        s.wake(2, 0);
        assert!(s.take_reschedule(0), "the woken thread waits out a slice behind a less important one");
        assert_eq!(s.take_pokes().to_mask(), 0, "nobody else needs telling");
        assert_eq!(next(&s), 2);
        assert_eq!(s.queued(), [1]);
    }

    #[test]
    fn a_sleeper_joins_the_set_of_its_cpu_and_any_cpu_may_wake_it() {
        let s = two_cpus();
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        s.pick_next(0);
        s.pick_next(1);
        let (on0, on1) = (s.current(0), s.current(1));
        assert!(on0 != IDLE && on1 != IDLE);
        s.suspend_current(0, State::Sleeping(50));
        s.suspend_current(1, State::Sleeping(20));
        assert_eq!(s.first_wake_on(0), Some(50));
        assert_eq!(s.first_wake_on(1), Some(20));
        assert_eq!(s.first_wake(), Some(20));
        sleepers_match(&s);
        // CPU 0's interrupt at 20 wakes the sleeper of CPU 1, not its own.
        s.wake_sleepers(20, 0);
        assert_eq!(s.state(on1), Some(State::Running), "still on CPU 1 until it switches");
        assert_eq!(s.state(on0), Some(State::Sleeping(50)));
        assert_eq!(s.first_wake_on(1), None);
        sleepers_match(&s);
    }

    #[test]
    fn a_woken_important_thread_takes_another_cpu_with_an_interrupt() {
        let s = two_cpus();
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, 3, ANY_CPU);
        s.add_with(9, 0, -5, ANY_CPU);
        s.take_pokes();
        assert_eq!(next(&s), 9);
        s.pick_next(1);
        assert_eq!(s.current(1), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        s.take_pokes();
        // Woken from CPU 1: CPU 0 runs the least important thread (3),
        // so CPU 0 is the one interrupted.
        s.wake(9, 1);
        assert_eq!(s.take_pokes().to_mask(), 1 << 0, "the CPU with the least important thread was not interrupted");
        assert!(s.take_reschedule(0));
        assert!(!s.take_reschedule(1));
    }

    #[test]
    fn a_thread_runs_only_on_the_cpus_it_may() {
        let s = two_cpus();
        s.add_with(1, 0, DEFAULT, 1 << 1);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "the idling CPU it may run on was not told");
        assert!(!s.take_reschedule(0), "a CPU it may not run on was offered it");
        assert_eq!(next(&s), IDLE, "CPU 0 took a thread pinned to CPU 1");
        s.pick_next(1);
        assert_eq!(s.current(1), 1);
        assert_eq!(s.affinity(1), Some(1 << 1));
    }

    #[test]
    fn a_running_thread_leaves_a_cpu_it_may_no_longer_use() {
        let s = two_cpus();
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.take_pokes();
        assert_eq!(next(&s), 1);
        assert!(s.set_affinity(1, 1 << 1, 0));
        assert!(s.take_reschedule(0), "the thread stayed on a CPU it may not use");
        assert_eq!(next(&s), IDLE);
        assert_eq!(s.take_pokes().to_mask(), 1 << 1, "CPU 1 was not told of it");
        s.pick_next(1);
        assert_eq!(s.current(1), 1);
    }

    #[test]
    fn a_new_priority_moves_a_queued_thread_and_can_end_a_running_ones_turn() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        s.add_with(3, 0, DEFAULT, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert!(s.set_priority(3, -1, 0));
        assert_eq!(s.queued(), [3, 2], "the queued thread did not move up");
        assert!(s.take_reschedule(0), "a more important thread waits behind a running one");
        assert_eq!(next(&s), 3);
        // 3 now lowers itself below the others: it gives way.
        assert!(s.set_priority(3, 1, 0));
        assert!(s.take_reschedule(0));
        assert_eq!(next(&s), 2);
        assert!(!s.set_priority(IDLE, -5, 0), "an idle thread has no priority to set");
        assert!(!s.set_priority(77, -5, 0), "a thread that is not there has no priority to set");
    }

    /// K65: a server lent a client's priority runs at it - ahead of busy
    /// threads of its own level - and back at its own once the loan is
    /// taken back; its own priority, as SCHED_GET reads it, never moves.
    #[test]
    fn a_lent_priority_is_run_at_and_given_back() {
        let s = Scheduler::new(IDLE);
        // 1 and 2 busy at the default; 3 a server at nice 10.
        s.add_with(1, 0, DEFAULT, ANY_CPU);
        s.add_with(2, 0, DEFAULT, ANY_CPU);
        s.add_with(3, 0, 10, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert_eq!(s.queued(), [2, 3]);
        // A call from a thread at -5 is taken by 3: it is lent -5.
        assert!(!s.holds_loan(3));
        assert!(s.lend(3, Some(-5), 0));
        assert!(s.holds_loan(3) && !s.holds_loan(1) && !s.holds_loan(IDLE));
        assert_eq!(s.queued(), [3, 2], "the server did not move ahead of the busy one");
        assert!(s.take_reschedule(0), "the server waits behind a running thread less important than its loan");
        assert_eq!(next(&s), 3);
        assert_eq!((s.priority(3), s.running_priority(3)), (Some(10), Some(-5)), "its own priority is its own");
        // The same loan again changes nothing.
        assert!(s.lend(3, Some(-5), 0));
        assert!(!s.take_reschedule(0));
        // Done: back at 10, it gives way.
        assert!(s.lend(3, None, 0));
        assert_eq!(s.running_priority(3), Some(10));
        assert!(s.take_reschedule(0));
        assert_eq!(next(&s), 2);
        // A sender less important than the server lends nothing.
        assert!(s.lend(3, Some(15), 0));
        assert_eq!(s.running_priority(3), Some(10));
        // A new priority set while lent: the loan still counts if it is
        // the more important one; dropped, the new own one is run at.
        assert!(s.lend(3, Some(-5), 0));
        assert!(s.set_priority(3, 5, 0));
        assert_eq!((s.priority(3), s.running_priority(3)), (Some(5), Some(-5)));
        assert!(s.set_priority(3, -8, 0));
        assert_eq!(s.running_priority(3), Some(-8), "an own priority more important than the loan wins");
        assert!(s.lend(3, None, 0));
        assert_eq!(s.running_priority(3), Some(-8));
        assert!(!s.lend(IDLE, Some(-5), 0), "an idle thread is lent nothing");
        // A loan grows, never shrinks, with the requests that come.
        assert!(s.set_priority(3, 10, 0));
        assert!(s.lend_more(3, 2, 0));
        assert!(s.lend_more(3, -3, 0));
        assert!(s.lend_more(3, 4, 0));
        assert_eq!(s.running_priority(3), Some(-3));
        assert!(s.lend(3, None, 0));
        assert_eq!(s.running_priority(3), Some(10));
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn randomized_with_priorities_and_affinity() {
        const CPUS: usize = 4;
        let idle_of = |cpu: usize| if cpu == 0 { IDLE } else { 1000 + cpu as u64 };
        let s = Scheduler::new(IDLE);
        for cpu in 1..CPUS {
            s.add_cpu(idle_of(cpu));
        }
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let threads = 24u64;
        for id in 1..=threads {
            let priority = (random() % 7) as Priority - 3;
            let affinity = if random() % 4 == 0 { 1 << (random() % CPUS as u64) } else { ANY_CPU };
            s.add_with(id, 0, priority, affinity);
        }
        // After each thing CPU `by` does: whoever is to be interrupted for
        // it has been asked to choose again, and is not `by` itself.
        let check_pokes = |s: &Scheduler, by: usize, step: u32| {
            let pokes = s.take_pokes().to_mask();
            for other in 0..CPUS {
                if pokes & (1 << other) != 0 {
                    assert!(s.reschedule_of(other), "step {step}: CPU {other} interrupted for nothing");
                    assert_ne!(other, by, "step {step}: CPU {other} told itself");
                }
            }
        };
        check_pokes(&s, 0, 0);
        let mut now = 0;
        for step in 0..40_000u32 {
            let cpu = (random() % CPUS as u64) as usize;
            if step as usize % CPUS == 0 {
                now += 1;
                s.tick(now, 0);
                check_pokes(&s, 0, step);
            } else {
                s.tick_slice(cpu);
                check_pokes(&s, cpu, step);
            }
            let on_idle = s.current(cpu) == idle_of(cpu);
            match random() % 16 {
                0 if !on_idle => s.suspend_current(cpu, State::Sleeping(now + random() % 5)),
                1 if !on_idle => s.suspend_current(cpu, State::Blocked),
                2..=4 => {
                    s.wake(1 + random() % threads, cpu);
                }
                5 => {
                    s.set_priority(1 + random() % threads, (random() % 7) as Priority - 3, cpu);
                }
                // Loans (K65) taken and given back, among the rest.
                7 => {
                    let sender = (random() % 3 != 0).then(|| (random() % 9) as Priority - 4);
                    s.lend(1 + random() % threads, sender, cpu);
                }
                6 => {
                    let affinity = if random() % 2 == 0 { 1 << (random() % CPUS as u64) } else { ANY_CPU };
                    s.set_affinity(1 + random() % threads, affinity, cpu);
                }
                _ => {}
            }
            check_pokes(&s, cpu, step);
            if random() % 3 != 0 {
                s.pick_next(cpu);
                check_pokes(&s, cpu, step);
                let current = s.current(cpu);
                assert!(s.allowed(current, cpu), "step {step}: CPU {cpu} runs thread {current}, which may not run there");
                // Strict: nobody allowed here and waiting is more
                // important than the thread just chosen.
                if let Some(best) = s.best_for(cpu) {
                    if current != idle_of(cpu) {
                        // By what they run at: a lent priority (K65) counts.
                        assert!(
                            s.running_priority(best) >= s.running_priority(current),
                            "step {step}: CPU {cpu} chose {current} over the more important {best}"
                        );
                    } else {
                        panic!("step {step}: CPU {cpu} idles while {best} may run there");
                    }
                }
            }
            for a in 0..CPUS {
                let current = s.current(a);
                for b in a + 1..CPUS {
                    assert_ne!(current, s.current(b), "one thread on CPUs {a} and {b}");
                }
                assert!(!s.queued().contains(&current), "thread {current} is on CPU {a} and in the queue");
            }
            for (n, id) in s.queued().iter().enumerate() {
                assert!(!s.queued().iter().skip(n + 1).any(|other| other == id), "thread {id} queued twice");
                assert_eq!(s.state(*id), Some(State::Ready));
            }
            sleepers_match(&s);
        }
    }

    /// A barrier for the CPUs-at-once tests that gives up when any of
    /// them has failed - std's would leave the rest waiting for ever.
    struct Gate {
        cpus: usize,
        arrived: AtomicUsize,
        round: AtomicUsize,
        failed: AtomicBool,
    }

    impl Gate {
        fn new(cpus: usize) -> Gate {
            Gate { cpus, arrived: AtomicUsize::new(0), round: AtomicUsize::new(0), failed: AtomicBool::new(false) }
        }

        /// Waits for all; true for exactly one of them (the last to come).
        fn wait(&self) -> bool {
            let round = self.round.load(SeqCst);
            if self.arrived.fetch_add(1, SeqCst) + 1 == self.cpus {
                self.arrived.store(0, SeqCst);
                self.round.fetch_add(1, SeqCst);
                return true;
            }
            while self.round.load(SeqCst) == round {
                assert!(!self.failed.load(SeqCst), "another CPU failed");
                std::thread::yield_now();
            }
            false
        }
    }

    /// Dropped when a CPU's host thread ends: if it ends by panicking,
    /// the gate is told, so the others stop waiting.
    struct Failed {
        gate: std::sync::Arc<Gate>,
        done: std::sync::Arc<AtomicBool>,
    }

    impl Drop for Failed {
        fn drop(&mut self) {
            if !self.done.load(SeqCst) {
                self.gate.failed.store(true, SeqCst);
            }
        }
    }

    // ---- CPUs at once (K193, journal entry 153) -------------------------

    /// The policy as the kernel uses it, on host threads: one host thread
    /// per CPU, each doing what that CPU does - ticks, waits, wake-ups of
    /// any thread, new priorities and affinities, switches - all at once,
    /// against one scheduler. Each switch is carried out as the kernel's
    /// mechanism does (threads.rs, `schedule`): the CPU lets go of the
    /// thread it leaves, then waits until no other CPU is on the thread it
    /// takes, and claims it; a thread two CPUs took fails the claim.
    /// Every so often all CPUs stop at a barrier and everything is
    /// checked against everything (`check_consistent`). At the end every
    /// thread is woken, and each must then run.
    ///
    /// With `idle_ticks` false an idling CPU's timer does not run - a CPU
    /// that misses a thread queued as it went idle then stays idle until
    /// asked, where in the kernel its next tick, 10 ms later, would find
    /// the thread. So only that way do these tests show whether "Nobody
    /// sleeps with work waiting" holds by itself.
    fn cpus_at_once(cpus: usize, threads: u64, steps: u32, seed: u64, idle_ticks: bool) {
        use std::sync::Arc as Shared;
        use std::vec;

        const FREE: usize = usize::MAX;
        let idle_of = |cpu: usize| if cpu == 0 { IDLE } else { 1000 + cpu as u64 };
        let s = Shared::new(Scheduler::new(IDLE));
        for cpu in 1..cpus {
            s.add_cpu(idle_of(cpu));
        }
        let mut setup = seed;
        let mut random = move || {
            setup ^= setup << 13;
            setup ^= setup >> 7;
            setup ^= setup << 17;
            setup
        };
        for id in 1..=threads {
            let priority = (random() % 5) as Priority - 2;
            let affinity = if random() % 4 == 0 { 1 << (random() % cpus as u64) } else { ANY_CPU };
            s.add_with(id, 0, priority, affinity);
        }
        // Which CPU is on each thread (FREE: none), as the mechanism would
        // know it; idle threads are their CPU's for ever.
        let owner: Shared<Vec<AtomicUsize>> = Shared::new((0..=threads).map(|_| AtomicUsize::new(FREE)).collect());
        let now = Shared::new(AtomicU64::new(0));
        let barrier = Shared::new(Gate::new(cpus));
        const CHECK_EVERY: u32 = 2000;

        let workers: Vec<_> = (0..cpus)
            .map(|cpu| {
                let (s, owner, now, barrier) = (s.clone(), owner.clone(), now.clone(), barrier.clone());
                let done = Shared::new(AtomicBool::new(false));
                let failed = Failed { gate: barrier.clone(), done: done.clone() };
                let mut state = seed ^ (0x1234_5678_9ABC_DEF1u64.wrapping_mul(cpu as u64 + 1));
                std::thread::spawn(move || {
                    let _failed = failed;
                    let mut random = move || {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        state
                    };
                    let mine = |id: ThreadId| id >= 1 && id <= threads;
                    for step in 0..steps {
                        if step % CHECK_EVERY == 0 {
                            // Everyone stops between two actions, as if
                            // each CPU sat with interrupts on; one checks.
                            if barrier.wait() {
                                s.check_consistent();
                            }
                            barrier.wait();
                        }
                        let time = if cpu == 0 { now.fetch_add(1, SeqCst) + 1 } else { now.load(SeqCst) };
                        s.wake_sleepers(time, cpu);
                        if idle_ticks || s.current(cpu) != idle_of(cpu) {
                            s.tick_slice(cpu);
                        }
                        let on_idle = s.current(cpu) == idle_of(cpu);
                        // A switch, carried out as the mechanism does.
                        let carry_out = |from: ThreadId, to: ThreadId| {
                            if mine(from) {
                                owner[from as usize].store(FREE, SeqCst); // its registers saved
                            }
                            if mine(to) {
                                while owner[to as usize].load(SeqCst) != FREE {
                                    core::hint::spin_loop(); // its last CPU still saving them
                                }
                                let claimed = owner[to as usize].compare_exchange(FREE, cpu, SeqCst, SeqCst);
                                assert!(claimed.is_ok(), "step {step}: CPU {cpu} took thread {to}, which CPU {:?} has", claimed);
                            }
                        };
                        match random() % 16 {
                            // K251's direct switch: any thread held for
                            // the running one, which then waits and hands
                            // its CPU over - or, refused, releases it.
                            8 if !on_idle => {
                                let held = Waker(s.rec(1 + random() % threads).expect("a thread"));
                                if s.hold_by(&held, cpu) == Hold::Held {
                                    s.suspend_current(cpu, State::Blocked);
                                    match s.hand_over(cpu, &held, None) {
                                        Some((Switch { from, to }, _, _)) => carry_out(from, to),
                                        None => assert!(s.release_held(&held, cpu), "step {step}: a held thread was moved"),
                                    }
                                }
                            }
                            0 if !on_idle => s.suspend_current(cpu, State::Sleeping(time + random() % 5)),
                            1 if !on_idle => s.suspend_current(cpu, State::Blocked),
                            2..=5 => {
                                s.wake(1 + random() % threads, cpu);
                            }
                            6 => {
                                s.set_priority(1 + random() % threads, (random() % 5) as Priority - 2, cpu);
                            }
                            7 => {
                                let affinity = if random() % 2 == 0 { 1 << (random() % cpus as u64) } else { ANY_CPU };
                                s.set_affinity(1 + random() % threads, affinity, cpu);
                            }
                            _ => {}
                        }
                        s.take_pokes();
                        // A busy CPU chooses when asked or when its thread
                        // yields, waits or ends; an idling one only when
                        // asked - halted, it does nothing else.
                        let idling = s.current(cpu) == idle_of(cpu);
                        if s.take_reschedule(cpu) || (!idling && random() % 3 == 0) {
                            if let Some(Switch { from, to }) = s.pick_next(cpu) {
                                carry_out(from, to);
                            }
                        }
                    }
                    done.store(true, SeqCst);
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("a CPU failed");
        }
        s.check_consistent();
        sleepers_match(&s);

        // Nobody lost: wake everyone, let them be allowed anywhere at one
        // priority (priorities are strict: a busy more important thread
        // would rightly keep a less important one from running), and run
        // the CPUs one after another until each thread has run.
        for id in 1..=threads {
            s.set_affinity(id, ANY_CPU, 0);
            s.set_priority(id, DEFAULT, 0);
            s.wake(id, 0);
        }
        let mut ran = vec![false; threads as usize + 1];
        for round in 0..threads * 4 {
            for cpu in 0..cpus {
                for _ in 0..SLICE {
                    s.tick_slice(cpu);
                }
                s.pick_next(cpu);
                let current = s.current(cpu);
                if mine(current) {
                    ran[current as usize] = true;
                }
            }
            if round % 8 == 0 {
                s.check_consistent();
            }
        }
        for id in 1..=threads {
            assert!(ran[id as usize], "thread {id} never ran once woken");
        }

        fn mine(id: ThreadId) -> bool {
            id >= 1 && id < 1000
        }
    }

    #[test]
    fn two_cpus_at_once() {
        cpus_at_once(2, 8, 60_000, 0x2545_F491_4F6C_DD1D, true);
    }

    #[test]
    fn four_cpus_at_once() {
        cpus_at_once(4, 24, 60_000, 0x9E37_79B9_7F4A_7C15, true);
    }

    #[test]
    fn eight_cpus_at_once_few_threads() {
        // Fewer threads than CPUs, often: idling and stealing at once.
        cpus_at_once(8, 6, 40_000, 0xD1B5_4A32_D192_ED03, true);
    }

    /// "Nobody sleeps with work waiting", the order the CPUs-at-once
    /// tests cannot catch (journal entry 153, bug 3): CPU 1 looks, finds
    /// nothing, and - before it says it idles - CPU 0 wakes a thread.
    /// CPU 1 is not idle yet, so the thread waits in busy CPU 0's queue
    /// and nobody is asked. Without its second look CPU 1 idled past it,
    /// and the thread waited for CPU 0's slice to end.
    #[test]
    fn a_cpu_about_to_idle_takes_a_thread_woken_as_it_looked() {
        let s = std::sync::Arc::new(two_cpus());
        // Thread 3 runs on CPU 0, then blocks: it last ran there.
        s.add(3, 0);
        assert_eq!(s.pick_next(0), Some(Switch { from: IDLE, to: 3 }));
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        // Thread 1 on CPU 0, thread 2 on CPU 1; nothing queued.
        s.add(1, 0);
        assert_eq!(s.pick_next(0), Some(Switch { from: IDLE, to: 1 }));
        s.add(2, 1);
        assert_eq!(s.pick_next(1), Some(Switch { from: 100, to: 2 }));
        assert!(s.queued().is_empty());
        s.take_pokes();
        let other = s.clone();
        at_race("before idling", move || {
            assert!(other.wake(3, 0)); // on CPU 0, at that moment
            assert_eq!(other.queued_on(0), [3], "queued at busy CPU 0, its last");
        });
        s.suspend_current(1, State::Blocked);
        s.pick_next(1);
        assert!(
            s.current(1) == 3 || s.reschedule_of(1),
            "CPU 1 idles, not asked, while thread 3 waits in busy CPU 0's queue: {:?}",
            s.queued()
        );
    }

    #[test]
    fn an_exited_thread_is_removable_only_once_off_its_cpu() {
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.pick_next(0);
        assert!(!s.removable(1), "running");
        s.suspend_current(0, State::Exited);
        assert!(!s.removable(1), "exited, but still on its CPU");
        s.pick_next(0);
        assert!(s.removable(1));
        assert!(s.removable(1), "asking changes nothing");
        assert!(s.remove(1));
        assert!(!s.removable(1) && s.state(1).is_none());
    }

    /// aa64-stack-slot-1: the reaper's two reads, with the thread's CPU
    /// running between them - the interleaving that freed a stack still
    /// in use. `leaving` stands for the thread's flag; reading it (the
    /// closure) is where the other CPU's steps are made to fall: the
    /// read returns the flag as it was, then the thread's CPU sets the
    /// flag and switches away. Read first (the old order), it said
    /// "clear" and `removable` then said yes, the CPU not yet done.
    #[test]
    fn an_exited_threads_stack_is_freed_only_after_its_cpu_has_left_it() {
        use core::cell::Cell;
        let s = Scheduler::new(IDLE);
        s.add(1, 0);
        s.pick_next(0);
        let leaving = Cell::new(false);
        // The thread says it has exited; its CPU has not yet entered
        // `schedule` (`threads::exit`).
        s.suspend_current(0, State::Exited);
        let leave_between = || {
            let seen = leaving.get();
            leaving.set(true); // `schedule`: rule 1's mark
            s.pick_next(0); // the switch chosen: `rq` NOWHERE
            seen
        };
        assert!(!s.reapable(1, leave_between), "freed while its CPU was still on its stack");
        // Whether the closure ran or not, the CPU now leaves (again, if
        // it did: nothing more to choose).
        leaving.set(true);
        s.pick_next(0);
        assert!(s.removable(1));
        assert!(!s.reapable(1, || leaving.get()), "switched away, not yet saved: still on its stack");
        leaving.set(false); // `switched` on the thread that followed
        assert!(s.reapable(1, || leaving.get()), "saved and off its CPU");
        assert!(s.remove(1));
        assert!(!s.reapable(1, || unreachable!("no flag read for a thread already forgotten")));
    }

    #[test]
    fn cpus_at_once_without_idle_ticks() {
        cpus_at_once(4, 6, 60_000, 0x6A09_E667_F3BC_C908, false);
        cpus_at_once(8, 4, 40_000, 0xBB67_AE85_84CA_A73B, false);
    }

    /// CPU 0 runs for `ticks` ticks of 10 ms, its time accounted as the
    /// kernel does (`account`, at each tick): how many ticks each thread
    /// had.
    fn run_ticks(s: &Scheduler, ticks: u64) -> std::collections::BTreeMap<ThreadId, u64> {
        let mut had = std::collections::BTreeMap::new();
        for _ in 0..ticks {
            *had.entry(s.current(0)).or_insert(0) += 1;
            s.account(0, 10_000_000);
            s.tick_slice(0);
            if s.take_reschedule(0) {
                s.pick_next(0);
            }
        }
        had
    }

    /// K99: priorities 0 to 18 share a CPU by their weights - nice 0
    /// and nice 5 about 3 to 1 (1024 to 335) - where they used to be
    /// strict, and nice 5 got nothing.
    #[test]
    fn fair_threads_share_a_cpu_by_their_weights() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, 5, ANY_CPU);
        s.add_with(3, 0, 0, ANY_CPU);
        s.pick_next(0);
        let had = run_ticks(&s, 6000);
        let (a, b, c) = (had[&1], had[&2], had[&3]);
        assert!(a.abs_diff(c) * 20 < a, "two at nice 0 had {a} and {c} ticks");
        let ratio = a as f64 / b as f64;
        assert!((2.6..=3.6).contains(&ratio), "nice 0 and nice 5 had {a} and {b} ticks: {ratio:.2} to 1, not about 3.06");
    }

    /// K99: priority 19 is the background - nothing while any other
    /// thread wants the CPU, everything once none does.
    #[test]
    fn a_background_thread_runs_only_when_nothing_else_will() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 19, ANY_CPU);
        s.add_with(2, 0, 18, ANY_CPU);
        s.pick_next(0);
        let had = run_ticks(&s, 500);
        assert_eq!(had.get(&1), None, "the background thread ran beside a thread at nice 18");
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_eq!(s.current(0), 1, "nothing else wants the CPU: the background thread");
        // Woken, the fair thread takes the CPU from it at once.
        s.wake(2, 0);
        assert!(s.take_reschedule(0), "a fair thread woken waited behind a background one");
        assert_eq!(next(&s), 2);
    }

    /// K99: real-time priorities stay strict among themselves and
    /// before every fair thread.
    #[test]
    fn real_time_threads_come_before_fair_ones() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, -1, ANY_CPU);
        s.pick_next(0);
        let had = run_ticks(&s, 300);
        assert_eq!((had.get(&1), had.get(&2)), (None, Some(&300)), "a fair thread ran beside a real-time one");
    }

    /// K258: a thread kept to a CPU past the first 64 runs there, and
    /// the 64-bit mask still reads its CPUs 0-63 the same.
    #[test]
    fn a_thread_kept_to_a_cpu_past_64_runs_only_there() {
        let idle_of = |cpu: usize| if cpu == 0 { IDLE } else { 1000 + cpu as u64 };
        let s = Scheduler::new(IDLE);
        for cpu in 1..70 {
            assert_eq!(s.add_cpu(idle_of(cpu)), cpu);
        }
        let mut set = CpuSet::one(65);
        s.add_on(1, 0, 0, set, 0, None);
        assert_eq!(s.affinity_set(1), Some(set));
        assert_eq!(s.affinity(1), Some(0), "none of CPUs 0-63 in the old mask");
        // Only CPU 65 takes it.
        let runs = |cpu: usize| {
            s.pick_next(cpu);
            s.current(cpu)
        };
        assert_eq!(runs(0), IDLE, "CPU 0 ran a thread kept to CPU 65");
        assert_eq!(runs(64), idle_of(64));
        assert_eq!(runs(65), 1);
        // Moved to CPUs 3 and 66: it leaves 65 at its next choice.
        set = CpuSet::one(3);
        set.insert(66);
        assert!(s.set_affinity_set(1, set, 65));
        assert_eq!(s.affinity(1), Some(1 << 3), "CPU 3 in the old mask, 66 not");
        assert_eq!(runs(65), idle_of(65));
        let took = [runs(3), runs(66)];
        assert!(took.contains(&1), "neither CPU 3 nor 66 took it: {took:?}");
    }

    /// K100: a group's threads share one share - one CPU, a group of 3
    /// busy threads and a group of 1, about half each.
    #[test]
    fn a_group_of_three_gets_what_a_group_of_one_gets() {
        let s = Scheduler::new(IDLE);
        let (many, one) = (Group::new(), Group::new());
        for id in 1..=3 {
            s.add_in_group(id, 0, 0, ANY_CPU, 0, Some(many.clone()));
        }
        s.add_in_group(4, 0, 0, ANY_CPU, 0, Some(one.clone()));
        assert_eq!((many.runnable(), one.runnable()), (3, 1));
        s.pick_next(0);
        let had = run_ticks(&s, 8000);
        let three = had[&1] + had[&2] + had[&3];
        let ratio = three as f64 / had[&4] as f64;
        assert!((0.8..=1.25).contains(&ratio), "a group of 3 had {three} ticks, a group of 1 {}: {ratio:.2} to 1", had[&4]);
        // A group's count follows its threads: blocked, a thread is not
        // counted; woken, it is again.
        let running = s.current(0);
        s.suspend_current(0, State::Blocked);
        let group = if running == 4 { &one } else { &many };
        let before = group.runnable();
        s.pick_next(0);
        s.wake(running, 0);
        assert_eq!(group.runnable(), before + 1);
    }

    /// K100: groups of processes - a group of 3 processes of 2 busy
    /// threads each gets what a group of 1 process of 1 thread gets,
    /// and the outer group counts its processes, not their threads.
    #[test]
    fn a_group_of_processes_gets_what_one_thread_gets() {
        let s = Scheduler::new(IDLE);
        let (user, alone) = (Group::new(), Group::new());
        let processes = [Group::within(&user), Group::within(&user), Group::within(&user)];
        for (n, process) in processes.iter().enumerate() {
            for t in 0..2 {
                s.add_in_group(10 + 2 * n as u64 + t, 0, 0, ANY_CPU, 0, Some(process.clone()));
            }
        }
        s.add_in_group(1, 0, 0, ANY_CPU, 0, Some(alone.clone()));
        assert_eq!(user.runnable(), 3, "the outer group counts processes");
        assert!(processes.iter().all(|p| p.runnable() == 2));
        assert_eq!(processes[0].scale(), 6, "2 threads x 3 processes");
        s.pick_next(0);
        let had = run_ticks(&s, 12000);
        let group: u64 = (10..16).map(|id| had.get(&id).copied().unwrap_or(0)).sum();
        let ratio = group as f64 / had[&1] as f64;
        assert!((0.8..=1.25).contains(&ratio), "the group of 6 threads had {group} ticks, one thread {}: {ratio:.2} to 1", had[&1]);
        // Within the group, the processes share alike.
        for n in 0..3u64 {
            let p = had.get(&(10 + 2 * n)).copied().unwrap_or(0) + had.get(&(11 + 2 * n)).copied().unwrap_or(0);
            let share = p as f64 / group as f64;
            assert!((0.25..=0.42).contains(&share), "process {n} had {p} of the group's {group} ticks");
        }
    }

    /// K100: an inner group leaves its parent's count only when its
    /// last runnable thread stops, and comes back with its first.
    #[test]
    fn a_process_counts_in_its_group_while_one_of_its_threads_runs() {
        let user = Group::new();
        let (a, b) = (Group::within(&user), Group::within(&user));
        a.up();
        a.up();
        b.up();
        assert_eq!((user.runnable(), a.scale(), b.scale()), (2, 4, 2));
        a.down();
        assert_eq!(user.runnable(), 2, "a still has a runnable thread");
        a.down();
        assert_eq!((user.runnable(), b.scale()), (1, 1));
        b.down();
        assert_eq!(user.runnable(), 0);
        // Three levels: the scale is the product, capped.
        let outer = Group::new();
        let middle = Group::within(&outer);
        let inner = Group::within(&middle);
        for _ in 0..100 {
            inner.up();
        }
        assert_eq!((outer.runnable(), middle.runnable(), inner.scale()), (1, 1, MOST_IN_GROUP as u64));
    }

    /// sched-18: a child handed no group goes beside its starter - in
    /// the starter's group, counted there - and a top-level process's
    /// child is at the top too.
    #[test]
    fn a_child_handed_no_group_goes_beside_its_starter() {
        let services = Group::new();
        let shell = Group::within(&services);
        let child = shell.sibling();
        assert!(Arc::ptr_eq(child.parent().unwrap(), &services));
        child.up();
        shell.up();
        assert_eq!(services.runnable(), 2, "both processes counted in the group");
        let init = Group::new();
        assert!(init.sibling().parent().is_none(), "beside a top-level process is the top");
    }

    /// K100 (k100-proc-group-1): every group has its own number, never
    /// 0; a process's group shows the number of the one around it, so
    /// the processes of one job show the same, and one at the top
    /// shows 0.
    #[test]
    fn a_processs_group_is_shown_by_the_number_of_the_one_around_it() {
        let services = Group::new();
        let job = Group::within(&services);
        let (a, b) = (Group::within(&job), Group::within(&job));
        let ids = [services.id(), job.id(), a.id(), b.id()];
        assert!(ids.iter().all(|&id| id != 0), "0 is kept for none");
        let unique: BTreeSet<u64> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "each group its own number");
        assert_eq!((a.outer_id(), b.outer_id()), (job.id(), job.id()), "one job's processes show one group");
        assert_eq!(job.outer_id(), services.id());
        assert_eq!(services.outer_id(), 0, "a group at the top is in none");
        // A child handed no group goes beside its starter: in the same
        // group, with a number of its own.
        let child = a.sibling();
        assert_eq!(child.outer_id(), job.id());
        assert!(child.id() != a.id());
        assert_eq!(services.sibling().outer_id(), 0);
    }

    /// K100: threads of many processes going runnable and not at once
    /// leave each parent counting exactly its members with a runnable
    /// thread - whatever order the changes reached it in.
    #[test]
    fn a_groups_count_is_exact_after_racing_changes() {
        let user = Group::new();
        let processes: Vec<Arc<Group>> = (0..4).map(|_| Group::within(&user)).collect();
        std::thread::scope(|scope| {
            for t in 0..8usize {
                let process = processes[t % 4].clone();
                scope.spawn(move || {
                    for _ in 0..20000 {
                        process.up();
                        process.down();
                    }
                    if t < 2 {
                        process.up(); // threads 0 and 1 stay runnable
                    }
                });
            }
        });
        assert_eq!(processes.iter().map(|p| p.runnable()).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!(user.runnable(), 2);
    }

    /// The groups' share of `ticks` ticks on one CPU, `groups[i]` given
    /// weight `weights[i]` (0: left at the default) and `threads[i]`
    /// busy threads, all in `parent` - beside `alone`, one busy thread
    /// at the top, if given. Thread ids: 100 × (i + 1) + n; the lone
    /// one is 1.
    fn weighed_run(parent: &Arc<Group>, weights: &[u64], threads: &[u64], alone: bool, ticks: u64) -> (Vec<u64>, u64) {
        let s = Scheduler::new(IDLE);
        let groups: Vec<Arc<Group>> = weights.iter().map(|_| Group::within(parent)).collect();
        for (i, (group, &weight)) in groups.iter().zip(weights).enumerate() {
            if weight != 0 {
                group.set_weight(weight);
            }
            // A process's group inside it, as the kernel makes one.
            let process = Group::within(group);
            for n in 0..threads[i] {
                s.add_in_group(100 * (i as u64 + 1) + n, 0, 0, ANY_CPU, 0, Some(process.clone()));
            }
        }
        if alone {
            s.add_in_group(1, 0, 0, ANY_CPU, 0, Some(Group::new()));
        }
        s.pick_next(0);
        let had = run_ticks(&s, ticks);
        let of = |i: usize| (0..threads[i]).map(|n| had.get(&(100 * (i as u64 + 1) + n)).copied().unwrap_or(0)).sum();
        ((0..weights.len()).map(of).collect(), had.get(&1).copied().unwrap_or(0))
    }

    /// K100 (k100-weight-1): groups in one parent share it in proportion
    /// to their weights - 300 to 100 about 3 to 1, 200 to 100 to 100
    /// about 2 to 1 to 1 - however many threads each has.
    #[test]
    fn groups_share_their_parent_in_proportion_to_their_weights() {
        let (had, _) = weighed_run(&Group::new(), &[300, 100], &[1, 1], false, 8000);
        let ratio = had[0] as f64 / had[1] as f64;
        assert!((2.7..=3.3).contains(&ratio), "weights 300 and 100 had {had:?}: {ratio:.2} to 1");
        // Three of them, the heavy one of three threads, a light one of
        // two: threads do not change a group's share.
        let (had, _) = weighed_run(&Group::new(), &[200, 100, 0], &[3, 2, 1], false, 12000);
        let total: u64 = had.iter().sum();
        for (i, wanted) in [0.5, 0.25, 0.25].into_iter().enumerate() {
            let share = had[i] as f64 / total as f64;
            assert!((share - wanted).abs() < 0.04, "group {i} had {share:.3} of the time, not {wanted}: {had:?}");
        }
        // The light end of the range: 10000 to 1 leaves the light one
        // next to nothing, but not nothing (WEIGHING_RANGE).
        let (had, _) = weighed_run(&Group::new(), &[10000, 1], &[1, 1], false, 20000);
        assert!(had[1] * 1000 < had[0], "weights 10000 and 1 had {had:?}");
    }

    /// k100-weight-1: weights share out the parent's share, never more -
    /// a parent of weights 300 and 100 still gets what a lone thread
    /// beside it gets, its heavy member three quarters of it.
    #[test]
    fn a_weighed_parent_still_gets_one_share() {
        let (had, alone) = weighed_run(&Group::new(), &[300, 100], &[1, 2], true, 16000);
        let group = had[0] + had[1];
        let ratio = group as f64 / alone as f64;
        assert!((0.85..=1.18).contains(&ratio), "the weighed parent had {group}, a lone thread {alone}: {ratio:.2} to 1");
        let heavy = had[0] as f64 / group as f64;
        assert!((0.70..=0.80).contains(&heavy), "the heavy member had {heavy:.3} of the parent's time: {had:?}");
    }

    /// k100-weight-1: at the default weights nothing changes - the
    /// weighing is exactly 1 at every level, wrapped counts too, and a
    /// run with every weight set to 100 by hand ticks exactly as one
    /// with none set.
    #[test]
    fn default_weights_change_nothing() {
        let outer = Group::new();
        let middle = Group::within(&outer);
        let inner = [Group::within(&middle), Group::within(&middle)];
        assert_eq!(inner[0].weight(), abi::sched::WEIGHT_DEFAULT);
        for _ in 0..3 {
            inner[0].up();
        }
        inner[1].up();
        assert_eq!(inner[0].share(), (6, WEIGHING_ONE));
        assert_eq!(outer.share(), (1, WEIGHING_ONE), "nothing runnable: 1");
        // A member's count a moment below zero: still weighed as 1.
        let wrapped = Group::within(&middle);
        wrapped.down();
        assert_eq!(wrapped.weight(), abi::sched::WEIGHT_DEFAULT, "a count below zero borrowed from the weight");
        assert_eq!(wrapped.share().1, WEIGHING_ONE);
        wrapped.up();
        assert_eq!((wrapped.runnable(), wrapped.weight(), middle.runnable()), (0, 100, 2));
        // The whole scheduler, deterministic: the same ticks to each
        // thread, set or not.
        let left = weighed_run(&Group::new(), &[0, 0, 0], &[1, 2, 3], true, 3000);
        let set = weighed_run(&Group::new(), &[100, 100, 100], &[1, 2, 3], true, 3000);
        assert_eq!(left, set);
    }

    /// k100-weight-1: a weight set while the group is counted changes
    /// its parent's sum by the difference; set while it is not, nothing
    /// until it is; and it stays through its threads going and coming.
    #[test]
    fn a_weight_reaches_the_parents_sum_once() {
        let parent = Group::new();
        let (a, b) = (Group::within(&parent), Group::within(&parent));
        assert_eq!(a.set_weight(400), 100, "the weight it had");
        assert_eq!(parent.weights.load(SeqCst), 0, "not counted: not in the sum");
        a.up();
        b.up();
        assert_eq!(parent.weights.load(SeqCst), 500);
        // 500 / 2 = 250 mean: a at 250/400 = 0.625, b at 2.5.
        assert_eq!(a.share(), (2, WEIGHING_ONE * 5 / 8));
        assert_eq!(b.share(), (2, WEIGHING_ONE * 5 / 2));
        assert_eq!(b.set_weight(50), 100);
        assert_eq!(parent.weights.load(SeqCst), 450);
        a.up();
        a.down();
        assert_eq!((a.weight(), parent.weights.load(SeqCst)), (400, 450), "a second thread changes neither");
        a.down();
        b.down();
        assert_eq!((parent.runnable(), parent.weights.load(SeqCst)), (0, 0));
        assert_eq!((a.weight(), b.weight()), (400, 50));
    }

    /// k100-weight-1: weights set while threads go runnable and not, all
    /// at once, leave the parent's sum exactly the weights of its
    /// members with a runnable thread.
    #[test]
    fn a_parents_weights_are_exact_after_racing_changes() {
        let user = Group::new();
        let members: Vec<Arc<Group>> = (0..4).map(|_| Group::within(&user)).collect();
        std::thread::scope(|scope| {
            for t in 0..8usize {
                let member = members[t % 4].clone();
                scope.spawn(move || {
                    for n in 0..20000u64 {
                        member.up();
                        if t >= 4 {
                            member.set_weight(1 + (n * 37 + t as u64) % abi::sched::WEIGHT_MAX);
                        }
                        member.down();
                    }
                    if t < 2 {
                        member.up(); // members 0 and 1 stay runnable
                    }
                });
            }
        });
        let weights: Vec<u64> = members.iter().map(|m| m.weight()).collect();
        assert!(weights.iter().all(|&w| (1..=abi::sched::WEIGHT_MAX).contains(&w)), "{weights:?}");
        assert_eq!(members.iter().map(|m| m.runnable()).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!(user.runnable(), 2);
        assert_eq!(user.weights.load(SeqCst), weights[0] + weights[1]);
    }

    /// K99: a fair thread woken after a long sleep is placed where the
    /// others are - owed a slice at most, not all the time it slept.
    #[test]
    fn a_long_sleeper_comes_back_owed_one_slice_not_all_it_slept() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        // Thread 2 alone for 10 s.
        let had = run_ticks(&s, 1000);
        assert_eq!(had[&2], 1000);
        s.wake(1, 0);
        // Woken owed time (an earlier deadline), it takes the CPU at
        // once - then they share: it must not run the 10 s it slept.
        assert!(s.take_reschedule(0), "a woken fair thread owed time waited out a slice");
        s.pick_next(0);
        let had = run_ticks(&s, 400);
        assert!(had[&1] < 250, "the sleeper ran {} of 400 ticks on its return", had[&1]);
    }

    /// The fair class's place in virtual time is kept when no fair thread
    /// is runnable (K99), for the next one to start there - not at 0,
    /// owed everything the others ran. k252-wake-2 writes it only when it
    /// moved: a write left out where it did move would start the next
    /// thread at 0.
    #[test]
    fn a_thread_started_when_none_is_runnable_starts_where_the_last_left_off() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.account(0, 10_000_000_000);
        // Started while 1 runs: at 1's virtual time.
        s.add_with(2, 0, 0, ANY_CPU);
        let at = s.rec(2).unwrap().vruntime.load(SeqCst);
        assert!(at >= s.rec(1).unwrap().vruntime.load(SeqCst) - SLICE_V, "2 started at {at}");
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), IDLE);
        // Nobody fair is runnable: 3 starts where they left off.
        s.add_with(3, 0, 0, ANY_CPU);
        assert!(s.rec(3).unwrap().vruntime.load(SeqCst) >= at, "a thread started with nobody runnable was owed all the time before");
    }

    /// A fair thread that yields gives the CPU to a waiting fair thread
    /// even when its own deadline is the earlier - a tick would have let
    /// it stay - and gets it back when that one yields. The kernel's
    /// self-test of two yielding threads panicked ("yield did not hand
    /// over the CPU", "aaabbb") about one AArch64 boot in 200, after K99.
    #[test]
    fn a_yielding_fair_thread_gives_way_whatever_its_deadline() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        // 2 waits with the later deadline: 1 has run little.
        s.account(0, 1_000_000);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        s.account(0, 15_000_000);
        s.wake(1, 0);
        s.take_reschedule(0);
        assert_eq!(next(&s), 1, "1, owed time, did not take the CPU");
        // A tick's choice keeps 1 (its deadline is the earlier) ...
        assert_eq!(s.pick_next(0), None, "a fair thread with the earlier deadline lost the CPU at a tick");
        // ... a yield does not.
        let yielded = s.pick_next_yielding(0).map(|(switch, _, _)| switch);
        assert_eq!(yielded, Some(Switch { from: 1, to: 2 }), "a yield did not hand over the CPU");
        let back = s.pick_next_yielding(0).map(|(switch, _, _)| switch);
        assert_eq!(back, Some(Switch { from: 2, to: 1 }), "the other's yield did not hand it back");
        // Alone, a yielding thread keeps its CPU; and it never gives it
        // to a less important one.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert_eq!(s.pick_next_yielding(0), None, "a thread alone left its CPU for the idle thread");
        s.add_with(3, 0, LOWEST, ANY_CPU);
        assert_eq!(s.pick_next_yielding(0), None, "a yield gave the CPU to a background thread");
    }

    /// ipc-direct-1: a yield is skipped only when choosing could change
    /// nothing - every queue empty, nothing asked of the CPU - and never
    /// when anyone waits anywhere, even a less important thread or one
    /// queued on another CPU, nor once a change to the running thread
    /// asked its CPU to choose again.
    #[test]
    fn a_yield_is_skipped_only_when_choosing_could_change_nothing() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert!(s.yield_keeps_cpu(0), "alone, a yield has nothing to choose");
        assert_eq!(s.pick_next_yielding(0), None, "and the choice it skips agrees");
        // Anyone waiting, however unimportant: chosen as ever.
        s.add_with(2, 0, LOWEST, ANY_CPU);
        assert!(!s.yield_keeps_cpu(0), "a background thread waits: the yield chooses");
        assert_eq!(s.pick_next_yielding(0), None, "(and keeps the CPU, as before)");
        // A thread waiting on another CPU's queue: not skipped either.
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.add_with(3, 0, 0, 0b10);
        assert!(!s.yield_keeps_cpu(0), "a thread queued on CPU 1");
        // Asked to choose again: its thread may no longer run here.
        let s = Scheduler::new(IDLE);
        s.add_cpu(100);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert!(s.yield_keeps_cpu(0));
        // A new priority with nobody waiting changes nothing: not asked.
        s.set_priority(1, 2, 0);
        assert!(s.yield_keeps_cpu(0), "a new priority, nobody waiting: nothing to choose");
        s.set_affinity(1, 0b10, 0);
        assert!(!s.yield_keeps_cpu(0), "its affinity left CPU 0: the yield must choose (and move it)");
        assert!(s.pick_next_yielding(0).is_some(), "and the choice moves it");
        // A spread wanted (smt-spread-1) or the CPU going offline: each
        // comes with a request to choose, but is a reason of its own.
        for flag in ["spread", "offline"] {
            let s = Scheduler::new(IDLE);
            s.add_cpu(100);
            s.add_with(1, 0, 0, ANY_CPU);
            assert_eq!(next(&s), 1);
            assert!(s.yield_keeps_cpu(0));
            let cpu = &s.cpus[0];
            if flag == "spread" { cpu.spread.store(true, SeqCst) } else { cpu.offline.store(true, SeqCst) }
            assert!(!cpu.reschedule.load(SeqCst));
            assert!(!s.yield_keeps_cpu(0), "{flag}: the yield must choose");
        }
    }

    /// churn-hang-1: a host that stops the machine while a fair thread
    /// runs does not make that thread wait for ever after. The stop came
    /// to `account` as time the thread ran - a second, at its next tick -
    /// and every thread made since started where the others were
    /// (`reference`), a second behind it. Choice is by deadline, so it
    /// waited until each of them had run that second: the thread
    /// self-test's 100 threads, yielding at a gate the stopped thread
    /// was to open, took 100 s of yields (the boots that stopped after
    /// "a thread that never yields was preempted"). A thread is charged
    /// a slice at most between two counts (`MOST_COUNTED`): it waits as
    /// after any slice, then. And the waiting threads' turns count, the
    /// part of a microsecond each left over kept (`Rec::vrest`): rounded
    /// down, turns of 0.35 us counted nothing, and a thread one slice
    /// ahead of them waited without end.
    #[test]
    fn a_host_stop_is_not_charged_as_time_the_thread_ran() {
        const WAITING: u64 = 50;
        const YIELD_NS: u64 = 50_000;
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.account(0, 1_000_000);
        for id in 2..2 + WAITING {
            s.add_with(id, 0, 0, ANY_CPU);
        }
        s.take_reschedule(0);
        // The host stops the machine for a second; the tick after it
        // counts the second, and the slice is over.
        s.account(0, 1_000_000_000);
        assert!(s.pick_next(0).is_some(), "the thread kept its CPU past its slice");
        // The others yield to each other, 50 us each, until it runs
        // again: as long as each running a slice or two, not a second.
        let most = (WAITING + 1) * 2 * SLICE_NS;
        let mut waited = 0;
        while s.current(0) != 1 {
            assert!(waited <= most, "the stopped thread waited over {} ms for {WAITING} yielding threads", most / 1_000_000);
            s.pick_next_charging(0, true, Some(YIELD_NS));
            waited += YIELD_NS;
        }
        // Yields of 0.35 us, as KVM switches kernel threads, after the
        // thread ran a whole slice (no stop at all): each yield counts.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        for id in 2..2 + WAITING {
            s.add_with(id, 0, 0, ANY_CPU);
        }
        s.take_reschedule(0);
        s.account(0, SLICE_NS);
        assert!(s.pick_next(0).is_some(), "the thread kept its CPU past its slice");
        const SWITCH_NS: u64 = 350;
        let most = (WAITING + 1) * 2 * SLICE_NS;
        let mut waited = 0;
        while s.current(0) != 1 {
            assert!(waited <= most, "a thread a slice ahead waited over {} ms for {WAITING} threads yielding every {SWITCH_NS} ns: their yields were not counted", most / 1_000_000);
            s.pick_next_charging(0, true, Some(SWITCH_NS));
            waited += SWITCH_NS;
        }
        // An ordinary long count - a tick late, interrupts off for a
        // while - is still counted in full up to the slice.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        let v = |s: &Scheduler| s.rec(1).map(|r| r.vruntime.load(SeqCst)).unwrap();
        let before = v(&s);
        s.account(0, SLICE_NS);
        assert_eq!(v(&s) - before, SLICE_V, "a slice's run was not counted in full");
        s.account(0, 3 * SLICE_NS);
        assert_eq!(v(&s) - before, 2 * SLICE_V, "more than a slice counted at once");
        // Counts of under a microsecond add up, at any fair weight.
        for priority in [0, 5, 18] {
            let s = Scheduler::new(IDLE);
            s.add_with(1, 0, priority, ANY_CPU);
            assert_eq!(next(&s), 1);
            let before = v(&s);
            for _ in 0..10_000 {
                s.account(0, 350);
            }
            let expected = 3_500_000 * u64::from(crate::policy::NICE_0) / (u64::from(crate::policy::weight(priority)) * 1000);
            assert_eq!(v(&s) - before, expected, "10000 counts of 350 ns at nice {priority}");
        }
        // Only counts over a slice are cut, and each is counted.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.account(0, SLICE_NS);
        assert_eq!(s.capped(0), 0, "a slice's count was said to be cut");
        s.account(0, SLICE_NS + 1);
        s.account(0, 1_000_000_000);
        assert_eq!(s.capped(0), 2, "the counts over a slice were not all counted");
        // A budget (K97) is charged the same: a slice at most per count.
        assert_eq!(charged_at_most(350), 350);
        assert_eq!(charged_at_most(SLICE_NS), SLICE_NS);
        assert_eq!(charged_at_most(1_000_000_000), SLICE_NS, "a host stop's second charged to a budget");
    }

    /// churn-hang-1: the remainder kept across counts holds for a
    /// thread of a group (`many` over 1), and after a nice change is off
    /// by less than w_old / w_new virtual microseconds, once.
    #[test]
    fn the_remainder_holds_in_a_group_and_across_a_nice_change() {
        let v = |s: &Scheduler, id| s.rec(id).map(|r| r.vruntime.load(SeqCst)).unwrap();
        // Two runnable threads of one group: each one's time counts twice.
        let s = Scheduler::new(IDLE);
        let group = Group::new();
        s.add_in_group(1, 0, 0, ANY_CPU, 0, Some(group.clone()));
        s.add_in_group(2, 0, 0, ANY_CPU, 0, Some(group.clone()));
        assert_eq!(next(&s), 1);
        let before = v(&s, 1);
        for _ in 0..10_000 {
            s.account(0, 350);
        }
        assert_eq!(v(&s, 1) - before, 7000, "10000 counts of 350 ns, two of the group runnable");
        // A remainder left at nice 0, then counts at nice 18.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.account(0, 999); // 0.999 us at nice 0: all of it left over
        assert_eq!(v(&s, 1), 0);
        assert!(s.rec(1).unwrap().vrest.load(SeqCst) > 0, "no remainder kept");
        assert!(s.set_priority(1, 18, 0));
        let at_18 = u64::from(crate::policy::weight(18));
        let n = 1000u64;
        for _ in 0..n {
            s.account(0, 1_000);
        }
        // Exactly: n us at nice 18, plus 0.999 us at nice 0.
        let exact = (n * 1_000 * u64::from(crate::policy::NICE_0)) / (at_18 * 1000);
        let off = u64::from(crate::policy::NICE_0) / at_18 + 1;
        let got = v(&s, 1);
        assert!(got >= exact && got <= exact + off, "after a nice change: {got} us, {exact} us exactly, {off} us allowed");
    }

    /// K254 (sched-34): the time counted inside the choice is counted as
    /// `account` before it counts it - the same switches, the same
    /// virtual times, the same published floor and key - and a thread
    /// that keeps its CPU has its new virtual time published.
    #[test]
    fn time_counted_in_the_choice_is_counted_as_account_counts_it() {
        let make = || {
            let s = Scheduler::new(IDLE);
            s.add_with(1, 0, 0, ANY_CPU);
            s.add_with(2, 0, 0, ANY_CPU);
            s.add_with(3, 0, 5, ANY_CPU);
            assert_eq!(next(&s), 1);
            s
        };
        let (apart, together) = (make(), make());
        let steps: [(u64, bool); 8] = [(1_000_000, false), (15_000_000, true), (3_000, true), (40_000_000, false), (0, false), (7_000_000, true), (900_000, false), (25_000_000, true)];
        for (at, &(ns, yielding)) in steps.iter().enumerate() {
            apart.account(0, ns);
            let a = if yielding { apart.pick_next_yielding(0) } else { apart.pick_next_with_handles(0) };
            let b = together.pick_next_charging(0, yielding, Some(ns));
            assert_eq!(a.map(|(switch, _, _)| switch), b.map(|(switch, _, _)| switch), "step {at}: another choice");
            for id in 1..=3 {
                let v = |s: &Scheduler| s.rec(id).map(|r| r.vruntime.load(SeqCst));
                assert_eq!(v(&apart), v(&together), "step {at}: thread {id}'s virtual time");
            }
            let published = |s: &Scheduler| (s.cpus[0].floor_running.load(SeqCst), s.cpus[0].running_key.load(SeqCst), s.cpus[0].current.load(SeqCst), s.cpus[0].idling.load(SeqCst));
            assert_eq!(published(&apart), published(&together), "step {at}: what CPU 0 published");
        }
        // Alone, it keeps the CPU at a yield, and the floor others are
        // offered by is its virtual time after this slice, not before.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        assert_eq!(s.pick_next_charging(0, true, Some(5_000_000)), None);
        let v = s.rec(1).map(|r| r.vruntime.load(SeqCst)).unwrap();
        assert!(v > 0, "the 5 ms were not counted");
        assert_eq!(s.cpus[0].floor_running.load(SeqCst), v, "the floor published is not its virtual time now");
    }

    /// K99: a woken fair thread takes the CPU from a fair thread with a
    /// later deadline - and not from one with an earlier.
    #[test]
    fn a_woken_fair_thread_takes_the_cpu_only_from_a_later_deadline() {
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.suspend_current(0, State::Blocked);
        assert_eq!(next(&s), 2);
        // 2 has run past its slice (20 ms of virtual time): 1, woken with
        // less, is owed.
        s.account(0, 25_000_000);
        s.wake(1, 0);
        assert!(s.take_reschedule(0), "a woken fair thread owed time did not take the CPU");
        assert_eq!(next(&s), 1);
        // Now 2 waits and 1 runs; 2 blocks and wakes owed nothing more
        // than 1: no preemption.
        let s = Scheduler::new(IDLE);
        s.add_with(1, 0, 0, ANY_CPU);
        s.add_with(2, 0, 0, ANY_CPU);
        assert_eq!(next(&s), 1);
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        s.suspend_current(0, State::Blocked);
        s.pick_next(0); // both blocked, idle
        s.wake(1, 0);
        s.pick_next(0);
        assert_eq!(s.current(0), 1);
        s.take_reschedule(0);
        s.wake(2, 0);
        assert!(!s.take_reschedule(0), "a woken fair thread took the CPU from one with the same deadline");
        // Nor within the running one's slice, though it has run some.
        s.suspend_current(0, State::Blocked);
        s.pick_next(0);
        assert_eq!(s.current(0), 2);
        s.wake(1, 0);
        s.account(0, 15_000_000);
        assert!(!s.take_reschedule(0), "a slice not yet used up was cut short");
    }
}
