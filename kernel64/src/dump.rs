//! The state dump (K222): Ctrl+Alt+SysRq, read by the keyboard's
//! driver, asks the kernel (KERNEL_DUMP) to print every CPU's state and
//! backtrace and every thread's state, to the serial line and the log
//! ring's kernel side - for a machine that looks frozen, on a real PC
//! with no debugger (Linux's SysRq "l" and "t").
//!
//! The other CPUs are asked by a non-maskable interrupt (x86): one that
//! spins with its interrupts off still answers. In the NMI a CPU only
//! writes down where it was - its instruction, stack and frame pointers
//! and up to FRAMES return addresses, walked by the kernel's own walker
//! over its own stack - into its slot here: it takes no lock (it may
//! have been stopped holding any, the console's too). The asking CPU
//! waits for them (WAIT_SPINS at most: a CPU that does not answer is
//! said not to have), then prints them all, and the threads.
//!
//! Who may ask: whoever holds an interrupt line's handle - a device's
//! driver, as the keyboard's is. Any program could otherwise fill the
//! log; a driver is trusted with its device already.

use crate::arch;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use kernel64::smp::MAX_CPUS;

/// Return addresses written down per CPU.
const FRAMES: usize = 16;
/// How long the asking CPU waits for the others (spins; several
/// milliseconds even on a fast CPU, longer under emulation).
const WAIT_SPINS: u64 = 50_000_000;

struct Slot {
    /// Set once this CPU has written its record, for this request.
    done: AtomicBool,
    rip: AtomicU64,
    rsp: AtomicU64,
    /// The privilege it was stopped in: 0 the kernel, 3 a program.
    ring: AtomicU64,
    count: AtomicUsize,
    frames: [AtomicU64; FRAMES],
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            done: AtomicBool::new(false),
            rip: AtomicU64::new(0),
            rsp: AtomicU64::new(0),
            ring: AtomicU64::new(0),
            count: AtomicUsize::new(0),
            frames: [const { AtomicU64::new(0) }; FRAMES],
        }
    }
}

static SLOTS: [Slot; MAX_CPUS] = [const { Slot::new() }; MAX_CPUS];
/// A dump is being taken: an NMI is the dump's, not a stop's.
static WANTED: AtomicBool = AtomicBool::new(false);
/// One at a time: a second request while one runs is refused.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Writes down where `cpu` was. Lock-free: from an NMI.
fn record(cpu: usize, rip: u64, rsp: u64, frame: u64, ring: u64) {
    let Some(slot) = SLOTS.get(cpu) else { return };
    slot.rip.store(rip, Ordering::Relaxed);
    slot.rsp.store(rsp, Ordering::Relaxed);
    slot.ring.store(ring, Ordering::Relaxed);
    let mut n = 0;
    // A program's frames are not the kernel's to walk: its stack may be
    // anywhere, or nowhere.
    if ring == 0 {
        kernel64::symbols::walk(
            frame,
            FRAMES,
            // SAFETY: `walk` reads only what may_read_stack allowed: a word
            // of the stack the walk started on, or of the kernel's data.
            // A word is the pointer's width (8 bytes, 4 on i686).
            |address| unsafe { (address as *const usize).read_volatile() as u64 },
            |from, to| crate::mm::may_read_stack(from, to) && crate::mm::may_read_stack(from, to + kernel64::symbols::WORD),
            |returned_to| {
                if n < FRAMES {
                    slot.frames[n].store(returned_to, Ordering::Relaxed);
                    n += 1;
                }
            },
        );
    }
    slot.count.store(n, Ordering::Relaxed);
    slot.done.store(true, Ordering::Release);
}

/// An NMI on this CPU: true if it was the dump's (written down; return
/// to what was interrupted), false if not (a stop, or a real NMI).
pub fn on_nmi(cpu: Option<usize>, rip: u64, rsp: u64, frame: u64, ring: u64) -> bool {
    if !WANTED.load(Ordering::Acquire) {
        return false;
    }
    if let Some(cpu) = cpu {
        record(cpu, rip, rsp, frame, ring);
    }
    true
}

/// KERNEL_DUMP: everything printed. Refused (QueueFull) while another runs.
pub fn dump() -> Result<(), abi::Error> {
    dump_for("Ctrl+Alt+SysRq")
}

/// `dump`, saying who asked (`why`): the keys, or the watchdog (K223).
pub fn dump_for(why: &str) -> Result<(), abi::Error> {
    // Where the dump's lines go is the console's: the log service's, if
    // it holds the console (K280), carried once. Taking the console back
    // here (vconsole-2) wrote them twice - on COM1, and on the virtio
    // console by a log service that had not yet heard it was taken - as
    // well as the lines it had written but not yet said carried, replayed
    // (full-1219's sysrq64-test: the dump twice, found by TheJat-WSL,
    // mail 288). A log service that is stuck is still covered: owed lines
    // for a second, and the kernel takes the console back itself,
    // replaying up to the whole queue on COM1 (`console::write_on_tick`);
    // qemu-boot waits 2 s after Ctrl+Alt+SysRq for the dump. A machine
    // whose CPUs are stuck with interrupts off never runs the keyboard's
    // driver to ask: qemu-boot's NMI then, and the watchdog, go through
    // `console::break_lock`, which takes the console back as any stop.
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(abi::Error::QueueFull);
    }
    let me = arch::cpu();
    let cpus = crate::threads::cpus().min(MAX_CPUS);
    for slot in SLOTS.iter().take(cpus) {
        slot.done.store(false, Ordering::Relaxed);
    }
    kprintln!("[dump] the kernel's state, asked from CPU {me} ({why}): {cpus} CPUs, at tick {}", crate::interrupts::ticks());
    // This CPU: where this call is.
    record(me, 0, 0, arch::frame_pointer(), 0);
    // A CPU switched off (K256) is not asked (AArch64's
    // `nmi_others_for_dump`), nor waited for: it would be waited for in
    // vain, WAIT_SPINS each time, and then said to have its interrupts
    // blocked - a false lead in a hang's report (k223-arm-2). The PC's
    // CPUs are never switched off: none is left out there.
    let off = crate::threads::cpus_off().without(me);
    WANTED.store(true, Ordering::Release);
    let asked = arch::smp::nmi_others_for_dump();
    let mut spins = 0u64;
    let waiting = |(cpu, slot): (usize, &Slot)| !off.contains(cpu) && !slot.done.load(Ordering::Acquire);
    while asked && spins < WAIT_SPINS && SLOTS.iter().enumerate().take(cpus).any(waiting) {
        core::hint::spin_loop();
        spins += 1;
    }
    WANTED.store(false, Ordering::Release);
    for (cpu, slot) in SLOTS.iter().enumerate().take(cpus) {
        if off.contains(cpu) && !slot.done.load(Ordering::Acquire) {
            kprintln!("[dump] CPU {cpu}: switched off (K256), not asked");
            continue;
        }
        if !slot.done.load(Ordering::Acquire) {
            kprintln!("[dump] CPU {cpu}: did not answer{}", if asked { " (its interrupts may be blocked even to an NMI, or it is stopped)" } else { " (not asked: this CPU has no NMI here)" });
            continue;
        }
        let ring = slot.ring.load(Ordering::Relaxed);
        let rip = slot.rip.load(Ordering::Relaxed);
        // Written where printed, not allocated (k223-arm-2: this is the
        // watchdog's report too, maybe on a CPU that hung in the allocator).
        let running = crate::threads::running_on(cpu);
        let thread: &dyn core::fmt::Display = match &running {
            Some(thread) => thread,
            None => &"?",
        };
        if cpu == me {
            kprintln!("[dump] CPU {cpu}: here, in the kernel, running {thread}");
        } else if ring == 3 {
            kprintln!("[dump] CPU {cpu}: in a program at {rip:#x} (stack {:#x}), running {thread}", slot.rsp.load(Ordering::Relaxed));
        } else {
            kprintln!("[dump] CPU {cpu}: in the kernel at {}, stack {:#x}, running {thread}", crate::backtrace::name(rip, false), slot.rsp.load(Ordering::Relaxed));
        }
        for n in 0..slot.count.load(Ordering::Relaxed).min(FRAMES) {
            kprintln!("[dump]     #{n:<2} {}", crate::backtrace::name(slot.frames[n].load(Ordering::Relaxed), true));
        }
    }
    crate::threads::report_all();
    kprintln!("[dump] done");
    BUSY.store(false, Ordering::Release);
    Ok(())
}
