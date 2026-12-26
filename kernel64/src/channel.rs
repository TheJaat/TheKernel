//! Channels: the state of a two-ended message pipe.
//!
//! A channel has two ends, 0 and 1. A message sent on one end lands in
//! the other end's inbox, so one channel carries traffic both ways - a
//! request one way, the reply back. Messages keep their boundaries (one
//! send, one receive) and their order.
//!
//! The inbox is bounded. A sender that outpaces its receiver gets
//! QueueFull instead of the kernel quietly growing a queue until memory
//! runs out: a misbehaving process must not be able to exhaust the
//! kernel's memory through someone else's channel.
//!
//! When an end closes, its inbox is emptied - nobody can read it any
//! more - and the other end learns of it: sends fail with PeerClosed,
//! and a receive gets PeerClosed once the inbox is drained. This is how
//! a client learns that the service it talks to has crashed.
//!
//! The messages are generic over `H`, the handles they carry; the kernel
//! wraps this with locking and blocking (ipc.rs). Dropping a message
//! drops its handles, so the kernel takes care to drop them outside its
//! locks - every function here hands dropped messages back to the caller
//! rather than dropping them itself.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use abi::Error;

/// A message's bytes (keyd-lock-1's review, point 7): zeroed when they
/// are let go of - received, discarded at a close, refused - so that a
/// password crossing the kernel (the screen lock's, on its way to the
/// log-in and keyd) does not stay in freed heap, or in a hibernation
/// snapshot of it. Written with volatile stores: a plain memset just
/// before the free may be left out by the compiler.
pub struct Bytes(Vec<u8>);

impl Bytes {
    /// Room for `length` bytes, none there yet: filled with `push`, so
    /// that what a copy that fails half way got is wiped with it
    /// (keyd-lock-1's second review). None: the heap has not the room.
    pub fn reserved(length: usize) -> Option<Bytes> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length).ok()?;
        Some(Bytes(bytes))
    }

    /// `more` added - only inside the room reserved: growing would move
    /// the bytes and leave the old copy unwiped. False, nothing added, if
    /// it does not fit.
    pub fn push(&mut self, more: &[u8]) -> bool {
        if self.0.capacity() - self.0.len() < more.len() {
            return false;
        }
        self.0.extend_from_slice(more);
        true
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Bytes {
        Bytes(bytes)
    }
}

impl core::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// For the host test: bytes found zero, and not zero, just before a
/// message's bytes were freed.
#[cfg(test)]
static ZEROED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static LEFT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

impl Drop for Bytes {
    fn drop(&mut self) {
        // Eight bytes a store where they line up, then the rest: messages
        // are mostly small, and the cost was measured on ipcbench64
        // (keyd-lock-1's journal).
        // SAFETY: any eight bytes are a valid u64, and a u64 any eight
        // bytes; align_to_mut keeps the words aligned and inside the Vec.
        let (head, words, tail) = unsafe { self.0.align_to_mut::<u64>() };
        for byte in head.iter_mut().chain(tail.iter_mut()) {
            // SAFETY: a valid byte of this Vec, which is ours.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        for word in words.iter_mut() {
            // SAFETY: a valid, aligned u64 inside this Vec's bytes.
            unsafe { core::ptr::write_volatile(word, 0) };
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        {
            use core::sync::atomic::Ordering;
            let zero = self.0.iter().filter(|&&byte| byte == 0).count();
            ZEROED.fetch_add(zero, Ordering::Relaxed);
            LEFT.fetch_add(self.0.len() - zero, Ordering::Relaxed);
        }
    }
}

pub struct Message<H> {
    pub data: Bytes,
    pub handles: Vec<H>,
    /// Its bytes, counted against its sender until it is received or
    /// dropped (K103); None for the kernel's own.
    pub charge: Option<crate::account::Charge>,
    /// The priority its sender ran at (K65), lent to the thread that
    /// takes it while it serves it; None for the kernel's own.
    pub priority: Option<i8>,
    /// Its sender's scheduling context, if it lent its priority and
    /// runs on one (K98): what the thread that serves it is charged to.
    pub client: Option<alloc::sync::Arc<crate::policy::SchedContext>>,
}

pub struct Channel<H> {
    /// inbox[n]: messages waiting to be received at end n.
    inbox: [VecDeque<Message<H>>; 2],
    open: [bool; 2],
    capacity: usize,
}

/// The other end.
pub fn peer(end: usize) -> usize {
    1 - end
}

impl<H> Channel<H> {
    pub fn new(capacity: usize) -> Channel<H> {
        Channel { inbox: [VecDeque::new(), VecDeque::new()], open: [true, true], capacity }
    }

    pub fn is_open(&self, end: usize) -> bool {
        self.open[end]
    }

    /// Whether a send from `end` would be accepted now.
    pub fn can_send(&self, end: usize) -> Result<(), Error> {
        let to = peer(end);
        if !self.open[to] {
            Err(Error::PeerClosed)
        } else if self.inbox[to].len() >= self.capacity {
            Err(Error::QueueFull)
        } else {
            Ok(())
        }
    }

    /// Queues `message` for the other end. On error the message comes
    /// back, so the caller keeps its handles.
    pub fn send(&mut self, end: usize, message: Message<H>) -> Result<(), (Error, Message<H>)> {
        if let Err(error) = self.can_send(end) {
            return Err((error, message));
        }
        self.inbox[peer(end)].push_back(message);
        Ok(())
    }

    /// The size of the next message for `end`: (bytes, handles). None if
    /// there is none yet; PeerClosed if none will ever come.
    pub fn peek(&self, end: usize) -> Result<Option<(usize, usize)>, Error> {
        match self.inbox[end].front() {
            Some(m) => Ok(Some((m.data.len(), m.handles.len()))),
            None if !self.open[peer(end)] => Err(Error::PeerClosed),
            None => Ok(None),
        }
    }

    /// Every message waiting, at either end - for whoever must look at
    /// what they carry (the kernel's cycle check, K66).
    pub fn queued(&self) -> impl Iterator<Item = &Message<H>> {
        self.inbox[0].iter().chain(self.inbox[1].iter())
    }

    pub fn receive(&mut self, end: usize) -> Option<Message<H>> {
        self.inbox[end].pop_front()
    }

    /// Closes `end`. Returns the messages that were waiting for it, for
    /// the caller to drop (outside any lock).
    pub fn close(&mut self, end: usize) -> VecDeque<Message<H>> {
        self.open[end] = false;
        core::mem::take(&mut self.inbox[end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(text: &str) -> Message<u32> {
        Message { data: text.as_bytes().to_vec().into(), handles: Vec::new(), charge: None, priority: None, client: None }
    }

    fn text(m: Message<u32>) -> String {
        String::from_utf8(m.data.to_vec()).unwrap()
    }

    #[test]
    fn messages_cross_both_ways_in_order() {
        let mut c = Channel::new(4);
        c.send(0, msg("one")).ok().unwrap();
        c.send(0, msg("two")).ok().unwrap();
        c.send(1, msg("reply")).ok().unwrap();
        assert_eq!(c.peek(1), Ok(Some((3, 0))));
        assert_eq!(text(c.receive(1).unwrap()), "one");
        assert_eq!(text(c.receive(1).unwrap()), "two");
        assert!(c.receive(1).is_none());
        assert_eq!(text(c.receive(0).unwrap()), "reply");
        assert_eq!(c.peek(0), Ok(None));
    }

    #[test]
    fn a_full_inbox_pushes_back_and_returns_the_message() {
        let mut c = Channel::new(2);
        c.send(0, msg("a")).ok().unwrap();
        c.send(0, msg("b")).ok().unwrap();
        let (error, back) = c.send(0, Message { data: Vec::new().into(), handles: vec![7], charge: None, priority: None, client: None }).err().unwrap();
        assert_eq!(error, Error::QueueFull);
        assert_eq!(back.handles, vec![7], "the handle comes back to the sender");
        c.receive(1);
        assert!(c.send(0, msg("c")).is_ok(), "room again");
    }

    #[test]
    fn closing_an_end_tells_the_other_and_discards_its_inbox() {
        let mut c = Channel::new(4);
        c.send(0, msg("unread")).ok().unwrap();
        c.send(1, msg("for 0")).ok().unwrap();
        let discarded = c.close(1);
        assert_eq!(discarded.len(), 1, "1's unread message goes with it");

        assert_eq!(c.send(0, msg("x")).err().unwrap().0, Error::PeerClosed);
        // What 1 sent before closing still arrives; then PeerClosed.
        assert_eq!(c.peek(0), Ok(Some((5, 0))));
        c.receive(0);
        assert_eq!(c.peek(0), Err(Error::PeerClosed));
    }

    /// keyd-lock-1's review, point 7: a message's bytes are zero before
    /// they are freed - received, or discarded at a close.
    #[test]
    fn a_message_s_bytes_are_wiped_before_they_are_freed() {
        use core::sync::atomic::Ordering;
        let before = ZEROED.load(Ordering::Relaxed);
        let mut c = Channel::new(4);
        c.send(0, msg("hunter2-secret")).ok().unwrap();
        c.send(0, msg("unread-secret!")).ok().unwrap();
        drop(c.receive(1).unwrap());
        drop(c.close(1));
        assert!(ZEROED.load(Ordering::Relaxed) - before >= 28, "both messages' 28 bytes zeroed when freed");
        // No test here sends a message with a zero byte in it: whatever
        // was left was some message's bytes, unwiped.
        assert_eq!(LEFT.load(Ordering::Relaxed), 0, "bytes freed unwiped");
    }

    /// keyd-lock-1's second review: bytes copied in pieces stay in the
    /// room reserved for them - never moved (the old copy unwiped) - and
    /// what a copy that stopped half way got is wiped when dropped.
    #[test]
    fn bytes_filled_in_pieces_never_move() {
        let mut bytes = Bytes::reserved(8).unwrap();
        let at = bytes.as_ptr();
        assert!(bytes.push(b"pass"));
        assert!(bytes.push(b"word"));
        assert_eq!(&bytes[..], b"password");
        assert_eq!(bytes.as_ptr(), at);
        assert!(!bytes.push(b"!"), "past the room: refused, not moved");
        assert_eq!(bytes.as_ptr(), at);
        assert_eq!(&bytes[..], b"password");
        // Dropped half full: wiped (counted by the test's Drop).
        use core::sync::atomic::Ordering;
        let before = ZEROED.load(Ordering::Relaxed);
        let mut half = Bytes::reserved(16).unwrap();
        assert!(half.push(b"secret"));
        drop(half);
        assert!(ZEROED.load(Ordering::Relaxed) - before >= 6);
        assert_eq!(LEFT.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn what_waits_at_both_ends_can_be_looked_at() {
        let mut c = Channel::new(4);
        c.send(0, Message { data: Vec::new().into(), handles: vec![1, 2], charge: None, priority: None, client: None }).ok().unwrap();
        c.send(1, Message { data: Vec::new().into(), handles: vec![3], charge: None, priority: None, client: None }).ok().unwrap();
        let mut carried: Vec<u32> = c.queued().flat_map(|m| m.handles.iter().copied()).collect();
        carried.sort();
        assert_eq!(carried, vec![1, 2, 3]);
        c.receive(1);
        assert_eq!(c.queued().count(), 1, "a message taken is no longer there");
    }
}
