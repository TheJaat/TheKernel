//! A process's end and its watchers' signals, in an order nobody can see
//! half of (wake-lost-1; TheJat-WSL's mailbox posts 37 and 38). The
//! parts that can be tested on the host; process.rs's `end_current` and
//! `Process::exit_code` use them.
//!
//! An end is told two ways: the exit code (what `waitpid`, PROCESS_WAIT
//! and the object waits read) and a signal to each watcher (SIGCHLD to a
//! parent, PROCESS_NOTIFY). Two programs look at them from the other
//! side, and each needs one of the two to come no later than the other:
//!
//! - a parent blocked in `waitid` must find its SIGCHLD already pending
//!   when the wait returns, so that its handler runs first (journal
//!   entry 105, bug 1): the signal no later than the code;
//! - a SIGCHLD handler that calls `waitpid(WNOHANG)` must find the code
//!   (mailbox 38: a handler on another CPU looked in the gap between the
//!   signal and the code, got 0, and was never told again - libuv's
//!   child then waited for ever): the code no later than the signal.
//!
//! Neither order of two stores gives both. So there are three steps: the
//! code is published, the signals are sent, and the end is marked told.
//! A reader that finds the code but not the mark waits for the mark - a
//! few microseconds: the ending thread does the three steps with its
//! interrupts off, nothing in them waits, and so no reader on its CPU can
//! run in between, and a reader on another waits only for a CPU that is
//! running. Then every reader sees either no end, or the code with every
//! signal already sent: the handler finds the code (it runs only once
//! its signal is sent, and by then the code is published), and the
//! parent's wait returns only once its signal is pending.

use core::sync::atomic::{AtomicBool, Ordering};

/// Whether an end's watchers have all been sent their signals.
pub struct Told(AtomicBool);

impl Told {
    pub const fn new() -> Told {
        Told(AtomicBool::new(false))
    }

    pub fn is_told(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Waits until the end that published its code has sent every
    /// signal. Only for an end whose code is published: its ending
    /// thread is then between the two, running (`end`).
    pub fn wait(&self) {
        while !self.is_told() {
            core::hint::spin_loop();
        }
    }
}

impl Default for Told {
    fn default() -> Told {
        Told::new()
    }
}

/// An end, in its one order: `publish` makes the exit code visible (and
/// gives whom to tell), `tell` sends the watchers' signals, then `told`
/// is marked. The caller runs it with interrupts off, and nothing in
/// `publish` or `tell` may wait for another CPU (an end's readers spin on
/// `told`) - nor for a lock whose holder can be switched out: each lock
/// they take is held with interrupts off everywhere (IrqLock, and
/// `exec::Record::quietly` for the forward). Returns what `publish` gave, for the caller to drop after.
pub fn end<W>(publish: impl FnOnce() -> W, tell: impl FnOnce(&W), told: &Told) -> W {
    let watchers = publish();
    tell(&watchers);
    told.0.store(true, Ordering::Release);
    watchers
}

/// What a reader of an end sees: `look`'s answer - the code, if it is
/// published - but only once `told`: never a code whose signals are not
/// all sent yet.
pub fn seen<R>(look: Option<R>, told: &Told) -> Option<R> {
    let found = look?;
    told.wait();
    Some(found)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::sync::atomic::AtomicI64;
    use std::sync::Arc;
    use std::thread;

    const RUNNING: i64 = i64::MIN;

    /// One end and its two observers.
    struct World {
        code: AtomicI64,
        signal: AtomicBool,
        told: Told,
    }

    impl World {
        fn new() -> World {
            World { code: AtomicI64::new(RUNNING), signal: AtomicBool::new(false), told: Told::new() }
        }

        fn look_raw(&self) -> Option<i64> {
            let code = self.code.load(Ordering::Acquire);
            (code != RUNNING).then_some(code)
        }
    }

    /// The orders compared: the two the kernel had, and this module's.
    #[derive(Clone, Copy, Debug)]
    enum Order {
        /// Before entry 105: the code, then the signal; readers read the
        /// code as it is.
        CodeFirst,
        /// Entry 105 to wake-lost-1: the signal, then the code.
        SignalFirst,
        /// `end` and `seen`.
        Told,
    }

    /// A moment for another thread to look in: the gap a CPU's interrupt
    /// or a slow store opens on a real machine, widened on the host.
    fn gap() {
        for _ in 0..200 {
            core::hint::spin_loop();
        }
        thread::yield_now();
    }

    fn finish(world: &World, order: Order) {
        let publish = || world.code.store(5, Ordering::Release);
        let tell = || world.signal.store(true, Ordering::Release);
        match order {
            Order::CodeFirst => {
                publish();
                gap();
                tell();
            }
            Order::SignalFirst => {
                tell();
                gap();
                publish();
            }
            Order::Told => end(
                || {
                    publish();
                    gap();
                },
                |_| {
                    tell();
                    gap();
                },
                &world.told,
            ),
        }
    }

    fn look(world: &World, order: Order) -> Option<i64> {
        match order {
            Order::Told => seen(world.look_raw(), &world.told),
            _ => world.look_raw(),
        }
    }

    /// Ends `rounds` processes, each watched by a SIGCHLD handler (on
    /// another thread: waits for its signal, then looks with WNOHANG) and
    /// a parent in `waitid` (looks until it sees the end, then checks its
    /// signal). How many times each was wrong.
    fn run(order: Order, rounds: usize) -> (usize, usize) {
        let (mut handler_missed, mut waiter_early) = (0, 0);
        for _ in 0..rounds {
            let world = Arc::new(World::new());
            let handler = {
                let world = world.clone();
                thread::spawn(move || {
                    while !world.signal.load(Ordering::Acquire) {
                        core::hint::spin_loop();
                    }
                    look(&world, order).is_none()
                })
            };
            let waiter = {
                let world = world.clone();
                thread::spawn(move || {
                    while look(&world, order).is_none() {
                        core::hint::spin_loop();
                    }
                    !world.signal.load(Ordering::Acquire)
                })
            };
            finish(&world, order);
            handler_missed += handler.join().unwrap() as usize;
            waiter_early += waiter.join().unwrap() as usize;
        }
        (handler_missed, waiter_early)
    }

    #[test]
    fn a_sigchld_handler_finds_the_code_and_a_waiter_finds_its_sigchld() {
        let (missed, early) = run(Order::Told, 2000);
        assert_eq!(missed, 0, "a SIGCHLD handler's WNOHANG found no end (mailbox 38)");
        assert_eq!(early, 0, "a waitid returned before its SIGCHLD was pending (entry 105)");
    }

    /// The two old orders, run the same way: each breaks one of the two
    /// rules - which is why neither will do, and `Told` exists. (Shown so
    /// that the test above is known to be able to fail.)
    #[test]
    fn each_old_order_breaks_one_rule() {
        let (missed, early) = run(Order::SignalFirst, 2000);
        assert!(missed > 0, "signal first: no handler ever looked in the gap");
        assert_eq!(early, 0);
        let (missed, early) = run(Order::CodeFirst, 2000);
        assert_eq!(missed, 0);
        assert!(early > 0, "code first: no waiter ever returned in the gap");
    }

    #[test]
    fn no_end_is_seen_as_none_at_once() {
        let told = Told::new();
        assert_eq!(seen::<i64>(None, &told), None, "no code: no wait for a mark");
        end(|| {}, |_| {}, &told);
        assert_eq!(seen(Some(3), &told), Some(3));
    }
}
