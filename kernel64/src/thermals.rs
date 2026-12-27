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
/// AMD's sensor and the brand's Tctl offset (m7-power-1, K243): read
/// by CPU 0 once a second, as the package's.
#[cfg(target_arch = "x86_64")]
static AMD: IrqLock<Option<(thermal::AmdSensor, u8)>> = IrqLock::new(None);

/// A board's sensor gives the package reading (k243-sensors-1: SCMI on
/// ARM, arch/aarch64/thermal.rs's reader thread): set when its first
/// reading comes, with the limit it is warned near.
static BOARD: AtomicBool = AtomicBool::new(false);

/// The board's sensor no longer read (k243-sensors-1: SCMI's platform
/// stopped answering): its last reading taken back, so THERMAL_INFO
/// says "not read yet" (0) rather than an old temperature as now. The
/// sensor stays the package's, and its next reading is kept again.
#[cfg(target_arch = "aarch64")]
pub fn board_lost() {
    PACKAGE_READING.store(0, Ordering::Relaxed);
}

/// A reading of a board's sensor (k243-sensors-1), in millidegrees, and
/// the zone's limit in °C (0: none - nothing to warn near): kept as the
/// package's, for THERMAL_INFO, and watched as the CPU's are. Called by
/// the reader, not at a tick: SCMI's answer is a firmware call away.
#[cfg(target_arch = "aarch64")]
pub fn board_reading(millicelsius: i32, limit: u8, what: &str) {
    // 0 is "not read yet": a reading at or under 0 °C is kept as 1.
    let celsius = millicelsius.div_euclid(1000).clamp(1, 255) as u8;
    TJ_MAX.store(limit, Ordering::Relaxed);
    PACKAGE_READING.store(celsius, Ordering::Relaxed);
    BOARD.store(true, Ordering::Relaxed);
    if limit != 0 {
        // The zone's trip, not a TjMax: the board's own words.
        match WATCHES[MAX_CPUS].lock().see(thermal::Reading { celsius, critical: false, throttling: false }, limit) {
            Said::Nothing | Said::Critical => {}
            Said::Hot => kprintln!("[thermal] warning: {what} is at {celsius} °C, near its zone's limit of {limit} °C"),
            Said::Cooled => kprintln!("[thermal] {what} has cooled to {celsius} °C"),
        }
    }
}

/// Which sensors there are, found once on the boot CPU (every CPU of a
/// machine has the same).
pub fn init() {
    let found = arch::thermal::sensors();
    CORE.store(found.core, Ordering::Relaxed);
    PACKAGE.store(found.package, Ordering::Relaxed);
    TJ_MAX.store(found.tj_max, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    if let Some((sensor, offset)) = found.amd {
        *AMD.lock() = Some((sensor, offset));
        let at = match sensor {
            thermal::AmdSensor::Northbridge => alloc::string::String::from("the northbridge's register"),
            thermal::AmdSensor::Smn { address, .. } => alloc::format!("SMN {address:#x}"),
        };
        kprintln!("[thermal] AMD's sensor ({at}), the package's temperature; Tctl offset {offset} °C; a warning from {} °C", found.tj_max.saturating_sub(thermal::WARN_BELOW));
        return;
    }
    if found.core {
        kprintln!("[thermal] a sensor in each core{}; TjMax {} °C; a warning from {} °C", if found.package { " and the package" } else { "" }, found.tj_max, found.tj_max.saturating_sub(thermal::WARN_BELOW));
    } else {
        kprintln!("[thermal] no temperature sensor this kernel can read (CPUID leaf 6 on Intel; AMD's from family 10h, through AMD's own bridge)");
    }
}

/// At each timer tick, on every CPU: its sensor read, once a second.
pub fn on_tick(now: u64) {
    #[cfg(target_arch = "x86_64")]
    amd_tick(now);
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

/// AMD's package reading (m7-power-1): CPU 0, once a second.
#[cfg(target_arch = "x86_64")]
fn amd_tick(now: u64) {
    let Some((sensor, offset)) = *AMD.lock() else { return };
    if arch::cpu() != 0 || now < LAST[0].load(Ordering::Relaxed) + crate::interrupts::HZ {
        return;
    }
    LAST[0].store(now, Ordering::Relaxed);
    let range = matches!(sensor, thermal::AmdSensor::Smn { range: true, .. });
    let celsius = thermal::amd_celsius(arch::thermal::amd_value(sensor), range, offset);
    PACKAGE_READING.store(celsius.max(1), Ordering::Relaxed);
    let limit = TJ_MAX.load(Ordering::Relaxed);
    // AMD's register has no critical bit: at the limit is said as hot.
    let said = WATCHES[MAX_CPUS].lock().see(thermal::Reading { celsius, critical: false, throttling: false }, limit);
    say(said, "the CPU package", None, celsius, limit);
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
    if BOARD.load(Ordering::Relaxed) {
        header[0] = abi::thermal::SENSOR_SCMI;
    }
    #[cfg(target_arch = "x86_64")]
    if AMD.lock().is_some() {
        header[0] = abi::thermal::SENSOR_AMD;
    }
    header[1] = u64::from(TJ_MAX.load(Ordering::Relaxed));
    header[2] = u64::from(PACKAGE_READING.load(Ordering::Relaxed));
    header[3] = u64::from(TJ_MAX.load(Ordering::Relaxed).saturating_sub(thermal::WARN_BELOW));
    let count = crate::threads::cpus().min(MAX_CPUS);
    for (slot, reading) in cpus.iter_mut().zip(READINGS.iter().take(count)) {
        *slot = u64::from(reading.load(Ordering::Relaxed));
    }
    count
}
