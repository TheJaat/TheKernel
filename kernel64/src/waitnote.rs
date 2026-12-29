//! What a blocked thread waits on, for the state dump (cmake-hang-1).
//!
//! The dump (dump.rs, K222) said of a waiting thread only "blocked
//! (waiting)". In stack-night-1 and stack-night-2 cmake's one thread hung
//! so, after its last ninja ended, every CPU idle - and the dump could not
//! say whether it waited for a child's end, a pipe's end of file, a lock
//! (a futex) or a signal. Now each wait a program makes says what it
//! waits on before it waits (`Slot::set`), and takes it back after
//! (`Slot::clear`); the dump reads it (`Slot::read`) and prints it with
//! what each thing waited on is now (`Look`).
//!
//! The note holds the addresses of the kernel objects waited on - the
//! waiting system call holds each by an `Arc` for the whole wait, so they
//! live as long as the note is set. The dump reads them from another CPU,
//! with no lock the waiter takes: a hazard flag instead (Dekker's).
//! - the waiter takes its note back with `set` cleared, then waits while
//!   `reading` is set;
//! - the dump sets `reading`, then looks at `set`.
//!
//! Both in SeqCst: at least one of them sees the other's store. Either
//! the dump finds the note gone and reads nothing, or the waiter finds
//! the dump reading and does not let its objects go until it is done. A
//! dump reads for a few lock tries (`try_lock`, never a wait), so the
//! waiter's spin is short; and it is the waiter alone that writes its
//! note, so `reading` is only ever the dump's (one dump at a time,
//! dump.rs's BUSY).
//!
//! Nothing here allocates: the dump is also the watchdog's report, made
//! on a CPU that may have hung inside the allocator (k223-arm-2). A
//! `Described` is written out where it is printed. Pure, for the host's
//! tests; the kernel (ipc.rs, futex.rs, threads.rs) fills it in.

use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

/// The things one note keeps (a wait may be on more: `Note::count` says
/// how many, and the dump says how many it does not show).
pub const ITEMS: usize = 4;

/// The holders of a channel's other end the dump names.
pub const HOLDERS: usize = 3;

/// The system call a thread waits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    /// CHANNEL_RECEIVE (a pipe's read, a server's next request).
    Receive,
    /// The answer to CHANNEL_CALL (or CALL_REPLY).
    Answer,
    /// OBJECT_WAIT and its kinds: the first of several to be ready.
    Wait,
    /// OBJECT_WAIT_UNLESS (poll, select): `Wait`, unless the u32 at
    /// `Note::address` changes - the thread's count of handlers run.
    WaitUnless,
    /// PROCESS_WAIT: a process's end.
    ProcessEnd,
    /// PROCESS_WAIT_EVENTS: an end, a stop or a continue.
    ProcessEvents,
    /// FUTEX_WAIT: while the u32 at `Note::address` holds `Note::value`.
    Futex,
    /// SIGNAL_TAKE: one of the held signals `Note::value` names.
    SignalTake,
    /// PORT_WAIT (or PORT_REPLY_RECEIVE's wait): a key at the port.
    PortWait,
    /// A touch of a page not in memory: page `Note::value` of the memory
    /// object at `Note::address`, its pager's answer (a swapped heap's
    /// page, a file's) - or a new pager, the old one gone.
    PageIn,
    /// Stopped by job control (SIGSTOP, SIGTSTP), until SIGCONT.
    Stopped,
}

impl Call {
    fn name(self) -> &'static str {
        match self {
            Call::Receive => "a receive",
            Call::Answer => "a call's answer",
            Call::Wait => "OBJECT_WAIT",
            Call::WaitUnless => "OBJECT_WAIT_UNLESS (poll)",
            Call::ProcessEnd => "PROCESS_WAIT",
            Call::ProcessEvents => "PROCESS_WAIT_EVENTS",
            Call::Futex => "FUTEX_WAIT",
            Call::SignalTake => "SIGNAL_TAKE",
            Call::PortWait => "PORT_WAIT",
            Call::PageIn => "a page-in",
            Call::Stopped => "a stop (job control)",
        }
    }
}

/// What of an object a wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A message at this end, or its peer closed.
    Channel,
    /// Room to send from this end, or its peer closed (K64).
    Writable,
    /// The process's end.
    Process,
    /// The process's end, stop or continue (K45).
    Job,
    /// An interrupt line.
    Interrupt,
    /// Memory pressure (K86).
    Pressure,
    /// A program waiting for memory (K86's manager).
    Starved,
    /// A key at a port.
    Port,
}

/// One thing waited on: what of it, the handle it was named by (0: none,
/// a wait the kernel made), and the object's address - for the kernel to
/// look at while the note is set, and a name for it in the dump. A
/// channel's end: which (0 or 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub handle: u32,
    pub end: u8,
    pub object: usize,
}

impl Item {
    pub const NONE: Item = Item { kind: Kind::Pressure, handle: 0, end: 0, object: 0 };
}

/// One wait: the call, what it waits on (the first ITEMS of `count`),
/// and a futex's or OBJECT_WAIT_UNLESS's word: its address and the value
/// waited while it holds (SIGNAL_TAKE: the set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Note {
    pub call: Call,
    pub items: [Item; ITEMS],
    pub count: usize,
    pub address: u64,
    pub value: u64,
}

impl Note {
    /// A wait on nothing yet: items are added with `add`.
    pub const fn new(call: Call) -> Note {
        Note { call, items: [Item::NONE; ITEMS], count: 0, address: 0, value: 0 }
    }

    /// One more thing waited on - kept if there is room, counted always.
    pub fn add(&mut self, item: Item) {
        if let Some(slot) = self.items.get_mut(self.count) {
            *slot = item;
        }
        self.count += 1;
    }

    /// The items kept.
    pub fn kept(&self) -> &[Item] {
        &self.items[..self.count.min(ITEMS)]
    }

    /// A futex's (or the unless-word's) address and expected value.
    pub fn at(mut self, address: u64, value: u64) -> Note {
        self.address = address;
        self.value = value;
        self
    }
}

/// A thread's note, as its `Thread` keeps it: see the top of this file.
pub struct Slot {
    set: AtomicBool,
    reading: AtomicBool,
    note: UnsafeCell<Note>,
}

// SAFETY: `note` is written only by its own thread, and only while `set`
// is false and no dump reads (`clear` waited for `reading` to clear); it
// is read by a dump only while `set` is true and `reading` holds the
// writer off. See the top of this file.
unsafe impl Sync for Slot {}

impl Slot {
    pub const fn new() -> Slot {
        Slot { set: AtomicBool::new(false), reading: AtomicBool::new(false), note: UnsafeCell::new(Note::new(Call::Wait)) }
    }

    /// The thread's own: about to wait on `note`. False (nothing done) if
    /// a note is set already - a wait inside a wait (a page brought in
    /// during a receive) keeps the outer one, which the thread is in.
    ///
    /// # Safety
    /// Only the thread whose slot it is may call it, and every address
    /// in `note` must stay valid until its `clear`.
    pub unsafe fn set(&self, note: Note) -> bool {
        if self.set.load(Ordering::Relaxed) {
            return false;
        }
        // No dump reads: `set` is false, and the last `clear` waited for
        // `reading` to clear (or there was none).
        // SAFETY: as above; only this thread writes.
        unsafe { *self.note.get() = note };
        self.set.store(true, Ordering::Release);
        true
    }

    /// The thread's own: the wait is over. Returns once no dump reads the
    /// note any more: after this its objects may go.
    pub fn clear(&self) {
        self.set.store(false, Ordering::SeqCst);
        while self.reading.load(Ordering::SeqCst) {
            core::hint::spin_loop();
        }
    }

    /// The dump's: `f` of the note, if one is set - its objects valid for
    /// as long as `f` runs. `f` must not wait (it may take a lock only by
    /// `try_lock`): the waiter spins until it returns.
    pub fn read<R>(&self, f: impl FnOnce(&Note) -> R) -> Option<R> {
        self.reading.store(true, Ordering::SeqCst);
        let answer = if self.set.load(Ordering::SeqCst) {
            // SAFETY: set, and the writer will not write again before
            // `reading` clears (see the top of this file).
            Some(f(unsafe { &*self.note.get() }))
        } else {
            None
        };
        self.reading.store(false, Ordering::SeqCst);
        answer
    }

    /// Whether a note is set (for tests).
    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire)
    }
}

impl Default for Slot {
    fn default() -> Slot {
        Slot::new()
    }
}

/// A channel end as the dump found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelLook {
    /// A byte stream: a pipe's (pipe-capacity-1).
    pub stream: bool,
    /// This end and the other still open.
    pub open_here: bool,
    pub open_peer: bool,
    /// Messages (and a stream's bytes) waiting to be received at this
    /// end, and at the other.
    pub messages_here: usize,
    pub bytes_here: usize,
    pub messages_peer: usize,
    /// A receiver waits at this end with a buffer (K62), and a message
    /// was copied into it already.
    pub receiver: bool,
    pub delivered: bool,
    /// The processes holding the other end (their pids; `holders` of
    /// them found, the first HOLDERS kept). None: not looked for (a
    /// table's lock was held).
    pub holders: Option<([u64; HOLDERS], usize)>,
}

impl ChannelLook {
    /// Whether a receive here would not wait: a message, or no peer.
    pub fn readable(&self) -> bool {
        self.messages_here > 0 || self.delivered || !self.open_peer
    }
}

/// What a thing waited on is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Its lock was held: not looked at (the dump does not wait).
    Busy,
    /// Not looked at: a look could change it (an interrupt line's).
    NotLooked,
    Channel(ChannelLook),
    /// A process: its pid, and its exit code if
    /// it has ended.
    Process { pid: u64, ended: Option<i64> },
    /// Anything else: whether it is ready.
    Ready(bool),
}

/// A note and what the dump found of each of its kept items: printed
/// with `{}`, allocating nothing.
pub struct Described {
    pub note: Note,
    pub looks: [Look; ITEMS],
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Channel => "a message or the end at",
        Kind::Writable => "room to send at",
        Kind::Process => "the end of",
        Kind::Job => "the end, stop or continue of",
        Kind::Interrupt => "interrupt",
        Kind::Pressure => "memory pressure",
        Kind::Starved => "a program short of memory",
        Kind::Port => "a key at port",
    }
}

impl fmt::Display for Described {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let note = &self.note;
        write!(f, "in {}", note.call.name())?;
        match note.call {
            Call::Futex => write!(f, " at {:#x} (while it holds {})", note.address, note.value)?,
            Call::WaitUnless => write!(f, " (unless the word at {:#x} leaves {})", note.address, note.value)?,
            Call::SignalTake => write!(f, " (the set {:#x})", note.value)?,
            Call::PageIn => write!(f, ": page {} of memory object {:#x}", note.value, note.address)?,
            _ => {}
        }
        if note.count == 0 {
            return if matches!(note.call, Call::Futex | Call::SignalTake | Call::PageIn | Call::Stopped) { Ok(()) } else { write!(f, ", on nothing (a signal or the time)") };
        }
        write!(f, ", on")?;
        for (n, (item, look)) in note.kept().iter().zip(self.looks.iter()).enumerate() {
            write!(f, "{} {}", if n == 0 { "" } else { ";" }, kind_name(item.kind))?;
            if item.handle != 0 {
                write!(f, " handle {}", item.handle)?;
            }
            match look {
                Look::Busy => write!(f, " (object {:#x}, its lock held: not looked at)", item.object)?,
                Look::NotLooked => write!(f, " (object {:#x})", item.object)?,
                Look::Channel(c) => {
                    write!(f, " ({} {:#x} end {}: ", if c.stream { "stream" } else { "channel" }, item.object, item.end)?;
                    if !c.open_here {
                        write!(f, "this end closed, ")?;
                    }
                    write!(f, "{} waiting here", c.messages_here)?;
                    if c.stream {
                        write!(f, " ({} bytes)", c.bytes_here)?;
                    }
                    write!(f, ", {} at the other end", c.messages_peer)?;
                    if c.receiver {
                        write!(f, ", a receiver's buffer{}", if c.delivered { " filled" } else { " empty" })?;
                    }
                    if !c.open_peer {
                        write!(f, "; the other end closed")?;
                    } else {
                        match c.holders {
                            None => write!(f, "; the other end open, its holders not looked for")?,
                            Some((_, 0)) => write!(f, "; the other end open, in no process's table (in a message, or the kernel's)")?,
                            Some((pids, found)) => {
                                write!(f, "; the other end held by process")?;
                                for (k, pid) in pids.iter().take(found.min(HOLDERS)).enumerate() {
                                    write!(f, "{}{pid}", if k == 0 { " " } else { ", " })?;
                                }
                                if found > HOLDERS {
                                    write!(f, " and {} more", found - HOLDERS)?;
                                }
                            }
                        }
                    }
                    write!(f, "{})", if matches!(item.kind, Kind::Channel) && c.readable() { " - READY" } else { "" })?;
                }
                Look::Process { pid, ended } => match ended {
                    Some(code) => write!(f, " process {pid} (ended, code {code} - READY)")?,
                    None => write!(f, " process {pid} (running)")?,
                },
                Look::Ready(ready) => write!(f, " ({:#x}: {})", item.object, if *ready { "READY" } else { "not ready" })?,
            }
        }
        if note.count > ITEMS {
            write!(f, "; and {} more not shown", note.count - ITEMS)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::ToString;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn pipe(handle: u32, look: ChannelLook) -> (Item, Look) {
        (Item { kind: Kind::Channel, handle, end: 1, object: 0x1000 }, Look::Channel(look))
    }

    fn described(call: Call, items: &[(Item, Look)]) -> String {
        let mut note = Note::new(call);
        let mut looks = [Look::Busy; ITEMS];
        for (n, (item, look)) in items.iter().enumerate() {
            note.add(*item);
            if n < ITEMS {
                looks[n] = *look;
            }
        }
        Described { note, looks }.to_string()
    }

    #[test]
    fn a_pipe_read_whose_writer_lives_names_the_writer() {
        let look = ChannelLook { stream: true, open_here: true, open_peer: true, holders: Some(([92, 0, 0], 1)), ..ChannelLook::default() };
        let line = described(Call::Receive, &[pipe(5, look)]);
        assert_eq!(line, "in a receive, on a message or the end at handle 5 (stream 0x1000 end 1: 0 waiting here (0 bytes), 0 at the other end; the other end held by process 92)");
    }

    #[test]
    fn a_closed_peer_is_said_ready() {
        let look = ChannelLook { stream: true, open_here: true, open_peer: false, ..ChannelLook::default() };
        let line = described(Call::WaitUnless, &[pipe(5, look)]);
        assert!(line.contains("the other end closed - READY"), "{line}");
        assert!(line.starts_with("in OBJECT_WAIT_UNLESS (poll) (unless the word at 0x0 leaves 0)"), "{line}");
    }

    #[test]
    fn processes_futexes_and_too_many_items() {
        let ended = (Item { kind: Kind::Process, handle: 9, end: 0, object: 0x2000 }, Look::Process { pid: 93, ended: Some(0) });
        let line = described(Call::ProcessEnd, &[ended]);
        assert_eq!(line, "in PROCESS_WAIT, on the end of handle 9 process 93 (ended, code 0 - READY)");
        let note = Note::new(Call::Futex).at(0x7000_1234, 2);
        assert_eq!(Described { note, looks: [Look::Busy; ITEMS] }.to_string(), "in FUTEX_WAIT at 0x70001234 (while it holds 2)");
        let many: Vec<(Item, Look)> = (0..6).map(|n| (Item { kind: Kind::Port, handle: n, end: 0, object: 0x30 }, Look::Ready(false))).collect();
        let line = described(Call::Wait, &many);
        assert_eq!(line.matches("a key at port").count(), ITEMS, "{line}");
        assert!(line.ends_with("; and 2 more not shown"), "{line}");
        assert_eq!(described(Call::WaitUnless, &[]), "in OBJECT_WAIT_UNLESS (poll) (unless the word at 0x0 leaves 0), on nothing (a signal or the time)");
        let note = Note::new(Call::PageIn).at(0xffff_c000_0001_0000, 7);
        assert_eq!(Described { note, looks: [Look::Busy; ITEMS] }.to_string(), "in a page-in: page 7 of memory object 0xffffc00000010000");
    }

    #[test]
    fn holders_past_the_kept_are_counted() {
        let look = ChannelLook { open_here: true, open_peer: true, holders: Some(([1, 2, 3], 5)), ..ChannelLook::default() };
        let line = described(Call::Answer, &[pipe(3, look)]);
        assert!(line.contains("held by process 1, 2, 3 and 2 more)"), "{line}");
        let look = ChannelLook { open_here: true, open_peer: true, holders: Some(([0; HOLDERS], 0)), ..ChannelLook::default() };
        assert!(described(Call::Receive, &[pipe(3, look)]).contains("in no process's table"));
    }

    #[test]
    fn an_inner_wait_keeps_the_outer_note() {
        let slot = Slot::new();
        // SAFETY: this thread's slot; the note holds no addresses.
        assert!(unsafe { slot.set(Note::new(Call::Receive)) });
        // SAFETY: as above.
        assert!(!unsafe { slot.set(Note::new(Call::Futex)) });
        assert_eq!(slot.read(|n| n.call), Some(Call::Receive));
        slot.clear();
        assert_eq!(slot.read(|n| n.call), None);
    }

    /// The hazard: a dump never reads a note whose objects were let go.
    /// The waiter sets a note naming a live box, clears it, then frees the
    /// box (marks it dead); the reader checks, inside `read`, that what
    /// the note names is alive.
    #[test]
    fn a_reader_never_sees_a_note_whose_objects_are_gone() {
        let slot = Arc::new(Slot::new());
        let alive = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let reader = {
            let (slot, alive, stop, reads) = (Arc::clone(&slot), Arc::clone(&alive), Arc::clone(&stop), Arc::clone(&reads));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    slot.read(|note| {
                        // The note names round `object`: that round's
                        // object must still be alive while we read.
                        let round = note.items[0].object;
                        for _ in 0..50 {
                            assert_eq!(alive.load(Ordering::SeqCst), round, "read a note whose object was let go");
                        }
                        reads.fetch_add(1, Ordering::Relaxed);
                    });
                }
            })
        };
        // At least 200,000 rounds, and on until the reader has read one
        // note (at most a minute more): on a loaded host the reader may
        // not run at all in the first 200,000 - stack-night-5's full
        // test64 ended them before it had, and the assert below failed
        // ("the test proved nothing"). The rounds only add chances.
        let started = std::time::Instant::now();
        let mut round = 0usize;
        while round < 200_000 || (reads.load(Ordering::Relaxed) == 0 && started.elapsed() < std::time::Duration::from_secs(60)) {
            round += 1;
            alive.store(round, Ordering::SeqCst);
            let mut note = Note::new(Call::Receive);
            note.add(Item { kind: Kind::Channel, handle: 1, end: 0, object: round });
            // SAFETY: this thread's slot; `round` stays "alive" until after clear.
            assert!(unsafe { slot.set(note) });
            slot.clear();
            alive.store(0, Ordering::SeqCst); // let go
        }
        stop.store(true, Ordering::Relaxed);
        reader.join().unwrap();
        assert!(reads.load(Ordering::Relaxed) > 0, "the reader never read: the test proved nothing");
    }
}
