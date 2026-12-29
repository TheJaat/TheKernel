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
//!
//! **A stream channel** (pipe-capacity-1, abi::channel_flags::STREAM: a
//! pipe's) carries bytes whose message boundaries mean nothing
//! (abi::stream), so its room is counted in bytes - abi::stream::CAPACITY,
//! 64 KiB, Linux's pipe - rather than in messages, and a small message
//! joins the last one waiting rather than taking a place of its own: a
//! program writing a byte at a time fills 64 KiB, not 32 messages of one
//! byte. A message joins the last one when both are data of the same
//! kind (the same first byte, the stream's tag, and more than the tag),
//! neither carries handles or lends a priority, both are charged to the
//! same account, and the two fit in one message (MESSAGE_MAX): its bytes
//! are appended whole, so a message is never split - a write of up to
//! PIPE_BUF bytes, one message, stays in one piece and is never mixed
//! with another writer's. The kernel looks only at the first byte, as
//! the stream's protocol says; a message with handles keeps its own place
//! as on any channel. Memory does not grow: the bytes were charged to
//! their sender already, and a joined message is one allocation, not
//! many. A message already taken by a receiver is no longer in the inbox,
//! so nothing joins a message being received.
//!
//! A stream's reader takes what it asks for: a receive into a buffer
//! smaller than the data message waiting takes its tag and as many bytes
//! as fit, and the rest waits first, its tag in front again
//! (`receive_up_to`). A message may hold several writes now, and a pipe
//! may have several readers in several programs; each must get what it
//! asked for and leave the rest to the others, as POSIX's pipe does.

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

    /// The room it has, filled or not.
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }

    /// Room for `capacity` bytes in all (pipe-capacity-1's joined
    /// messages, stack-night-2): the bytes moved to a new block and the
    /// old one wiped as it is freed - never a Vec's own growth, which
    /// would free the old copy unwiped. False, nothing changed, if the
    /// heap has not the room.
    pub fn grow_to(&mut self, capacity: usize) -> bool {
        if capacity <= self.0.capacity() {
            return true;
        }
        let Some(mut grown) = Bytes::reserved(capacity) else { return false };
        grown.0.extend_from_slice(&self.0);
        // The old block, now `grown`'s to drop: wiped there (`Drop`).
        core::mem::swap(self, &mut grown);
        true
    }

    /// Bytes `from..to` taken out, those after moved down in place
    /// (pipe-capacity-1's partial receive, stack-night-2): the place they
    /// leave at the end wiped first, as `Drop` would - a Vec's `drain`
    /// would leave a copy of them past the new length, which no wipe
    /// reaches.
    pub fn cut(&mut self, from: usize, to: usize) {
        let length = self.0.len();
        let (from, to) = (from.min(length), to.min(length));
        if from >= to {
            return;
        }
        self.0.copy_within(to.., from);
        let kept = length - (to - from);
        for byte in &mut self.0[kept..] {
            // SAFETY: a valid byte of this Vec, which is ours.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
        self.0.truncate(kept);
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
    /// A byte stream (pipe-capacity-1): room counted in bytes too, and
    /// small messages joined (above).
    stream: bool,
    capacity: usize,
}

/// A stream channel's room, in bytes of data waiting at an end
/// (pipe-capacity-1): Linux's pipe's.
pub const STREAM_CAPACITY: usize = abi::stream::CAPACITY;
/// The most bytes of data in one message: whatever follows the tag.
const DATA_MAX: usize = abi::MESSAGE_MAX as usize - 1;

/// The bytes of data in a stream's message of `length` bytes: all but
/// its first, the tag.
fn data_bytes(length: usize) -> usize {
    length.saturating_sub(1)
}

/// The other end.
pub fn peer(end: usize) -> usize {
    1 - end
}

impl<H> Channel<H> {
    pub fn new(capacity: usize) -> Channel<H> {
        Channel { inbox: [VecDeque::new(), VecDeque::new()], open: [true, true], stream: false, capacity }
    }

    /// A stream channel (pipe-capacity-1): up to `capacity` messages
    /// and STREAM_CAPACITY bytes of data waiting at each end, small
    /// messages joined.
    pub fn new_stream(capacity: usize) -> Channel<H> {
        Channel { stream: true, ..Channel::new(capacity) }
    }

    pub fn is_stream(&self) -> bool {
        self.stream
    }

    /// The bytes of data waiting at `end`, as a stream counts them.
    /// Counted when asked, from at most `capacity` messages: nothing to
    /// keep in step as messages come, go, grow or are put back.
    pub fn queued_bytes(&self, end: usize) -> usize {
        self.inbox[end].iter().map(|m| data_bytes(m.data.len())).sum()
    }

    /// Messages waiting to be received at `end` (for the state dump).
    pub fn waiting_at(&self, end: usize) -> usize {
        self.inbox[end].len()
    }

    pub fn is_open(&self, end: usize) -> bool {
        self.open[end]
    }

    /// Whether a send from `end` would be accepted now - any send: a
    /// stream channel needs room for a whole message's data too, so that
    /// a writer told there is room (abi::wait::WRITABLE) is never refused
    /// (POSIX's pipe is writable when PIPE_BUF bytes fit).
    pub fn can_send(&self, end: usize) -> Result<(), Error> {
        self.can_queue(end, DATA_MAX + 1)
    }

    /// How many more messages from `end` its peer's queue has places for
    /// now: 0 if the peer is closed (reclaim-recency-1: a pager's
    /// channel keeps places for FILLs that STOREs may not take).
    pub fn room(&self, end: usize) -> usize {
        let to = peer(end);
        if self.open[to] { self.capacity.saturating_sub(self.inbox[to].len()) } else { 0 }
    }

    /// Whether a message of `length` bytes from `end` could be queued in
    /// a place of its own now.
    pub fn can_queue(&self, end: usize, length: usize) -> Result<(), Error> {
        let to = peer(end);
        if !self.open[to] {
            Err(Error::PeerClosed)
        } else if self.inbox[to].len() >= self.capacity {
            Err(Error::QueueFull)
        } else if self.stream && self.queued_bytes(to) + data_bytes(length) > STREAM_CAPACITY {
            Err(Error::QueueFull)
        } else {
            Ok(())
        }
    }

    /// Queues `message` for the other end - on a stream channel joined
    /// to the last message there if it may be (above). On error the
    /// message comes back, so the caller keeps its handles.
    pub fn send(&mut self, end: usize, message: Message<H>) -> Result<(), (Error, Message<H>)> {
        let message = match self.stream && self.open[peer(end)] {
            true => match self.join(peer(end), message) {
                Ok(()) => return Ok(()),
                Err(message) => message,
            },
            false => message,
        };
        if let Err(error) = self.can_queue(end, message.data.len()) {
            return Err((error, message));
        }
        self.inbox[peer(end)].push_back(message);
        Ok(())
    }

    /// `message` appended to the last one waiting at `to`, if it may be
    /// and the stream has room for its bytes; else it comes back.
    fn join(&mut self, to: usize, mut message: Message<H>) -> Result<(), Message<H>> {
        let room = STREAM_CAPACITY.saturating_sub(self.queued_bytes(to));
        let Some(last) = self.inbox[to].back_mut() else { return Err(message) };
        let data = data_bytes(message.data.len());
        let joins = message.data.len() > 1
            && last.data.len() > 1
            && last.data[0] == message.data[0]
            && last.data.len() + data <= DATA_MAX + 1
            && data <= room
            && message.handles.is_empty()
            && last.handles.is_empty()
            && message.priority.is_none()
            && last.priority.is_none()
            && message.client.is_none()
            && last.client.is_none()
            && crate::account::Charge::same_payer(&last.charge, &message.charge);
        if !joins {
            return Err(message);
        }
        // Grown by doubling, as a Vec grows, but never past one message:
        // a byte at a time is not a copy of the whole each time. Through
        // `Bytes::grow_to` (keyd-lock-1's wipe, stack-night-2): the old
        // block wiped as it goes; no room on the heap, and the message
        // keeps its own place, not joined.
        let wanted = last.data.len() + data;
        if last.data.capacity() < wanted {
            let grown = (last.data.capacity() * 2).clamp(wanted, DATA_MAX + 1);
            if !last.data.grow_to(grown) {
                return Err(message);
            }
        }
        let joined = last.data.push(&message.data[1..]);
        debug_assert!(joined, "room made above");
        if let (Some(charge), Some(more)) = (last.charge.as_mut(), message.charge.take()) {
            charge.absorb(more);
        }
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

    /// Puts `message` back first in `end`'s inbox, as though it had never
    /// left it (K251: a message delivered into a receiver's registers'
    /// words that its buffer could not take), past the inbox's capacity
    /// if need be - it was in it a moment ago. If `end` is closed it
    /// comes back, for the caller to drop outside its locks.
    pub fn put_back(&mut self, end: usize, message: Message<H>) -> Option<Message<H>> {
        if !self.open[end] {
            return Some(message);
        }
        self.inbox[end].push_front(message);
        None
    }

    /// What a receive into `capacity` bytes would take at `end`: as
    /// `peek`, but on a stream channel a data message longer than the
    /// buffer is taken in part (`receive_up_to`) - its tag and as many of
    /// its bytes as fit - rather than refused as too big.
    pub fn peek_up_to(&self, end: usize, capacity: usize) -> Result<Option<(usize, usize)>, Error> {
        Ok(self.peek(end)?.map(|(length, count)| match self.splits(end, capacity) {
            true => (capacity, count),
            false => (length, count),
        }))
    }

    /// The next message for `end`, or - on a stream channel, a data
    /// message longer than `capacity` - its first part: its tag and
    /// `capacity - 1` of its bytes, the rest left first in the inbox, its
    /// tag in front again (pipe-capacity-1). A pipe's reader takes what
    /// it asks for and no more, as POSIX's read does: with a small write
    /// joined to the last message, a message may hold several writes,
    /// and a reader that took all of it into its own memory would keep
    /// from the pipe's other readers what it did not ask for
    /// (multiprocessing's workers each read one task from one pipe).
    /// The part is charged to nobody now: its bytes are delivered.
    pub fn receive_up_to(&mut self, end: usize, capacity: usize) -> Option<Message<H>> {
        if !self.splits(end, capacity) {
            return self.receive(end);
        }
        let front = self.inbox[end].front_mut()?;
        let part = Bytes::from(front.data[..capacity].to_vec());
        front.data.cut(1, capacity);
        if let Some(charge) = front.charge.as_mut() {
            charge.give_back(capacity as u64 - 1);
        }
        Some(Message { data: part, handles: Vec::new(), charge: None, priority: front.priority, client: front.client.clone() })
    }

    /// Whether the next message for `end` is taken in part by a receive
    /// into `capacity` bytes: a stream's data message (its tag and bytes,
    /// no handles) longer than the buffer, which holds the tag and at
    /// least one byte.
    fn splits(&self, end: usize, capacity: usize) -> bool {
        self.stream
            && capacity >= 2
            && self.inbox[end].front().is_some_and(|m| m.handles.is_empty() && m.data.len() > capacity)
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

    /// A stream's data message: the tag (abi::stream::DATA), then `bytes`.
    fn data(bytes: &[u8]) -> Message<u32> {
        let mut data = vec![abi::stream::DATA];
        data.extend_from_slice(bytes);
        Message { data: data.into(), handles: Vec::new(), charge: None, priority: None, client: None }
    }

    fn payload(m: Message<u32>) -> Vec<u8> {
        assert_eq!(m.data[0], abi::stream::DATA, "still a data message");
        m.data[1..].to_vec()
    }

    #[test]
    fn a_stream_joins_small_messages_into_the_last_one() {
        let mut c = Channel::new_stream(4);
        for byte in b"abc" {
            c.send(0, data(&[*byte])).ok().unwrap();
        }
        assert_eq!(c.peek(1), Ok(Some((4, 0))), "one message: the tag and three bytes");
        assert_eq!(c.queued_bytes(1), 3);
        assert_eq!(payload(c.receive(1).unwrap()), b"abc");
        assert!(c.receive(1).is_none());
        // Taken: the next one starts a message of its own.
        c.send(0, data(b"d")).ok().unwrap();
        assert_eq!(payload(c.receive(1).unwrap()), b"d");
    }

    #[test]
    fn a_plain_channel_never_joins() {
        let mut c = Channel::new(4);
        c.send(0, data(b"a")).ok().unwrap();
        c.send(0, data(b"b")).ok().unwrap();
        assert_eq!(payload(c.receive(1).unwrap()), b"a", "each message its own, as ever");
        assert_eq!(payload(c.receive(1).unwrap()), b"b");
    }

    #[test]
    fn a_stream_holds_its_capacity_in_bytes_written_one_at_a_time() {
        let mut c = Channel::new_stream(abi::CHANNEL_QUEUE_MAX);
        for n in 0..STREAM_CAPACITY {
            assert!(c.send(0, data(&[n as u8])).is_ok(), "byte {n} fits");
        }
        assert_eq!(c.queued_bytes(1), STREAM_CAPACITY);
        let (error, back) = c.send(0, data(b"x")).err().unwrap();
        assert_eq!(error, Error::QueueFull, "the 65537th byte does not");
        assert_eq!(payload(back), b"x", "and comes back");
        assert_eq!(c.can_send(0), Err(Error::QueueFull), "not writable");
        // Every byte back, in order, a message's worth at a time.
        let mut all = Vec::new();
        while let Some(m) = c.receive(1) {
            assert!(m.data.len() <= abi::MESSAGE_MAX as usize, "no message past MESSAGE_MAX");
            all.extend(payload(m));
        }
        assert_eq!(all.len(), STREAM_CAPACITY);
        assert!(all.iter().enumerate().all(|(n, &b)| b == n as u8), "in order");
    }

    #[test]
    fn a_stream_is_writable_only_with_room_for_a_whole_message() {
        let mut c = Channel::new_stream(abi::CHANNEL_QUEUE_MAX);
        let big = vec![7u8; DATA_MAX];
        for _ in 0..STREAM_CAPACITY / DATA_MAX {
            c.send(0, data(&big)).ok().unwrap();
        }
        let left = STREAM_CAPACITY - (STREAM_CAPACITY / DATA_MAX) * DATA_MAX;
        assert!(left > 0 && left < DATA_MAX);
        assert_eq!(c.can_send(0), Err(Error::QueueFull), "less than a message's room: not writable");
        assert_eq!(c.send(0, data(&big[..left + 1])).err().unwrap().0, Error::QueueFull, "more than the room: refused whole");
        assert!(c.send(0, data(&big[..left])).is_ok(), "what fits is taken");
        assert_eq!(c.queued_bytes(1), STREAM_CAPACITY);
        c.receive(1);
        assert_eq!(c.can_send(0), Ok(()), "a message taken: room for one again");
    }

    #[test]
    fn a_full_stream_read_a_byte_at_a_time_has_room_only_once_a_messages_worth_is_read() {
        // ipc.rs's receive wakes the writers only when `can_send` says
        // so (stack-night-3's S): a byte taken from a full stream is no
        // room for the writer's next message, nor are DATA_MAX - 1.
        let mut c = Channel::new_stream(abi::CHANNEL_QUEUE_MAX);
        let big = vec![7u8; DATA_MAX];
        while c.send(0, data(&big)).is_ok() {}
        let left = STREAM_CAPACITY - c.queued_bytes(1);
        assert!(left < DATA_MAX, "full: {left} bytes left");
        for n in 0..DATA_MAX - left {
            assert_eq!(c.can_send(0), Err(Error::QueueFull), "after {n} bytes read");
            let part = c.receive_up_to(1, 2).unwrap();
            assert_eq!(payload(part), [7], "one byte, its tag before it");
        }
        assert_eq!(c.can_send(0), Ok(()), "a message's worth read: room for one");
    }

    #[test]
    fn a_message_up_to_pipe_buf_is_never_split_or_mixed() {
        // Two writers' messages, each joined whole or queued whole: what
        // the reader takes is whole messages, so each writer's run of
        // bytes is in one piece.
        let mut c = Channel::new_stream(abi::CHANNEL_QUEUE_MAX);
        let a = vec![b'a'; 3000];
        let b = vec![b'b'; 3000];
        for _ in 0..10 {
            c.send(0, data(&a)).ok().unwrap();
            c.send(0, data(&b)).ok().unwrap();
        }
        let mut stream = Vec::new();
        while let Some(m) = c.receive(1) {
            stream.extend(payload(m));
        }
        assert_eq!(stream.len(), 60000);
        for (n, run) in stream.chunks(3000).enumerate() {
            assert!(run.iter().all(|&x| x == run[0]), "run {n} is one writer's");
        }
        // A message that does not fit in the last one is not split to
        // fill it: it starts the next.
        let mut c = Channel::new_stream(abi::CHANNEL_QUEUE_MAX);
        c.send(0, data(&vec![1; DATA_MAX - 10])).ok().unwrap();
        c.send(0, data(&[2; 11])).ok().unwrap();
        assert_eq!(c.peek(1), Ok(Some((DATA_MAX - 9, 0))), "the first left as it was");
        c.receive(1);
        assert_eq!(payload(c.receive(1).unwrap()), vec![2; 11], "the second whole");
    }

    #[test]
    fn handles_priorities_and_other_tags_are_never_joined() {
        let mut c = Channel::new_stream(8);
        c.send(0, data(b"a")).ok().unwrap();
        let mut carrying = data(b"b");
        carrying.handles.push(9);
        c.send(0, carrying).ok().unwrap();
        c.send(0, data(b"c")).ok().unwrap();
        let mut lending = data(b"d");
        lending.priority = Some(3);
        c.send(0, lending).ok().unwrap();
        c.send(0, data(b"e")).ok().unwrap();
        c.send(0, Message { data: vec![abi::stream::DATA].into(), handles: Vec::new(), charge: None, priority: None, client: None }).ok().unwrap();
        c.send(0, Message { data: b"Xf".to_vec().into(), handles: Vec::new(), charge: None, priority: None, client: None }).ok().unwrap();
        c.send(0, data(b"g")).ok().unwrap();
        let lengths: Vec<(usize, usize)> = core::iter::from_fn(|| c.receive(1)).map(|m| (m.data.len(), m.handles.len())).collect();
        // a | b+handle | c | d (lends) | e | the tag alone (kept, not
        // joined: no message vanishes) | Xf (another tag) | g
        assert_eq!(lengths, vec![(2, 0), (2, 1), (2, 0), (2, 0), (2, 0), (1, 0), (2, 0), (2, 0)]);
    }

    #[test]
    fn a_stream_still_counts_messages() {
        // Messages that cannot join (handles) still take a place each.
        let mut c = Channel::new_stream(2);
        for n in 0..2 {
            let mut m = data(b"h");
            m.handles.push(n);
            c.send(0, m).ok().unwrap();
        }
        assert_eq!(c.can_send(0), Err(Error::QueueFull));
        let mut m = data(b"h");
        m.handles.push(5);
        assert_eq!(c.send(0, m).err().unwrap().0, Error::QueueFull);
    }

    #[test]
    fn charges_join_only_from_the_same_account() {
        use crate::account::{Account, Charge, Object};
        use alloc::sync::Arc;
        let mine = Arc::new(Account::new(1 << 20));
        let theirs = Arc::new(Account::new(1 << 20));
        let charged = |account: &Arc<Account>, bytes: &[u8]| {
            let mut m = data(bytes);
            m.charge = Charge::take(account, Object::MessageBytes, m.data.len() as u64);
            m
        };
        let mut c = Channel::new_stream(8);
        c.send(0, charged(&mine, b"ab")).ok().unwrap();
        c.send(0, charged(&mine, b"cd")).ok().unwrap();
        c.send(0, charged(&theirs, b"ef")).ok().unwrap();
        assert_eq!(mine.objects(Object::MessageBytes), 6, "both of mine still counted, in one message");
        assert_eq!(theirs.objects(Object::MessageBytes), 3);
        let first = c.receive(1).unwrap();
        assert_eq!(payload(first), b"abcd", "mine joined");
        assert_eq!(mine.objects(Object::MessageBytes), 0, "given back whole when it went");
        assert_eq!(payload(c.receive(1).unwrap()), b"ef", "theirs its own");
        assert_eq!(theirs.objects(Object::MessageBytes), 0);
    }

    #[test]
    fn a_stream_reader_takes_what_it_asks_for_and_leaves_the_rest() {
        use crate::account::{Account, Charge, Object};
        use alloc::sync::Arc;
        let account = Arc::new(Account::new(1 << 20));
        let mut c = Channel::new_stream(4);
        for task in [b"one|", b"two|"] {
            let mut m = data(task);
            m.charge = Charge::take(&account, Object::MessageBytes, m.data.len() as u64);
            c.send(0, m).ok().unwrap();
        }
        assert_eq!(account.objects(Object::MessageBytes), 10);
        // Two tasks in one message; a reader asking for one takes one.
        assert_eq!(c.peek_up_to(1, 5), Ok(Some((5, 0))), "the tag and four bytes");
        assert_eq!(payload(c.receive_up_to(1, 5).unwrap()), b"one|");
        assert_eq!(account.objects(Object::MessageBytes), 6, "the part delivered given back");
        assert_eq!(c.peek(1), Ok(Some((5, 0))), "the rest, its tag in front again");
        assert_eq!(c.queued_bytes(1), 4);
        assert_eq!(c.peek_up_to(1, 100), Ok(Some((5, 0))), "a big enough buffer takes it whole");
        assert_eq!(payload(c.receive_up_to(1, 100).unwrap()), b"two|");
        assert_eq!(account.objects(Object::MessageBytes), 0, "all given back");
        assert!(c.receive_up_to(1, 5).is_none());
    }

    #[test]
    fn only_a_streams_data_is_taken_in_part() {
        // A plain channel: the whole message's size, for the caller's
        // BufferTooSmall, and the whole message.
        let mut c = Channel::new(4);
        c.send(0, data(b"abcdef")).ok().unwrap();
        assert_eq!(c.peek_up_to(1, 3), Ok(Some((7, 0))));
        assert_eq!(payload(c.receive_up_to(1, 3).unwrap()), b"abcdef");
        // A stream: not a message with handles, and not into a buffer
        // with no room for a byte after the tag.
        let mut c = Channel::new_stream(4);
        let mut carrying = data(b"abcdef");
        carrying.handles.push(1);
        c.send(0, carrying).ok().unwrap();
        assert_eq!(c.peek_up_to(1, 3), Ok(Some((7, 1))));
        assert_eq!(c.receive_up_to(1, 3).unwrap().data.len(), 7);
        c.send(0, data(b"abcdef")).ok().unwrap();
        assert_eq!(c.peek_up_to(1, 1), Ok(Some((7, 0))), "a buffer of one byte: too small, nothing taken");
        assert_eq!(c.peek_up_to(1, 2), Ok(Some((2, 0))));
        assert_eq!(payload(c.receive_up_to(1, 2).unwrap()), b"a");
        assert_eq!(payload(c.receive(1).unwrap()), b"bcdef");
    }

    #[test]
    fn a_closed_stream_reader_refuses_and_joins_nothing() {
        let mut c = Channel::new_stream(4);
        c.send(0, data(b"a")).ok().unwrap();
        let discarded = c.close(1);
        assert_eq!(discarded.len(), 1);
        assert_eq!(c.send(0, data(b"b")).err().unwrap().0, Error::PeerClosed);
    }

    #[test]
    fn a_message_put_back_is_the_next_received_even_in_a_full_inbox() {
        let mut ch: Channel<u32> = Channel::new(2);
        ch.send(0, msg("a")).ok().unwrap();
        ch.send(0, msg("b")).ok().unwrap();
        let first = ch.receive(1).unwrap();
        ch.send(0, msg("c")).ok().unwrap();
        // Full again: put back past its capacity, first in line.
        assert!(ch.put_back(1, first).is_none());
        assert_eq!(text(ch.receive(1).unwrap()), "a");
        assert_eq!(text(ch.receive(1).unwrap()), "b");
        assert_eq!(text(ch.receive(1).unwrap()), "c");
        // A closed end takes nothing back: the message is the caller's.
        ch.close(1);
        assert_eq!(ch.put_back(1, msg("d")).map(text), Some("d".into()));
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

    /// stack-night-2 (keyd-lock-1 x pipe-capacity-1): a stream's joined
    /// message grows into a new block, the old one wiped, and a partial
    /// receive moves the rest down and wipes the place it left - no copy
    /// of a message's bytes past its length.
    #[test]
    fn a_stream_s_joins_and_parts_leave_no_copy_unwiped() {
        let mut bytes = Bytes::reserved(4).unwrap();
        assert!(bytes.push(b"\x01abc"));
        let before = ZEROED.load(core::sync::atomic::Ordering::Relaxed);
        assert!(bytes.grow_to(16));
        assert!(bytes.capacity() >= 16);
        // The old block's four bytes wiped as it was freed (TheJat-WSL's
        // check in ecdsa-keyd-1's version of this merge).
        assert!(ZEROED.load(core::sync::atomic::Ordering::Relaxed) - before >= 4, "the old copy wiped");
        assert!(bytes.push(b"defgh"));
        assert_eq!(&bytes[..], b"\x01abcdefgh");
        bytes.cut(1, 5);
        assert_eq!(&bytes[..], b"\x01efgh");
        // The four bytes past the new length: zero.
        // SAFETY: inside the block's capacity; u8 has no invalid values,
        // and these were written (by push, then wiped by cut).
        let tail = unsafe { core::slice::from_raw_parts(bytes.as_ptr().add(bytes.len()), 4) };
        assert_eq!(tail, &[0; 4]);
        // Through the channel: joined and taken in part, nothing left.
        use core::sync::atomic::Ordering;
        let mut c = Channel::new_stream(4);
        for chunk in [&b"one"[..], b"two", b"three"] {
            c.send(0, data(chunk)).ok().unwrap();
        }
        assert_eq!(payload(c.receive_up_to(1, 4).unwrap()), b"one");
        assert_eq!(payload(c.receive(1).unwrap()), b"twothree");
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
