//! `kprint!` and `kprintln!`: formatted output from anywhere in the
//! kernel.
//!
//! Portable: the actual bytes go to `arch::console_write`, which on
//! x86_64 is the COM1 serial port and on AArch64 a PL011.
//!
//! A lock keeps each message whole: without it, a message printed by an
//! interrupt handler could land in the middle of another one's line.
//!
//! Two kinds of text come through here, treated differently:
//!
//!   - The kernel's own messages (`kprintln!`) are written at once,
//!     while the caller waits - until the port's transmit interrupt is
//!     routed (K22). From then on they are queued like programs', in
//!     order with them, and the interrupt writes them (console-fast-1):
//!     under KVM every byte polled out was a VM exit or two, ~0.1 ms a
//!     line and ~3 ms behind a queue of programs' output, all of it
//!     with interrupts off. Nothing is lost by the wait: a panic, or any
//!     stop (`break_lock`), writes out everything queued first, polled,
//!     and then its own words polled too; a kernel line that finds no
//!     room in the queue writes the queue out at once rather than drop
//!     anything; and before the kernel halts or resets on purpose it
//!     drains the queue (`drain`).
//!   - What programs print (the debug_write call) is queued, and
//!     written when the CPU is idle. A program does not wait for the
//!     serial line; and the kernel never keeps interrupts off for the
//!     length of a program's message. If programs print faster than the
//!     line can carry - a flood - messages are dropped, and the log says
//!     how much is missing.
//!
//!     "When the CPU is idle" alone is not enough. A machine whose
//!     every CPU is busy computing is never idle, and its queue would
//!     sit there until the computing ended - on a machine whose serial
//!     line is also its screen (AArch64, so far) that is a terminal
//!     that stops answering while a program runs in the background.
//!     So the timer writes a little too, every tick, busy or not
//!     (`write_on_tick`).
//!
//!     And on the PC the port itself asks (K22): while programs' output
//!     waits, COM1's transmit interrupt is on, and each time its FIFO
//!     is empty the kernel puts the next 8-16 bytes in
//!     (`transmit_ready`). The line is then as busy as it can be,
//!     whether the CPUs are or not, and no CPU waits on it.
//!
//! Order is kept: before the kernel writes a message of its own it
//! writes out everything queued before it.
//!
//! And lines are kept whole, as far as that can be had: while one
//! writer has a line unfinished, what the others write - the kernel
//! too - waits for it to end, for a few ticks at most
//! (`kernel64::logmerge`, which has the why). So a message of the
//! kernel's is *not* always written before `kprintln!` returns: it may
//! be held, for those few ticks, behind a program's half line. When
//! the kernel is stopping nothing is held any more (`break_lock`).

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::logmerge::{Merge, Writer};

use crate::irqlock::IrqLock;

/// Room for a few screens of text between two idle moments.
const QUEUE_SIZE: usize = 64 * 1024;
/// Bytes written per turn of the idle loop, with interrupts off: about
/// 1.4 ms at 115200 baud.
const CHUNK: usize = 16;

/// Bytes written per timer tick, with interrupts off. A tick is 10 ms,
/// in which the line carries 115 bytes at 115200 baud: this is a
/// quarter of that, so at worst - a queue that never empties, a line
/// that really is that slow - a quarter of one CPU goes on writing. It
/// is still some 3000 characters a second: a screenful in under one.
const TICK_CHUNK: usize = 32;
/// More per tick, a CHUNK at a time, while the port's own queue is
/// empty, so that no byte waits for the line (K22): on a port that
/// says so (AArch64's PL011, `arch::console_empty`), output is no
/// longer capped at TICK_CHUNK a tick - some 3200 bytes a second - but
/// goes as fast as the line. QEMU's line takes each byte at once: up to
/// 100 KB a second. A real one at 115200 baud empties 32 bytes in
/// 2.8 ms, so the tick finds it empty again only rarely, and writes
/// about what it did; a transmit interrupt would do better there.
const TICK_MORE: usize = 1024;

/// Room for what waits behind somebody's unfinished line: a few
/// ticks' worth of messages.
const HELD_SIZE: usize = 4 * 1024;

type Log = Merge<QUEUE_SIZE, HELD_SIZE>;

/// The lock for the serial line, and what it guards: the queue.
static QUEUE: IrqLock<Log> = IrqLock::new(Merge::new());

/// The kernel is on its way to halting: its last words are written at
/// once, whoever's line they land in.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// The port's transmit interrupt is routed to the kernel, so it - not
/// the idle loop, not the tick - writes programs' output (K22). Set
/// once, by the platform's start (`transmit_by_interrupt`); until then,
/// and where it never is (AArch64), the idle loop and the tick write.
static BY_INTERRUPT: AtomicBool = AtomicBool::new(false);

/// The transmit interrupts taken, and the bytes they wrote (K22).
static TRANSMIT_INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static TRANSMITTED: AtomicU64 = AtomicU64::new(0);
/// Ticks that found the transmitter empty, bytes waiting and still no
/// interrupt - a lost one - and so asked again.
static ASKED_AGAIN: AtomicU64 = AtomicU64::new(0);
/// `TRANSMIT_INTERRUPTS` at the last tick.
static LAST_SEEN: AtomicU64 = AtomicU64::new(0);
/// Whether the transmit interrupt is on, as last set (console-fast-1):
/// `kick` then leaves it be, instead of writing the port's interrupt
/// register - a VM exit - for every line.
static TRANSMIT_ON: AtomicBool = AtomicBool::new(false);

/// Of each tick (10 ms), the most the transmit interrupt may take of its
/// CPU, in nanoseconds: half. An emulated port has room again as soon as
/// it is filled; without an end, a flood of output left CPU 0's threads
/// next to nothing for as long as it lasted, and init stopped services
/// that could not answer (serial-share-1). A real port asks every
/// 1.4 ms, for some microseconds, and never comes near it.
const SHARE_NS: u64 = 5_000_000;
/// What it took since the last tick.
static SPENT_NS: AtomicU64 = AtomicU64::new(0);
/// The share is used up: the interrupt stays off, whatever is queued,
/// until the next tick (`write_on_tick`; CPU 0's never stop) or until
/// that CPU has nothing else to do (`write_queued`).
static RESTING: AtomicBool = AtomicBool::new(false);

/// The share is whole again. The lock is held; `kick` comes after.
fn rested() {
    SPENT_NS.store(0, Ordering::Relaxed);
    RESTING.store(false, Ordering::Relaxed);
}

/// The transmit interrupt on or off, and remembered. The lock is held.
fn transmit(on: bool) {
    TRANSMIT_ON.store(on, Ordering::Relaxed);
    crate::arch::console_transmit_interrupt(on);
}

/// The serial line itself, for the kernel's own messages.
struct Console {
    /// Whether the last piece written ended a line; None if nothing
    /// was written.
    ended: Option<bool>,
}

/// Implementing `fmt::Write` is all it takes to get `{}` formatting:
/// `write_fmt` comes free with the trait and calls `write_str` with each
/// formatted piece.
impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if !text.is_empty() {
            self.ended = Some(text.ends_with('\n'));
        }
        crate::arch::console_write(text);
        // And in the system log (K136) - not while stopping: last words
        // must not wait for anything.
        if !STOPPING.load(Ordering::Relaxed) {
            crate::logtap::piece(Writer::Kernel, text.as_bytes());
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::netcons::log(text.as_bytes());
        } else {
            // Last words: into the crash record the next boot finds (K188).
            crate::logtap::last_words(text.as_bytes());
            // And to the host over the network (K225), the card's lock
            // taken from whoever held it.
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::netcons::last_words(text.as_bytes());
        }
        // And on the screen - once the kernel has taken it, to stop.
        #[cfg(target_arch = "x86_64")]
        crate::lastwords::echo(text);
        Ok(())
    }
}

/// Writes out up to `limit` queued bytes; and, once the queue is empty,
/// a line saying what was dropped, if anything was. Returns whether it
/// wrote anything. The caller holds the lock.
fn flush(log: &mut Log, limit: usize) -> bool {
    let queue = log.queue();
    let mut chunk = [0u8; CHUNK];
    let mut written = 0;
    while written < limit {
        let n = queue.pop(&mut chunk[..CHUNK.min(limit - written)]);
        if n == 0 {
            break;
        }
        crate::arch::console_write_bytes(&chunk[..n]);
        written += n;
    }
    if queue.is_empty() {
        let dropped = queue.take_dropped();
        if dropped > 0 {
            let _ = writeln!(Console { ended: None }, "\n[log] {dropped} bytes of program output are missing here: the serial line could not keep up");
            return true;
        }
    }
    written > 0
}

/// Not for direct use - the macros call it. `pub` only because macros
/// expand at the call site, which may be in another module.
pub fn print(args: fmt::Arguments) {
    let mut log = QUEUE.lock();
    let stopping = STOPPING.load(Ordering::Relaxed);
    if !stopping && !log.free_for(Writer::Kernel) {
        // A program is in the middle of a line. This message waits
        // behind it - formatted now, written when that line ends or
        // the timer has waited long enough.
        let now = crate::interrupts::ticks();
        let _ = Held { log: &mut log, now }.write_fmt(args);
        return;
    }
    if !stopping && BY_INTERRUPT.load(Ordering::Relaxed) {
        // Queued, for the port's interrupt to write (console-fast-1).
        let _ = Queued { log: &mut log }.write_fmt(args);
        kick(&mut log);
        return;
    }
    if stopping {
        log.let_go();
    }
    // What programs printed before this comes before it.
    flush(&mut log, usize::MAX);
    let mut console = Console { ended: None };
    // Writing to the console cannot fail, so the Result carries nothing.
    let _ = console.write_fmt(args);
    if let Some(ended) = console.ended {
        log.wrote(Writer::Kernel, ended);
    }
}

/// A message of the kernel's, queued (console-fast-1): the line is the
/// kernel's, so its pieces go straight into the queue, in order. A piece
/// that finds no room writes the queue out first, polled - slow, but a
/// kernel line is never dropped, as programs' output in a flood is.
struct Queued<'a> {
    log: &'a mut Log,
}

impl Write for Queued<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.log.queue().room() {
            flush(self.log, usize::MAX);
        }
        if text.len() > self.log.queue().room() {
            // Bigger than the whole queue: straight out, polled.
            crate::arch::console_write(text);
            self.log.wrote(Writer::Kernel, text.ends_with('\n'));
        } else {
            self.log.write(Writer::Kernel, text.as_bytes(), 0);
        }
        crate::logtap::piece(Writer::Kernel, text.as_bytes());
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        crate::netcons::log(text.as_bytes());
        Ok(())
    }
}

/// Writes out everything queued, polled, now, and waits until the port has
/// sent it: before the kernel halts, resets the machine or switches it off
/// on purpose, when no interrupt will come to write it (console-fast-1) -
/// and what is still in the port's FIFO goes with the machine. The wait
/// has an end: a port that never empties must not keep the machine on.
#[allow(dead_code)] // the fault-test builds have no deliberate halt
pub fn drain() {
    let mut log = QUEUE.lock();
    log.let_go();
    flush(&mut log, usize::MAX);
    // 32 bytes at 115200 baud are 3 ms; a look at a port's register is at
    // least 100 ns on a real machine, a microsecond or two on a virtual one.
    for _ in 0..100_000 {
        if crate::arch::console_empty() {
            break;
        }
        core::hint::spin_loop();
    }
}

/// A message of the kernel's that has to wait: its pieces go where a
/// program's would.
struct Held<'a> {
    log: &'a mut Log,
    now: u64,
}

impl Write for Held<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.log.write(Writer::Kernel, text.as_bytes(), self.now);
        crate::logtap::piece(Writer::Kernel, text.as_bytes());
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        crate::netcons::log(text.as_bytes());
        Ok(())
    }
}

/// Queues what the program `pid` printed for the log. Never waits: if
/// there is no room the message is dropped, and counted.
pub fn write_later(pid: u64, bytes: &[u8]) {
    let mut log = QUEUE.lock();
    log.write(Writer::Program(pid), bytes, crate::interrupts::ticks());
    kick(&mut log);
    drop(log);
    crate::logtap::piece(Writer::Program(pid), bytes);
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    crate::netcons::log(bytes);
}

/// Where the port asks for bytes (K22): its transmit interrupt on while
/// anything waits. The lock is held, so the interrupt - on this CPU or
/// another - finds the queue as it is now.
fn kick(log: &mut Log) {
    if RESTING.load(Ordering::Relaxed) {
        return;
    }
    if BY_INTERRUPT.load(Ordering::Relaxed) && !log.queue().is_empty() && !TRANSMIT_ON.load(Ordering::Relaxed) {
        transmit(true);
    }
}

/// From the port's transmit interrupt (the PC's COM1, K22): its FIFO is
/// empty. The next bytes go in; with none left, the interrupt goes off,
/// until `write_later` has more.
pub fn transmit_ready() {
    let began = crate::clock::monotonic();
    let mut log = QUEUE.lock();
    fill_port(&mut log);
    let took = crate::clock::monotonic().saturating_sub(began);
    if SPENT_NS.fetch_add(took, Ordering::Relaxed) + took >= SHARE_NS && !log.queue().is_empty() {
        RESTING.store(true, Ordering::Relaxed);
        transmit(false);
    }
}

/// `transmit_ready`'s work, the lock held.
fn fill_port(log: &mut Log) {
    TRANSMIT_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    // The FIFO has bytes still - the kernel's own message was being
    // written by polling, or two asks crossed - and more would overrun
    // it. Nothing is written; but the interrupt is turned off and on,
    // which drops the line, so that the FIFO's emptying raises it
    // again: a new edge. Left as it was, the line stayed up and no edge
    // came again (bug 3).
    if !crate::arch::console_room() {
        transmit(false);
        transmit(true);
        return;
    }
    let queue = log.queue();
    let taken = crate::arch::console_fill(|| {
        let mut byte = [0u8];
        (queue.pop(&mut byte) == 1).then_some(byte[0])
    });
    TRANSMITTED.fetch_add(taken as u64, Ordering::Relaxed);
    if log.queue().is_empty() {
        transmit(false);
        // What a flood dropped, said once the queue is empty, as `flush`
        // says it.
        flush(log, 0);
    }
}

/// The transmit interrupt is routed (the PC's COM1, by `platform`):
/// from now on it writes programs' output.
pub fn transmit_by_interrupt() {
    BY_INTERRUPT.store(true, Ordering::Relaxed);
    kick(&mut QUEUE.lock());
}

/// Whether the port's transmit interrupt writes programs' output.
pub fn by_interrupt() -> bool {
    BY_INTERRUPT.load(Ordering::Relaxed)
}

/// The transmit interrupts taken so far, the bytes they wrote, and how
/// many times a tick had to ask again for a lost one.
pub fn transmit_counts() -> (u64, u64, u64) {
    (
        TRANSMIT_INTERRUPTS.load(Ordering::Relaxed),
        TRANSMITTED.load(Ordering::Relaxed),
        ASKED_AGAIN.load(Ordering::Relaxed),
    )
}

/// Writes a little of what is queued; false if there was nothing. For
/// the idle loop, which calls it until then. Not when the port's
/// interrupt writes (K22): the idle loop would only wait on the line,
/// byte by byte, for what the interrupt writes without waiting. But it
/// asks the port again if bytes wait and the transmitter is empty: the
/// CPU is about to halt, and an idle CPU has no tick to do it (K72) -
/// a lost interrupt would leave the queue standing until something
/// else woke it (bug 3).
pub fn write_queued() -> bool {
    if BY_INTERRUPT.load(Ordering::Relaxed) {
        let mut log = QUEUE.lock();
        if RESTING.load(Ordering::Relaxed) {
            // The CPU that takes the interrupt has nothing else to do:
            // the port may have all of it.
            if crate::arch::cpu() == 0 {
                rested();
                kick(&mut log);
            }
            return false;
        }
        if !log.queue().is_empty() && crate::arch::console_empty() {
            ask_again();
        }
        return false;
    }
    flush(&mut QUEUE.lock(), CHUNK)
}

/// The transmit interrupt off and on: a 16550 with its transmitter empty
/// raises it again - a new edge on ISA IRQ 4. The lock is held by the
/// caller. A second interrupt, if one was coming anyway, finds the FIFO
/// as it is and writes only into an empty one (`transmit_ready`).
fn ask_again() {
    ASKED_AGAIN.fetch_add(1, Ordering::Relaxed);
    transmit(false);
    transmit(true);
}

/// Writes a little of what is queued, from the timer interrupt: what
/// keeps programs' output moving on a machine that is never idle.
/// And what lets go of text that has waited long enough for somebody
/// else's line to end.
pub fn write_on_tick() {
    let mut log = QUEUE.lock();
    rested();
    log.tick(crate::interrupts::ticks());
    // Text held behind a line, let go now, is the port's to ask for too.
    kick(&mut log);
    if BY_INTERRUPT.load(Ordering::Relaxed) {
        // The port asks for bytes itself. But its interrupt is an edge
        // (ISA IRQ 4): one lost - its edge come while the line was
        // masked, say - and nothing would ask again. The transmitter
        // empty with bytes waiting, at a tick, is that: turning the
        // interrupt off and on makes the 16550 raise it again.
        // And none taken since the last tick: one may be on its way.
        let taken = TRANSMIT_INTERRUPTS.load(Ordering::Relaxed);
        let quiet = LAST_SEEN.swap(taken, Ordering::Relaxed) == taken;
        if quiet && !log.queue().is_empty() && crate::arch::console_empty() {
            ask_again();
        }
        return;
    }
    if !flush(&mut log, TICK_CHUNK) {
        return;
    }
    let mut more = 0;
    while more < TICK_MORE && crate::arch::console_empty() && flush(&mut log, CHUNK) {
        more += CHUNK;
    }
}

/// Frees the console lock, for a panic or fatal exception that must be
/// reported even if it struck while something was printing.
///
/// # Safety
/// Only on the way to halting: whoever held the lock never runs again.
pub unsafe fn break_lock() {
    // With several CPUs the lock may be held by another one, which is
    // alive and about to let go: give it a moment, so that its line and
    // the report do not come out letter by letter through each other.
    // If the holder is this CPU - the fault struck while it was
    // printing - nobody will ever let go, and the wait runs out.
    for _ in 0..2_000_000 {
        if !QUEUE.is_locked() {
            break;
        }
        core::hint::spin_loop();
    }
    if QUEUE.is_locked() {
        QUEUE.force_unlock();
    }
    STOPPING.store(true, Ordering::Relaxed);
    // The kernel is stopping: what it says now goes on the screen too.
    #[cfg(target_arch = "x86_64")]
    crate::lastwords::begin();
}

/// Writes `text` straight to the port, polled, holding the console's
/// lock so that nothing else is written meanwhile: the path a panic's
/// words take, timed by the console selftest (console-fast-1).
pub fn write_polled(text: &str) {
    let _log = QUEUE.lock();
    crate::arch::console_write(text);
}

/// Like `print!`, for the kernel.
#[allow(unused_macros)] // part of the console's interface; not every build uses it
macro_rules! kprint {
    ($($arg:tt)*) => {
        $crate::console::print(format_args!($($arg)*))
    };
}

/// Like `println!`, for the kernel.
///
/// `#[macro_use]` on `mod console` in main.rs makes both macros usable by
/// name in every module declared after it.
macro_rules! kprintln {
    () => {
        $crate::console::print(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::console::print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
