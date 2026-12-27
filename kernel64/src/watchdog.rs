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
//!
//! Every CPU at once (nmi-watchdog-1): each CPU's performance counter
//! also raises an NMI every couple of seconds (`on_nmi`), and a CPU
//! whose own beat is older than `HUNG_MS` there writes the record itself
//! - the one case the beats cannot see, where no CPU is left to look.
//! On AArch64 (k223-arm-1) the NMI is a pseudo-NMI (`arch/aarch64/pnmi.rs`)
//! from each CPU's physical timer, and it exists only where the GIC lets
//! interrupts be masked by priority; the words of the lines come from
//! `arch::watchdog::NMI_WHAT` and `NMI_EVERY`.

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
/// The NMI watchdog wanted: unless the command line says `nmi_watchdog=0`.
static NMI_WANTED: AtomicBool = AtomicBool::new(true);
/// Per CPU: one NMI handled both the counter and the dump - so the
/// counter's own NMI, delivered after it, finds the counter set again
/// and nobody claims it; it is swallowed then, once (`swallowed`), not
/// taken for a real NMI, which stops the kernel. As Linux's
/// `swallow_nmi`. Forgotten at the next counter NMI.
static SWALLOW: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

/// `nmi_watchdog=0` on the kernel's command line: no performance-counter
/// NMI (for a machine whose counters misbehave, or a profiler that wants
/// counter 0). Before `start`.
pub fn nmi_off() {
    NMI_WANTED.store(false, Ordering::Relaxed);
}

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
    // The NMI watchdog (nmi-watchdog-1): decided here, set on each CPU at
    // its next tick (`beat`).
    if !NMI_WANTED.load(Ordering::Relaxed) {
        kprintln!("[watchdog] no {} (nmi_watchdog=0): a hang of every CPU at once is left to the hardware watchdog", crate::arch::watchdog::NMI_WHAT);
    } else {
        match crate::arch::watchdog::nmi_plan() {
            Ok(ms) => kprintln!(
                "[watchdog] {} every {ms} ms or sooner: a CPU silent for {} s is found even when every CPU's interrupts are off",
                crate::arch::watchdog::NMI_EVERY,
                hangs::HUNG_MS / 1000
            ),
            Err(why) => {
                NMI_WANTED.store(false, Ordering::Relaxed);
                kprintln!("[watchdog] no {} ({why}): a hang of every CPU at once is left to the hardware watchdog", crate::arch::watchdog::NMI_WHAT)
            }
        }
    }
    WATCHING.store(true, Ordering::Release);
}

/// A timer tick on this CPU (interrupts off).
// Never inlined: aarch64-hang-test reads `watchdog::beat` in the stopped
// CPU's record (the timer's interrupt calls it); inlined into
// timer::on_interrupt it was not there (stack-night-2's full test).
#[inline(never)]
pub fn beat() {
    if !WATCHING.load(Ordering::Acquire) {
        return;
    }
    let cpu = crate::arch::cpu();
    let now = now_ms();
    SINCE.beat(cpu, now);
    // This CPU's counter NMI, set at its first tick (and after a sleep):
    // a load from then on (nmi-watchdog-1).
    if NMI_WANTED.load(Ordering::Relaxed) {
        crate::arch::watchdog::nmi_arm_here(cpu);
    }
    #[cfg(all(feature = "fault-hang", not(feature = "fault-hang-all")))]
    if cpu != 0 && HANG_WANTED.swap(false, Ordering::AcqRel) {
        hang_here();
    }
    // Every CPU that ticks hangs (nmi-watchdog-2) - before `look`, so no
    // CPU that ticks can find the others hung: the beats see nothing, and
    // only the counters' NMIs are left to find it. A CPU whose ticks are
    // stopped (idle) does not look either, and joins at its next tick.
    #[cfg(feature = "fault-hang-all")]
    if HANG_WANTED.load(Ordering::Acquire) {
        hang_here_all();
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

/// An NMI on `cpu` (None: not known - its APIC not one of the kernel's),
/// which interrupted `rip` in ring `ring`: true if it was the NMI
/// watchdog's (its counter overflowed). Then, if this CPU's own beat is
/// older than `HUNG_MS`, it has hung with its interrupts off and writes
/// the record itself (`hung_in_nmi`). Lock-free up to that point; no GS
/// used (it may be a program's).
pub fn on_nmi(cpu: Option<usize>, rip: u64, ring: u64) -> bool {
    let Some(cpu) = cpu else { return false };
    if !crate::arch::watchdog::nmi_counter(cpu) {
        return false;
    }
    if let Some(swallow) = SWALLOW.get(cpu) {
        swallow.store(false, Ordering::Relaxed);
    }
    if !WATCHING.load(Ordering::Acquire) || HANGING.load(Ordering::Relaxed) || crate::arch::watchdog::nmi_held() {
        return true;
    }
    // A kernel stopped in gdb (K198) is not hung - and with every CPU
    // stopped there, no beat is left to `look` and hold the watchdog.
    #[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
    if crate::arch::gdb::attached() {
        return true;
    }
    // In a program, interrupts are on: a CPU there with no ticks has a
    // timer that stopped, which the beats of the others report - and GS
    // here is the program's, which the report would use.
    if ring != 0 {
        return true;
    }
    let now = now_ms();
    let Some(silent) = SINCE.state(cpu).and_then(|state| hangs::stuck(now, state)) else { return true };
    // Another CPU still beats: its look finds this one within `LOOK_MS`,
    // and its record says more (this CPU's place as caught by the dump's
    // NMI, its own as "here"). Only a hang no beat can see is this NMI's.
    // Every slot is read - those of CPUs not started hold 0, "quiet".
    if !hangs::others_look(now, cpu, SINCE.states(MAX_CPUS)) {
        hung_in_nmi(cpu, silent, rip);
    }
    true
}

/// An NMI on `cpu` was the counter's and the dump's at once: the next one
/// nobody claims is swallowed (`SWALLOW`).
pub fn swallow_next(cpu: Option<usize>) {
    if let Some(swallow) = cpu.and_then(|cpu| SWALLOW.get(cpu)) {
        swallow.store(true, Ordering::Relaxed);
    }
}

/// An NMI on `cpu` that nobody claimed: true if it is to be swallowed -
/// the counter's, late (`swallow_next`).
pub fn swallowed(cpu: Option<usize>) -> bool {
    cpu.and_then(|cpu| SWALLOW.get(cpu)).is_some_and(|swallow| swallow.swap(false, Ordering::Relaxed))
}

/// `cpu` found itself hung, in its counter's NMI: where it was, then as
/// `hung`. If another CPU is already reporting a hang, back to where it
/// was - with NMIs on again there, it answers that report's dump.
fn hung_in_nmi(cpu: usize, silent: u64, rip: u64) {
    if HANGING.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: as in `hung`.
    unsafe { crate::console::break_lock() };
    kprintln!();
    // The NMI's name is the architecture's: x86's performance counter,
    // AArch64's timer pseudo-NMI (k223-arm-1). x86's words are as before.
    kprintln!(
        "*** KERNEL HUNG: CPU {cpu} has had no timer interrupt for {silent} ms - found by its own {}, its interrupts off (the watchdog, K223)",
        crate::arch::watchdog::NMI_WHAT
    );
    kprintln!("[watchdog] CPU {cpu} was at {}", crate::backtrace::name(rip, false));
    report_and_reset()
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
    report_and_reset()
}

/// Where each CPU was, the others stopped, and the reset: the end of
/// `hung` and `hung_in_nmi`.
fn report_and_reset() -> ! {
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
    if cfg!(feature = "fault-hang-all") {
        kprintln!("[test] every CPU hangs at its next tick, its interrupts off: no beat is left, for the NMI watchdog to find");
    } else {
        kprintln!("[test] a CPU other than 0 hangs at its next tick, for the watchdog to find");
    }
    HANG_WANTED.store(true, Ordering::Release);
}

/// The test of K223 (`fault-hang`): this CPU spins with its interrupts
/// off, as a kernel bug would, for the watchdog to find.
#[cfg(all(feature = "fault-hang", not(feature = "fault-hang-all")))]
#[inline(never)] // its name in the record: the test looks for it
fn hang_here() -> ! {
    crate::arch::disable_interrupts();
    kprintln!("[test] CPU {} hangs now, its interrupts off, for the watchdog to find", crate::arch::cpu());
    loop {
        core::hint::spin_loop();
    }
}

/// The test of nmi-watchdog-2 (`fault-hang-all`): every CPU that ticks
/// spins here with its interrupts off - a hang of the whole machine, as
/// a deadlock between CPUs that each turned interrupts off would be. No
/// CPU beats any more, so none looks: only each CPU's performance-counter
/// NMI can find it (`on_nmi`). Its name holds `hang_here`, which the
/// record must show.
#[cfg(feature = "fault-hang-all")]
#[inline(never)] // its name in the record: the test looks for it
fn hang_here_all() -> ! {
    crate::arch::disable_interrupts();
    kprintln!("[test] CPU {} hangs now, its interrupts off, with every CPU that ticks, for the NMI watchdog to find", crate::arch::cpu());
    loop {
        core::hint::spin_loop();
    }
}
