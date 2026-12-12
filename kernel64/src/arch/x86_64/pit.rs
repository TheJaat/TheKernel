//! The PIT (8253/8254 Programmable Interval Timer) - only as a ruler.
//!
//! The local APIC timer counts at the CPU's bus clock, which differs
//! from machine to machine and is not reported anywhere reliable. The
//! PIT's input clock is the same on every PC since 1981: 1,193,182 Hz.
//! So: start both, wait for the PIT to measure off 10 ms, and see how
//! far the APIC timer (and the TSC) got. That gives their frequencies.
//!
//! Channel 2 is used because its output can be read back through port
//! 0x61 (it was the PC speaker's tone generator) - so this needs no
//! interrupt, and works before interrupts are set up.

use super::port::{inb, outb};

pub const FREQUENCY: u64 = 1_193_182;

const CHANNEL_2: u16 = 0x42;
const COMMAND: u16 = 0x43;
const SPEAKER: u16 = 0x61; // bit 0: channel 2 gate; bit 1: speaker on; bit 5: channel 2 output

/// Sets channel 2 up for a window of `microseconds` - mode 0 ("interrupt
/// on terminal count": its output goes high when the count reaches 0),
/// binary - all but the count's high byte and the gate (tsc-3): the
/// caller writes those with `begin`, reading the TSC right around it.
/// Where the window starts depends on who the PIT is: a real one counts
/// from the gate's rise; KVM's (`i8254.c`, mode 0) ignores the gate and
/// counts from the count's load - the high byte. Both happen inside
/// `begin`, so a stop of this vCPU anywhere there shows in the time it
/// took, whichever PIT it is. Returns the count, and port 0x61's value
/// with the gate down, for `begin`.
///
/// # Safety
/// Interrupts disabled; uses PIT channel 2 and port 0x61.
pub unsafe fn prepare(microseconds: u64) -> (u16, u8) {
    let count = (FREQUENCY * microseconds / 1_000_000).min(0xFFFF) as u16;
    let control = inb(SPEAKER) & !0b11;
    outb(SPEAKER, control);
    outb(COMMAND, 0b1011_0000);
    outb(CHANNEL_2, count as u8);
    (count, control)
}

/// The count's high byte, then the gate raised: the window starts.
///
/// # Safety
/// After `prepare`, with its answer.
pub unsafe fn begin(count: u16, control: u8) {
    outb(CHANNEL_2, (count >> 8) as u8);
    outb(SPEAKER, control | 1);
}

/// Waits for channel 2's output to go high (tsc-3), reading the TSC
/// around every look at it,
/// and returns the TSC just after the look that saw it high, the time
/// between that look and the one before (the end fell somewhere in it),
/// the shortest time between two looks (what one look costs when nothing
/// comes between), and the longest (a stop of the vCPU, if there was one).
///
/// # Safety
/// After `begin`; port 0x61 is only read.
pub unsafe fn wait_timed(tsc: impl Fn() -> u64) -> (u64, u64, u64, u64) {
    let mut before = tsc();
    let (mut usual, mut longest) = (u64::MAX, 0);
    loop {
        let high = inb(SPEAKER) & 0x20 != 0;
        let now = tsc();
        let gap = now - before;
        usual = usual.min(gap);
        longest = longest.max(gap);
        if high {
            return (now, gap, usual, longest);
        }
        before = now;
    }
}

