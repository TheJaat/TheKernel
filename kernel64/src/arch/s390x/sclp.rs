//! The SCLP (service-call logical processor): the machine's console and
//! its description, as kernel64::s390x::sclp lays out the requests.
//!
//! A request is a control block (an SCCB) in the first 2 GiB of real
//! memory, named by `servc` with a command. The SCLP answers in the
//! block's response code, then raises a service-signal external
//! interruption. This kernel waits for the response code instead (the
//! service-signal subclass stays masked in control register 0): QEMU
//! answers before `servc` completes (hw/s390x/sclp.c), and a real SCLP
//! writes the code when done, which the loop below sees.
//!
//! The console is the VT220 one (event type 0x1A): QEMU's
//! `s390-ccw-virtio` gives it to the first serial device
//! (hw/s390x/s390-virtio-ccw.c, `sclpconsole`), so `-nographic` or
//! `-serial stdio` shows it. One block, in `.bss`: the console's callers
//! are serialized by console.rs's lock; the boot's two requests come
//! before any second CPU.
//!
//! The console's input (k172-3, for init's terminal): the service-signal
//! subclass is let in (`start_input`), and QEMU raises a service signal
//! whose parameter's low bit says an event is waiting - when a key
//! arrives, and after any request while one still waits. The kernel then
//! reads the events (read-event-data, in a block of its own) and keeps
//! the VT220 console's bytes in a ring, and fires the console's line.
//! What the bytes mean - the line discipline, the keys - is the serial
//! driver's, in user mode, which reads them through its device handle
//! (abi::device::CONSOLE_READ). A request of the kernel's own under way
//! (a write) when the signal comes: the read waits for its end (`call`).

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::irqlock::IrqLock;

use kernel64::s390x::sclp;

#[repr(C, align(4096))]
struct Block([u8; sclp::SCCB_MAX]);

static mut BLOCK: Block = Block([0; sclp::SCCB_MAX]);

/// Whether the VT220 console said it takes events.
static CONSOLE: AtomicBool = AtomicBool::new(false);

/// The input's block (k172-3): read-event-data's answers.
static mut INPUT_BLOCK: Block = Block([0; sclp::SCCB_MAX]);

/// A request is under way (`call`), and an event waits to be read once
/// it ends.
static BUSY: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);

/// The block's real address: below 2 GiB, as the image is.
fn block_physical() -> u64 {
    super::mmu::kernel_physical(&raw const BLOCK as u64)
}

/// Sends `command` with the console's block, and waits for the answer;
/// then reads input that came meanwhile.
///
/// BUSY is waited for while another CPU reads input (k172-4: taken
/// regardless, and given back as it was found, it was left set for good
/// when that CPU's read ended first, and no key was read again). This
/// CPU never holds it here already: `read_input` holds it with
/// interrupts masked, and the console's lock serializes the writers.
fn call(command: u32) -> Option<u16> {
    while BUSY.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: only the response code's address is taken.
    let response = unsafe { &raw const BLOCK.0[sclp::RESPONSE] };
    let code = call_with(block_physical(), response, command);
    BUSY.store(false, Ordering::Release);
    if PENDING.load(Ordering::Acquire) {
        read_input();
    }
    code
}

/// Sends `command` with the block at real `address` (its response code
/// at `response`), and waits for the answer. The response code, or None
/// if the SCLP took no request (`servc`'s condition code 3, or busy for
/// too long).
fn call_with(address: u64, response: *const u8, command: u32) -> Option<u16> {
    for _ in 0..1_000_000 {
        let cc: u64;
        // SAFETY: the block is ours, in real memory below 2 GiB, aligned;
        // `servc` reads and writes only it. It is privileged: the kernel
        // runs in the supervisor state.
        unsafe {
            asm!(
                ".insn rre, 0xb2200000, {command}, {address}",
                "ipm {cc}",
                "srlg {cc}, {cc}, 28",
                command = in(reg) u64::from(command),
                address = in(reg) address,
                cc = out(reg) cc,
                options(nostack),
            )
        };
        match cc & 3 {
            0 => {
                // Accepted: wait for the response code.
                for _ in 0..100_000_000u64 {
                    // SAFETY: the block's response code, read as the SCLP
                    // writes it.
                    let code = unsafe { response.cast::<u16>().read_volatile() };
                    if code != 0 {
                        return Some(code);
                    }
                    core::hint::spin_loop();
                }
                return None;
            }
            2 => core::hint::spin_loop(), // busy: again
            _ => return None,
        }
    }
    None
}

#[allow(static_mut_refs)]
fn block() -> &'static mut [u8; sclp::SCCB_MAX] {
    // SAFETY: the callers are serialized (see the top of this file).
    unsafe { &mut BLOCK.0 }
}

/// Tells the SCLP the kernel sends and receives VT220 events. True if
/// it says it takes them.
pub fn init() -> bool {
    let vt220 = sclp::mask_bit(sclp::EVENT_VT220);
    sclp::event_mask(block(), vt220, vt220);
    let taken = call(sclp::WRITE_EVENT_MASK) == Some(sclp::NORMAL_COMPLETION) && sclp::event_mask_answer(block()).1 & vt220 != 0;
    CONSOLE.store(taken, Ordering::Relaxed);
    taken
}

/// Writes `bytes` to the VT220 console, each '\n' as "\r\n".
pub fn write(bytes: &[u8]) {
    if !CONSOLE.load(Ordering::Relaxed) {
        return;
    }
    let mut line = [0u8; 256];
    let mut used = 0;
    for &byte in bytes {
        if byte == b'\n' {
            line[used] = b'\r';
            used += 1;
        }
        line[used] = byte;
        used += 1;
        if used >= line.len() - 1 {
            send(&line[..used]);
            used = 0;
        }
    }
    if used > 0 {
        send(&line[..used]);
    }
}

fn send(mut text: &[u8]) {
    while !text.is_empty() {
        let (_, taken) = sclp::vt220_write(block(), text);
        if call(sclp::WRITE_EVENT_DATA) != Some(sclp::NORMAL_COMPLETION) {
            return;
        }
        text = &text[taken..];
    }
}

/// What read-SCP-info says: the memory's size and the CPUs.
pub fn info() -> Option<sclp::Info> {
    for command in [sclp::READ_SCP_INFO_FORCED, sclp::READ_SCP_INFO] {
        sclp::read_info(block());
        if call(command).is_some() {
            if let Some(info) = sclp::info(block()) {
                return Some(info);
            }
        }
    }
    None
}

/// The console's input, kept until the serial driver reads it: 4 KiB,
/// a pasted line's worth many times over. Bytes that find it full are
/// dropped, and counted.
struct Ring {
    bytes: [u8; 4096],
    start: usize,
    used: usize,
}

static RING: IrqLock<Ring> = IrqLock::new(Ring { bytes: [0; 4096], start: 0, used: 0 });
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The console's device line's number, plus one (0 until `start_input`),
/// and the line.
static LINE: AtomicUsize = AtomicUsize::new(0);
static LINE_HELD: IrqLock<Option<&'static crate::interrupts::InterruptLine>> = IrqLock::new(None);

/// From the external interruption: a service signal. Its parameter's
/// low bit says an event is waiting; the rest is the block of the
/// request just answered, which `call` waits for itself.
pub fn service_signal(parameter: u32) {
    if parameter & 1 == 0 || LINE.load(Ordering::Relaxed) == 0 {
        return;
    }
    PENDING.store(true, Ordering::Release);
    if !BUSY.load(Ordering::Acquire) {
        read_input();
    }
}

/// Reads every event waiting, keeping the VT220 console's bytes, and
/// fires the line if any came. Interrupts masked: a service signal for
/// this very request is taken after, and finds nothing more to read.
fn read_input() {
    let were = super::disable_interrupts();
    if BUSY.swap(true, Ordering::Acquire) {
        super::restore_interrupts(were);
        return; // a request under way: it reads at its end
    }
    let mut came = 0;
    while PENDING.swap(false, Ordering::AcqRel) {
        loop {
            #[allow(static_mut_refs)]
            // SAFETY: the input block is only used here, BUSY held.
            let block = unsafe { &mut INPUT_BLOCK.0 };
            sclp::read_events(block);
            let address = super::mmu::kernel_physical(block.as_ptr() as u64);
            if call_with(address, &raw const block[sclp::RESPONSE], sclp::READ_EVENT_DATA) != Some(sclp::NORMAL_COMPLETION) {
                break; // none waiting (NO_EVENTS), or refused
            }
            let mut ring = RING.lock();
            came += sclp::vt220_input(block, |byte| {
                if ring.used == ring.bytes.len() {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                let at = (ring.start + ring.used) % ring.bytes.len();
                ring.bytes[at] = byte;
                ring.used += 1;
            });
        }
    }
    BUSY.store(false, Ordering::Release);
    super::restore_interrupts(were);
    let line = LINE.load(Ordering::Relaxed);
    if came > 0 && line > 0 {
        crate::interrupts::device_fired(line - 1);
    }
}

/// The console's input from now on (init's terminal): a device line,
/// fired when bytes come, and the service-signal subclass let in. The
/// line, or None if none is left, or the VT220 console was refused.
pub fn start_input() -> Option<&'static crate::interrupts::InterruptLine> {
    if !CONSOLE.load(Ordering::Relaxed) {
        return None;
    }
    let (n, line) = crate::interrupts::allocate_device_line()?;
    *LINE_HELD.lock() = Some(line);
    LINE.store(n + 1, Ordering::Release);
    super::control_set(0, kernel64::s390x::cr0::SERVICE_SIGNAL);
    // Anything typed before now waits already.
    PENDING.store(true, Ordering::Release);
    read_input();
    Some(line)
}

/// abi::device::CONSOLE_READ: up to `out.len()` bytes of the input, in
/// the order typed. How many.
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
