//! PORT_REPLY_RECEIVE's decisions (K251, k251-port-1): which handle a
//! key's message may be taken through, whether a key may be armed again,
//! and what a take that failed says. Pure, for the host's tests; the
//! kernel (`ipc::port_reply_receive`, `Port::rearm`) gives them the port's
//! binding and the waiting process's handle table.
//!
//! The rule both follow: a port's binding is no capability. It outlives
//! the handle it was made through (it lasts while the channel end is open
//! anywhere), and a port can be handed to another process. So what the
//! binding names is used only through the handle it was bound with, and
//! only while that handle, in the table of the process making the call,
//! still names the same end with the right the plain call would want.
//! `E` is an end's identity (the kernel compares `Arc` pointers).

use abi::Error;

/// Whether a request's FLAGS word is one the call knows.
pub fn flags_known(flags: u64) -> bool {
    flags & !abi::port_request::REARM == 0
}

/// The handle to take the key's message through, or None for the key
/// alone. `bound_ready`: the end the key is bound READY to (None: bound
/// otherwise, not bound, or the end closed everywhere) and the handle it
/// was bound with. `held`: the end that handle names in the caller's
/// table now with RECEIVE (None: no such handle, not a channel, or
/// without RECEIVE).
pub fn take_through<E: PartialEq>(bound_ready: Option<(E, u64)>, held: impl FnOnce(u64) -> Option<E>) -> Option<u64> {
    let (bound, handle) = bound_ready?;
    (held(handle)? == bound).then_some(handle)
}

/// What an arming again comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rearm {
    /// Armed.
    Arm,
    /// Refused, the binding left as it is.
    Refused(Error),
    /// The end is closed everywhere: the binding goes, NotFound.
    Gone,
}

/// Whether a key may be armed again. `bound`: the end it is bound to
/// (None: closed everywhere). `held`: what the handle it was bound with
/// names in the caller's table now, with the right port_bind wanted (the
/// table's own refusal otherwise).
pub fn rearm<E: PartialEq>(bound: Option<E>, held: impl FnOnce() -> Result<E, Error>) -> Rearm {
    let Some(bound) = bound else { return Rearm::Gone };
    match held() {
        Ok(end) if end == bound => Rearm::Arm,
        Ok(_) => Rearm::Refused(Error::NotFound),
        Err(error) => Rearm::Refused(error),
    }
}

/// What the call says after its take (a receive whose deadline is now).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterTake {
    /// The message was taken: the call returns as channel_receive.
    Taken(u64),
    /// Asked to stop waiting (the receive's test took THREAD_INTERRUPT):
    /// the key armed again, Interrupted.
    Interrupted,
    /// Anything else - nothing there after all, a closed peer, a buffer
    /// too small: the message left where it is, the key alone.
    KeyOnly,
}

pub fn after_take(received: Result<u64, Error>) -> AfterTake {
    match received {
        Ok(packed) => AfterTake::Taken(packed),
        Err(Error::Interrupted) => AfterTake::Interrupted,
        Err(_) => AfterTake::KeyOnly,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn flags_other_than_rearm_are_refused() {
        assert!(flags_known(0));
        assert!(flags_known(abi::port_request::REARM));
        assert!(!flags_known(2));
        assert!(!flags_known(abi::port_request::REARM | 1 << 63));
    }

    #[test]
    fn a_message_is_taken_only_through_the_binding_handle_still_naming_its_end() {
        // The same end under the bound handle, with RECEIVE.
        assert_eq!(take_through(Some((7, 3)), |h| (h == 3).then_some(7)), Some(3));
        // The handle closed, or held without RECEIVE (the table says None).
        assert_eq!(take_through(Some((7, 3)), |_| None::<i32>), None);
        // The number reused for another end (a duplicate closed, a new
        // channel given its slot): never that end's message.
        assert_eq!(take_through(Some((7, 3)), |_| Some(8)), None);
        // Bound for WRITABLE, not bound, or closed everywhere: the table
        // is not even asked.
        let asked = Cell::new(false);
        assert_eq!(take_through(None::<(i32, u64)>, |_| { asked.set(true); Some(7) }), None);
        assert!(!asked.get());
    }

    #[test]
    fn the_handle_looked_up_is_the_bound_one_not_another() {
        // A process the port was handed to holds the same end under
        // another number: the bound number is what is asked.
        let asked = Cell::new(0);
        assert_eq!(take_through(Some((7, 3)), |h| { asked.set(h); (h == 5).then_some(7) }), None);
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_key_is_armed_again_only_by_a_holder_of_its_handle() {
        assert_eq!(rearm(Some(7), || Ok(7)), Rearm::Arm);
        // Another end under that number now.
        assert_eq!(rearm(Some(7), || Ok(8)), Rearm::Refused(Error::NotFound));
        // The handle gone, or without the right: the table's refusal.
        assert_eq!(rearm(Some(7), || Err::<i32, _>(Error::InvalidHandle)), Rearm::Refused(Error::InvalidHandle));
        assert_eq!(rearm(Some(7), || Err::<i32, _>(Error::AccessDenied)), Rearm::Refused(Error::AccessDenied));
        // Closed everywhere: the binding goes, the table not asked.
        let asked = Cell::new(false);
        assert_eq!(rearm(None::<i32>, || { asked.set(true); Ok(7) }), Rearm::Gone);
        assert!(!asked.get());
    }

    #[test]
    fn a_take_that_fails_says_the_key_alone_but_an_interruption_is_kept() {
        assert_eq!(after_take(Ok(0)), AfterTake::Taken(0));
        assert_eq!(after_take(Ok(16 | 2 << 32)), AfterTake::Taken(16 | 2 << 32));
        assert_eq!(after_take(Err(Error::Interrupted)), AfterTake::Interrupted);
        for error in [Error::TimedOut, Error::PeerClosed, Error::BufferTooSmall, Error::TooManyHandles, Error::BadAddress] {
            assert_eq!(after_take(Err(error)), AfterTake::KeyOnly);
        }
    }
}
