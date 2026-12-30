//! Measuring power (K247) and the power profile's CPU side (K246), the
//! kernel's part: CPU 0 reads the energy counters once a second at its
//! tick and adds them up; ENERGY_INFO (`energy`, `top`) says what they
//! came to, and sets the profile. Each CPU applies a new profile's
//! speed preference itself at its next tick (an MSR is the CPU's own).
//! The decoding and the rules are `kernel64::energy`'s, tested on the
//! host.

use crate::arch;
use crate::irqlock::IrqLock;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use kernel64::energy::{self, Absent, Counter, Profile, Source};
use kernel64::smp::MAX_CPUS;

/// What the machine has: set once, at boot.
// Before `init` - and for good on AArch64, whose boot does not call it
// (no counters read there yet): the reason that is true there.
static SOURCE: IrqLock<Source> = IrqLock::new(Source::None(if cfg!(target_arch = "x86_64") { Absent::NotThisCpu } else { Absent::NotX86 }));
static SHIFT: AtomicU8 = AtomicU8::new(0);
static HWP: AtomicU8 = AtomicU8::new(0);

struct Counters {
    package: Counter,
    cores: Counter,
    /// The last second's: microjoules each, over nanoseconds.
    last: (u64, u64, u64),
    read_at: u64,
}

static COUNTERS: IrqLock<Counters> = IrqLock::new(Counters { package: Counter::new(), cores: Counter::new(), last: (0, 0, 0), read_at: 0 });
/// When CPU 0 last read them (ticks).
static LAST: AtomicU64 = AtomicU64::new(0);

/// The profile (abi::energy::PROFILE_*), and how many times it has been
/// set: each CPU applies it when its own count is behind.
static PROFILE: AtomicU64 = AtomicU64::new(1);
static SET: AtomicU64 = AtomicU64::new(0);
static APPLIED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// HWP's maximum (pss-2): the ratio of the firmware's `_PPC` limit,
/// handed over with PERF_STATES; 0 leaves the CPU's own. Applied with
/// the preference, by each CPU at its tick.
static HWP_MAX: AtomicU8 = AtomicU8::new(0);
/// The CPU's speed cap (energy-cap-1): abi::energy::CAP_PERCENT's
/// word, 1..=100, 100 none. Set by the `power` service (passive
/// cooling, `_TPC`); the governor's ceiling on its P-state choice
/// (`cap`), and under HWP part of HWP's maximum, applied by each CPU
/// at its tick as the preference is.
static CAP: AtomicU8 = AtomicU8::new(100);
/// Whether a cap was ever applied under HWP: lifting it must then put
/// HWP's maximum back up (to `_PPC`'s, or the CPU's highest), where
/// before any cap the maximum is left as the firmware set it.
static CAPPED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The CPU's speed cap in percent, 1..=100 (energy-cap-1): the
/// governor's ceiling (`kernel64::perf::governor::capped`).
pub fn cap() -> u32 {
    u32::from(CAP.load(Ordering::Relaxed))
}

/// The profile in force (abi::energy::PROFILE_*): the CPU speed's
/// policy is chosen from it (K157, perf::governor).
pub fn profile() -> u64 {
    PROFILE.load(Ordering::Relaxed)
}

/// Which counters there are, found once on the boot CPU.
pub fn init() {
    let cpuid = arch::energy::cpuid();
    let mut source = if cfg!(target_arch = "x86_64") { energy::source(&cpuid) } else { Source::None(Absent::NotX86) };
    if source != Source::None(Absent::NotX86) && energy::hwp(cpuid.leaf6_eax) && !cpuid.hypervisor {
        HWP.store(1, Ordering::Relaxed);
    }
    if matches!(source, Source::Intel | Source::Amd) {
        let (unit, _, _) = arch::energy::read(source);
        match energy::energy_shift(unit) {
            Some(shift) => SHIFT.store(shift as u8, Ordering::Relaxed),
            // A unit MSR of nothing: as good as none.
            None => source = Source::None(Absent::NotThisCpu),
        }
    }
    *SOURCE.lock() = source;
    let hwp = if HWP.load(Ordering::Relaxed) != 0 { "; the CPU chooses its own speed (HWP), guided by the power profile" } else { "" };
    match source {
        Source::Intel | Source::Amd => {
            kprintln!("[energy] {} RAPL counters: the package's and the cores', in units of 1/2^{} J{hwp}", if source == Source::Intel { "Intel's" } else { "AMD's" }, SHIFT.load(Ordering::Relaxed))
        }
        Source::None(why) => kprintln!("[energy] no energy counters: {}{hwp}", absent(why)),
    }
}

pub fn absent(why: Absent) -> &'static str {
    match why {
        Absent::VirtualMachine => "a virtual machine (a hypervisor counts no energy for its guests)",
        Absent::NotThisCpu => "this CPU has none the kernel knows (RAPL: Intel's from Sandy Bridge, AMD's from Zen)",
        Absent::NotX86 => "not read on this architecture yet",
    }
}

/// This CPU's HWP request set again at its next tick (s3-msrs-1): an S3
/// wake resets IA32_PM_ENABLE and IA32_HWP_REQUEST, while `APPLIED`
/// still says this CPU is up to date - so without this the CPU ran on
/// the firmware's own speed control after every wake, whatever the
/// profile.
pub fn apply_again(cpu: usize) {
    if cpu < MAX_CPUS {
        // Never a count `SET` reaches: the next tick's comparison fails.
        APPLIED[cpu].store(u64::MAX, Ordering::Relaxed);
        // And its clock modulation (tstates-apply-1): a wake resets
        // IA32_CLOCK_MODULATION to the full clock too.
        THROTTLED[cpu].store(u64::MAX, Ordering::Relaxed);
    }
}

/// How many times each CPU has written the throttling state in force
/// (kernel64::throttle::APPLIED's count, tstates-apply-1).
static THROTTLED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// At each timer tick, on every CPU: a new profile's preference set on
/// this CPU; and on CPU 0, once a second, the counters read.
pub fn on_tick(now: u64) {
    let cpu = arch::cpu();
    if cpu >= MAX_CPUS {
        return;
    }
    // The T-state in force (tstates-apply-1): written by each CPU to its
    // own IA32_CLOCK_MODULATION, once per change - and never before
    // the power service handed a table the CPU was checked to take.
    #[cfg(target_arch = "x86_64")]
    if let Some((control, count)) = kernel64::throttle::APPLIED.due(THROTTLED[cpu].load(Ordering::Relaxed)) {
        THROTTLED[cpu].store(count, Ordering::Relaxed);
        arch::energy::set_clock_modulation(control);
    }
    let set = SET.load(Ordering::Acquire);
    if APPLIED[cpu].load(Ordering::Relaxed) != set {
        APPLIED[cpu].store(set, Ordering::Relaxed);
        if HWP.load(Ordering::Relaxed) != 0 {
            if let Some(profile) = Profile::from_number(PROFILE.load(Ordering::Relaxed)) {
                // The policy's limits for this CPU (K157,
                // k157-cpu-power-1: the cpupower service's), none by
                // default.
                let limits = &kernel64::cpupower::LIMITS;
                let speed = limits.speed(cpu);
                // HWP's maximum: `_PPC`'s, under the cap (energy-cap-1)
                // and the policy's ceiling - worked out against this
                // CPU's own highest ratio. A ceiling, like a cap, once
                // set must give the speed back when lifted.
                let ppc = u32::from(HWP_MAX.load(Ordering::Relaxed));
                let highest = arch::energy::hwp_highest();
                let ceiling = cap().min(u32::from(speed.max));
                let lowered = CAPPED.load(Ordering::Relaxed) || limits.changes() != 0;
                let max = kernel64::perf::hwp_ceiling(highest, ppc, ceiling, lowered);
                // And its minimum, the policy's floor: written only once a
                // floor was ever set (left as the firmware set it before),
                // never over the maximum (perf::with_hwp_min).
                let min = kernel64::cpupower::hwp_min_ratio(highest, u32::from(speed.min));
                let word = kernel64::cpupower::hwp_word(max, min, limits.floored());
                arch::energy::set_hwp(speed.epp.unwrap_or(profile.epp()), word);
            }
        }
    }
    if cpu != 0 || now < LAST.load(Ordering::Relaxed) + crate::interrupts::HZ {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    let source = *SOURCE.lock();
    if !matches!(source, Source::Intel | Source::Amd) {
        return;
    }
    let (_, package, cores) = arch::energy::read(source);
    let shift = u32::from(SHIFT.load(Ordering::Relaxed));
    let at = crate::threads::now_ns();
    let mut c = COUNTERS.lock();
    let p = c.package.see(package);
    let k = c.cores.see(cores);
    if c.read_at != 0 {
        c.last = (energy::to_microjoules(p, shift), energy::to_microjoules(k, shift), at - c.read_at);
    }
    c.read_at = at;
}

/// Whether the CPU chooses its own speed (HWP): PERF_STATES' table is
/// then not used.
pub fn hwp() -> bool {
    HWP.load(Ordering::Relaxed) != 0
}

/// Every CPU's HWP request written again at its next tick (K157,
/// k157-cpu-power-1): the policy's limits changed.
pub fn apply_all() {
    let _s = STATE.lock();
    SET.fetch_add(1, Ordering::Release);
}

/// HWP's maximum set to `ratio` (0: the CPU's own), with the profile's
/// preference, by every CPU at its next tick (pss-2).
pub fn set_hwp_max(ratio: u8) {
    let _s = STATE.lock();
    HWP_MAX.store(ratio, Ordering::Relaxed);
    SET.fetch_add(1, Ordering::Release);
}

/// The cap set (energy-cap-1): 1..=100, 100 none. Each CPU takes it
/// at its next tick - the governor at its next window (within its
/// window of a few milliseconds: `choose` bounds every choice by it),
/// HWP's maximum with the preference. Said once per change.
fn set_cap(percent: u64) {
    let percent = percent.clamp(1, 100) as u8;
    let s = STATE.lock();
    let was = CAP.swap(percent, Ordering::Relaxed);
    if was == percent {
        return;
    }
    if percent < 100 {
        CAPPED.store(true, Ordering::Relaxed);
    }
    SET.fetch_add(1, Ordering::Release);
    // After the lock, which holds interrupts off.
    drop(s);
    if percent == 100 {
        kprintln!("[energy] the CPU's speed cap lifted (was {was} %)");
    } else {
        kprintln!("[energy] the CPU's speed capped at {percent} % of its fastest (power: passive cooling or the firmware's throttling limit)");
    }
}

/// Sets the profile (abi::energy::PROFILE_*), or the cap (CAP_SET |
/// percent, energy-cap-1); each CPU applies it at its next tick. False
/// for a number that is none.
pub fn set_profile(n: u64) -> bool {
    use abi::energy::*;
    if n & !CAP_MASK == CAP_SET {
        set_cap(cap_percent(n));
        return true;
    }
    let mut s = STATE.lock();
    match n {
        PROFILE_AUTO => s.auto = true,
        SOURCE_MAINS => s.on_battery = Some(false),
        SOURCE_BATTERY => s.on_battery = Some(true),
        THERMAL_SLOW => s.slowed = true,
        THERMAL_NORMAL => s.slowed = false,
        n if Profile::from_number(n).is_some() => {
            s.chosen = n;
            s.auto = false;
        }
        _ => return false,
    }
    let now = energy::effective(s.chosen, s.auto, s.on_battery, s.slowed);
    // Idle CPUs poll before halting only where power is not short
    // (wake-fast-1): not under the saver, not on battery.
    crate::threads::set_poll_power(!energy::packs(now) && s.on_battery != Some(true));
    if now != PROFILE.load(Ordering::Relaxed) {
        PROFILE.store(now, Ordering::Relaxed);
        SET.fetch_add(1, Ordering::Release);
        // The placement follows the profile (K257, sched-29): under the
        // saver - chosen, on battery under `auto`, or a zone too hot - a
        // woken thread takes an idle hyper-thread of a core already
        // awake before it wakes a whole core, so the other cores stay in
        // their deep C-states. The threads packed so run slower, as two
        // share a core: what the saver trades. No change without
        // hyper-threads (sched.rs `offer_from`).
        // The rule itself, host-tested: energy::packs (energy-pack-1).
        let saving = energy::packs(now);
        if saving != SAVING.swap(saving, Ordering::Relaxed) {
            crate::threads::set_energy_saving(saving);
            // Said once per change, for top64-test and for whoever reads
            // the log after a slow spell on battery - after the lock,
            // which holds interrupts off.
            drop(s);
            match (saving, crate::threads::cores_shared()) {
                (true, true) => kprintln!("[sched] the saver profile: a woken thread takes an idle hyper-thread of an awake core before it wakes a whole core"),
                (true, false) => kprintln!("[sched] the saver profile: no CPUs share a core here, so threads are placed as before"),
                (false, _) => kprintln!("[sched] the saver profile ended: woken threads spread over idle cores again"),
            }
        }
    }
    true
}

/// Whether the scheduler packs woken threads (K257): the saver in
/// force. Kept here so that a change is said once.
static SAVING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// What the profile in force comes from (thermal-1): the one chosen,
/// `auto`, the power source the `power` service read, and passive
/// cooling.
struct Choice {
    chosen: u64,
    auto: bool,
    on_battery: Option<bool>,
    slowed: bool,
}

static STATE: IrqLock<Choice> = IrqLock::new(Choice { chosen: abi::energy::PROFILE_BALANCED, auto: false, on_battery: None, slowed: false });

fn flags() -> u64 {
    use abi::energy::*;
    let s = STATE.lock();
    let mut f = 0;
    if s.auto {
        f |= FLAG_AUTO;
    }
    if let Some(battery) = s.on_battery {
        f |= FLAG_SOURCE_KNOWN | if battery { FLAG_ON_BATTERY } else { 0 };
    }
    if s.slowed {
        f |= FLAG_SLOWED;
    }
    f
}

/// ENERGY_INFO's answer: abi::energy's words.
pub fn info() -> [u64; abi::energy::WORDS] {
    let source = *SOURCE.lock();
    let c = COUNTERS.lock();
    let shift = u32::from(SHIFT.load(Ordering::Relaxed));
    let (kind, why) = match source {
        Source::Intel => (abi::energy::SOURCE_INTEL, 0),
        Source::Amd => (abi::energy::SOURCE_AMD, 0),
        Source::None(Absent::VirtualMachine) => (abi::energy::SOURCE_NONE, abi::energy::ABSENT_VIRTUAL_MACHINE),
        Source::None(Absent::NotThisCpu) => (abi::energy::SOURCE_NONE, abi::energy::ABSENT_NOT_THIS_CPU),
        Source::None(Absent::NotX86) => (abi::energy::SOURCE_NONE, abi::energy::ABSENT_NOT_X86),
    };
    [
        kind,
        why,
        c.package.microjoules(shift),
        c.cores.microjoules(shift),
        energy::milliwatts(c.last.0, c.last.2),
        energy::milliwatts(c.last.1, c.last.2),
        PROFILE.load(Ordering::Relaxed),
        u64::from(HWP.load(Ordering::Relaxed)),
        flags(),
        u64::from(CAP.load(Ordering::Relaxed)),
    ]
}
