//! The console's input (k171-2): what is typed at the hypervisor's vty,
//! for init's terminal. Only the kernel can read it (H_GET_TERM_CHAR is
//! an hcall), so - as s390x's SCLP console (arch/s390x/sclp.rs) - the
//! kernel keeps the bytes in a ring and hands the serial driver a device
//! handle to read them through (abi::device::CONSOLE_READ), and a line
//! that fires when some come.
//!
//! Arrival is an interrupt: the vty's own source (its `interrupts`,
//! firmware.rs), turned on at the device by H_VIO_SIGNAL (where the
//! device has the signal: QEMU's vty has none, and pulses its source
//! whenever bytes arrive in an empty buffer) and at XICS by
//! RTAS's `ibm,set-xive` (this CPU's server, a priority every CPPR here
//! lets in) and `ibm,int-on`. Each time it fires, mod.rs's `external`
//! calls `interrupt`, which reads every byte waiting (16 a call) and
//! fires the line. If any of that is refused, the input is polled from
//! CPU 0's tick instead (`poll`), and the boot says so.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::ppc64::{hcall, term_bytes};

use super::hv;
use super::rtas::{self, Token};
use crate::irqlock::IrqLock;

/// The XICS priority the vty's source is given: any CPPR here (0xFF)
/// lets it in.
const PRIORITY: u32 = 5;

/// The input, kept until the serial driver reads it: 4 KiB. Bytes that
/// find it full are dropped, and counted.
struct Ring {
    bytes: [u8; 4096],
    start: usize,
    used: usize,
}

static RING: IrqLock<Ring> = IrqLock::new(Ring { bytes: [0; 4096], start: 0, used: 0 });
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The device line's number plus one (0 until `start_input`), and the line.
static LINE: AtomicUsize = AtomicUsize::new(0);
static LINE_HELD: IrqLock<Option<&'static crate::interrupts::InterruptLine>> = IrqLock::new(None);

/// The vty's XICS source while it interrupts (0: it does not).
static SOURCE: AtomicU32 = AtomicU32::new(0);
/// Polled from the tick instead.
static POLLED: AtomicBool = AtomicBool::new(false);
/// Times its interrupt was taken.
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// How the input arrives, for the boot's line.
pub enum How {
    Interrupt(u32),
    Polled(&'static str),
}

/// The input from now on: a device line, fired when bytes come, and
/// the vty's interrupt turned on (or polling). None if no line is left.
pub fn start_input() -> Option<(&'static crate::interrupts::InterruptLine, How)> {
    let (n, line) = crate::interrupts::allocate_device_line()?;
    *LINE_HELD.lock() = Some(line);
    LINE.store(n + 1, Ordering::Release);
    let said = super::firmware::said();
    let how = match turn_on(said.terminal, said.terminal_interrupt, said.server) {
        Ok(source) => {
            SOURCE.store(source, Ordering::Release);
            How::Interrupt(source)
        }
        Err(why) => {
            POLLED.store(true, Ordering::Release);
            How::Polled(why)
        }
    };
    // Anything typed before now waits already.
    drain();
    Some((line, how))
}

/// The vty's interrupt on, at the device and at XICS: its source.
fn turn_on(terminal: u64, source: u32, server: u32) -> Result<u32, &'static str> {
    if source == 0 {
        return Err("the firmware names no interrupt for the vty");
    }
    let (signal, _) = hv::call(hcall::VIO_SIGNAL, [terminal, hcall::VIO_SIGNAL_ON, 0, 0, 0, 0]);
    // QEMU's vty has no signal to turn on (its class gives no mask, so
    // H_VIO_SIGNAL answers H_PARAMETER): its interrupt is always on, and
    // only XICS gates it. Any other refusal is one.
    if signal != hcall::SUCCESS && signal != hcall::PARAMETER {
        return Err("H_VIO_SIGNAL refused");
    }
    let mut status = [0u32; 1];
    match rtas::call(Token::SetXive, &[source, server, PRIORITY], &mut status) {
        Some(0) => {}
        None => return Err("RTAS has no ibm,set-xive"),
        Some(_) => return Err("ibm,set-xive refused"),
    }
    match rtas::call(Token::IntOn, &[source], &mut status) {
        Some(0) => Ok(source),
        None => Err("RTAS has no ibm,int-on"),
        Some(_) => Err("ibm,int-on refused"),
    }
}

/// Whether XICS source `source` is the vty's.
pub fn is_source(source: u32) -> bool {
    source != 0 && SOURCE.load(Ordering::Acquire) == source
}

/// From `external`: the vty's interrupt.
pub fn interrupt() {
    TAKEN.fetch_add(1, Ordering::Relaxed);
    drain();
}

/// Whether the input is polled from the tick.
pub fn polled() -> bool {
    POLLED.load(Ordering::Relaxed)
}

/// From CPU 0's tick, when the input is polled.
pub fn poll() {
    if POLLED.load(Ordering::Relaxed) {
        drain();
    }
}

/// Reads every byte waiting into the ring, and fires the line if any came.
fn drain() {
    let terminal = super::firmware::said().terminal;
    let mut came = 0;
    // At most a ring's worth a time: a vty that never runs dry must not
    // keep the CPU here.
    for _ in 0..256 {
        let (result, [length, first, second]) = hv::call(hcall::GET_TERM_CHAR, [terminal, 0, 0, 0, 0, 0]);
        if result != hcall::SUCCESS || length == 0 {
            break;
        }
        let (bytes, length) = term_bytes(length, first, second);
        let mut ring = RING.lock();
        for &byte in &bytes[..length] {
            if ring.used == ring.bytes.len() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let at = (ring.start + ring.used) % ring.bytes.len();
            ring.bytes[at] = byte;
            ring.used += 1;
            came += 1;
        }
    }
    let line = LINE.load(Ordering::Acquire);
    if came > 0 && line > 0 {
        crate::interrupts::device_fired(line - 1);
    }
}

/// abi::device::CONSOLE_READ: up to `out.len()` bytes, in the order
/// typed. How many.
pub fn read(out: &mut [u8]) -> usize {
    let mut ring = RING.lock();
    let taken = out.len().min(ring.used);
    for byte in out.iter_mut().take(taken) {
        *byte = ring.bytes[ring.start];
        ring.start = (ring.start + 1) % ring.bytes.len();
        ring.used -= 1;
    }
    taken
}

/// The console's line (abi::device::INTERRUPT on its handle).
pub fn line() -> Option<&'static crate::interrupts::InterruptLine> {
    *LINE_HELD.lock()
}

/// Times the vty's interrupt was taken, and bytes dropped.
pub fn counts() -> (u64, u64) {
    (TAKEN.load(Ordering::Relaxed), DROPPED.load(Ordering::Relaxed))
}
