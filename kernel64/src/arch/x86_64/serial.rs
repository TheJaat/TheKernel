//! COM1, the first serial port - a 16550-compatible UART at port 0x3F8.
//!
//! The simplest output device there is, and the most useful one this
//! early: QEMU (`-serial stdio`), VMware and VirtualBox can all connect
//! it to a terminal or a file, so the kernel can talk before it can draw.

use super::port::{inb, outb};

const COM1: u16 = 0x3F8;

// Registers, as offsets from the base port.
const DATA: u16 = 0; // send/receive; divisor low byte while DLAB is set
const INTERRUPTS: u16 = 1; // interrupt enable; divisor high byte while DLAB is set
const FIFO: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

const LINE_STATUS_TX_EMPTY: u8 = 0x20;
/// The interrupt-enable bit for "the transmitter has room" (K22).
const INTERRUPT_TX_EMPTY: u8 = 0x02;
/// The transmit FIFO of a 16550A: 16 bytes, all free when LINE_STATUS
/// says the transmitter is empty (in FIFO mode the bit means the FIFO).
pub const FIFO_SIZE: usize = 16;

/// 115200 baud, 8 data bits, no parity, one stop bit ("8N1").
pub fn init() {
    // SAFETY: COM1 is a standard, well-known device; these are its
    // documented setup steps and touch nothing else.
    unsafe {
        outb(COM1 + INTERRUPTS, 0x00); // no interrupts: we poll
        outb(COM1 + LINE_CONTROL, 0x80); // DLAB on, to set the divisor
        outb(COM1 + DATA, 0x01); // divisor 1 = 115200 baud (low byte)
        outb(COM1 + INTERRUPTS, 0x00); //                    (high byte)
        outb(COM1 + LINE_CONTROL, 0x03); // DLAB off; 8N1
        outb(COM1 + FIFO, 0xC7); // enable and clear FIFOs
        outb(COM1 + MODEM_CONTROL, 0x0B); // DTR, RTS, OUT2
    }
}

/// Waits for the transmit FIFO to be empty, then puts `bytes` (at most
/// FIFO_SIZE) in. Polled: the kernel's messages before the transmit
/// interrupt is routed, and its last words, go this way.
fn write_fifo(bytes: &[u8]) {
    // SAFETY: as for init - reading the status and writing the data
    // register are the UART's normal operation.
    unsafe {
        // Wait until the FIFO is empty: then FIFO_SIZE bytes fit. With
        // no UART present the port reads 0xFF, so this falls straight
        // through rather than hanging a machine without a serial port.
        while inb(COM1 + LINE_STATUS) & LINE_STATUS_TX_EMPTY == 0 {
            core::hint::spin_loop();
        }
    }
    fill(bytes);
}

/// Whether the transmit FIFO is empty: FIFO_SIZE bytes may be written
/// without waiting.
pub fn transmit_empty() -> bool {
    // SAFETY: reading the line status has no effect but the answer.
    unsafe { inb(COM1 + LINE_STATUS) & LINE_STATUS_TX_EMPTY != 0 }
}

/// The transmit interrupt on or off (K22): when on, the port interrupts
/// (ISA IRQ 4) whenever its transmit FIFO is empty - at once, if it is
/// empty already.
pub fn transmit_interrupt(on: bool) {
    // SAFETY: the interrupt-enable register; receiving interrupts stay
    // off (nothing reads COM1 on the PC).
    unsafe { outb(COM1 + INTERRUPTS, if on { INTERRUPT_TX_EMPTY } else { 0 }) }
}

/// Writes `bytes` (at most FIFO_SIZE, "\n" already made "\r\n") into
/// an empty transmit FIFO, without waiting.
///
/// One `out` each. A `rep outsb` was tried (console-fast-1): under KVM it
/// is no cheaper - KVM and QEMU still take the string a byte at a time,
/// ~14 us a byte here, the same as a status read and an `out`.
pub fn fill(bytes: &[u8]) {
    debug_assert!(bytes.len() <= FIFO_SIZE);
    for &byte in bytes {
        // SAFETY: the data register; the FIFO has room for all of them.
        unsafe { outb(COM1 + DATA, byte) }
    }
}

/// Writes `bytes`, polled, a FIFO at a time ("\n" made "\r\n": terminals
/// expect it; Rust strings use "\n").
pub fn write_bytes(bytes: &[u8]) {
    let mut out = [0u8; FIFO_SIZE];
    let mut n = 0;
    for &byte in bytes {
        let need = if byte == b'\n' { 2 } else { 1 };
        if n + need > FIFO_SIZE {
            write_fifo(&out[..n]);
            n = 0;
        }
        if byte == b'\n' {
            out[n] = b'\r';
            n += 1;
        }
        out[n] = byte;
        n += 1;
    }
    write_fifo(&out[..n]);
}
