//! Malta's i8259 pair (k173-4): the PIIX4's interrupt controllers, the
//! PC's, whose output reaches the CPU as IP2. The kernel polls them
//! (OCW3) for the line asking, instead of taking a vector: there is no
//! acknowledge cycle on a MIPS core. What is written and read is
//! kernel64::mips64::i8259's, host-tested; here only the port accesses.
//!
//! A device line is masked when it fires and unmasked when its driver
//! waits (`rearm`), as the other CPUs' wired lines (arch::irq). The pair
//! is edge-triggered (the ELCR at reset): an edge that comes while the
//! line is masked is kept in the request register and asks once it is
//! unmasked, so nothing is lost between the driver's last read and its
//! wait. The PCI pins' IRQ 10 and 11 are level-triggered (k173-6,
//! pci.rs): a pin still up when its line is unmasked asks again.

use kernel64::mips64::i8259::{end_of, mask_bytes, polled, setup, with_line, ALL_MASKED, CASCADE, END_OF_INTERRUPT, MASTER_COMMAND, MASTER_DATA, POLL, SLAVE_COMMAND, SLAVE_DATA};
use kernel64::mips64::{ISA_IO, UNCACHED_WINDOW};

use crate::irqlock::IrqLock;

/// The 16 mask bits as last written, master's low.
static MASK: IrqLock<u16> = IrqLock::new(ALL_MASKED);

fn port(port: u64) -> *mut u8 {
    (UNCACHED_WINDOW + ISA_IO + port) as *mut u8
}

fn write(at: u64, value: u8) {
    // SAFETY: one of the i8259 pair's four ports, through Malta's ISA
    // window, uncached; the kernel is their only user.
    unsafe { port(at).write_volatile(value) };
}

fn read(at: u64) -> u8 {
    // SAFETY: as `write`.
    unsafe { port(at).read_volatile() }
}

/// Sets the pair up, every line masked but the cascade.
pub fn init() {
    let mut mask = MASK.lock();
    for (at, value) in setup() {
        write(at, value);
    }
    *mask = ALL_MASKED;
}

/// Lets `line` through (`on`) or masks it.
pub fn set(line: u8, on: bool) {
    let mut mask = MASK.lock();
    let new = with_line(*mask, line, on);
    let (master, slave) = mask_bytes(new);
    if new as u8 != *mask as u8 {
        write(MASTER_DATA, master);
    }
    if new >> 8 != *mask >> 8 {
        write(SLAVE_DATA, slave);
    }
    *mask = new;
}

/// The next line asking, acknowledged; masked before its end of
/// interrupt, so that a level that stays up does not ask again until
/// its driver has looked. None when none asks (or only a spurious one,
/// gone before the poll).
pub fn next() -> Option<u8> {
    write(MASTER_COMMAND, POLL);
    let mut line = polled(read(MASTER_COMMAND))?;
    if line == CASCADE {
        write(SLAVE_COMMAND, POLL);
        match polled(read(SLAVE_COMMAND)) {
            Some(slave) => line = 8 + slave,
            None => {
                // The slave's request went away: the master's cascade
                // acknowledged, nothing to hand on.
                write(MASTER_COMMAND, END_OF_INTERRUPT);
                return None;
            }
        }
    }
    set(line, false);
    for command in end_of(line).into_iter().flatten() {
        write(command, END_OF_INTERRUPT);
    }
    Some(line)
}
