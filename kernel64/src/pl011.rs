//! The PL011 serial port's interrupts (K22): the arithmetic, tested on
//! the host. The registers are written in `arch/aarch64/pl011.rs`.
//!
//! The PL011 has one interrupt line for everything. On AArch64 the
//! kernel takes it: its transmit half writes the log, as COM1's
//! interrupt does on the PC, and its receive half is the `serial`
//! driver's, a program. When the port says bytes have arrived, the
//! kernel switches receiving off at the port (its interrupt mask,
//! IMSC) and tells the driver, which reads them; when the driver waits
//! again, receiving is switched back on. The line itself, at the
//! interrupt controller, stays on throughout - the transmit half needs
//! it.
//!
//! So IMSC has two users, and only the kernel writes it: one value,
//! kept here, changed under one lock (read, change one half, write),
//! so that switching one half never undoes the other.

/// IMSC, RIS, MIS and ICR's bits: a byte received (the receive queue
/// at its trigger level); bytes waited in it a while (receive timeout);
/// room to send (the transmit queue at or below its trigger level).
pub const RECEIVED: u32 = 1 << 4;
pub const TRANSMIT: u32 = 1 << 5;
pub const RECEIVE_TIMEOUT: u32 = 1 << 6;
/// Both of the driver's.
pub const RECEIVING: u32 = RECEIVED | RECEIVE_TIMEOUT;

/// IFLS: the receive trigger at half the queue (16 of 32, what the
/// port starts with), the transmit trigger at an eighth: the transmit
/// interrupt comes with at most 4 bytes still queued, so at least
/// `TRANSMIT_ROOM` may be written without looking.
pub const LEVELS: u32 = 0b010 << 3;
pub const TRANSMIT_ROOM: usize = 32 - 4;

/// The interrupt mask, as the kernel last wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mask(u32);

impl Mask {
    /// Everything off: what `init` writes.
    pub const fn new() -> Mask {
        Mask(0)
    }

    pub fn value(self) -> u32 {
        self.0
    }

    /// The transmit half on or off; the receive half kept. The value
    /// to write.
    pub fn transmit(&mut self, on: bool) -> u32 {
        self.set(TRANSMIT, on)
    }

    /// The receive half on or off - off when the port has told the
    /// driver, on when the driver waits again; the transmit half kept.
    pub fn receive(&mut self, on: bool) -> u32 {
        self.set(RECEIVING, on)
    }

    fn set(&mut self, bits: u32, on: bool) -> u32 {
        self.0 = if on { self.0 | bits } else { self.0 & !bits };
        self.0
    }
}

/// What an interrupt from the port is, from MIS (the masked status).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cause {
    /// Room to send: the log's next bytes.
    pub transmit: bool,
    /// Bytes have arrived: the driver's.
    pub receive: bool,
    /// Anything else (line errors, modem lines): never let in, so
    /// never expected; cleared if seen.
    pub other: u32,
}

pub fn cause(mis: u32) -> Cause {
    Cause { transmit: mis & TRANSMIT != 0, receive: mis & RECEIVING != 0, other: mis & !(TRANSMIT | RECEIVING) & 0x7FF }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_half_of_the_mask_never_undoes_the_other() {
        let mut mask = Mask::new();
        assert_eq!(mask.receive(true), RECEIVING);
        assert_eq!(mask.transmit(true), RECEIVING | TRANSMIT);
        assert_eq!(mask.receive(false), TRANSMIT, "receiving off keeps transmitting");
        assert_eq!(mask.transmit(false), 0);
        assert_eq!(mask.transmit(true), TRANSMIT);
        assert_eq!(mask.receive(true), RECEIVING | TRANSMIT);
        assert_eq!(mask.transmit(false), RECEIVING, "transmitting off keeps receiving");
        // Twice is once.
        assert_eq!(mask.receive(true), RECEIVING);
        assert_eq!(mask.transmit(false), RECEIVING);
    }

    /// The driver's life, as the kernel sees it: bytes arrive and the
    /// receive half goes off; the driver ends (a crash, or killed)
    /// before it waits again, so it stays off - the port keeps what
    /// arrives, nothing interrupts for nobody; the next driver's first
    /// wait (the line's rearm) puts it on again. The log goes on
    /// throughout.
    #[test]
    fn a_driver_that_ends_leaves_receiving_off_until_the_next_one_waits() {
        let mut mask = Mask::new();
        mask.transmit(true);
        // The first driver waits: on.
        mask.receive(true);
        // Bytes: off, and the driver told.
        let interrupt = cause(RECEIVED | TRANSMIT);
        assert!(interrupt.receive && interrupt.transmit && interrupt.other == 0);
        assert_eq!(mask.receive(false), TRANSMIT);
        // The driver ends here. The log's queue empties meanwhile, and
        // fills again: the receive half is untouched by it.
        assert_eq!(mask.transmit(false), 0);
        assert_eq!(mask.transmit(true), TRANSMIT);
        assert_eq!(mask.value() & RECEIVING, 0, "nobody to tell: receiving stays off");
        // init starts it again; its first wait.
        assert_eq!(mask.receive(true), RECEIVING | TRANSMIT);
    }

    #[test]
    fn an_interrupt_is_sorted_by_its_masked_status() {
        assert_eq!(cause(0), Cause { transmit: false, receive: false, other: 0 });
        assert_eq!(cause(RECEIVE_TIMEOUT), Cause { transmit: false, receive: true, other: 0 });
        assert_eq!(cause(TRANSMIT), Cause { transmit: true, receive: false, other: 0 });
        // A framing error (bit 7), and bits past the 11 the port has.
        assert_eq!(cause(1 << 7 | 1 << 20 | RECEIVED), Cause { transmit: false, receive: true, other: 1 << 7 });
        // The transmit trigger leaves room for at least 14 lines' ends.
        assert!(TRANSMIT_ROOM >= 2 * 14);
        assert_eq!(LEVELS & 0b111, 0, "transmit at an eighth");
    }
}
