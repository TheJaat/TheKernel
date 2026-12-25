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
//!
//! The service signal is floating (k172-6): pending for the machine, it
//! is taken by the first CPU that lets the subclass in (control register
//! 0's bit 54) with its PSW's external bit on - QEMU's flic keeps it so
//! (hw/intc/s390_flic.c, `qemu_s390_inject_service`), as a real machine
//! does. Only the CPU that ran `start_input` let it in, so input waited
//! for that CPU, however busy (interrupts masked) it was. Now every CPU
//! does (`service_here`), as the I/O subclass (css.rs's `io_here`): the
//! one asking as it starts the input, the others from an emergency
//! signal, as they start and as they are started again. Which CPU takes
//! it changes nothing here: BUSY and PENDING are the machine's, not a
//! CPU's.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::irqlock::IrqLock;

use kernel64::s390x::sclp;
use kernel64::smp::{CpuSet, MAX_CPUS};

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
    // SeqCst, both here and in `service_signal`, which stores PENDING
    // and then loads BUSY (k172-6: the signal may be another CPU's now):
    // either this load sees PENDING, or that CPU sees BUSY clear and
    // reads the input itself. Release and Acquire alone would let both
    // miss the other.
    BUSY.store(false, Ordering::SeqCst);
    if PENDING.load(Ordering::SeqCst) {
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
    SERVICE_BY_CPU[super::cpu()].fetch_add(1, Ordering::Relaxed);
    if parameter & 1 == 0 || LINE.load(Ordering::Relaxed) == 0 {
        return;
    }
    PENDING.store(true, Ordering::SeqCst);
    if !BUSY.load(Ordering::SeqCst) {
        read_input();
    }
}

/// Whether every CPU is to let the service signal in (k172-6), and
/// whether each has; service signals taken, by CPU.
static SERVICE_WANTED: AtomicBool = AtomicBool::new(false);
static SERVICE_LOADED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static SERVICE_BY_CPU: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Lets this CPU take the service signal, once it is wanted: on each
/// CPU, as css.rs's `io_here` (smp.rs calls both). Interrupts off, or as
/// good as.
pub fn service_here() {
    let cpu = super::cpu();
    if !SERVICE_WANTED.load(Ordering::Acquire) || SERVICE_LOADED[cpu].load(Ordering::Relaxed) {
        return;
    }
    super::control_set(0, kernel64::s390x::cr0::SERVICE_SIGNAL);
    SERVICE_LOADED[cpu].store(true, Ordering::Release);
}

/// Forgets that CPU `cpu` let it in: stopped (K256), its start again
/// resets its control registers.
pub fn service_forget(cpu: usize) {
    SERVICE_LOADED[cpu].store(false, Ordering::Release);
}

/// Lets the service signal in on every running CPU: here, and on the
/// others by an emergency signal (whose handler calls `service_here`).
/// How many CPUs have it within a second.
fn service_everywhere() -> usize {
    SERVICE_WANTED.store(true, Ordering::Release);
    service_here();
    let running = super::smp::running();
    super::smp::poke(CpuSet::ALL);
    let have = || (0..running).filter(|&cpu| SERVICE_LOADED[cpu].load(Ordering::Acquire)).count();
    let start = super::timer::counter();
    while have() < running && super::timer::milliseconds_since(start) < 1000 {
        core::hint::spin_loop();
    }
    have()
}

/// A block of the self-test's own, so that its request needs neither
/// the console's lock nor the input's block.
static mut CHECK_BLOCK: Block = Block([0; sclp::SCCB_MAX]);

/// The check (k172-6), wherever two CPUs run: the service signal is any
/// CPU's. This CPU masks its own interruptions and asks the SCLP
/// something (the event mask again, in a block of its own, BUSY held as
/// `read_input` holds it); the answer's service signal must be taken by
/// another CPU within a second, and never by this one. Before, only the
/// CPU that let the subclass in took it, and it stayed pending until
/// that CPU let interruptions in again.
pub fn selftest_service_on_other_cpus() {
    let running = super::smp::running();
    if running < 2 || !CONSOLE.load(Ordering::Relaxed) {
        return;
    }
    let have = service_everywhere();
    assert!(have == running, "the service signal let in on {have} of {running} CPUs");
    let were = super::disable_interrupts();
    let me = super::cpu();
    while BUSY.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let before: [u64; MAX_CPUS] = core::array::from_fn(|cpu| SERVICE_BY_CPU[cpu].load(Ordering::Relaxed));
    #[allow(static_mut_refs)]
    // SAFETY: the check's block, used only here, once at a time (BUSY).
    let block = unsafe { &mut CHECK_BLOCK.0 };
    let vt220 = sclp::mask_bit(sclp::EVENT_VT220);
    sclp::event_mask(block, vt220, vt220);
    let address = super::mmu::kernel_physical(block.as_ptr() as u64);
    let answer = call_with(address, &raw const block[sclp::RESPONSE], sclp::WRITE_EVENT_MASK);
    let others = || (0..running).filter(|&cpu| cpu != me && SERVICE_BY_CPU[cpu].load(Ordering::Relaxed) != before[cpu]).collect::<alloc::vec::Vec<_>>();
    let start = super::timer::counter();
    while others().is_empty() && super::timer::milliseconds_since(start) < 1000 {
        core::hint::spin_loop();
    }
    let took = others();
    let mine = SERVICE_BY_CPU[me].load(Ordering::Relaxed) != before[me];
    BUSY.store(false, Ordering::SeqCst);
    super::restore_interrupts(were);
    assert!(answer == Some(sclp::NORMAL_COMPLETION), "the SCLP did not answer the check's request: {answer:?}");
    assert!(!mine, "CPU {me} took a service signal with its interruptions masked");
    assert!(!took.is_empty(), "with CPU {me}'s interruptions masked, no other CPU took the SCLP's service signal within a second");
    kprintln!("[selftest] service signals on every CPU: with CPU {me}'s masked, the SCLP's answer was taken by CPU {}", took[0]);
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
    // On every CPU (k172-6): a key is taken by whichever CPU is free.
    let have = service_everywhere();
    kprintln!("[sclp] the console's input: service signals let in on {have} of {} CPU(s)", super::smp::running());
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
