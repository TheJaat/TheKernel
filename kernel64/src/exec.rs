//! Exec that keeps the pid (J57): the parts that can be tested on the
//! host. The kernel's `Process` (process.rs) embeds a `Link` and uses
//! these; nothing here knows what a process holds.
//!
//! An exec builds a new record for the process ahead of time
//! (PROCESS_PREPARE: everything allocated, so nothing can fail later),
//! then swaps it in (PROCESS_EXEC). The pid and the account stay; the old
//! record is cut down to a stub that only forwards to the new one, and is
//! freed when its last handle closes. Whoever holds a handle to an old
//! record - a parent waiting, a sender of signals, a debugger - reaches
//! the process as it is now with `now`.
//!
//! What is here (Track A's review of the design, 2026-12-11):
//! - **One state word** (`Life`) for exec, exit and kill: Running, then
//!   Execing or Ending, then Replaced or Ended - each step one
//!   compare-and-swap, so an exit or a kill racing an exec cannot end the
//!   process while exec moves its pid: the loser backs off.
//! - **The forward** (`Link`): each stub points at the record that
//!   replaced it, and every stub still alive is moved on to the newest at
//!   each exec - so `now` is one hop (two if it races an exec), and its
//!   loop's bound of `HOPS_MAX` is never what stops it. A stub in the
//!   middle that nobody holds is freed: a thousand execs with a handle to
//!   the first leave two records, not a thousand (the test below).
//! - **No lost signal** (`send`, `replace`): a sender sets its bit, then
//!   reads the forward again and, if there is one, delivers to `now`;
//!   exec carries the bits over, sets the forward, then carries them over
//!   once more. Whichever comes first, every bit reaches the new record.
//! - **No exit code from an exec** (`end_seen`): a waiter on an old record
//!   sees an end only when the record `now` finds has ended.
//! - **Acts on a process are delivered** (`deliver`, Track A's review of
//!   j57-2): a kill, a signal's decision, a watcher's entry - done on the
//!   record, then the forward read again and done again on the record an
//!   exec put in its place. The exec's carry must move the kill (its flag
//!   and code) as it moves signal bits, and the new main thread must look
//!   for a kill before its first instruction.
//! - **The list of whom to tell** (`register`): an exec moves it under its
//!   lock and leaves None, then sets the forward; a watcher finding None
//!   follows the forward, or waits while the record is Execing - only a
//!   record that has ended tells the watcher at once.

use crate::sync::SpinLock;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// A process's state for exec, exit and kill (J57).
pub const RUNNING: u32 = 0;
/// An exec has begun: an exit or a kill must wait for it to end, then
/// act on the record `now` finds.
pub const EXECING: u32 = 1;
/// Ending (an exit, a kill, a crash): an exec must back off.
pub const ENDING: u32 = 2;
/// Exec'd: this record is a stub forwarding to the new one.
pub const REPLACED: u32 = 3;
/// Ended: its exit code is final.
pub const ENDED: u32 = 4;
/// Prepared for an exec, not yet in its process's place (Track A's
/// review, item 4): neither an exec nor an end can begin on it, and the
/// process list does not show it - its pid is still the old record's.
/// `Life::run` makes it Running, at the swap.
pub const PREPARED: u32 = 5;

/// The longest forward `now` follows. Each stub alive is moved on to
/// the newest record at every exec, so the chain is one hop, two while an
/// exec races the walk; past this something is wrong, and `now` says so
/// rather than walking on.
pub const HOPS_MAX: usize = 64;

/// The state word (J57): every change one compare-and-swap.
#[derive(Debug)]
pub struct Life(AtomicU32);

/// What `Life::begin_end` found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Begin {
    /// This caller ends the process: it, and only it.
    Won,
    /// An exec is moving the process: wait for it, then end the record
    /// `now` finds (the exec may itself back off and leave this one).
    Execing,
    /// Already ending or ended, or replaced: nothing for this caller to
    /// do here (for a replaced record, the new one is `now`'s).
    No(u32),
}

impl Life {
    pub const fn new() -> Life {
        Life(AtomicU32::new(RUNNING))
    }

    /// A prepared record's (PREPARED).
    pub const fn prepared() -> Life {
        Life(AtomicU32::new(PREPARED))
    }

    /// A prepared record takes its process's place: Running.
    pub fn run(&self) {
        let was = self.0.compare_exchange(PREPARED, RUNNING, Ordering::AcqRel, Ordering::Acquire);
        debug_assert_eq!(was, Ok(PREPARED), "a record run that was not prepared");
    }

    pub fn get(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }

    /// Running to Execing: the exec goes on. Anything else - an end
    /// begun, or another exec - and it backs off with what it found.
    pub fn begin_exec(&self) -> Result<(), u32> {
        self.0.compare_exchange(RUNNING, EXECING, Ordering::AcqRel, Ordering::Acquire).map(|_| ())
    }

    /// An exec that backs off before its point of no return: Running
    /// again. (After that point it cannot fail: `replaced`.)
    pub fn exec_backed_off(&self) {
        let was = self.0.compare_exchange(EXECING, RUNNING, Ordering::AcqRel, Ordering::Acquire);
        debug_assert_eq!(was, Ok(EXECING), "backing off an exec that was not begun");
    }

    /// The exec done: this record is a stub.
    pub fn replaced(&self) {
        let was = self.0.compare_exchange(EXECING, REPLACED, Ordering::AcqRel, Ordering::Acquire);
        debug_assert_eq!(was, Ok(EXECING), "an exec finished that was not begun");
    }

    /// Running to Ending, for an exit, a kill or a crash.
    pub fn begin_end(&self) -> Begin {
        match self.0.compare_exchange(RUNNING, ENDING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Begin::Won,
            Err(EXECING) => Begin::Execing,
            Err(state) => Begin::No(state),
        }
    }

    /// The end done: the exit code is final (published before this).
    pub fn ended(&self) {
        let was = self.0.compare_exchange(ENDING, ENDED, Ordering::AcqRel, Ordering::Acquire);
        debug_assert_eq!(was, Ok(ENDING), "an end finished that was not begun");
    }
}

impl Default for Life {
    fn default() -> Life {
        Life::new()
    }
}

/// A record's place in its process's line of execs (J57).
pub struct Link<T> {
    pub life: Life,
    /// The record that replaced this one: set once, by `replace`, and
    /// moved on to each newer one after. Only held `quietly` (`next`,
    /// `forward`): an end's signals read it (`deliver`).
    next: SpinLock<Option<Arc<T>>>,
    /// The stubs forwarding to this record, so that the next exec moves
    /// them on: weak - a stub nobody holds is freed, and dropped from
    /// here at that exec.
    before: SpinLock<Vec<Weak<T>>>,
}

impl<T> Link<T> {
    pub const fn new() -> Link<T> {
        Link { life: Life::new(), next: SpinLock::new(None), before: SpinLock::new(Vec::new()) }
    }

    /// A prepared record's link (PREPARED).
    pub const fn prepared() -> Link<T> {
        Link { life: Life::prepared(), next: SpinLock::new(None), before: SpinLock::new(Vec::new()) }
    }

    /// How many stubs forward here (for tests and the process list).
    pub fn stubs(&self) -> usize {
        self.before.lock().iter().filter(|w| w.strong_count() > 0).count()
    }
}

impl<T: Record> Link<T> {
    /// The record that replaced this one, if any.
    pub fn next(&self) -> Option<Arc<T>> {
        T::quietly(|| self.next.lock().clone())
    }

    /// This record replaced by `newer`. What it forwarded to before is
    /// dropped after the lock: a last reference would free a record.
    fn forward(&self, newer: &Arc<T>) {
        let before = T::quietly(|| self.next.lock().replace(newer.clone()));
        drop(before);
    }
}

impl<T> Default for Link<T> {
    fn default() -> Link<T> {
        Link::new()
    }
}

/// What has a `Link`: the kernel's `Process`, and the tests' records.
pub trait Record: Sized {
    fn link(&self) -> &Link<Self>;

    /// Runs `act` with nothing able to take this CPU from it: the kernel's
    /// records turn interrupts off. The forward's lock is held only so.
    ///
    /// An end sends its watchers' signals with interrupts off, and whoever
    /// reads that end spins until they are sent (`ends::Told::wait`) - with
    /// interrupts off too, in a wait's condition. The signals read the
    /// watcher's forward. A thread switched out by the timer while it held
    /// that lock, its CPU then taken by such a reader, never ran again:
    /// the reader waited for the end, the end for the lock, and the lock's
    /// holder for the reader's CPU (longnames64-test's hang, night-b19).
    /// Required, not given a default, so that no kernel's record forgets.
    fn quietly<R>(act: impl FnOnce() -> R) -> R;
}

/// The record a process is now (J57): `record` if it was never replaced,
/// or the newest that replaced it. None only if the forward is longer
/// than HOPS_MAX - never, unless something is broken.
pub fn now<T: Record>(record: &Arc<T>) -> Option<Arc<T>> {
    let mut at = record.clone();
    for _ in 0..=HOPS_MAX {
        let Some(next) = at.link().next() else { return Some(at) };
        at = next;
    }
    None
}

/// The swap (J57): `new` takes `old`'s place. `old` must be Execing
/// (`Life::begin_exec`), and everything that can fail done: from here
/// nothing can.
///
/// `carry(old, new)` moves what must not be lost - pending signals, a
/// kill asked for - and is called twice: before the forward is set, and
/// once more after, for what a sender set on `old` in between (a sender
/// that comes later reads the forward and goes to `new` itself: `send`).
/// It must be safe to call twice: moving bits is.
///
/// Every stub that forwarded to `old` is moved on to `new`, so a handle
/// to any record of the process is one hop from it.
pub fn replace<T: Record>(old: &Arc<T>, new: &Arc<T>, mut carry: impl FnMut(&T, &T)) {
    debug_assert_eq!(old.link().life.get(), EXECING);
    carry(old, new);
    old.link().forward(new);
    carry(old, new);
    // The stubs before: moved on, and with `old`, kept by `new` (weakly).
    let before = core::mem::take(&mut *old.link().before.lock());
    let mut kept: Vec<Weak<T>> = Vec::with_capacity(before.len() + 1);
    for stub in before {
        if let Some(stub) = stub.upgrade() {
            stub.link().forward(new);
            kept.push(Arc::downgrade(&stub));
        }
    }
    kept.push(Arc::downgrade(old));
    new.link().before.lock().extend(kept);
    old.link().life.replaced();
}

/// Something done to a process (J57): `act` on `target`, then the
/// forward read again - and, if an exec replaced the record meanwhile,
/// `act` again on the record it is now, and so on. An exec carries over
/// what `act` set (`replace`'s `carry`, before and after the forward is
/// set), so whichever comes first, the act reaches the process as it is
/// now: a signal's bit, a kill (Track A's review: a kill set on the old
/// record after the exec's carry would be lost), a decision made again
/// by the new program's handlers. Returns the record acted on last.
pub fn deliver<T: Record>(target: &Arc<T>, mut act: impl FnMut(&Arc<T>)) -> Arc<T> {
    let mut at = target.clone();
    for _ in 0..=HOPS_MAX {
        act(&at);
        match at.link().next() {
            None => return at,
            Some(next) => at = next,
        }
    }
    at
}

/// A signal's bit sent to `target` (J57): `deliver`ed, set on each
/// record it meets. `pending` is the record's word of bits.
pub fn send<T: Record>(target: &Arc<T>, bit: u64, pending: impl Fn(&T) -> &AtomicU64) -> Arc<T> {
    // AcqRel: pairs with the exec's carry, an RMW of the same word - if
    // the carry came first, its forward is seen after.
    deliver(target, |at| {
        pending(at).fetch_or(bit, Ordering::AcqRel);
    })
}

/// Something put on a record's list that an exec moves (J57): whom to
/// tell when the process ends. `push` puts `item` on a record's list
/// under its lock, or gives it back if the record has no list - ended,
/// or an exec has moved its list. An exec moves the list under that
/// lock, then sets the forward: so a record with no list and no forward
/// is either ended (Err: tell the watcher now) or in the moment between
/// an exec's move and its forward - its state Execing, which waits here
/// for the forward. Returns the record the item went on.
pub fn register<T: Record, L>(target: &Arc<T>, mut item: L, mut push: impl FnMut(&T, L) -> Result<(), L>) -> Result<Arc<T>, L> {
    let mut at = target.clone();
    let mut hops = 0;
    loop {
        item = match push(&at, item) {
            Ok(()) => return Ok(at),
            Err(item) => item,
        };
        // The state before the forward: an exec sets the forward before it
        // says Replaced, so a state read as Replaced has its forward seen
        // below - read the other way round, an exec finishing between the
        // two reads looked like an end (found by this test, 1 run in 12).
        let execing = at.link().life.get();
        match at.link().next() {
            Some(next) if hops < HOPS_MAX => {
                at = next;
                hops += 1;
            }
            Some(_) => return Err(item),
            None if execing == EXECING => core::hint::spin_loop(),
            None => return Err(item),
        }
    }
}

/// Moves `old`'s pending bits to `new` (a `carry` for `replace`).
pub fn carry_bits(from: &AtomicU64, to: &AtomicU64) {
    let bits = from.swap(0, Ordering::AcqRel);
    if bits != 0 {
        to.fetch_or(bits, Ordering::AcqRel);
    }
}

/// Whether a waiter on `record` has seen the process end (J57): only if
/// the record `now` finds has ended - a replaced record's end is an
/// exec's, never the process's. A waiter woken for less waits again.
pub fn end_seen<T: Record>(record: &Arc<T>) -> Option<Arc<T>> {
    now(record).filter(|now| now.link().life.get() == ENDED)
}

/// What one record does with a signal, by its own handlers (J57: a bit
/// carried by an exec is decided again by the new program's, which has
/// none - Track A's review: kept pending, it would be delivered to a
/// handler entry of 0).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Decision {
    /// Caught: pending, for the handler.
    Pending,
    /// Its default ends a program.
    End,
    /// Ignored, by the program or by default.
    Nothing,
    /// Its default stops the process (K45, job control): its threads
    /// held at their way back to the program until SIGCONT.
    Stop,
}

/// `bit`'s decision with these caught and ignored sets (and the signals
/// ignored by default), and `held`: the signals the kernel keeps pending
/// for a program an exec started, until it says where its signals go -
/// the old program's mask (POSIX: blocked signals stay pending across an
/// exec; the coordinator's decision). An ignored signal is dropped even
/// if blocked, as POSIX says. `stopping`: the signals whose default stops
/// the process (K45) - 0 for a system process, which is never stopped:
/// for it they do nothing, as if ignored.
pub fn decide(bit: u64, caught: u64, ignored: u64, held: u64, ignored_by_default: u64, stopping: u64) -> Decision {
    if ignored & bit != 0 {
        Decision::Nothing
    } else if (caught | held) & bit != 0 {
        Decision::Pending
    } else if stopping & bit != 0 {
        Decision::Stop
    } else if ignored_by_default & bit != 0 {
        Decision::Nothing
    } else {
        Decision::End
    }
}

/// The default of a signal no handler takes: `decide` with nothing
/// caught, ignored or held.
pub fn default_of(bit: u64, ignored_by_default: u64, stopping: u64) -> Decision {
    decide(bit, 0, 0, 0, ignored_by_default, stopping)
}

/// The pending signals a thread may take now: all but those held.
pub fn deliverable(pending: u64, held: u64) -> u64 {
    pending & !held
}

/// What the way back to the program does with the lowest deliverable
/// pending signal.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Take {
    /// To the program's handler entry.
    Deliver(u64),
    /// No entry to deliver to (0: never jumped to - the coordinator's
    /// rule 3): the signal's default, an end or nothing, now.
    Default(u64, Decision),
}

/// The lowest signal of `pending` not `held`, and what happens to it:
/// delivered at `entry`, or - with no entry - its default at once.
pub fn take(pending: u64, held: u64, entry: u64, ignored_by_default: u64, stopping: u64) -> Option<Take> {
    let ready = deliverable(pending, held);
    if ready == 0 {
        return None;
    }
    let signal = u64::from(ready.trailing_zeros());
    if entry != 0 {
        return Some(Take::Deliver(signal));
    }
    Some(Take::Default(signal, default_of(1 << signal, ignored_by_default, stopping)))
}

/// Whether a debugger may act on a record (J57, Track A's review of
/// j57-4): only on one Running and not being stopped by an exec. Once an
/// exec has begun, the debugger was let go, and a STOP set again would
/// park the old program's threads where the exec waits for them.
pub fn debuggable(state: u32, exec_stopping: bool) -> bool {
    state == RUNNING && !exec_stopping
}

/// Whether a thread stopped by a debugger stays stopped: while the stop
/// is asked for and its process is not to stop - a kill, or an exec
/// stopping its threads (Track A: the exec joins them, and nothing cuts
/// the exec's wait short, so one parked here would hold it for ever).
pub fn stays_stopped(stop: bool, must_stop: bool) -> bool {
    stop && !must_stop
}

/// Who lets go of a handle with DEBUG to a process (K142).
pub enum LettingGo {
    /// A process: closing the handle, or ending with it (`debug::closed`,
    /// `debug::ended`).
    Holder(u64),
    /// Nobody: the handle was in a message nobody received, buried with
    /// the channel end it waited at (debug-buried-1).
    Buried,
}

/// Whether letting go of a handle with DEBUG lets go of the debugging
/// (K142): only of a process attached; by its debugger (whoever last
/// used the call), or by anyone while none has claimed it yet (a
/// process started stopped, `debug::stop_at_entry`: its handle is passed
/// on, and the first to use it is its debugger). A handle buried unread
/// lets go only of an unclaimed one: its debugger, if any, may still
/// hold another handle, and is let go of at its own close or end. Unless
/// it did let go here, a child started stopped whose handle was in an
/// unread answer stayed stopped before its first instruction for ever
/// (TheJat-WSL, mails 328, 329: libc-drain-1, start-drain-1).
pub fn lets_go(attached: bool, debugger: u64, who: LettingGo) -> bool {
    attached
        && match who {
            LettingGo::Holder(pid) => debugger == pid || debugger == 0,
            LettingGo::Buried => debugger == 0,
        }
}

/// What a handle given as an exec's ticket holds (J57), as PREPARE's
/// init half sees it.
pub enum Held<P> {
    /// A ticket: minted only by a process for itself (no-argument
    /// PROCESS_PREPARE).
    Ticket(P),
    /// A handle to a process - a parent's to its child, say: never a
    /// ticket (Track A's review of j57-3: with one, a parent could make
    /// init prepare again and again in its child's name, each time
    /// charging the child's account and holding the memory).
    Process(P),
    Other,
}

/// The process an exec is prepared for: only from a ticket. A process
/// handle, or anything else, is the wrong type.
pub fn ticket<P>(held: Held<P>) -> Result<P, abi::Error> {
    match held {
        Held::Ticket(process) => Ok(process),
        Held::Process(_) | Held::Other => Err(abi::Error::WrongType),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;
    extern crate std;
    use std::thread;
    use std::vec::Vec;

    struct Rec {
        link: Link<Rec>,
        pending: AtomicU64,
        /// The records of its test alive (tests run at once: each its own).
        live: Arc<AtomicUsize>,
        /// Ballast, as a stub's own memory would be.
        #[allow(dead_code)]
        ballast: [u8; 256],
    }

    impl Rec {
        fn new() -> Arc<Rec> {
            Rec::counted(Arc::new(AtomicUsize::new(0)))
        }

        fn counted(live: Arc<AtomicUsize>) -> Arc<Rec> {
            live.fetch_add(1, Ordering::SeqCst);
            Arc::new(Rec { link: Link::new(), pending: AtomicU64::new(0), live, ballast: [0; 256] })
        }

        fn live(&self) -> usize {
            self.live.load(Ordering::SeqCst)
        }
    }

    impl Drop for Rec {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
        }
    }

    std::thread_local! {
        /// How many times this thread ran something `quietly`.
        static QUIET: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    impl Record for Rec {
        fn link(&self) -> &Link<Rec> {
            &self.link
        }

        /// Counted, for `the_forward_is_only_held_quietly`.
        fn quietly<R>(act: impl FnOnce() -> R) -> R {
            QUIET.with(|count| count.set(count.get() + 1));
            act()
        }
    }

    fn exec(old: &Arc<Rec>) -> Arc<Rec> {
        let new = Rec::counted(old.live.clone());
        old.link.life.begin_exec().expect("running");
        replace(old, &new, |o, n| carry_bits(&o.pending, &n.pending));
        new
    }

    #[test]
    fn exec_exit_and_kill_take_turns_by_one_word() {
        let life = Life::new();
        assert_eq!(life.begin_exec(), Ok(()));
        // An exit or a kill while an exec moves the process: it waits.
        assert_eq!(life.begin_end(), Begin::Execing);
        assert_eq!(life.begin_exec(), Err(EXECING));
        life.exec_backed_off();
        assert_eq!(life.begin_end(), Begin::Won);
        // Ending: an exec backs off, and so does a second end.
        assert_eq!(life.begin_exec(), Err(ENDING));
        assert_eq!(life.begin_end(), Begin::No(ENDING));
        life.ended();
        assert_eq!(life.begin_end(), Begin::No(ENDED));
        let life = Life::new();
        life.begin_exec().unwrap();
        life.replaced();
        assert_eq!(life.begin_end(), Begin::No(REPLACED));
        assert_eq!(life.begin_exec(), Err(REPLACED));
        // A prepared record: nothing begins on it until it runs.
        let life = Life::prepared();
        assert_eq!(life.begin_end(), Begin::No(PREPARED));
        assert_eq!(life.begin_exec(), Err(PREPARED));
        life.run();
        assert_eq!(life.begin_end(), Begin::Won);
    }

    #[test]
    fn exec_and_end_race_and_exactly_one_wins() {
        for _ in 0..2000 {
            let life = Arc::new(Life::new());
            let (a, b) = (life.clone(), life.clone());
            let exec = thread::spawn(move || a.begin_exec().is_ok());
            let end = thread::spawn(move || b.begin_end() == Begin::Won);
            let (exec, end) = (exec.join().unwrap(), end.join().unwrap());
            assert!(exec != end, "exec {exec}, end {end}");
        }
    }

    #[test]
    fn a_thousand_execs_leave_two_records_and_one_hop() {
        let first = Rec::new();
        let mut current = exec(&first);
        for _ in 1..1000 {
            current = exec(&current);
        }
        // The first, held (a parent's handle), and the newest: the 998
        // between were freed as each was replaced.
        assert_eq!(current.live(), 2);
        assert!(Arc::ptr_eq(&now(&first).unwrap(), &current));
        assert!(Arc::ptr_eq(&first.link.next().unwrap(), &current), "one hop");
        assert_eq!(current.link.stubs(), 1);
        // Handles kept to every hundredth: each one hop from the newest.
        let mut held = Vec::new();
        for n in 0..1000 {
            if n % 100 == 0 {
                held.push(current.clone());
            }
            current = exec(&current);
        }
        assert_eq!(current.live(), 2 + held.len());
        for stub in held.iter().chain([&first]) {
            assert!(Arc::ptr_eq(&stub.link.next().unwrap(), &current));
        }
        drop(held);
        drop(first);
        assert_eq!(current.live(), 1);
        assert_eq!(current.link.stubs(), 0);
    }

    #[test]
    fn no_signal_is_lost_while_a_process_execs() {
        for round in 0..300 {
            let first = Rec::new();
            let target = first.clone();
            let senders: Vec<_> = (0..4u64)
                .map(|t| {
                    let target = target.clone();
                    thread::spawn(move || {
                        for k in 0..16u64 {
                            send(&target, 1 << (t * 16 + k), |r: &Rec| &r.pending);
                            if (k + round) % 3 == 0 {
                                thread::yield_now();
                            }
                        }
                    })
                })
                .collect();
            let mut current = first.clone();
            for _ in 0..8 {
                current = exec(&current);
                thread::yield_now();
            }
            for s in senders {
                s.join().unwrap();
            }
            // Every bit reached the process as it is now. (A stub may keep
            // a copy of a bit a sender set after the last carry: a stub
            // runs nothing, and its bits are never delivered.)
            assert_eq!(current.pending.load(Ordering::SeqCst), u64::MAX, "round {round}");
        }
    }

    struct Killable {
        link: Link<Killable>,
        killed: AtomicU64,
        list: SpinLock<Option<Vec<u32>>>,
    }

    impl Record for Killable {
        fn link(&self) -> &Link<Killable> {
            &self.link
        }

        fn quietly<R>(act: impl FnOnce() -> R) -> R {
            act()
        }
    }

    fn killable() -> Arc<Killable> {
        Arc::new(Killable { link: Link::new(), killed: AtomicU64::new(0), list: SpinLock::new(Some(Vec::new())) })
    }

    /// An exec as the kernel's must do it: the kill carried as the bits
    /// are, and the list moved under its lock (the forward is set by
    /// `replace` right after).
    fn exec_killable(old: &Arc<Killable>) -> Arc<Killable> {
        let new = killable();
        old.link.life.begin_exec().expect("running");
        let mut moved = false;
        replace(old, &new, |o, n| {
            carry_bits(&o.killed, &n.killed);
            if !moved {
                let list = o.list.lock().take().expect("a running record has its list");
                n.list.lock().as_mut().expect("new").extend(list);
                moved = true;
            }
        });
        new
    }

    fn kill(target: &Arc<Killable>) {
        deliver(target, |at| {
            at.killed.store(1, Ordering::Release);
        });
    }

    fn push(at: &Killable, item: u32) -> Result<(), u32> {
        match at.list.lock().as_mut() {
            Some(list) => {
                list.push(item);
                Ok(())
            }
            None => Err(item),
        }
    }

    #[test]
    fn a_kill_sent_while_a_process_execs_is_never_lost() {
        for round in 0..20000 {
            let first = killable();
            let target = first.clone();
            // Both start together, so that the kill falls inside the
            // execs as often as can be.
            let ready = Arc::new(std::sync::Barrier::new(2));
            let go = ready.clone();
            let killer = thread::spawn(move || {
                go.wait();
                for _ in 0..round % 4 {
                    core::hint::spin_loop();
                }
                kill(&target);
            });
            ready.wait();
            let mut current = first.clone();
            for _ in 0..3 {
                current = exec_killable(&current);
            }
            killer.join().unwrap();
            assert_eq!(current.killed.load(Ordering::SeqCst), 1, "round {round}: the kill was lost");
        }
    }

    #[test]
    fn a_watcher_registered_while_a_process_execs_is_told_once() {
        for round in 0..500 {
            let first = killable();
            let watchers: Vec<_> = (0..4u32)
                .map(|t| {
                    let target = first.clone();
                    thread::spawn(move || {
                        for k in 0..8u32 {
                            register(&target, t * 8 + k, push).expect("never ended");
                            if (k + round) % 2 == 0 {
                                thread::yield_now();
                            }
                        }
                    })
                })
                .collect();
            let mut current = first.clone();
            for _ in 0..6 {
                current = exec_killable(&current);
                thread::yield_now();
            }
            for w in watchers {
                w.join().unwrap();
            }
            // Each of the 32 exactly once, on the process as it is now.
            let mut list = current.list.lock().clone().unwrap();
            list.sort();
            assert_eq!(list, (0..32).collect::<Vec<u32>>(), "round {round}");
        }
        // An ended process has no list: told at once (Err).
        let ended = killable();
        ended.list.lock().take();
        assert_eq!(ended.link.life.begin_end(), Begin::Won);
        ended.link.life.ended();
        assert_eq!(register(&ended, 7, push).err(), Some(7));
    }

    #[test]
    fn a_waiter_never_takes_an_exec_for_an_end() {
        let first = Rec::new();
        let current = exec(&first);
        // The old record is replaced, not ended: no end seen.
        assert_eq!(first.link.life.get(), REPLACED);
        assert!(end_seen(&first).is_none());
        assert_eq!(current.link.life.begin_end(), Begin::Won);
        assert!(end_seen(&first).is_none(), "still ending");
        current.link.life.ended();
        assert!(Arc::ptr_eq(&end_seen(&first).unwrap(), &current));
    }

    #[test]
    fn a_signal_carried_by_an_exec_is_decided_by_the_new_programs_handlers() {
        let (term, chld) = (1 << 15, 1 << 17);
        let by_default = chld;
        // The old program caught both; the new one catches nothing.
        assert_eq!(decide(term, term | chld, 0, 0, by_default, 0), Decision::Pending);
        assert_eq!(decide(term, 0, 0, 0, by_default, 0), Decision::End, "never pending without a handler");
        assert_eq!(decide(chld, 0, 0, 0, by_default, 0), Decision::Nothing);
        // Ignored stays ignored across the exec.
        assert_eq!(decide(term, 0, term, 0, by_default, 0), Decision::Nothing);
    }

    /// One record's signal state, as the kernel keeps it, through an
    /// exec and the new program's first steps.
    struct Signals {
        pending: u64,
        caught: u64,
        ignored: u64,
        held: u64,
        entry: u64,
        ended: Option<u64>,
        delivered: Vec<u64>,
    }

    const BY_DEFAULT: u64 = 1 << 17; // SIGCHLD
    const TERM: u64 = 15;
    const USR1: u64 = 10;

    impl Signals {
        /// The record an exec made: no handlers, the old mask held, the
        /// old pending bits decided again.
        fn after_exec(old_pending: u64, blocked: u64, ignored: u64) -> Signals {
            let mut new = Signals { pending: 0, caught: 0, ignored, held: blocked, entry: 0, ended: None, delivered: Vec::new() };
            for signal in 0..64 {
                if old_pending & (1 << signal) != 0 {
                    new.send(signal);
                }
            }
            new
        }

        fn send(&mut self, signal: u64) {
            match decide(1 << signal, self.caught, self.ignored, self.held, BY_DEFAULT, 0) {
                Decision::Pending => self.pending |= 1 << signal,
                Decision::End => self.ended = self.ended.or(Some(signal)),
                Decision::Nothing | Decision::Stop => {}
            }
        }

        /// signal_setup: an entry given, the kernel's hold ends (libc
        /// keeps the mask from then: caught covers what it blocks).
        fn setup(&mut self, entry: u64, caught: u64) {
            self.entry = entry;
            self.caught = caught;
            if entry != 0 {
                self.held = 0;
            }
        }

        /// The way back to the program, until nothing is left to take.
        fn back_to_the_program(&mut self) {
            while let Some(taken) = take(self.pending, self.held, self.entry, BY_DEFAULT, 0) {
                let signal = match taken {
                    Take::Deliver(signal) | Take::Default(signal, _) => signal,
                };
                self.pending &= !(1 << signal);
                match taken {
                    Take::Deliver(signal) => self.delivered.push(signal),
                    Take::Default(signal, Decision::End) => self.ended = self.ended.or(Some(signal)),
                    Take::Default(..) => {}
                }
            }
        }
    }

    #[test]
    fn a_blocked_signal_survives_an_exec_and_comes_once_unblocked_with_a_handler() {
        // SIGTERM blocked and pending at the exec.
        let mut new = Signals::after_exec(1 << TERM, 1 << TERM, 0);
        assert_eq!(new.pending, 1 << TERM, "kept pending");
        assert_eq!(new.ended, None);
        // The new program runs before its library has said anything: the
        // signal is held, never jumped to at entry 0.
        new.back_to_the_program();
        assert!(new.delivered.is_empty() && new.ended.is_none() && new.pending == 1 << TERM);
        // A second SIGTERM meanwhile: held too, not an end.
        new.send(TERM);
        assert_eq!(new.ended, None);
        // libc starts: its entry, the blocked signal among the caught (it
        // keeps it in its own pending set until unblocked and handled).
        new.setup(0x1000, 1 << TERM);
        new.back_to_the_program();
        assert_eq!(new.delivered, [TERM], "delivered once, to the entry");
        assert_eq!(new.ended, None);
    }

    #[test]
    fn an_unblocked_signal_with_no_handler_ends_or_is_dropped_at_the_exec() {
        let new = Signals::after_exec(1 << TERM | BY_DEFAULT, 0, 0);
        assert_eq!(new.ended, Some(TERM), "its default: the end");
        assert_eq!(new.pending, 0, "SIGCHLD's default: dropped");
        // Ignored before: dropped, even if blocked.
        let new = Signals::after_exec(1 << USR1, 1 << USR1, 1 << USR1);
        assert_eq!((new.pending, new.ended), (0, None));
    }

    #[test]
    fn a_signal_is_never_delivered_to_an_entry_of_0() {
        // Pending and deliverable with no entry: its default, at once.
        assert_eq!(take(1 << TERM, 0, 0, BY_DEFAULT, 0), Some(Take::Default(TERM, Decision::End)));
        assert_eq!(take(BY_DEFAULT, 0, 0, BY_DEFAULT, 0), Some(Take::Default(17, Decision::Nothing)));
        assert_eq!(take(1 << TERM, 1 << TERM, 0, BY_DEFAULT, 0), None, "held: stays");
        assert_eq!(take(1 << TERM, 0, 0x1000, BY_DEFAULT, 0), Some(Take::Deliver(TERM)));
        // Held bits stay while the program has no entry: a held one
        // released with still no entry takes its default then.
        let mut new = Signals::after_exec(1 << TERM, 1 << TERM, 0);
        new.held = 0;
        new.back_to_the_program();
        assert_eq!(new.ended, Some(TERM));
    }

    #[test]
    fn a_debugger_cannot_hold_an_exec() {
        // Not acted on once an exec has begun or is stopping threads.
        assert!(debuggable(RUNNING, false));
        assert!(!debuggable(RUNNING, true), "exec stopping its threads");
        for state in [PREPARED, EXECING, ENDING, REPLACED, ENDED] {
            assert!(!debuggable(state, false), "state {state}");
        }
        // A stop set anyway (the debugger's call raced the exec) does not
        // keep a thread from leaving: the exec's stopping lets it go.
        assert!(stays_stopped(true, false));
        assert!(!stays_stopped(true, true), "let go for the exec, or a kill");
        assert!(!stays_stopped(false, false));
    }

    #[test]
    fn a_buried_debug_handle_lets_go_of_an_unclaimed_process_only() {
        // Unclaimed (started stopped, debugger 0): whoever lets go frees
        // it - a holder, or a message buried unread (debug-buried-1).
        assert!(lets_go(true, 0, LettingGo::Buried), "a stopped child's handle buried: let go");
        assert!(lets_go(true, 0, LettingGo::Holder(5)));
        // Claimed: only its debugger lets go; a buried handle does not
        // (the debugger may hold another).
        assert!(lets_go(true, 7, LettingGo::Holder(7)));
        assert!(!lets_go(true, 7, LettingGo::Holder(5)));
        assert!(!lets_go(true, 7, LettingGo::Buried));
        // Not attached: nothing to let go of.
        assert!(!lets_go(false, 0, LettingGo::Buried));
        assert!(!lets_go(false, 0, LettingGo::Holder(0)));
    }

    #[test]
    fn only_a_ticket_names_the_process_to_prepare_for() {
        assert_eq!(ticket(Held::Ticket(7)), Ok(7));
        assert_eq!(ticket(Held::Process(7)), Err(abi::Error::WrongType), "a process handle is no ticket");
        assert_eq!(ticket::<u32>(Held::Other), Err(abi::Error::WrongType));
    }

    /// Each look at a forward, and each change of one, asks for quiet: a
    /// holder switched out could keep an end's signals waiting for ever
    /// (`Record::quietly`).
    #[test]
    fn the_forward_is_only_held_quietly() {
        let counted = |act: &mut dyn FnMut()| {
            let before = QUIET.with(|count| count.get());
            act();
            QUIET.with(|count| count.get()) - before
        };
        let first = Rec::new();
        assert_eq!(counted(&mut || drop(now(&first))), 1, "now, never replaced");
        assert_eq!(counted(&mut || drop(send(&first, 1, |r| &r.pending))), 1, "a signal");
        let mut second = None;
        assert_eq!(counted(&mut || second = Some(exec(&first))), 1, "an exec's forward");
        assert_eq!(counted(&mut || drop(exec(second.as_ref().unwrap()))), 2, "and its stub moved on");
        assert_eq!(counted(&mut || drop(send(&first, 1, |r| &r.pending))), 2, "a signal through a stub");
    }

    #[test]
    fn now_stops_at_its_bound() {
        // Built by hand, as no exec would: a chain longer than HOPS_MAX.
        let records: Vec<Arc<Rec>> = (0..HOPS_MAX + 3).map(|_| Rec::new()).collect();
        for pair in records.windows(2) {
            *pair[0].link.next.lock() = Some(pair[1].clone());
        }
        assert!(now(&records[0]).is_none());
        assert!(Arc::ptr_eq(&now(&records[3]).unwrap(), records.last().unwrap()));
    }
}
