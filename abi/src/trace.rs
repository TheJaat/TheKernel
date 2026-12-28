//! Tracing (TheTaaJ K139): what the kernel does, as it does it - system
//! calls, messages sent and received, threads switched, faults,
//! interrupts - each an event in a ring of its CPU's, in memory the
//! kernel hands out as the handle for tracing. Whoever holds it can
//! switch tracing on and off (a word in the header) and read the
//! events; nobody else can, and while it is off each trace point costs
//! the kernel one load.
//!
//! The memory: a header of `HEADER` bytes, then a block for each CPU.
//!
//! | Offset | Size | What |
//! |---|---|---|
//! | 0 | 8 | `MAGIC` |
//! | 8 | 8 | how many CPUs (blocks) |
//! | 16 | 8 | events in each CPU's ring |
//! | 24 | 8 | on: not 0 while tracing (the holder's to write) |
//! | 32 | 8 | only: the kinds recorded, bit `1 << kind` each; 0 for every kind (the holder's to write; fs-pages-1) |
//!
//! `only` is for the profiler: with every kind on, each system call and
//! message writes events, which slowed a file request under `profile`
//! from 55 to 200 us and overflowed the rings (fs-pages-1); its samples
//! alone cost nothing between them.
//!
//! A CPU's block: its `written` count (8 bytes: events ever written,
//! each CPU's own), padding to `BLOCK_HEADER`, then its ring of events,
//! `EVENT` bytes each:
//!
//! | Offset | Size | What |
//! |---|---|---|
//! | 0 | 8 | sequence: the event's number + 1, written last |
//! | 8 | 8 | when: nanoseconds since the kernel's clock started |
//! | 16 | 2 | kind (`kind`) |
//! | 18 | 2 | the CPU |
//! | 20 | 4 | the process (0: the kernel's own threads) |
//! | 24 | 8 | a value, by kind |
//!
//! Each CPU writes only its own ring, so CPUs never wait for one
//! another. On one CPU an interrupt may come in the middle of an event:
//! the kernel takes each event's number from a counter of its own
//! (atomically), so the two take different slots; and a slot's sequence
//! is written last, so a reader that finds the sequence it expected -
//! before and after copying - has a whole event, and one that finds a
//! later one knows the ring came round.

use core::sync::atomic::{AtomicU64, Ordering};

/// "TAAJTRC1", little-endian.
pub const MAGIC: u64 = u64::from_le_bytes(*b"TAAJTRC1");
pub const HEADER: usize = 64;
pub const BLOCK_HEADER: usize = 64;
pub const EVENT: usize = 32;

/// What an event is, and what its value means.
pub mod kind {
    /// A system call began: its number.
    pub const SYSCALL: u16 = 1;
    /// A message was sent on a channel: its length in bytes.
    pub const SEND: u16 = 2;
    /// A message was received: its length in bytes.
    pub const RECEIVE: u16 = 3;
    /// The CPU switched threads: the process of the thread it switched
    /// to (0: a thread of the kernel's). The event's own process is the
    /// leaving thread's.
    pub const SWITCH: u16 = 4;
    /// A program's page fault: the address.
    pub const FAULT: u16 = 5;
    /// An interrupt: its number (the vector on a PC, the GIC's id on Arm).
    pub const INTERRUPT: u16 = 6;
    /// Where the CPU was when the timer interrupted it (K140, the
    /// profiler): the address - the kernel's (high) or the event's
    /// process's (low). On AArch64, at every interrupt (mostly the
    /// timer's).
    pub const SAMPLE: u16 = 7;
    /// A step of a message's way through the kernel (K251, so that a
    /// round trip can be taken apart): which, `ipc`'s.
    pub const IPC: u16 = 8;
    /// A system call is returning: its number - where the time since
    /// its `SYSCALL` went.
    pub const SYSCALL_END: u16 = 9;
    /// The CPU chose the thread it switches to, whose process is the
    /// value (as `SWITCH`'s), before its address space is loaded: the
    /// time from here to its `SWITCH` is the page-table switch (K254,
    /// asked for by K251).
    pub const CHOSEN: u16 = 10;
    /// This CPU interrupted another so that it chooses again (a
    /// reschedule IPI, K252): the other CPU's number. One event for each
    /// CPU interrupted.
    pub const POKE: u16 = 11;
    /// This CPU took such an interrupt, before it chooses: value 0. From
    /// a `POKE` to here is the interrupt's way between the CPUs.
    pub const POKED: u16 = 12;

    /// Its name, for showing.
    pub fn name(kind: u16) -> &'static str {
        match kind {
            SYSCALL => "syscall",
            SEND => "send",
            RECEIVE => "receive",
            SWITCH => "switch",
            FAULT => "fault",
            INTERRUPT => "interrupt",
            SAMPLE => "sample",
            IPC => "ipc",
            SYSCALL_END => "return",
            CHOSEN => "chosen",
            POKE => "poke",
            POKED => "poked",
            _ => "?",
        }
    }
}

/// The steps of an `IPC` event (K251): its value.
pub mod ipc {
    /// The channel's handle looked up, its rights checked.
    pub const LOOKED_UP: u64 = 1;
    /// The message copied straight into a receiver that was waiting.
    pub const COPIED: u64 = 2;
    /// The message queued: nobody was waiting with room for it.
    pub const QUEUED: u64 = 3;
    /// Whoever waits for it woken.
    pub const WOKEN: u64 = 4;
    /// The thread is about to wait for a message.
    pub const WAITING: u64 = 5;
    /// The thread entered the scheduler to give up its CPU (K254): from
    /// `WAITING` to here is the wait's own bookkeeping, from here to
    /// `kind::CHOSEN` the choosing of the next thread.
    pub const SCHEDULING: u64 = 6;

    /// Its name, for showing.
    pub fn name(step: u64) -> &'static str {
        match step {
            LOOKED_UP => "looked up",
            COPIED => "copied",
            QUEUED => "queued",
            WOKEN => "woken",
            WAITING => "waiting",
            SCHEDULING => "scheduling",
            _ => "?",
        }
    }
}

/// One event, as read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    /// Its number on its CPU.
    pub number: u64,
    pub time: u64,
    pub kind: u16,
    pub cpu: u16,
    pub pid: u32,
    pub value: u64,
}

/// The memory, through a raw pointer: it is shared between address
/// spaces.
#[derive(Clone, Copy)]
pub struct Trace {
    base: *mut u8,
    cpus: usize,
    slots: u64,
}

// SAFETY: the memory is shared on purpose; every access is atomic or
// volatile, and a reader checks each event's sequence (see the module).
unsafe impl Send for Trace {}
// SAFETY: as for Send.
unsafe impl Sync for Trace {}

/// The bytes the memory needs for `cpus` rings of `slots` events.
pub const fn size(cpus: usize, slots: usize) -> usize {
    HEADER + cpus * (BLOCK_HEADER + slots * EVENT)
}

impl Trace {
    /// Makes the rings in `bytes` bytes at `base`: for the kernel, once.
    /// None if `cpus` rings of at least 16 events do not fit.
    ///
    /// # Safety
    /// `base` is valid for reads and writes of `bytes` bytes, 8-aligned,
    /// for as long as the trace is used.
    pub unsafe fn create(base: *mut u8, bytes: usize, cpus: usize) -> Option<Trace> {
        if cpus == 0 || bytes < HEADER {
            return None;
        }
        let slots = ((bytes - HEADER) / cpus).checked_sub(BLOCK_HEADER)? / EVENT;
        if slots < 16 {
            return None;
        }
        let trace = Trace { base, cpus, slots: slots as u64 };
        trace.word(8).store(cpus as u64, Ordering::Relaxed);
        trace.word(16).store(slots as u64, Ordering::Relaxed);
        trace.word(24).store(0, Ordering::Relaxed);
        trace.word(32).store(0, Ordering::Relaxed);
        for cpu in 0..cpus {
            trace.word(trace.block(cpu)).store(0, Ordering::Relaxed);
        }
        trace.word(0).store(MAGIC, Ordering::Release);
        Some(trace)
    }

    /// The rings the kernel made in `bytes` bytes at `base`: for the
    /// holder. None if they are not.
    ///
    /// # Safety
    /// As for `create`.
    pub unsafe fn open(base: *mut u8, bytes: usize) -> Option<Trace> {
        let probe = Trace { base, cpus: 0, slots: 0 };
        if bytes < HEADER || probe.word(0).load(Ordering::Acquire) != MAGIC {
            return None;
        }
        let cpus = usize::try_from(probe.word(8).load(Ordering::Relaxed)).ok()?;
        let slots = usize::try_from(probe.word(16).load(Ordering::Relaxed)).ok()?;
        (cpus > 0 && slots >= 16 && cpus <= 1024 && size(cpus, slots) <= bytes).then_some(Trace { base, cpus, slots: slots as u64 })
    }

    #[inline]
    fn word(&self, at: usize) -> &AtomicU64 {
        // SAFETY: inside the memory, 8-aligned (`base` is, and every
        // offset used is a multiple of 8); valid while the trace is.
        unsafe { AtomicU64::from_ptr(self.base.add(at).cast::<u64>()) }
    }

    fn block(&self, cpu: usize) -> usize {
        HEADER + cpu * (BLOCK_HEADER + self.slots as usize * EVENT)
    }

    fn slot(&self, cpu: usize, number: u64) -> usize {
        self.block(cpu) + BLOCK_HEADER + (number % self.slots) as usize * EVENT
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    pub fn slots(&self) -> u64 {
        self.slots
    }

    /// Whether tracing is on. Inlined (K251): every trace point asks it,
    /// one at every system call's end among them, and when tracing is
    /// off that must be a load and a branch, not a call.
    #[inline]
    pub fn on(&self) -> bool {
        self.word(24).load(Ordering::Relaxed) != 0
    }

    /// Switches tracing on or off: the holder's.
    pub fn set_on(&self, on: bool) {
        self.word(24).store(u64::from(on), Ordering::Release);
    }

    /// Whether events of `kind` are recorded while tracing is on: all of
    /// them unless `set_only` said which (fs-pages-1). Asked only once
    /// `on` said yes.
    #[inline]
    pub fn wants(&self, kind: u16) -> bool {
        let only = self.word(32).load(Ordering::Relaxed);
        only == 0 || (kind < 64 && only & (1u64 << kind) != 0)
    }

    /// Records only the kinds in `kinds` from now on (an empty list:
    /// every kind again): the holder's, before `set_on`, and back to
    /// every kind after it.
    pub fn set_only(&self, kinds: &[u16]) {
        let only = kinds.iter().filter(|&&kind| kind < 64).fold(0u64, |mask, &kind| mask | 1u64 << kind);
        self.word(32).store(only, Ordering::Release);
    }

    /// Events ever written on `cpu`.
    pub fn written(&self, cpu: usize) -> u64 {
        self.word(self.block(cpu)).load(Ordering::Acquire)
    }

    /// Writes event `number` of `cpu` (the kernel's: each number once,
    /// from its own counter). Does nothing for a CPU past the last.
    pub fn put(&self, cpu: usize, number: u64, time: u64, kind: u16, pid: u32, value: u64) {
        if cpu >= self.cpus {
            return;
        }
        let at = self.slot(cpu, number);
        let sequence = self.word(at);
        sequence.store(0, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        self.word(at + 8).store(time, Ordering::Relaxed);
        self.word(at + 16).store(u64::from(kind) | u64::from(cpu as u16) << 16 | u64::from(pid) << 32, Ordering::Relaxed);
        self.word(at + 24).store(value, Ordering::Relaxed);
        sequence.store(number + 1, Ordering::Release);
        self.word(self.block(cpu)).fetch_max(number + 1, Ordering::Release);
    }

    /// Event `number` of `cpu`: Ok if it is there and whole; Err(true)
    /// if the ring came round past it, Err(false) if it is not written
    /// yet (or is being written).
    pub fn get(&self, cpu: usize, number: u64) -> Result<Event, bool> {
        let at = self.slot(cpu, number);
        let sequence = self.word(at).load(Ordering::Acquire);
        if sequence != number + 1 {
            return Err(sequence > number + 1);
        }
        let time = self.word(at + 8).load(Ordering::Relaxed);
        let packed = self.word(at + 16).load(Ordering::Relaxed);
        let value = self.word(at + 24).load(Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Acquire);
        // Written over meanwhile?
        let again = self.word(at).load(Ordering::Relaxed);
        if again != sequence {
            return Err(again > number + 1);
        }
        Ok(Event { number, time, kind: packed as u16, cpu: (packed >> 16) as u16, pid: (packed >> 32) as u32, value })
    }

    /// The events since `from[cpu]` (each CPU's `written` when the span
    /// began, or where the last read stopped) up to `written` now, CPU by
    /// CPU, oldest first, each to `each`; `from` is moved on to where
    /// this read stopped, for the next. Returns how many were lost: the
    /// ring came round before they were read, or they were being
    /// written over. Read often enough, a span can be any length.
    ///
    /// An event still being written stops the read of its CPU there, and
    /// the next read starts with it. `written` counts up to the highest
    /// number finished, and an interrupt in the middle of an event
    /// finishes a higher number first (`numbers_taken_out_of_order...`):
    /// read in that moment, the unfinished one was counted lost and
    /// stepped over, though it was whole a moment later - `trace` said
    /// "1 lost" now and then (trace64-test, 2026-12-04).
    pub fn read(&self, from: &mut [u64], mut each: impl FnMut(Event)) -> u64 {
        let mut lost = 0;
        for (cpu, place) in from.iter_mut().enumerate().take(self.cpus) {
            let start = *place;
            let end = self.written(cpu);
            // Only the last `slots` can still be there.
            let first = start.max(end.saturating_sub(self.slots));
            lost += first - start;
            *place = end.max(start);
            for number in first..end {
                match self.get(cpu, number) {
                    Ok(event) => each(event),
                    Err(true) => lost += 1,
                    Err(false) => {
                        *place = number;
                        break;
                    }
                }
            }
        }
        lost
    }
}

/// A round trip by `channel_call`, taken apart (K251): from the trace's
/// events, the time each step took - the caller's call, the server's
/// receive and send, and the switches between them. A server that
/// answers with channel_reply_receive (K251) sends and receives in one
/// call: its steps from the send's return to the next receive's entry
/// are not there, and take no time (`Way::Replying`).
pub mod round_trip {
    use super::{ipc, kind, Event};
    use crate::call;

    /// How many steps a round trip is taken into.
    pub const STEPS: usize = 20;

    /// What each step is, in order: its time is from the step before
    /// it (`AFTER`) to its own event.
    pub const NAMES: [&str; STEPS] = [
        "caller: call entered -> its handle looked up",
        "caller: -> the request copied into the waiting server",
        "caller: -> the server woken",
        "caller: -> waiting for the answer",
        "caller: -> the scheduler entered",
        "the server woken -> its thread chosen",
        "-> its address space loaded (the switch)",
        "server: -> has the request",
        "server: -> back in its program",
        "server: its program, from the request to its answer",
        "server: send entered -> the answer copied into the caller",
        "server: -> the caller woken",
        "server: -> send returns",
        "server: its program, from the send to its next receive",
        "server: receive entered -> waiting",
        "server: -> the scheduler entered",
        "the caller woken -> its thread chosen",
        "-> its address space loaded (the switch back)",
        "caller: -> has the answer",
        "caller: -> call returns",
    ];

    /// Whose event each step is.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Who {
        Caller,
        Server,
        /// A switch to the server's thread (on any CPU, from anything).
        ToServer,
        ToCaller,
    }

    /// Each step's event: whose, its kind and its value.
    const EVENTS: [(Who, u16, u64); STEPS] = [
        (Who::Caller, kind::IPC, ipc::LOOKED_UP),
        (Who::Caller, kind::IPC, ipc::COPIED),
        (Who::Caller, kind::IPC, ipc::WOKEN),
        (Who::Caller, kind::IPC, ipc::WAITING),
        (Who::Caller, kind::IPC, ipc::SCHEDULING),
        (Who::ToServer, kind::CHOSEN, 0),
        (Who::ToServer, kind::SWITCH, 0),
        (Who::Server, kind::RECEIVE, 0),
        (Who::Server, kind::SYSCALL_END, call::CHANNEL_RECEIVE),
        (Who::Server, kind::SYSCALL, call::CHANNEL_SEND),
        (Who::Server, kind::IPC, ipc::COPIED),
        (Who::Server, kind::IPC, ipc::WOKEN),
        (Who::Server, kind::SYSCALL_END, call::CHANNEL_SEND),
        (Who::Server, kind::SYSCALL, call::CHANNEL_RECEIVE),
        (Who::Server, kind::IPC, ipc::WAITING),
        (Who::Server, kind::IPC, ipc::SCHEDULING),
        (Who::ToCaller, kind::CHOSEN, 0),
        (Who::ToCaller, kind::SWITCH, 0),
        (Who::Caller, kind::RECEIVE, 0),
        (Who::Caller, kind::SYSCALL_END, call::CHANNEL_CALL),
    ];

    /// The step each one is timed from: the one before it - but a
    /// switch to the server comes after it is woken, not after the
    /// caller waits (on two CPUs the server may run first), and the
    /// caller's has-the-answer after its switch.
    // (K254: each switch is two steps - the thread chosen, then its
    // address space loaded - and the thread giving way is seen entering
    // the scheduler, a step beside the way: its CPU may not be the one
    // the other runs on.)
    const AFTER: [Option<usize>; STEPS] = [
        None, Some(0), Some(1), Some(2), Some(3), Some(2), Some(5), Some(6), Some(7), Some(8), Some(9), Some(10), Some(11), Some(12), Some(13),
        Some(14), Some(11), Some(16), Some(17), Some(18),
    ];

    /// The switches: there is none when the thread never stopped (the
    /// answer came before its caller waited, on another CPU). Then the
    /// step takes no time.
    const OPTIONAL: [bool; STEPS] = [
        false, false, false, false, true, true, true, false, false, false, false, false, false, false, false, true, true, true, false, false,
    ];

    /// The whole round trip, from its call entered to its return: the
    /// steps on the way from the last back to the first. (Some steps are
    /// beside it - the caller going on to wait while its server already
    /// runs - and are not added.)
    pub fn whole(times: &[u64; STEPS]) -> u64 {
        let mut total = 0;
        let mut step = Some(STEPS - 1);
        while let Some(s) = step {
            total += times[s];
            step = AFTER[s];
        }
        total
    }

    /// The step at which the server has the request.
    const RECEIVED: usize = 7;
    /// The server back in its program with the request: the end of the
    /// call it waited in, which says how it answers.
    const BACK: usize = 8;
    /// The steps a server answering with channel_reply_receive does not
    /// have: its send's return and its receive's entry, one call there.
    const NOT_REPLYING: [usize; 2] = [12, 13];

    /// How the server answered.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Way {
        /// A channel_send, then a channel_receive.
        SendReceive,
        /// One channel_reply_receive.
        Replying,
    }

    /// Step `step`'s event for a server that answers `way`.
    fn event(step: usize, way: Way) -> (Who, u16, u64) {
        let (who, kind, value) = EVENTS[step];
        match way {
            Way::Replying if kind == super::kind::SYSCALL || kind == super::kind::SYSCALL_END => match who {
                Who::Server => (who, kind, call::CHANNEL_REPLY_RECEIVE),
                _ => (who, kind, value),
            },
            _ => (who, kind, value),
        }
    }

    /// Whether `event` starts a round trip: a channel_call entered.
    pub fn starts(event: &Event) -> bool {
        event.kind == kind::SYSCALL && event.value == call::CHANNEL_CALL
    }

    /// The round trip that starts at `events[start]`, taken apart: each
    /// step's time in ns, the steps in `NAMES`' order. `events` are
    /// every CPU's, in order of time. None if it cannot be taken apart:
    /// the request was queued, not copied (nobody waited for it), or an
    /// event is missing (lost, or the span ended), or a step came in an
    /// order this does not know.
    ///
    /// Steps are looked for up to the caller's next call, and the
    /// server's beyond it by as many events again (its last steps, on
    /// another CPU, may come after the caller has gone on).
    pub fn take_apart(events: &[Event], start: usize) -> Option<[u64; STEPS]> {
        take_apart_as(events, start).map(|(times, _)| times)
    }

    /// `take_apart`, and how the server answered: told by the call its
    /// thread came back from with the request - a channel_receive, or a
    /// channel_reply_receive (then its steps `NOT_REPLYING` take no
    /// time). Any other: not taken apart.
    pub fn take_apart_as(events: &[Event], start: usize) -> Option<([u64; STEPS], Way)> {
        let first = events.get(start).filter(|e| starts(e))?;
        let caller = first.pid;
        let next = events[start + 1..].iter().position(|e| e.pid == caller && starts(e)).map_or(events.len(), |at| start + 1 + at);
        let beyond = (next + (next - start)).min(events.len());
        // The server: the first other process to receive once the
        // request was copied into a receiver's buffer - the one woken.
        // (Another may receive in that moment on another CPU; then the
        // steps after it rarely all match, and a median does not mind
        // the odd one that does.)
        let copied = start + events[start..next].iter().position(|e| e.pid == caller && e.kind == kind::IPC && e.value == ipc::COPIED)?;
        let server = events[copied..next].iter().find(|e| e.kind == kind::RECEIVE && e.pid != caller && e.pid != 0)?.pid;
        // A request queued is another path: not this one.
        if events[start..next].iter().any(|e| e.pid == caller && e.kind == kind::IPC && e.value == ipc::QUEUED) {
            return None;
        }
        let mut at = [(0usize, 0u64); STEPS];
        let mut way = Way::SendReceive;
        for step in 0..STEPS {
            let (from, since) = match AFTER[step] {
                None => (start, first.time),
                Some(before) => at[before],
            };
            if step == BACK {
                // The server's first call to end after the request: the
                // one it had it in.
                let back = events.get(from + 1..beyond)?.iter().find(|e| e.pid == server && e.kind == super::kind::SYSCALL_END)?;
                way = match back.value {
                    call::CHANNEL_RECEIVE => Way::SendReceive,
                    call::CHANNEL_REPLY_RECEIVE => Way::Replying,
                    _ => return None,
                };
            }
            if way == Way::Replying && NOT_REPLYING.contains(&step) {
                at[step] = (from, since);
                continue;
            }
            let (who, kind, value) = event(step, way);
            // The switches and the request's receive belong to this
            // round trip only before the caller's next call; the server's
            // steps after it may come later, but before it receives
            // again - so that, an event lost, the next round trip's is
            // never taken for it.
            let until = match who {
                Who::Server if step > RECEIVED => {
                    let after = at[RECEIVED].0 + 1;
                    events[after..beyond].iter().position(|e| e.pid == server && e.kind == super::kind::RECEIVE).map_or(beyond, |i| after + i)
                }
                _ => next,
            };
            let matches = |e: &Event| {
                e.kind == kind
                    && match who {
                        Who::Caller => e.pid == caller && (kind == super::kind::RECEIVE || e.value == value),
                        Who::Server => e.pid == server && (kind == super::kind::RECEIVE || e.value == value),
                        Who::ToServer => e.value == u64::from(server),
                        Who::ToCaller => e.value == u64::from(caller),
                    }
            };
            let found = events.get(from + 1..until).and_then(|span| span.iter().position(matches)).map(|i| from + 1 + i);
            at[step] = match found {
                Some(i) => (i, events[i].time),
                None if OPTIONAL[step] => (from, since),
                None => return None,
            };
        }
        // An optional switch found after the step that follows it is
        // another switch: the thread did not stop for this one.
        for (step, (index, _)) in at.iter().enumerate().filter(|&(s, _)| OPTIONAL[s]) {
            if let Some(later) = (step + 1..STEPS).find(|&s| AFTER[s] == Some(step)) {
                if *index > at[later].0 {
                    return None;
                }
            }
        }
        let mut times = [0u64; STEPS];
        for step in 0..STEPS {
            let since = match AFTER[step] {
                None => first.time,
                Some(before) => at[before].1,
            };
            times[step] = at[step].1.checked_sub(since)?;
        }
        Some((times, way))
    }
}

/// A thread woken onto another CPU, taken apart (K252, `trace -w`):
/// from the waker's system call to the woken thread back in its program
/// on the CPU that was interrupted for it. On a busy machine this is
/// where a woken thread's time goes - Linux's 9 µs against TheTaaJ's 21
/// in the same QEMU (sched-27).
pub mod cross_wake {
    use super::{ipc, kind, Event};

    /// How many steps a wake is taken into.
    pub const STEPS: usize = 6;

    /// What each step is, in order: each timed from the one before.
    pub const NAMES: [&str; STEPS] = [
        "waker: its system call entered -> the other CPU interrupted",
        "-> the interrupt taken there",
        "-> its scheduler entered",
        "-> the woken thread chosen",
        "-> its address space loaded (the switch)",
        "-> back in its program (its system call returns)",
    ];

    /// Whether `event` starts a wake: another CPU interrupted.
    pub fn starts(event: &Event) -> bool {
        event.kind == kind::POKE
    }

    /// One wake, taken apart.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Wake {
        /// Each step's time in ns, in `NAMES`' order.
        pub times: [u64; STEPS],
        /// Whether the CPU interrupted was running a program (a busy
        /// one, the woken thread taking it over) rather than idling:
        /// the two cost differently - an idle CPU wakes from its halt.
        pub onto_busy: bool,
    }

    /// The wake that starts at `events[start]` (a `POKE`), taken apart.
    /// `events` are every CPU's, in order of time. None if it cannot be: the interrupted CPU chose nobody new
    /// (it was asked, but the thread had gone elsewhere or had run), or
    /// a step is missing (lost, or the span ended). The waker's step is
    /// 0 when the interrupt was sent from no system call (a timer's
    /// wake, an interrupt's).
    ///
    /// Each step on the other CPU must be the interrupt's own: its
    /// scheduler entered before that CPU's program enters another system
    /// call or the next such interrupt comes (else the interrupt led to
    /// no switch - the thread was taken elsewhere - and a later switch,
    /// a busy CPU's ordinary one, must not stand for it); the thread
    /// chosen and switched to in that same entry, before the next; its
    /// return before the next. So an event lost, or a wake that did not
    /// happen there, is never taken apart wrongly - only not at all.
    pub fn take_apart(events: &[Event], start: usize) -> Option<Wake> {
        let poke = events.get(start).filter(|e| starts(e))?;
        let target = u16::try_from(poke.value).ok()?;
        let on_target = |from: usize| events.iter().enumerate().skip(from).filter(move |(_, e)| e.cpu == target);
        // The waker's system call: the last one its thread entered on
        // its CPU, with none returned since.
        let mut called = poke.time;
        for e in events[..start].iter().rev().filter(|e| e.cpu == poke.cpu) {
            if e.kind == kind::SYSCALL_END || e.kind == kind::SWITCH {
                break;
            }
            if e.kind == kind::SYSCALL && e.pid == poke.pid {
                called = e.time;
                break;
            }
        }
        let (poked_at, poked) = on_target(start + 1).find(|(_, e)| e.kind == kind::POKED)?;
        let scheduling = |e: &Event| e.kind == kind::IPC && e.value == ipc::SCHEDULING;
        let (entered_at, entered) = on_target(poked_at + 1)
            .take_while(|(_, e)| e.kind != kind::SYSCALL && e.kind != kind::POKED)
            .find(|(_, e)| scheduling(e))?;
        // Up to the next scheduler entry there: the choice of this one.
        let within = |from: usize| on_target(from).take_while(|(_, e)| !scheduling(e) && e.kind != kind::POKED);
        let (chosen_at, chosen) = within(entered_at + 1).find(|(_, e)| e.kind == kind::CHOSEN)?;
        // The kernel's own threads and the idle loop are not a woken
        // program's.
        let woken = u32::try_from(chosen.value).ok().filter(|&pid| pid != 0)?;
        let (switched_at, switched) = within(chosen_at + 1).find(|(_, e)| e.kind == kind::SWITCH)?;
        let (_, back) = on_target(switched_at + 1)
            .take_while(|(_, e)| !scheduling(e))
            .find(|(_, e)| e.kind == kind::SYSCALL_END && e.pid == woken)?;
        let at = [called, poke.time, poked.time, entered.time, chosen.time, switched.time, back.time];
        let mut times = [0; STEPS];
        for step in 0..STEPS {
            times[step] = at[step + 1].checked_sub(at[step])?;
        }
        // The interrupt's event is the process it interrupted: 0 if the
        // CPU was idling (or in a kernel thread).
        Some(Wake { times, onto_busy: poked.pid != 0 })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn memory(cpus: usize, slots: usize) -> Vec<u64> {
        vec![0u64; size(cpus, slots) / 8]
    }

    #[test]
    fn events_come_back_as_written_cpu_by_cpu() {
        let mut m = memory(2, 16);
        let kernel = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 2) }.unwrap();
        assert_eq!((kernel.cpus(), kernel.slots()), (2, 16));
        let holder = unsafe { Trace::open(m.as_mut_ptr().cast(), m.len() * 8) }.unwrap();
        assert!(!kernel.on());
        holder.set_on(true);
        assert!(kernel.on());
        let mut from = [holder.written(0), holder.written(1)];
        kernel.put(0, 0, 100, kind::SYSCALL, 7, 3);
        kernel.put(1, 0, 101, kind::INTERRUPT, 0, 32);
        kernel.put(0, 1, 102, kind::SEND, 7, 40);
        kernel.put(9, 0, 1, kind::FAULT, 1, 1); // no such CPU: nothing
        let mut got = Vec::new();
        assert_eq!(holder.read(&mut from, |e| got.push(e)), 0);
        assert_eq!(from, [2, 1]);
        assert_eq!(
            got,
            [
                Event { number: 0, time: 100, kind: kind::SYSCALL, cpu: 0, pid: 7, value: 3 },
                Event { number: 1, time: 102, kind: kind::SEND, cpu: 0, pid: 7, value: 40 },
                Event { number: 0, time: 101, kind: kind::INTERRUPT, cpu: 1, pid: 0, value: 32 },
            ]
        );
        // Read again: only what came since.
        kernel.put(0, 2, 103, kind::RECEIVE, 7, 40);
        let mut again = Vec::new();
        assert_eq!(holder.read(&mut from, |e| again.push(e.number)), 0);
        assert_eq!((again, from), (std::vec![2], [3, 1]));
        holder.set_on(false);
        assert!(!kernel.on());
    }

    #[test]
    fn only_the_kinds_asked_for_are_wanted() {
        let mut m = memory(1, 16);
        let kernel = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        let holder = unsafe { Trace::open(m.as_mut_ptr().cast(), m.len() * 8) }.unwrap();
        // Every kind until asked.
        assert!(kernel.wants(kind::SYSCALL) && kernel.wants(kind::SAMPLE) && kernel.wants(kind::POKED));
        holder.set_only(&[kind::SAMPLE]);
        assert!(kernel.wants(kind::SAMPLE));
        assert!(!kernel.wants(kind::SYSCALL) && !kernel.wants(kind::SYSCALL_END) && !kernel.wants(kind::IPC));
        // A kind past the mask is never wanted, nor taken into it.
        holder.set_only(&[kind::SEND, 64, 200]);
        assert!(kernel.wants(kind::SEND) && !kernel.wants(kind::SAMPLE) && !kernel.wants(64));
        holder.set_only(&[]);
        assert!(kernel.wants(kind::SYSCALL) && kernel.wants(200));
        // A made header starts with every kind, whatever was there.
        m.iter_mut().for_each(|w| *w = u64::MAX);
        let again = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        assert!(again.wants(kind::SYSCALL) && !again.on());
    }

    #[test]
    fn a_ring_that_came_round_says_how_much_was_lost() {
        let mut m = memory(1, 16);
        let kernel = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        for n in 0..40 {
            kernel.put(0, n, n, kind::SWITCH, 1, n);
        }
        let mut got = Vec::new();
        assert_eq!(kernel.read(&mut [0], |e| got.push(e.number)), 24);
        assert_eq!(got, (24..40).collect::<Vec<_>>());
        // An event not written yet, and one written over.
        assert_eq!(kernel.get(0, 40), Err(false));
        assert_eq!(kernel.get(0, 3), Err(true));
    }

    #[test]
    fn numbers_taken_out_of_order_on_one_cpu_both_arrive() {
        // An interrupt in the middle of an event: number 1 is written
        // before number 0 is finished.
        let mut m = memory(1, 16);
        let kernel = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        kernel.put(0, 1, 20, kind::INTERRUPT, 0, 32);
        kernel.put(0, 0, 10, kind::SYSCALL, 3, 1);
        let mut got = Vec::new();
        assert_eq!(kernel.read(&mut [0], |e| got.push(e.kind)), 0);
        assert_eq!(got, [kind::SYSCALL, kind::INTERRUPT]);
        assert_eq!(kernel.written(0), 2);
    }

    #[test]
    fn an_event_being_written_is_read_next_time_not_lost() {
        // Read in the middle: number 1 (the interrupt's) is finished, so
        // `written` says 2, but number 0 is not.
        let mut m = memory(1, 16);
        let kernel = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        kernel.put(0, 1, 20, kind::INTERRUPT, 0, 32);
        let mut from = [0];
        let mut got = Vec::new();
        assert_eq!(kernel.read(&mut from, |e| got.push(e.number)), 0);
        assert_eq!((got.len(), from), (0, [0]));
        // Finished: both come, in order, and nothing was lost.
        kernel.put(0, 0, 10, kind::SYSCALL, 3, 1);
        assert_eq!(kernel.read(&mut from, |e| got.push(e.number)), 0);
        assert_eq!((got, from), (std::vec![0, 1], [2]));
        // A slot the ring came round past while unread is still lost.
        for n in 2..40 {
            kernel.put(0, n, n, kind::SWITCH, 1, n);
        }
        let mut late = Vec::new();
        assert_eq!(kernel.read(&mut from, |e| late.push(e.number)), 22);
        assert_eq!(late, (24..40).collect::<Vec<_>>());
    }

    #[test]
    fn what_is_not_a_trace_is_not_opened_and_too_little_is_not_made() {
        let mut m = memory(1, 16);
        assert!(unsafe { Trace::open(m.as_mut_ptr().cast(), m.len() * 8) }.is_none());
        assert!(unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 0) }.is_none());
        assert!(unsafe { Trace::create(m.as_mut_ptr().cast(), HEADER + 100, 1) }.is_none());
        assert!(unsafe { Trace::create(m.as_mut_ptr().cast(), 8, 1) }.is_none());
        let _ = unsafe { Trace::create(m.as_mut_ptr().cast(), m.len() * 8, 1) }.unwrap();
        // Says it is bigger than the memory it is said to be in.
        assert!(unsafe { Trace::open(m.as_mut_ptr().cast(), HEADER + 64) }.is_none());
        for k in 1..=10 {
            assert!(!kind::name(k).is_empty());
            assert_ne!(kind::name(k), "?", "kind {k} named");
        }
    }

    /// One round trip on one CPU: caller 7, server 9.
    fn one_trip(base: u64, out: &mut Vec<Event>) {
        use crate::call;
        let steps: [(u32, u16, u64); 17] = [
            (7, kind::SYSCALL, call::CHANNEL_CALL),
            (7, kind::IPC, ipc::LOOKED_UP),
            (7, kind::IPC, ipc::COPIED),
            (7, kind::SEND, 16),
            (7, kind::IPC, ipc::WOKEN),
            (7, kind::IPC, ipc::WAITING),
            (7, kind::SWITCH, 9),
            (9, kind::RECEIVE, 16),
            (9, kind::SYSCALL_END, call::CHANNEL_RECEIVE),
            (9, kind::SYSCALL, call::CHANNEL_SEND),
            (9, kind::IPC, ipc::COPIED),
            (9, kind::IPC, ipc::WOKEN),
            (9, kind::SYSCALL_END, call::CHANNEL_SEND),
            (9, kind::SYSCALL, call::CHANNEL_RECEIVE),
            (9, kind::IPC, ipc::WAITING),
            (9, kind::SWITCH, 7),
            (7, kind::RECEIVE, 16),
        ];
        for (n, &(pid, kind, value)) in steps.iter().enumerate() {
            out.push(Event { number: 0, time: base + 10 * n as u64 + n as u64 * n as u64, kind, cpu: 0, pid, value });
        }
        out.push(Event { number: 0, time: base + 1000, kind: kind::SYSCALL_END, cpu: 0, pid: 7, value: crate::call::CHANNEL_CALL });
    }

    #[test]
    fn a_round_trip_is_taken_apart_step_by_step() {
        let mut events = Vec::new();
        one_trip(0, &mut events);
        one_trip(5000, &mut events);
        let times = round_trip::take_apart(&events, 0).expect("taken apart");
        // Event n is at 10n + n^2; each step from the one before it.
        let at = |n: u64| 10 * n + n * n;
        assert_eq!(times[0], at(1));
        assert_eq!(times[1], at(2) - at(1));
        assert_eq!(times[2], at(4) - at(2)); // (the SEND between is no step)
        // No CHOSEN events here: each switch's choosing takes no time,
        // and the switch is timed from the wake-up, as before K254.
        assert_eq!(times[5], 0);
        assert_eq!(times[6], at(6) - at(4)); // switched to after it was woken
        assert_eq!(times[17], at(15) - at(11)); // the caller woken at 11
        assert_eq!(times[19], 1000 - at(16));
        assert_eq!(round_trip::whole(&times), 1000, "from the call to its return");
        // The server's answer lost: the next round trip's is not taken
        // for it.
        let mut lost = events.clone();
        lost.remove(10);
        assert!(round_trip::take_apart(&lost, 0).is_none());
        assert!(round_trip::take_apart(&events, 18).is_some(), "the second");
        assert!(round_trip::take_apart(&events, 1).is_none(), "not a start");
        // A step missing: not taken apart.
        let mut missing = events.clone();
        missing.remove(7);
        assert!(round_trip::take_apart(&missing, 0).is_none());
        // Queued, not copied: another path.
        let mut queued = events.clone();
        queued[2].value = ipc::QUEUED;
        assert!(round_trip::take_apart(&queued, 0).is_none());
        // On two CPUs the caller need not stop: no switch to it, and
        // that step takes no time.
        let mut busy = events.clone();
        busy.remove(15);
        let times = round_trip::take_apart(&busy, 0).expect("without the switch");
        assert_eq!(times[17], 0);
        // With the choosing traced (K254): a switch is two steps, the
        // thread chosen and its address space loaded.
        let mut chosen = Vec::new();
        for event in &events[..18] {
            if event.kind == kind::SWITCH {
                chosen.push(Event { time: event.time - 5, kind: kind::IPC, value: ipc::SCHEDULING, ..*event });
                chosen.push(Event { time: event.time - 3, kind: kind::CHOSEN, ..*event });
            }
            chosen.push(*event);
        }
        let times = round_trip::take_apart(&chosen, 0).expect("with the choosing");
        assert_eq!((times[5], times[6]), (at(6) - 3 - at(4), 3));
        assert_eq!((times[16], times[17]), (at(15) - 3 - at(11), 3));
        // The scheduler entered 2 before the choice, after the waiting.
        assert_eq!((times[4], times[15]), (at(6) - 5 - at(5), at(15) - 5 - at(14)));
        assert_eq!(round_trip::whole(&times), 1000);
        assert_eq!(round_trip::NAMES.len(), round_trip::STEPS);
    }

    #[test]
    fn a_round_trip_answered_by_reply_receive_is_taken_apart() {
        use crate::call;
        let mut plain = Vec::new();
        one_trip(0, &mut plain);
        one_trip(5000, &mut plain);
        assert_eq!(round_trip::take_apart_as(&plain, 0).map(|(_, way)| way), Some(round_trip::Way::SendReceive));
        // The same server answering with channel_reply_receive: back from
        // it with the request, into it with the answer, and no send's
        // return or receive's entry between the answer and the wait.
        let replying_trip = |trip: &[Event]| {
            let mut events: Vec<Event> = trip.to_vec();
            events[8].value = call::CHANNEL_REPLY_RECEIVE;
            events[9].value = call::CHANNEL_REPLY_RECEIVE;
            events.drain(12..14);
            events
        };
        let mut events = replying_trip(&plain[..18]);
        events.extend(replying_trip(&plain[18..]));
        let (times, way) = round_trip::take_apart_as(&events, 0).expect("taken apart");
        assert_eq!(way, round_trip::Way::Replying);
        let at = |n: u64| 10 * n + n * n;
        assert_eq!(times[8], at(8) - at(7), "back in its program");
        assert_eq!(times[9], at(9) - at(8), "its program, to the answer");
        assert_eq!((times[10], times[11]), (at(10) - at(9), at(11) - at(10)));
        assert_eq!((times[12], times[13]), (0, 0), "one call: nothing between");
        assert_eq!(times[14], at(14) - at(11), "woken -> waiting");
        assert_eq!(times[17], at(15) - at(11));
        assert_eq!(round_trip::whole(&times), 1000);
        assert_eq!(round_trip::take_apart(&events, 0), Some(times));
        assert!(round_trip::take_apart_as(&events, 16).is_some_and(|(_, way)| way == round_trip::Way::Replying), "the second");
        // Another program's call ending meanwhile, on another CPU, is
        // not the server's.
        let mut beside = events.clone();
        beside.insert(8, Event { time: events[7].time + 1, cpu: 1, pid: 3, value: call::CHANNEL_SEND, ..events[8] });
        assert_eq!(round_trip::take_apart_as(&beside, 0).map(|(_, way)| way), Some(round_trip::Way::Replying));
        // Back from some other call: neither way.
        let mut other = events.clone();
        other[8].value = call::CHANNEL_SEND;
        assert!(round_trip::take_apart(&other, 0).is_none());
        // Back from a receive but answering by reply_receive: no send,
        // so not taken apart as either.
        let mut mixed = events.clone();
        mixed[8].value = call::CHANNEL_RECEIVE;
        assert!(round_trip::take_apart(&mixed, 0).is_none());
        // Its answer lost: not taken from the next round trip.
        let mut lost = events.clone();
        lost.remove(10);
        assert!(round_trip::take_apart(&lost, 0).is_none());
    }

    fn at(time: u64, cpu: u16, pid: u32, kind: u16, value: u64) -> Event {
        Event { number: time, time, kind, cpu, pid, value }
    }

    #[test]
    fn a_wake_onto_another_cpu_is_taken_apart_step_by_step() {
        use cross_wake::{take_apart, STEPS};
        let sched = ipc::SCHEDULING;
        // CPU 0's program 7 wakes a thread of program 9 onto busy CPU 1,
        // where program 5 runs; a stray interrupt of CPU 2 between.
        let events = [
            at(100, 0, 7, kind::SYSCALL, 33),
            at(110, 1, 5, kind::SYSCALL, 1),
            at(130, 0, 7, kind::POKE, 1),
            at(131, 2, 0, kind::POKED, 0),
            at(150, 1, 5, kind::POKED, 0),
            at(160, 1, 5, kind::IPC, sched),
            at(175, 1, 5, kind::CHOSEN, 9),
            at(190, 1, 5, kind::SWITCH, 9),
            at(195, 1, 5, kind::SYSCALL_END, 1), // not the woken one's
            at(220, 1, 9, kind::SYSCALL_END, 33),
        ];
        let wake = take_apart(&events, 2).unwrap();
        assert_eq!(wake.times, [30, 20, 10, 15, 15, 30]);
        assert!(wake.onto_busy, "CPU 1 was running program 5");
        assert_eq!(wake.times.iter().sum::<u64>(), 120);
        // The same onto an idling CPU: the interrupt came to no program.
        let mut onto_idle = events;
        onto_idle[4] = at(150, 1, 0, kind::POKED, 0);
        assert_eq!(take_apart(&onto_idle, 2).map(|w| w.onto_busy), Some(false));
        assert_eq!(take_apart(&events, 0), None, "a wake starts only at a poke");
        assert_eq!(STEPS, cross_wake::NAMES.len());

        // From no system call (the waker's last call returned): its step is 0.
        let mut no_call = events;
        no_call[1] = at(110, 0, 7, kind::SYSCALL_END, 33);
        assert_eq!(take_apart(&no_call, 2).map(|w| w.times[0]), Some(0));

        // Nothing new chosen before CPU 1's next interrupt: not this wake.
        let nobody = [
            at(130, 0, 7, kind::POKE, 1),
            at(150, 1, 5, kind::POKED, 0),
            at(160, 1, 5, kind::IPC, sched),
            at(170, 1, 5, kind::POKED, 0),
            at(175, 1, 5, kind::CHOSEN, 9),
            at(190, 1, 5, kind::SWITCH, 9),
            at(220, 1, 9, kind::SYSCALL_END, 33),
        ];
        assert_eq!(take_apart(&nobody, 0), None);

        // The busy program went on into another system call: the
        // interrupt led to no switch, and a later one is not this wake's.
        let no_switch = [
            at(130, 0, 7, kind::POKE, 1),
            at(150, 1, 5, kind::POKED, 0),
            at(155, 1, 5, kind::SYSCALL, 34),
            at(160, 1, 5, kind::IPC, sched),
            at(175, 1, 5, kind::CHOSEN, 9),
            at(190, 1, 5, kind::SWITCH, 9),
            at(220, 1, 9, kind::SYSCALL_END, 33),
        ];
        assert_eq!(take_apart(&no_switch, 0), None);
        // Entered, but nobody chosen in that entry: a later entry's
        // choice is not this wake's.
        let chose_later = [
            at(130, 0, 7, kind::POKE, 1),
            at(150, 1, 5, kind::POKED, 0),
            at(160, 1, 5, kind::IPC, sched),
            at(170, 1, 5, kind::IPC, sched),
            at(175, 1, 5, kind::CHOSEN, 9),
            at(190, 1, 5, kind::SWITCH, 9),
            at(220, 1, 9, kind::SYSCALL_END, 33),
        ];
        assert_eq!(take_apart(&chose_later, 0), None);

        // The idle loop chosen (value 0) is no woken program.
        let mut idle = events;
        idle[6] = at(175, 1, 5, kind::CHOSEN, 0);
        assert_eq!(take_apart(&idle, 2), None);

        // The return lost: the next scheduler entry ends the search.
        let lost = [
            at(130, 0, 7, kind::POKE, 1),
            at(150, 1, 5, kind::POKED, 0),
            at(160, 1, 5, kind::IPC, sched),
            at(175, 1, 5, kind::CHOSEN, 9),
            at(190, 1, 5, kind::SWITCH, 9),
            at(300, 1, 9, kind::IPC, sched),
            at(320, 1, 9, kind::SYSCALL_END, 33),
        ];
        assert_eq!(take_apart(&lost, 0), None);
    }
}
