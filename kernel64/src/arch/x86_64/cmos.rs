//! The PC's real-time clock, in the "CMOS" chip: the date, read once
//! at boot (rtc.rs turns it into seconds).
//!
//! Its registers are reached through two I/O ports: write a register's
//! number to 0x70, then read its value from 0x71. Once a second the
//! chip spends about two milliseconds moving its registers on, and a
//! read in that time can see half of the change - 23:59:59 becoming
//! 00:00:00 read as 00:59:59. Status A's top bit says an update is
//! coming; and to be sure, the registers are read until two reads in
//! a row agree.

use super::port::{inb, outb};
use kernel64::rtc::CmosRegisters;

const SELECT: u16 = 0x70;
const DATA: u16 = 0x71;

const STATUS_A: u8 = 0x0A;
const STATUS_B: u8 = 0x0B;
/// Status A: the chip is about to update its registers.
const UPDATING: u8 = 0x80;

fn read(register: u8) -> u8 {
    // SAFETY: the CMOS chip's ports, on every PC; selecting a register
    // and reading it changes nothing. Called at boot, before anything
    // else uses them, with interrupts off - nothing can select another
    // register in between.
    unsafe {
        outb(SELECT, register);
        inb(DATA)
    }
}

fn read_all() -> CmosRegisters {
    // Wait out an update (at most ~2 ms, once a second); give up after
    // a million reads, which only a machine with no chip at all would
    // reach - its port reads 0xFF.
    for _ in 0..1_000_000 {
        if read(STATUS_A) & UPDATING == 0 {
            break;
        }
    }
    CmosRegisters {
        second: read(0x00),
        minute: read(0x02),
        hour: read(0x04),
        day: read(0x07),
        month: read(0x08),
        year: read(0x09),
        status_b: read(STATUS_B),
    }
}

fn write(register: u8, value: u8) {
    // SAFETY: the CMOS chip's ports; called by `set` alone, with
    // interrupts off.
    unsafe {
        outb(SELECT, register);
        outb(DATA, value);
    }
}

/// Status B: the chip stops moving its registers on while the date is
/// written.
const SET: u8 = 0x80;

/// Sets the clock to `seconds` since 1970 (K156), in whatever format it
/// keeps (status B); then reads it back: what it now says, or None.
pub fn set(seconds: u64) -> Option<u64> {
    let were_enabled = super::disable_interrupts();
    let status_b = read(STATUS_B);
    let date = kernel64::rtc::Date::from_unix_seconds(seconds);
    let written = CmosRegisters::from_date(&date, status_b & !SET).map(|registers| {
        write(STATUS_B, status_b | SET);
        write(0x00, registers.second);
        write(0x02, registers.minute);
        write(0x04, registers.hour);
        write(0x07, registers.day);
        write(0x08, registers.month);
        write(0x09, registers.year);
        write(STATUS_B, status_b & !SET);
    });
    super::restore_interrupts(were_enabled);
    written.and_then(|()| self::seconds())
}

/// Seconds since 1970 the clock says, or None if what it says is not a
/// date.
pub fn seconds() -> Option<u64> {
    let mut last = read_all();
    for _ in 0..10 {
        let now = read_all();
        if now == last {
            return now.date().unix_seconds();
        }
        last = now;
    }
    None
}

/// The seconds register, as it is (tsc-2) - no waiting for an update to
/// end: what changes is all that is looked at.
fn second() -> u8 {
    let were_enabled = super::disable_interrupts();
    let second = read(0x00);
    super::restore_interrupts(were_enabled);
    second
}

/// The next edge of the CMOS clock's seconds, as the time-stamp counter
/// sees it (tsc-2), looking from `from` (a counter value at most a
/// second before the edge, `hz` its rate as known) for at most `look`
/// counts. Reads the seconds register back to back, the counter around
/// every read: the change came between the last read of the old second
/// and the first of the new. None if no edge came, or if something - an
/// interrupt, the host - came between two reads for longer than `worst`
/// counts, which would blur the edge.
pub fn second_edge(look: u64, worst: u64) -> Option<kernel64::tscrate::Edge> {
    let tsc = super::tsc;
    let end = tsc().saturating_add(look);
    let mut low = tsc();
    let was = second();
    loop {
        let before = tsc();
        let now = second();
        let after = tsc();
        if now != was {
            return (after - low <= worst).then_some(kernel64::tscrate::Edge { low, high: after });
        }
        if after > end {
            return None;
        }
        low = before;
    }
}

/// Looks at the seconds register once a tick, for at most `ticks` ticks
/// (tsc-2), asleep between: the counter just after it changed - within a
/// tick of the edge - or None.
pub fn second_changed_within(ticks: u64) -> Option<u64> {
    let was = second();
    for _ in 0..ticks {
        crate::threads::sleep(1);
        if second() != was {
            return Some(super::tsc());
        }
    }
    None
}
