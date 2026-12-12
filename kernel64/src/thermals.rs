//! The CPU's temperature (K243): each CPU reads its own core's sensor
//! once a second, at its timer tick, and CPU 0 the package's too; the
//! readings are kept here for THERMAL_INFO (`temp`), and a warning goes
//! to the log - the serial line and the kernel's side of the log ring -
//! when a CPU comes within 10 °C of TjMax, and again if the CPU says it
//! is at its critical temperature.
//!
//! Not done here: switching off at the critical point. A clean
//! switch-off is init's (its services stopped in order, the disks
//! flushed: K149), and the kernel has no way to ask init for it; the
//! CPU itself switches off at its THERMTRIP point, and slows itself
//! from TjMax (PROCHOT), whatever software does. The decoding and the
//! warnings' rules are `kernel64::thermal`'s, tested on the host.

use crate::arch;
use crate::irqlock::IrqLock;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use kernel64::smp::MAX_CPUS;
use kernel64::thermal::{self, Said, Watch};

/// What the machine has: set once, at boot.
static CORE: AtomicBool = AtomicBool::new(false);
static PACKAGE: AtomicBool = AtomicBool::new(false);
static TJ_MAX: AtomicU8 = AtomicU8::new(thermal::TJ_MAX_DEFAULT);

/// The last readings, in °C; 0: none yet.
static READINGS: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
static PACKAGE_READING: AtomicU8 = AtomicU8::new(0);
/// When each CPU last read its sensor (ticks).
static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Each sensor's warnings, and the package's (the last).
static WATCHES: [IrqLock<Watch>; MAX_CPUS + 1] = [const { IrqLock::new(Watch::new()) }; MAX_CPUS + 1];

/// Which sensors there are, found once on the boot CPU (every CPU of a
/// machine has the same).
pub fn init() {
    let found = arch::thermal::sensors();
    CORE.store(found.core, Ordering::Relaxed);
    PACKAGE.store(found.package, Ordering::Relaxed);
    TJ_MAX.store(found.tj_max, Ordering::Relaxed);
    if found.core {
        kprintln!("[thermal] a sensor in each core{}; TjMax {} °C; a warning from {} °C", if found.package { " and the package" } else { "" }, found.tj_max, found.tj_max.saturating_sub(thermal::WARN_BELOW));
    } else {
        kprintln!("[thermal] no temperature sensor this kernel can read (CPUID leaf 6, Intel only)");
    }
}

/// At each timer tick, on every CPU: its sensor read, once a second.
pub fn on_tick(now: u64) {
    if !CORE.load(Ordering::Relaxed) {
        return;
    }
    let cpu = arch::cpu();
    if cpu >= MAX_CPUS || now < LAST[cpu].load(Ordering::Relaxed) + crate::interrupts::HZ {
        return;
    }
    LAST[cpu].store(now, Ordering::Relaxed);
    let tj_max = TJ_MAX.load(Ordering::Relaxed);
    if let Some(r) = thermal::reading(arch::thermal::core_status(), tj_max) {
        READINGS[cpu].store(r.celsius.max(1), Ordering::Relaxed);
        let said = WATCHES[cpu].lock().see(r, tj_max);
        say(said, "CPU", Some(cpu), r.celsius, tj_max);
    }
    if cpu == 0 && PACKAGE.load(Ordering::Relaxed) {
        if let Some(r) = thermal::reading(arch::thermal::package_status(), tj_max) {
            PACKAGE_READING.store(r.celsius.max(1), Ordering::Relaxed);
            let said = WATCHES[MAX_CPUS].lock().see(r, tj_max);
            say(said, "the CPU package", None, r.celsius, tj_max);
        }
    }
}

fn say(said: Said, what: &str, cpu: Option<usize>, celsius: u8, tj_max: u8) {
    let n = cpu.map(|c| alloc::format!(" {c}")).unwrap_or_default();
    match said {
        Said::Nothing => {}
        Said::Hot => kprintln!("[thermal] warning: {what}{n} is at {celsius} °C, near its TjMax of {tj_max} °C - it will slow itself down"),
        Said::Critical => kprintln!("[thermal] CRITICAL: {what}{n} is at its critical temperature ({celsius} °C) - it will switch itself off; save your work and switch off"),
        Said::Cooled => kprintln!("[thermal] {what}{n} has cooled to {celsius} °C"),
    }
}

/// THERMAL_INFO's answer (abi::thermal): the header, then each CPU's
/// reading, `capacity` of them at most. Returns how many CPUs there are.
pub fn info(header: &mut [u64; abi::thermal::HEADER_WORDS], cpus: &mut [u64]) -> usize {
    let core = CORE.load(Ordering::Relaxed);
    header[0] = if core { abi::thermal::SENSOR_INTEL } else { abi::thermal::SENSOR_NONE };
    header[1] = u64::from(TJ_MAX.load(Ordering::Relaxed));
    header[2] = u64::from(PACKAGE_READING.load(Ordering::Relaxed));
    header[3] = u64::from(TJ_MAX.load(Ordering::Relaxed).saturating_sub(thermal::WARN_BELOW));
    let count = crate::threads::cpus().min(MAX_CPUS);
    for (slot, reading) in cpus.iter_mut().zip(READINGS.iter().take(count)) {
        *slot = u64::from(reading.load(Ordering::Relaxed));
    }
    count
}
