//! What a port binding's `what` is told of, and whether the telling wakes
//! the port's waiters (speed-read-1). Pure, for the host's tests; the
//! kernel (`ipc::Shared::tell_ports_placed`, `ipc::port_bind`) asks it.
//!
//! READY: a message at the end, or its peer closed. WRITABLE: room to
//! send, or its peer closed (told as room). QUIET_END: as READY - the
//! key is queued for either, and a key handed out is checked as READY's
//! is - but the peer's
//! close queues it without waking anyone: the port's waiter takes it at
//! its next wait that wakes for something else, or that finds keys
//! queued already, or at its deadline. A server whose open files mostly
//! end with their clients' closes binds such files so - fs, for a file
//! opened only to read - and is not run at once for each close, a switch
//! there and back (and on x86 an IBPB each way) to let go of a node
//! nobody else is waiting on. As Linux leaves the last `fput` of a file
//! to the task's return to user (task_work) or a worker, and as
//! io_uring's DEFER_TASKRUN keeps completions for the ring's owner to run
//! when it next waits, not interrupting it.

/// What happened at a channel end, for the ports bound to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A message is there.
    Message,
    /// Its peer was closed (everywhere), for READY's kinds. (WRITABLE is
    /// told of a close as `Room`: a send there no longer waits.)
    PeerClosed,
    /// Room to send there again, or its peer closed.
    Room,
}

/// How a binding is told of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tell {
    /// Not at all: the binding waits for something else.
    No,
    /// Queued, and the port's waiters woken.
    Wake,
    /// Queued, nobody woken (QUIET_END's close).
    Quiet,
}

/// How a binding for `what` is told of `event`.
pub fn tell(what: u64, event: Event) -> Tell {
    use abi::wait::{QUIET_END, READY, WRITABLE};
    match (what, event) {
        (READY, Event::Message | Event::PeerClosed) => Tell::Wake,
        (QUIET_END, Event::Message) => Tell::Wake,
        (QUIET_END, Event::PeerClosed) => Tell::Quiet,
        (WRITABLE, Event::Room) => Tell::Wake,
        _ => Tell::No,
    }
}

/// Whether a binding for `what` is ready as READY is - a message there,
/// or the peer closed: READY's and QUIET_END's, no other kind.
pub fn as_ready(what: u64) -> bool {
    matches!(what, abi::wait::READY | abi::wait::QUIET_END)
}

/// The right port_bind wants of the handle for `what`, or None if a
/// channel cannot be bound for it.
pub fn right_for(what: u64) -> Option<u32> {
    use abi::wait::{QUIET_END, READY, WRITABLE};
    match what {
        READY | QUIET_END => Some(abi::rights::RECEIVE),
        WRITABLE => Some(abi::rights::SEND),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abi::wait::{JOB, QUIET_END, READY, WRITABLE};

    #[test]
    fn ready_and_writable_are_told_as_before() {
        assert_eq!(tell(READY, Event::Message), Tell::Wake);
        assert_eq!(tell(READY, Event::PeerClosed), Tell::Wake);
        assert_eq!(tell(READY, Event::Room), Tell::No);
        assert_eq!(tell(WRITABLE, Event::Room), Tell::Wake);
        assert_eq!(tell(WRITABLE, Event::PeerClosed), Tell::No, "a close is told it as Room, once");
        assert_eq!(tell(WRITABLE, Event::Message), Tell::No);
    }

    #[test]
    fn a_quiet_end_wakes_for_a_message_only() {
        assert_eq!(tell(QUIET_END, Event::Message), Tell::Wake);
        assert_eq!(tell(QUIET_END, Event::PeerClosed), Tell::Quiet, "queued, nobody woken");
        assert_eq!(tell(QUIET_END, Event::Room), Tell::No);
        assert!(as_ready(QUIET_END) && as_ready(READY));
        assert!(!as_ready(WRITABLE) && !as_ready(JOB) && !as_ready(5));
    }

    #[test]
    fn only_channels_kinds_are_bound() {
        assert_eq!(right_for(READY), Some(abi::rights::RECEIVE));
        assert_eq!(right_for(QUIET_END), Some(abi::rights::RECEIVE), "it takes messages: RECEIVE, as READY");
        assert_eq!(right_for(WRITABLE), Some(abi::rights::SEND));
        assert_eq!(right_for(JOB), None);
        assert_eq!(right_for(abi::port::UNBIND), None);
        assert_eq!(right_for(5), None);
        for what in [JOB, 5, u64::MAX] {
            assert_eq!(tell(what, Event::Message), Tell::No);
            assert_eq!(tell(what, Event::PeerClosed), Tell::No);
        }
    }

    /// The kinds port_bind takes are all different, and none is UNBIND
    /// (port_bind's `what` 2).
    #[test]
    fn the_kinds_are_distinct() {
        let kinds = [READY, WRITABLE, abi::port::UNBIND, JOB, QUIET_END];
        for (i, a) in kinds.iter().enumerate() {
            for b in &kinds[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
