//! The watchdog's kernel side (K223): each CPU's beat, the look at
//! them, feeding the hardware, and what is done when a CPU has hung.
//! What counts as hung, and the hardware's numbers: kernel64's
//! `hangs` (host-tested).
//!
//! Every timer interrupt is a beat (`beat`); a CPU stopping its ticks to
//! idle (K72) goes quiet (`quiet`), and one starting them again counts
//! from then (`ticking`). Every `LOOK_MS` some CPU's beat looks at them
//! all: if none has hung, the hardware is fed; if one has, `hung` writes
//! where each CPU was - into the crash record, as a panic's words go -
//! and has the hardware reset the machine.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel64::smp::MAX_CPUS;
use kernel64::hangs::{self, Beats, LOOK_MS};

/// Per CPU: its last sign of life (milliseconds of the clock), 0 while
/// quiet (`hangs::Beats`, host-tested).
static SINCE: Beats = Beats::new();
/// When the next look is due (ms).
static NEXT_LOOK: AtomicU64 = AtomicU64::new(0);
/// Watching: from `start` (the clock running, every CPU up).
static WATCHING: AtomicBool = AtomicBool::new(false);
/// A hang is being handled: once.
static HANGING: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    // 1, not 0, at the clock's start: 0 is "quiet".
    crate::clock::monotonic() / 1_000_000 + 1
}

/// Starts watching, and arms the hardware if there is one. After the
/// other CPUs are up and the clock runs.
pub fn start() {
    let now = now_ms();
    // The ticking CPUs count from now; the quiet ones (idle, their ticks
    // stopped: K72) stay quiet - they have no tick to beat with until
    // they next run, and were found "hung" 10 s on (watchdog-128).
    SINCE.start(now, crate::threads::cpus().min(MAX_CPUS));
    NEXT_LOOK.store(now + LOOK_MS, Ordering::Relaxed);
    match crate::arch::watchdog::arm(hangs::HARDWARE_MS) {
        Some((what, ms)) => {
            // One that cannot count that long resets the machine before a
            // hung CPU is found: no record then, but no hung machine.
            let first = if ms > hangs::HUNG_MS + 2 * LOOK_MS { "is reported first" } else { "would be reported, but the reset comes before" };
            kprintln!(
                "[watchdog] {what}: the machine resets {} s after the kernel stops feeding it; a CPU silent for {} s {first}",
                ms / 1000,
                hangs::HUNG_MS / 1000
            )
        }
        None => kprintln!("[watchdog] no hardware watchdog: a CPU silent for {} s is reported, and the machine reset", hangs::HUNG_MS / 1000),
    }
    WATCHING.store(true, Ordering::Release);
}

/// A timer tick on this CPU (interrupts off).
pub fn beat() {
    if !WATCHING.load(Ordering::Acquire) {
        return;
    }
    let cpu = crate::arch::cpu();
    let now = now_ms();
    SINCE.beat(cpu, now);
    #[cfg(feature = "fault-hang")]
    if cpu != 0 && HANG_WANTED.swap(false, Ordering::AcqRel) {
        hang_here();
    }
    let due = NEXT_LOOK.load(Ordering::Relaxed);
    if now >= due && NEXT_LOOK.compare_exchange(due, now + LOOK_MS, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
        look(now);
    }
}

/// This CPU stops its ticks to idle: not watched until they start.
pub fn quiet() {
    SINCE.quiet(crate::arch::cpu());
}

/// This CPU's ticks start (again): watched from now. Called at every
/// choice of thread, so it is a load when they never stopped.
pub fn ticking() {
    SINCE.ticking(crate::arch::cpu(), now_ms);
}

fn look(now: u64) {
    if HANGING.load(Ordering::Relaxed) {
        return;
    }
    // A kernel stopped in gdb (K198) is not hung: held, the hardware too.
    #[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
    if crate::arch::gdb::attached() {
        crate::arch::watchdog::hold();
        return;
    }
    let cpus = crate::threads::cpus().min(MAX_CPUS);
    match hangs::hung(now, SINCE.states(cpus)) {
        None => crate::arch::watchdog::feed(),
        Some((cpu, silent)) => hung(cpu, silent),
    }
}

/// `cpu` has hung: where every CPU was, into the crash record (the
/// console's stopping mode, as a panic's words), then the reset.
fn hung(cpu: usize, silent: u64) -> ! {
    if HANGING.swap(true, Ordering::AcqRel) {
        crate::arch::halt_forever();
    }
    // SAFETY: the kernel stops here - the machine resets. A CPU that hung
    // holding the console's lock never lets go of it.
    unsafe { crate::console::break_lock() };
    kprintln!();
    kprintln!("*** KERNEL HUNG: CPU {cpu} has had no timer interrupt for {silent} ms (the watchdog, K223)");
    kprintln!("[watchdog] where each CPU was:");
    // Every CPU's place, the hung one's too: an NMI reaches it with its
    // interrupts off (K222's dump).
    let _ = crate::dump::dump_for("the watchdog");
    // The others stopped, as for a panic: nothing more is written.
    crate::arch::stop_other_cpus();
    match crate::arch::watchdog::reset_soon(hangs::RESET_SOON_MS) {
        Some(ms) => kprintln!("[watchdog] the hardware resets the machine in {ms} ms"),
        None => kprintln!("[watchdog] no hardware to reset the machine: resetting it now, if this CPU can"),
    }
    crate::arch::watchdog::reset_now_if_no_hardware();
    crate::arch::halt_forever()
}

/// The test of K223 (`fault-hang`): the next CPU other than 0 to tick
/// hangs there.
#[cfg(feature = "fault-hang")]
static HANG_WANTED: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "fault-hang")]
pub fn hang_soon() {
    kprintln!("[test] a CPU other than 0 hangs at its next tick, for the watchdog to find");
    HANG_WANTED.store(true, Ordering::Release);
}

/// The test of K223 (`fault-hang`): this CPU spins with its interrupts
/// off, as a kernel bug would, for the watchdog to find.
#[cfg(feature = "fault-hang")]
#[inline(never)] // its name in the record: the test looks for it
fn hang_here() -> ! {
    crate::arch::disable_interrupts();
    kprintln!("[test] CPU {} hangs now, its interrupts off, for the watchdog to find", crate::arch::cpu());
    loop {
        core::hint::spin_loop();
    }
}
