//! A 16550-compatible serial port (QEMU `virt`'s "ns16550a"): the
//! kernel's console, written to as on a PC's COM1, but through memory
//! instead of I/O ports - one byte a register.
//!
//! The firmware has already set the speed (it wrote its own banner
//! there), so the kernel only writes, waiting for room each time.
//! Where the tree names no such port, the console goes through the
//! firmware instead (`sbi::putchar`).

use core::sync::atomic::{AtomicUsize, Ordering};

/// Where the registers are mapped; 0 until `init`, and while it is 0
/// every byte goes to the firmware.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The registers used: transmit (offset 0) and line status (5).
const TRANSMIT: usize = 0;
const LINE_STATUS: usize = 5;
/// Line status: room in the transmit queue; and everything sent.
const TRANSMIT_EMPTY: u8 = 1 << 5;
const SENT: u8 = 1 << 6;

/// # Safety
/// `registers` must be a 16550's, mapped as device memory.
pub unsafe fn init(registers: *mut u8) {
    BASE.store(registers as usize, Ordering::Relaxed);
}

fn status(base: usize) -> u8 {
    // SAFETY: the port's line status register, mapped by `init`'s caller;
    // reading it changes nothing.
    unsafe { ((base + LINE_STATUS) as *const u8).read_volatile() }
}

pub fn write_bytes(bytes: &[u8]) {
    let base = BASE.load(Ordering::Relaxed);
    for &byte in bytes {
        if byte == b'\n' {
            put(base, b'\r');
        }
        put(base, byte);
    }
}

fn put(base: usize, byte: u8) {
    if base == 0 {
        super::sbi::putchar(byte);
        return;
    }
    while status(base) & TRANSMIT_EMPTY == 0 {
        core::hint::spin_loop();
    }
    // SAFETY: the transmit register, with room in its queue.
    unsafe { ((base + TRANSMIT) as *mut u8).write_volatile(byte) };
}

/// Whether everything written has gone out.
pub fn transmit_empty() -> bool {
    let base = BASE.load(Ordering::Relaxed);
    base == 0 || status(base) & SENT != 0
}
