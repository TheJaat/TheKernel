//! A debugger's stop of a thread waiting in a system call (K262,
//! small-kernel-1): the rules, pure, for the host's tests.
//!
//! A debugger's STOP stops each thread at its next way back to the
//! program. A thread waiting inside a system call - asleep, receiving,
//! on a futex - would stop only when the call returned, maybe never: so
//! STOP also wakes the process's threads, and one that finds it is in a
//! call records its stop there ("parked"), its registers those the
//! call's way in saved, and waits on. Its call is not cut short: the
//! program never sees an interruption it did not cause, and no call
//! needs to be restartable (several send, then wait: running them again
//! would send twice). The debugger sees it stopped (reason `IN_CALL`
//! added to `ASKED`), reads its registers and its stack; it cannot
//! change them (the call has not answered yet), and a STEP lets it
//! finish the call - one instruction, as a system call always counts -
//! and stop just after. CONTINUE forgets the parked records: those
//! threads were never held, and go on waiting. A parked thread whose
//! call ends while its process is still stopped stops for real at its
//! way back, in place of its record - the debugger already told of it.

/// Whether a thread waiting in a system call records its stop there now:
/// its process is to stop (`stop`), is not being killed or exec'd
/// (`must_stop`: j57-4's rule, never held then), the thread is not
/// single-stepping (it was let go alone: its step ends when the call
/// returns) and has no stop recorded yet.
pub fn parks(stop: bool, must_stop: bool, stepping: bool, recorded: bool) -> bool {
    crate::exec::stays_stopped(stop, must_stop) && !stepping && !recorded
}

/// What a sleep does after its look, or after being woken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterSleep {
    /// Returns: whether the whole time was slept.
    Return(bool),
    /// Records a debugger's stop (`debug::park_in_call`), then sleeps on.
    Park,
    /// Sleeps on: woken with nothing to end the sleep (a debugger's
    /// STOP for a thread already parked, or a signal another thread took).
    Again,
}

/// `cut`: the look found a kill, a caught signal or THREAD_INTERRUPT
/// (`threads::interrupted`); `park`: a debugger's stop to record (only
/// looked at when not cut); `time_came`: the clock is at the deadline.
/// A cut sleep returns, saying whether its time had come anyway, as
/// before; a sleep whose time came returns whole; else a stop is
/// recorded, or it sleeps on.
pub fn after_sleep(cut: bool, park: bool, time_came: bool) -> AfterSleep {
    if cut || time_came {
        AfterSleep::Return(time_came)
    } else if park {
        AfterSleep::Park
    } else {
        AfterSleep::Again
    }
}

/// A thread's stop at its way back (`debug::stop_here`), when its record
/// from inside the call may be there (`parked_reported`: whether the
/// debugger was told of that one): whether the new stop counts as told.
/// Never: a debugger told of the stop inside the call is told again,
/// as the registers changed (the call's answer is in them) and are now
/// writable - its copy of them is stale (the review of small-kernel-1).
pub fn reported_after_park(parked_reported: Option<bool>) -> bool {
    let _ = parked_reported;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_thread_parks_only_for_its_processs_stop() {
        assert!(parks(true, false, false, false), "stopping, not killed, not stepping, not yet recorded");
        assert!(!parks(false, false, false, false), "not stopping");
        assert!(!parks(true, true, false, false), "killed or exec'd: never held (j57-4)");
        assert!(!parks(true, false, true, false), "single-stepping: its step ends when the call returns");
        assert!(!parks(true, false, false, true), "once: already recorded");
        // Every combination but the one.
        for bits in 0..16u8 {
            let (stop, must, step, rec) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            assert_eq!(parks(stop, must, step, rec), stop && !must && !step && !rec, "{bits:04b}");
        }
    }

    #[test]
    fn a_sleep_ends_only_when_cut_or_its_time_comes() {
        // As before: a cut sleep returns, whole only if the time came too.
        assert_eq!(after_sleep(true, false, false), AfterSleep::Return(false));
        assert_eq!(after_sleep(true, false, true), AfterSleep::Return(true));
        // A park is never looked at when cut (the callers ask only then),
        // but if it were, the cut still wins.
        assert_eq!(after_sleep(true, true, false), AfterSleep::Return(false));
        // The time came: whole, whatever else.
        assert_eq!(after_sleep(false, true, true), AfterSleep::Return(true));
        assert_eq!(after_sleep(false, false, true), AfterSleep::Return(true));
        // A debugger's stop: recorded, then on.
        assert_eq!(after_sleep(false, true, false), AfterSleep::Park);
        // Woken for nothing (STOP's wake of a thread already parked): on.
        // Before K262 this returned "not whole" - an EINTR the program
        // would have seen for a debugger's look at it.
        assert_eq!(after_sleep(false, false, false), AfterSleep::Again);
    }

    #[test]
    fn a_stop_at_the_way_back_is_told_once() {
        assert!(!reported_after_park(None), "no record from the call: told");
        assert!(!reported_after_park(Some(false)), "a record not yet told: told now");
        assert!(!reported_after_park(Some(true)), "told inside the call: told again, its registers changed");
    }
}
