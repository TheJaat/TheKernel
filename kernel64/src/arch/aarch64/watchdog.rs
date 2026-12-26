//! The watchdog on AArch64 (K223, k223-arm-1): its two hardware layers.
//!
//! **ARM's SBSA generic watchdog**, where the device tree has one
//! (`arm,sbsa-gwdt`): armed at the start of watching, refreshed by every
//! look that finds no CPU hung (`feed`), and left to reset the machine
//! when one is (`reset_soon`). The registers and the arithmetic:
//! kernel64's `sbsawdt` (host-tested). QEMU's `virt` has none - its
//! `sbsa-ref` has, but boots only through its own firmware - so on
//! `virt` the first layer works alone, as before: a hung CPU is found,
//! reported, and the machine stays stopped.
//!
//! **The NMI watchdog**, with pseudo-NMIs (`pnmi.rs`): each CPU's
//! physical timer (CNTP; the kernel's ticks are the virtual timer's)
//! interrupts at NMI priority every `NMI_MS`, so it arrives even while
//! the CPU has its interrupts off, and `crate::watchdog::on_nmi` looks
//! at that CPU's own beat - as x86's performance counter does
//! (nmi-watchdog-1). A timer, not the PMU's cycle counter: it is in
//! every AArch64 CPU and every emulator, and counts the same time
//! everywhere. It would wake an idle CPU, where x86's counter counts no
//! halted cycles: so it is paused while the CPU's ticks are stopped
//! (`nmi_pause_here`), when the beats do not watch it either.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use kernel64::hangs::pmu::NMI_MS;
use kernel64::pnmi::{self, timer_control};
use kernel64::sbsawdt::{self, control, refresh};
use kernel64::smp::MAX_CPUS;

use super::{gic, timer};

/// How the NMI is named in the log (the kernel's `watchdog.rs`).
pub const NMI_WHAT: &str = "timer pseudo-NMI";
pub const NMI_EVERY: &str = "each CPU's physical timer raises a pseudo-NMI";

// ---- ARM's SBSA generic watchdog -------------------------------------------

/// Its two frames, mapped (0: none found).
static SBSA_CONTROL: AtomicU64 = AtomicU64::new(0);
static SBSA_REFRESH: AtomicU64 = AtomicU64::new(0);
static SBSA_VERSION: AtomicU8 = AtomicU8::new(0);
/// Armed by `arm`: it runs, and is refreshed.
static SBSA_ARMED: AtomicBool = AtomicBool::new(false);
/// Held (`hold`): disabled until the next `feed`.
static SBSA_HELD: AtomicBool = AtomicBool::new(false);

/// The device tree's SBSA watchdog, if it has one: mapped, its version
/// read. Once, on the boot CPU, before watching starts.
pub fn find(machine: &kernel64::devicetree::Machine) {
    let Some((control_frame, refresh_frame)) = machine.sbsa_watchdog else { return };
    let control_base = crate::mm::map_mmio(control_frame.start, control_frame.size.max(0x1000));
    let refresh_base = crate::mm::map_mmio(refresh_frame.start, refresh_frame.size.max(0x1000));
    // SAFETY: the control frame, mapped a moment ago as device memory;
    // W_IIDR is read-only.
    let iidr = unsafe { ((control_base + control::IIDR as u64) as *const u32).read_volatile() };
    let version = sbsawdt::version(iidr);
    SBSA_VERSION.store(version, Ordering::Relaxed);
    SBSA_REFRESH.store(refresh_base, Ordering::Relaxed);
    SBSA_CONTROL.store(control_base, Ordering::Release);
    kprintln!(
        "[watchdog] ARM's SBSA generic watchdog at {:#x} (refreshed at {:#x}), version {version}",
        control_frame.start,
        refresh_frame.start
    );
}

/// Writes WOR (a refresh, by itself) for a reset `ms` from now, and
/// enables the watchdog: the ms that WOR really gives.
fn sbsa_set(base: u64, ms: u64) -> u64 {
    let version = SBSA_VERSION.load(Ordering::Relaxed);
    let (offset, real) = sbsawdt::offset_for(ms, timer::frequency(), version);
    let (low, high) = sbsawdt::offset_words(offset);
    // SAFETY: the control frame `find` mapped; WOR's words, then WCS.EN.
    // Version 0's WOR is one word, its high half reserved: not written.
    unsafe {
        ((base + control::OFFSET as u64) as *mut u32).write_volatile(low);
        if version >= 1 {
            ((base + control::OFFSET as u64 + 4) as *mut u32).write_volatile(high);
        }
        ((base + control::STATUS as u64) as *mut u32).write_volatile(control::ENABLE);
    }
    real
}

/// Starts the hardware watchdog, if there is one: a reset `ms` after the
/// kernel stops refreshing it. What it is and how long it really waits.
pub fn arm(ms: u64) -> Option<(&'static str, u64)> {
    let base = SBSA_CONTROL.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let real = sbsa_set(base, ms);
    SBSA_ARMED.store(true, Ordering::Release);
    Some(("ARM's SBSA generic watchdog", real))
}

/// Every look that finds no CPU hung: the watchdog refreshed (enabled
/// again if it was held), and the NMI watchdog's hold ended.
pub fn feed() {
    NMI_HELD.store(false, Ordering::Relaxed);
    if !SBSA_ARMED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the frames `find` mapped. Enabling sets the compare value
    // from now, so a held watchdog starts a whole timeout again.
    unsafe {
        if SBSA_HELD.swap(false, Ordering::Relaxed) {
            ((SBSA_CONTROL.load(Ordering::Relaxed) + control::STATUS as u64) as *mut u32).write_volatile(control::ENABLE);
        }
        ((SBSA_REFRESH.load(Ordering::Relaxed) + refresh::REFRESH as u64) as *mut u32).write_volatile(0);
    }
}

/// Held - a kernel stopped in a debugger, a machine about to sleep: the
/// watchdog disabled until the next `feed`, and no CPU judged by its NMI.
pub fn hold() {
    NMI_HELD.store(true, Ordering::Relaxed);
    if SBSA_ARMED.load(Ordering::Acquire) {
        SBSA_HELD.store(true, Ordering::Relaxed);
        // SAFETY: the control frame; WCS 0 disables it.
        unsafe { ((SBSA_CONTROL.load(Ordering::Relaxed) + control::STATUS as u64) as *mut u32).write_volatile(0) };
    }
}

/// A hang was reported: the reset in about `ms`, by the hardware - None
/// if there is none.
pub fn reset_soon(ms: u64) -> Option<u64> {
    if !SBSA_ARMED.load(Ordering::Acquire) {
        return None;
    }
    Some(sbsa_set(SBSA_CONTROL.load(Ordering::Relaxed), ms))
}

/// No reset without the hardware: the kernel stays stopped, its record
/// written, as after a panic.
pub fn reset_now_if_no_hardware() {}

// ---- the NMI watchdog: each CPU's physical timer, a pseudo-NMI -------------

/// The physical timer's interrupt (a PPI; 0: not known yet).
static TIMER_ID: AtomicU32 = AtomicU32::new(0);
/// Its period in counter steps; 0 until `nmi_plan` says there is one.
static PERIOD: AtomicU64 = AtomicU64::new(0);
/// Per CPU: its timer set (`nmi_arm_here`), and paused while it idles.
static ARMED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static PAUSED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Held (`hold`): the NMI comes and is set again, but no CPU is judged.
static NMI_HELD: AtomicBool = AtomicBool::new(false);

/// The physical timer's interrupt, from the device tree (`init_interrupts`).
pub fn nmi_timer_is(id: u32) {
    TIMER_ID.store(id, Ordering::Relaxed);
}

/// Interrupt `id` is the NMI watchdog's timer. (0 is never: an SGI.)
pub fn is_nmi_timer(id: u32) -> bool {
    id != 0 && id == TIMER_ID.load(Ordering::Relaxed)
}

fn now() -> u64 {
    let count: u64;
    // SAFETY: CNTPCT_EL0, the physical count, which the physical timer
    // compares against: EL1 may read it (CNTHCTL_EL2.EL1PCTEN, entry.rs).
    unsafe { asm!("isb", "mrs {}, cntpct_el0", out(reg) count, options(nomem, nostack, preserves_flags)) };
    count
}

/// This CPU's physical timer: its next NMI `period` steps from now, on.
fn timer_set(period: u64) {
    // SAFETY: this CPU's own physical timer, which nothing else in the
    // kernel uses; EL1 may (CNTHCTL_EL2.EL1PCEN, entry.rs). The compare
    // value first, so enabling cannot fire at an old one.
    unsafe {
        asm!(
            "msr cntp_cval_el0, {at}",
            "msr cntp_ctl_el0, {on}",
            "isb",
            at = in(reg) now().wrapping_add(period),
            on = in(reg) timer_control::ENABLE,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// This CPU's physical timer off: it asks for nothing.
fn timer_off() {
    // SAFETY: as `timer_set`; ENABLE clear.
    unsafe { asm!("msr cntp_ctl_el0, xzr", "isb", options(nomem, nostack, preserves_flags)) };
}

/// How often each CPU's NMI comes, in ms, or why there is none. Once, on
/// the first CPU, when watching starts.
pub fn nmi_plan() -> Result<u64, &'static str> {
    if !super::pnmi::on() {
        return Err("no pseudo-NMIs on this machine - the [irq] line says why");
    }
    if TIMER_ID.load(Ordering::Relaxed) == 0 {
        return Err("the physical timer's interrupt is not known");
    }
    let hz = timer::frequency();
    if hz == 0 {
        return Err("the counter's rate is not known");
    }
    PERIOD.store(pnmi::timer_period(hz, NMI_MS), Ordering::Release);
    Ok(NMI_MS)
}

/// This CPU's timer set and its interrupt on, at its first tick once
/// watching has begun (and after it was switched off): a load at every
/// later tick. In the timer interrupt, interrupts off.
pub fn nmi_arm_here(cpu: usize) {
    let period = PERIOD.load(Ordering::Acquire);
    let Some(armed) = ARMED.get(cpu) else { return };
    if period == 0 || armed.load(Ordering::Relaxed) {
        return;
    }
    timer_set(period);
    // The priority is the NMIs' (`gic::enable`, `pnmi::priority_for`).
    gic::enable(TIMER_ID.load(Ordering::Relaxed));
    PAUSED[cpu].store(false, Ordering::Relaxed);
    armed.store(true, Ordering::Relaxed);
}

/// This CPU's timer off (switched off, K256; or a restore): set again at
/// its next tick (`nmi_arm_here`).
pub fn nmi_off_here(cpu: usize) {
    let Some(armed) = ARMED.get(cpu) else { return };
    if armed.swap(false, Ordering::Relaxed) {
        timer_off();
    }
    PAUSED[cpu].store(false, Ordering::Relaxed);
}

/// Every CPU's timer taken as not set: each sets it again at its next
/// tick (x86 needs this after a hibernation's resume; kept the same here).
pub fn nmi_forget() {
    for armed in ARMED.iter() {
        armed.store(false, Ordering::Relaxed);
    }
}

/// This CPU stops its ticks to idle: its NMI timer paused - the beats do
/// not watch an idle CPU, and it is not woken every `NMI_MS` for nothing.
/// Interrupts off.
pub fn nmi_pause_here() {
    let cpu = super::cpu();
    if ARMED.get(cpu).is_some_and(|armed| armed.load(Ordering::Relaxed)) && !PAUSED[cpu].load(Ordering::Relaxed) {
        timer_off();
        PAUSED[cpu].store(true, Ordering::Relaxed);
    }
}

/// Its ticks start again: so does its NMI timer, a whole period away. A
/// load when it was not paused (this is called at every choice of
/// thread). Interrupts off.
pub fn nmi_resume_here() {
    let cpu = super::cpu();
    if PAUSED.get(cpu).is_some_and(|paused| paused.load(Ordering::Relaxed)) {
        timer_set(PERIOD.load(Ordering::Relaxed));
        PAUSED[cpu].store(false, Ordering::Relaxed);
    }
}

/// The NMI watchdog's timer interrupted `cpu`: true if it was set (it is
/// set again, a whole period away, which also lowers its interrupt).
/// One that fired while not set - switched off meanwhile - is silenced,
/// or its level-triggered interrupt would come for ever. Lock-free: in
/// an NMI.
pub fn nmi_counter(cpu: usize) -> bool {
    let control: u64;
    // SAFETY: reads this CPU's physical timer's control (as `timer_set`).
    unsafe { asm!("mrs {}, cntp_ctl_el0", out(reg) control, options(nomem, nostack, preserves_flags)) };
    if !timer_control::fired(control) {
        return false;
    }
    if !ARMED.get(cpu).is_some_and(|armed| armed.load(Ordering::Relaxed)) {
        timer_off();
        return false;
    }
    timer_set(PERIOD.load(Ordering::Relaxed));
    true
}

/// Held (`hold`): a machine about to sleep, or a kernel in a debugger.
pub fn nmi_held() -> bool {
    NMI_HELD.load(Ordering::Relaxed)
}
