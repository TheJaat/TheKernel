//! The serial port: an Arm PL011 UART.
//!
//! The PL011 is the serial port Arm designed and nearly every AArch64
//! board has (QEMU's virt machine, the Raspberry Pi, most servers). A
//! PC's serial port is reached through I/O ports - a second, small
//! address space with its own instructions, `in` and `out`. AArch64
//! has no such thing: a device's registers are at memory addresses,
//! and are read and written like memory. That is "memory-mapped I/O".
//!
//! "Like memory" with one difference: these are not variables. Writing
//! the data register sends a byte each time; reading the flag register
//! gives a new answer each time. `read_volatile` and `write_volatile`
//! tell the compiler exactly that - do every one of these accesses, in
//! this order, and do not reason about what the "value" must be.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::irqlock::IrqLock;
use kernel64::pl011::{Mask, LEVELS, TRANSMIT_ROOM};

// Registers, as byte offsets from the device's base address.
const DATA: usize = 0x00;
const FLAGS: usize = 0x18;
const BAUD_INTEGER: usize = 0x24;
const BAUD_FRACTION: usize = 0x28;
const LINE_CONTROL: usize = 0x2C;
const CONTROL: usize = 0x30;
const LEVEL_SELECT: usize = 0x34;
const INTERRUPT_MASK: usize = 0x38;
const MASKED_STATUS: usize = 0x40;
const INTERRUPT_CLEAR: usize = 0x44;

/// Flag: the transmit queue is full; a byte written now would be lost.
const TRANSMIT_FULL: u32 = 1 << 5;
/// Flag: a byte is still on its way out.
const BUSY: u32 = 1 << 3;
/// Flag: the transmit queue (32 bytes) is empty.
const TRANSMIT_EMPTY: u32 = 1 << 7;

/// Where the registers are, as the kernel sees them; 0 until `init`.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// The interrupt mask (IMSC), as last written (K22). Only the kernel
/// writes it, and only here, under this lock: a half switched on or off
/// is read, changed and written whole, so the transmit half (the log)
/// and the receive half (the `serial` driver's) never undo each other.
static MASK: IrqLock<Mask> = IrqLock::new(Mask::new());

/// The port's interrupt, in the GIC's numbering, once the kernel has
/// taken it (`take_line`); 0 before.
static LINE: AtomicU32 = AtomicU32::new(0);

fn read(register: usize) -> u32 {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: `init` was given the mapped address of a PL011, whose
    // registers are 32 bits wide at these offsets.
    unsafe { ((base + register) as *const u32).read_volatile() }
}

fn write(register: usize, value: u32) {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: as for `read`.
    unsafe { ((base + register) as *mut u32).write_volatile(value) }
}

/// Sets the port up: 115200 baud, 8 data bits, no parity, one stop bit,
/// no interrupts - the same line as COM1 on the PC.
///
/// `clock_hz` is the clock the device counts from; the baud rate is
/// that clock divided by 16 times a divisor, and the divisor has a
/// whole part and a part in 64ths.
///
/// # Safety
/// `registers` must be the mapped address of a PL011, and nothing else
/// may be using it.
pub unsafe fn init(registers: *mut u8, clock_hz: u32) {
    BASE.store(registers as usize, Ordering::Relaxed);

    // Let a byte the loader was sending finish, then switch off: the
    // manual says not to change the line settings while it is running.
    while read(FLAGS) & BUSY != 0 {
        core::hint::spin_loop();
    }
    write(CONTROL, 0);

    // The divisor times 64, rounded: clock * 64 / (16 * baud).
    let divisor_64ths = (clock_hz * 4 + 115_200 / 2) / 115_200;
    write(BAUD_INTEGER, divisor_64ths >> 6);
    write(BAUD_FRACTION, divisor_64ths & 0x3F);
    write(LINE_CONTROL, 0b11 << 5 | 1 << 4); // 8 bits; queues on
    // The transmit interrupt with at most 4 bytes still queued (K22).
    write(LEVEL_SELECT, LEVELS);
    write(INTERRUPT_MASK, Mask::new().value());
    write(INTERRUPT_CLEAR, 0x7FF);
    write(CONTROL, 1 | 1 << 8 | 1 << 9); // on; transmit; receive
}

fn write_byte(byte: u8) {
    while read(FLAGS) & TRANSMIT_FULL != 0 {
        core::hint::spin_loop();
    }
    write(DATA, u32::from(byte));
}

/// Whether the transmit queue is empty: 32 bytes may be written
/// without waiting (K22). False before `init`.
pub fn transmit_empty() -> bool {
    BASE.load(Ordering::Relaxed) != 0 && read(FLAGS) & TRANSMIT_EMPTY != 0
}

pub fn write_bytes(bytes: &[u8]) {
    if BASE.load(Ordering::Relaxed) == 0 {
        return; // nowhere to write yet
    }
    for &byte in bytes {
        // Terminals expect "\r\n"; Rust strings use "\n".
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
}

/// The port's interrupt is the kernel's from now on (K22): `line`, the
/// GIC's number. Nothing is let in yet - the transmit half when the log
/// has bytes (`transmit_interrupt`), the receive half when the `serial`
/// driver first waits (`receive_interrupt`).
pub fn take_line(line: u32) {
    LINE.store(line, Ordering::Relaxed);
}

/// The port's interrupt, if the kernel took it.
pub fn line() -> Option<u32> {
    Some(LINE.load(Ordering::Relaxed)).filter(|&line| line != 0)
}

fn change_mask(change: impl FnOnce(&mut Mask) -> u32) {
    let mut mask = MASK.lock();
    let value = change(&mut mask);
    write(INTERRUPT_MASK, value);
}

/// The transmit half of the mask: on while the log has bytes queued.
/// Switched on with room in the port, it interrupts at once: the
/// transmit status stays raised while the queue is at or below its
/// trigger, until bytes are written past it.
pub fn transmit_interrupt(on: bool) {
    if BASE.load(Ordering::Relaxed) != 0 {
        change_mask(|mask| mask.transmit(on));
    }
}

/// The receive half of the mask: off when the driver has been told,
/// on when it waits again (the line's rearm).
pub fn receive_interrupt(on: bool) {
    if BASE.load(Ordering::Relaxed) != 0 {
        change_mask(|mask| mask.receive(on));
    }
}

/// Whether the transmit interrupt's room is there: at most 4 bytes
/// queued (the raw status, whether or not let in).
pub fn transmit_room() -> bool {
    const RAW_STATUS: usize = 0x3C;
    BASE.load(Ordering::Relaxed) != 0 && read(RAW_STATUS) & kernel64::pl011::TRANSMIT != 0
}

/// From the transmit interrupt: up to `TRANSMIT_ROOM` bytes, each "\n"
/// as "\r\n". A polled writer on another CPU (a panic's last words)
/// may be filling the queue too: each byte waits for room, which at
/// worst is one byte's time.
pub fn fill(mut next: impl FnMut() -> Option<u8>) -> usize {
    let (mut written, mut taken) = (0, 0);
    while written + 2 <= TRANSMIT_ROOM {
        let Some(byte) = next() else { break };
        taken += 1;
        if byte == b'\n' {
            write_byte(b'\r');
            written += 1;
        }
        write_byte(byte);
        written += 1;
    }
    taken
}

/// From the interrupt handler, for the port's line: the log's bytes,
/// and the driver told of what arrived - its receive half off first,
/// since the driver, a program, has not read them by the time this
/// returns. False if the driver has no line to be told on (`told`).
pub fn interrupt(told: impl FnOnce() -> bool) {
    let cause = kernel64::pl011::cause(read(MASKED_STATUS));
    if cause.other != 0 {
        write(INTERRUPT_CLEAR, cause.other);
    }
    if cause.receive {
        receive_interrupt(false);
        let _ = told();
    }
    if cause.transmit {
        crate::console::transmit_ready();
    }
}
