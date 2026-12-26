//! The watchdog (TheTaaJ K223): what decides that the kernel has hung,
//! and the arithmetic of the PC's hardware watchdog - pure, tested on
//! the host. The kernel's side (the binary's `watchdog.rs`) keeps the
//! beats and feeds the hardware.
//!
//! **Two layers.** Each CPU's timer interrupt is its *beat*. A CPU that
//! is meant to be ticking and has not beaten for `HUNG_MS` is hung - it
//! spins with its interrupts off, or is stuck in an interrupt. Another
//! CPU's beat notices it (`hung`): the kernel then writes, into the
//! crash record, where every CPU was (an NMI each: K222's dump) and lets
//! the hardware reset the machine. That is the first layer, and it says
//! where. The second is the hardware's: the ICH9's TCO timer (what q35
//! and Intel PCs have) resets the machine `HARDWARE_MS` after it was last
//! fed - and only a healthy kernel feeds it, from the beats. So a kernel
//! that hangs on every CPU at once, where nothing is left to notice, is
//! still reset; its record says less (the next boot is told the TCO
//! reset it, if the chipset keeps that bit through a reset).
//!
//! **Idle CPUs.** A CPU with nothing to run stops its ticks (K72): it
//! has no beat, and is not hung. Only CPUs that are ticking are
//! watched; a CPU that starts ticking again counts from then.
//!
//! **Every CPU at once** (nmi-watchdog-1). The first layer needs one CPU
//! still beating to notice the others; a hang of every CPU together -
//! all spinning with their interrupts off, or a deadlock between them -
//! left only the hardware's reset, with no record of where any CPU was
//! (journal 735). So each CPU also has its own performance counter
//! count its cycles and raise an NMI every `pmu::NMI_MS` or so: an NMI
//! arrives with interrupts off, and a CPU that finds its own beat older
//! than `HUNG_MS` there (`stuck`) is hung - it writes the record itself.
//! As Linux's hard-lockup detector (`watchdog_hld.c`). A halted CPU
//! counts no cycles, so an idle CPU is not woken by it.

/// A ticking CPU silent this long is hung, in milliseconds. Long, on
/// purpose: an emulated machine on a loaded host has had its CPUs
/// unscheduled for 1.5 s (2026-12-03's night tests, "CPU 0 had no
/// tick"), and a false reset would cost more than a late one.
pub const HUNG_MS: u64 = 10_000;

/// How long the hardware waits, unfed, before it resets the machine,
/// in milliseconds: past `HUNG_MS`, so that the first layer has time to
/// write its record first.
pub const HARDWARE_MS: u64 = 24_000;

/// Once the record is written, the hardware is set to reset this soon.
pub const RESET_SOON_MS: u64 = 2_400;

/// How often the beats are looked at (and the hardware fed), ms.
pub const LOOK_MS: u64 = 500;

/// The ICH9's TCO timer counts in 0.6 s steps.
pub const TCO_STEP_MS: u64 = 600;

/// What TCO_TMR is set to so that the machine resets `ms` after the
/// last feed. The TCO resets at its *second* timeout - the first only
/// says so (and asks for an SMI) - so each is half; and the register
/// holds 2 to 1023 steps (10 bits; 0 and 1 are not allowed).
pub fn tco_steps(ms: u64) -> u16 {
    (ms / 2).div_ceil(TCO_STEP_MS).clamp(2, 0x3FF) as u16
}

/// One CPU, as the beats see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// Not ticking (idle, K72), or not started: not watched.
    Quiet,
    /// Ticking: its last beat, or when it began to tick if that is
    /// later (milliseconds of the clock).
    Since(u64),
}

/// The first hung CPU, and how long it has been silent: a ticking CPU
/// whose last sign of life is more than `HUNG_MS` before `now`.
pub fn hung(now: u64, cpus: impl IntoIterator<Item = Cpu>) -> Option<(usize, u64)> {
    cpus.into_iter().enumerate().find_map(|(n, cpu)| match cpu {
        Cpu::Since(at) if now.saturating_sub(at) > HUNG_MS => Some((n, now - at)),
        _ => None,
    })
}

/// This CPU's own beat, seen from its NMI (nmi-watchdog-1): how long it
/// has been silent if that is past `HUNG_MS` - the same rule as `hung`,
/// for the one CPU that cannot ask another.
pub fn stuck(now: u64, cpu: Cpu) -> Option<u64> {
    hung(now, [cpu]).map(|(_, silent)| silent)
}

/// A beat this recent means its CPU is still ticking, and will look at
/// the others within `LOOK_MS`, ms.
pub const LOOKING_MS: u64 = 2 * LOOK_MS;

/// Whether a CPU other than `me` still beats - and so will find `me`
/// hung at its next look, and write the fuller record (the hung CPU's
/// place as its NMI caught it, the looker's own as "here"; hang-test
/// checks both). The NMI watchdog leaves a hang to the beats then, and
/// reports only when none is left to (nmi-watchdog-1). A beat read after
/// `now` (another CPU's clock) counts as recent.
pub fn others_look(now: u64, me: usize, cpus: impl IntoIterator<Item = Cpu>) -> bool {
    cpus.into_iter().enumerate().any(|(n, cpu)| n != me && matches!(cpu, Cpu::Since(at) if now.saturating_sub(at) <= LOOKING_MS))
}

/// x86's architectural performance counters (Intel SDM 3, 20.2), as the
/// NMI watchdog uses them (nmi-watchdog-1): general counter 0 counts
/// unhalted core cycles and raises an NMI when it overflows.
pub mod pmu {
    /// How often each CPU's counter is meant to raise its NMI, ms: well
    /// under `HUNG_MS`, so a hang is found at most this much late. A
    /// counter that cannot count that far raises it more often.
    pub const NMI_MS: u64 = 2_000;

    /// IA32_PERFEVTSEL0's value: event 0x3C, umask 0 ("UnHalted Core
    /// Cycles", architectural), in user mode (bit 16) and the kernel (17),
    /// an interrupt on overflow (20), counting (22).
    pub const CYCLES_EVENT: u64 = 0x3C | 1 << 16 | 1 << 17 | 1 << 20 | 1 << 22;

    /// A counter written through IA32_PMCx (not its full-width alias,
    /// which not every CPU has) takes bits 31:0, sign-extended: so it can
    /// be set at most this many counts short of overflowing.
    pub const LEGACY_MAX: u64 = (1 << 31) - 1;

    /// What CPUID leaf 0xA says, as used here.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Arch {
        /// The architectural version (1 has no global control or status).
        pub version: u8,
        /// General counters' width in bits.
        pub width: u8,
    }

    /// Why there is no counter to use.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Missing {
        /// Version 0: no architectural counters (TCG, AMD - whose own are
        /// not used yet - or a hypervisor that offers none).
        NoCounters,
        /// No general counter.
        NoGeneral,
        /// The cycles event is not offered (EBX bit 0 set, or EBX's
        /// length too short to cover it).
        NoCycles,
        /// Counters narrower than 32 bits, or wider than 64: not as the
        /// SDM describes.
        Width,
    }

    /// Leaf 0xA's EAX and EBX read: the counters, if usable.
    pub fn decode(eax: u32, ebx: u32) -> Result<Arch, Missing> {
        let version = eax as u8;
        let general = (eax >> 8) as u8;
        let width = (eax >> 16) as u8;
        let events = (eax >> 24) as u8;
        if version == 0 {
            return Err(Missing::NoCounters);
        }
        if general == 0 {
            return Err(Missing::NoGeneral);
        }
        // EBX's bit n set means event n is NOT available; only bits below
        // EAX[31:24] mean anything.
        if events == 0 || ebx & 1 != 0 {
            return Err(Missing::NoCycles);
        }
        if !(32..=64).contains(&width) {
            return Err(Missing::Width);
        }
        Ok(Arch { version, width })
    }

    /// The largest count a counter of `width` bits can be set short of
    /// its overflow and still read as not yet overflowed (`overflowed`)
    /// - and that a legacy write can set.
    fn longest(width: u8) -> u64 {
        let half = 1u64.checked_shl(u32::from(width) - 1).unwrap_or(u64::MAX) - 1;
        half.min(LEGACY_MAX)
    }

    /// Counts to the NMI: `ms` of cycles at the TSC's rate (a core at its
    /// base clock; a faster one gets its NMI sooner), at least 1, at most
    /// what the counter can be set to.
    pub fn period(tsc_hz: u64, ms: u64, width: u8) -> u64 {
        let wanted = u128::from(tsc_hz) * u128::from(ms) / 1000;
        (u64::try_from(wanted).unwrap_or(u64::MAX)).clamp(1, longest(width))
    }

    /// The counter's value `period` counts short of overflowing: what is
    /// written to it. Within `width` bits (as Linux writes it); a legacy
    /// write's sign extension of bit 31 gives the same value, since
    /// `period` is under 2^31.
    pub fn preload(period: u64, width: u8) -> u64 {
        let mask = 1u64.checked_shl(u32::from(width)).map_or(u64::MAX, |top| top - 1);
        period.wrapping_neg() & mask
    }

    /// The counter, as read, has overflowed: started with its top bit set
    /// (`preload`), it has wrapped past zero and that bit is clear. The
    /// version-1 way, which needs no global status register (Linux's too).
    pub fn overflowed(value: u64, width: u8) -> bool {
        let top = 1u64 << (u32::from(width) - 1);
        value & top == 0
    }

    /// How long `period` counts take at the TSC's rate, ms (for the line
    /// that says it).
    pub fn period_ms(period: u64, tsc_hz: u64) -> u64 {
        if tsc_hz == 0 { 0 } else { (u128::from(period) * 1000 / u128::from(tsc_hz)) as u64 }
    }

    /// Which counter the NMI watchdog uses, and how (nmi-watchdog-1 for
    /// Intel, k223-arm-1 for AMD): the MSRs, the event, the width, how
    /// far it may be set, and what global control there is.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Counter {
        /// The event select MSR (Intel's IA32_PERFEVTSEL0, AMD's PERF_CTL0).
        pub control: u32,
        /// The count MSR (IA32_PMC0, PERF_CTR0).
        pub counter: u32,
        /// What `control` is set to: cycles, everywhere, an interrupt on
        /// overflow, counting.
        pub event: u64,
        pub width: u8,
        /// The longest period it can be set to (`period`).
        pub longest: u64,
        pub global: Global,
    }

    /// Global control and overflow status, beside each counter's own.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Global {
        /// Intel version 1, or AMD before PerfMonV2: none - the counter's
        /// enable bit and its top bit are all there is.
        None,
        /// Intel version 2 or later: IA32_PERF_GLOBAL_CTRL (0x38F) bit 0
        /// must be set too, and IA32_PERF_GLOBAL_OVF_CTRL (0x390) bit 0
        /// clears the overflow.
        Intel,
        /// AMD's PerfMonV2 (CPUID 0x80000022 EAX bit 0, Zen 4 on):
        /// PerfCntrGlobalCtl (0xC0000301) bit 0 must be set too, and
        /// PerfCntrGlobalStatusClr (0xC0000302) bit 0 clears the overflow.
        Amd,
    }

    impl Global {
        /// The control MSR and the status-clear MSR, if there are any.
        pub fn registers(self) -> Option<(u32, u32)> {
            match self {
                Global::None => None,
                Global::Intel => Some((0x38F, 0x390)),
                Global::Amd => Some((amd::GLOBAL_CONTROL, amd::GLOBAL_STATUS_CLEAR)),
            }
        }
    }

    /// Intel's architectural counter 0, as leaf 0xA described it.
    pub fn intel(arch: Arch) -> Counter {
        Counter {
            control: 0x186,
            counter: 0xC1,
            event: CYCLES_EVENT,
            width: arch.width,
            longest: longest(arch.width),
            global: if arch.version >= 2 { Global::Intel } else { Global::None },
        }
    }

    /// The same for counters written at their full width (AMD's): any
    /// count short of the top bit.
    fn longest_full(width: u8) -> u64 {
        1u64.checked_shl(u32::from(width) - 1).unwrap_or(u64::MAX) - 1
    }

    /// `period` for a `Counter`: within what that counter can be set to.
    pub fn period_for(counter: &Counter, tsc_hz: u64, ms: u64) -> u64 {
        let wanted = u128::from(tsc_hz) * u128::from(ms) / 1000;
        (u64::try_from(wanted).unwrap_or(u64::MAX)).clamp(1, counter.longest)
    }

    /// AMD's core performance counters (AMD64 APM vol. 2, 13.2; the BKDGs
    /// and PPRs for each family). No CPUID leaf 0xA: leaf 0x8000_0001's
    /// ECX bit 23 (PerfCtrExtCore, family 15h on) says six counters at
    /// 0xC0010200 onwards, control and count interleaved; without it, the
    /// four legacy ones (K7's), controls at 0xC0010000 and counts at
    /// 0xC0010004. Both 48 bits wide, written whole (no sign extension
    /// as Intel's legacy alias has). The event is 0x76, "CPU clocks not
    /// halted" - Linux's `amd_perfmon_event_map` for cycles.
    pub mod amd {
        use super::{Counter, Global};

        pub const LEGACY_CONTROL: u32 = 0xC001_0000;
        pub const LEGACY_COUNTER: u32 = 0xC001_0004;
        pub const CORE_CONTROL: u32 = 0xC001_0200;
        pub const CORE_COUNTER: u32 = 0xC001_0201;
        pub const GLOBAL_CONTROL: u32 = 0xC000_0301;
        pub const GLOBAL_STATUS_CLEAR: u32 = 0xC000_0302;
        /// Event 0x76, user (16) and kernel (17), interrupt (20), on (22):
        /// the same bits as Intel's event select.
        pub const CYCLES_EVENT: u64 = 0x76 | 1 << 16 | 1 << 17 | 1 << 20 | 1 << 22;
        pub const WIDTH: u8 = 48;
        /// CPUID 0x8000_0001 ECX: PerfCtrExtCore.
        pub const PERF_CTR_EXT_CORE: u32 = 1 << 23;

        /// CPUID leaf 0's vendor (EBX, EDX, ECX) is AMD's, or Hygon's
        /// (whose Dhyana is a Zen, with Zen's counters).
        pub fn is_amd(ebx: u32, edx: u32, ecx: u32) -> bool {
            let mut name = [0u8; 12];
            name[..4].copy_from_slice(&ebx.to_le_bytes());
            name[4..8].copy_from_slice(&edx.to_le_bytes());
            name[8..].copy_from_slice(&ecx.to_le_bytes());
            &name == b"AuthenticAMD" || &name == b"HygonGenuine"
        }

        /// The counter to use: `max_extended` is leaf 0x8000_0000's EAX,
        /// `ext_ecx` leaf 0x8000_0001's ECX, `perfmon_eax` leaf
        /// 0x8000_0022's EAX (read only if `max_extended` reaches it).
        pub fn choose(max_extended: u32, ext_ecx: u32, perfmon_eax: u32) -> Counter {
            let core = max_extended >= 0x8000_0001 && ext_ecx & PERF_CTR_EXT_CORE != 0;
            let v2 = max_extended >= 0x8000_0022 && perfmon_eax & 1 != 0;
            let (control, counter) = if core { (CORE_CONTROL, CORE_COUNTER) } else { (LEGACY_CONTROL, LEGACY_COUNTER) };
            Counter {
                control,
                counter,
                event: CYCLES_EVENT,
                width: WIDTH,
                longest: super::longest_full(WIDTH),
                global: if v2 { Global::Amd } else { Global::None },
            }
        }
    }
}

/// Each CPU's last sign of life, as the kernel keeps it (the binary's
/// `watchdog.rs` holds one): milliseconds of the clock, 0 while quiet.
/// Kept here so that its rules - who may write a CPU's word, and when -
/// are tested on the host (watchdog-128).
///
/// Each CPU writes its own word: a beat (`beat`), stopping its ticks
/// (`quiet`), starting them (`ticking`). Only `start` writes another
/// CPU's - and it must not wake a quiet one: a CPU that stopped its
/// ticks to idle before the watching began has no tick to beat with,
/// and nothing would put its word back to 0 until it next ran. Before
/// watchdog-128, `start` stored "now" into every CPU's word; a CPU
/// still idle 10 s later was "hung" (schedbench at 128 CPUs, CPU 88).
pub struct Beats {
    since: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS],
}

impl Default for Beats {
    fn default() -> Self {
        Beats::new()
    }
}

impl Beats {
    pub const fn new() -> Self {
        Beats { since: [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CPUS] }
    }

    /// The watching starts at `now` (non-zero) for the first `cpus`: each
    /// CPU that is ticking counts from now - its word may be old, as
    /// beats were not kept before - and a quiet one stays quiet. A
    /// compare-and-swap, not a load and a store: the CPU may go quiet at
    /// the same moment, and its 0 must not be overwritten.
    pub fn start(&self, now: u64, cpus: usize) {
        use core::sync::atomic::Ordering::Relaxed;
        for slot in self.since.iter().take(cpus) {
            let mut at = slot.load(Relaxed);
            while at != 0 {
                match slot.compare_exchange_weak(at, now, Relaxed, Relaxed) {
                    Ok(_) => break,
                    Err(seen) => at = seen,
                }
            }
        }
    }

    /// A timer tick on `cpu` at `now` (non-zero): watched, from now.
    pub fn beat(&self, cpu: usize, now: u64) {
        if let Some(slot) = self.since.get(cpu) {
            slot.store(now, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// `cpu` stops its ticks to idle: not watched.
    pub fn quiet(&self, cpu: usize) {
        if let Some(slot) = self.since.get(cpu) {
            slot.store(0, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// `cpu`'s ticks start (again) at `now`: watched from then, unless
    /// they never stopped. `now` is asked for only if they had.
    pub fn ticking(&self, cpu: usize, now: impl FnOnce() -> u64) {
        use core::sync::atomic::Ordering::Relaxed;
        if let Some(slot) = self.since.get(cpu) {
            if slot.load(Relaxed) == 0 {
                slot.store(now(), Relaxed);
            }
        }
    }

    /// One CPU's word (the NMI watchdog's own look, nmi-watchdog-1), or
    /// None past `MAX_CPUS`.
    pub fn state(&self, cpu: usize) -> Option<Cpu> {
        self.since.get(cpu).map(|slot| match slot.load(core::sync::atomic::Ordering::Relaxed) {
            0 => Cpu::Quiet,
            at => Cpu::Since(at),
        })
    }

    /// The first `cpus`, as `hung` takes them.
    pub fn states(&self, cpus: usize) -> impl Iterator<Item = Cpu> + '_ {
        self.since.iter().take(cpus).map(|slot| match slot.load(core::sync::atomic::Ordering::Relaxed) {
            0 => Cpu::Quiet,
            at => Cpu::Since(at),
        })
    }
}

/// The ICH9 LPC bridge (q35, and Intel PCs of its age and after): bus
/// 0, device 31, function 0 - its vendor and device in config word 0.
pub mod ich9 {
    pub const DEVICE: (u8, u8, u8) = (0, 31, 0);
    pub const ID: u32 = 0x2918_8086;
    /// Config: PMBASE (the ACPI I/O ports, bits 15:7) and ACPI_CNTL
    /// (bit 7: those ports on).
    pub const PMBASE: u16 = 0x40;
    pub const PMBASE_MASK: u32 = 0xFF80;
    pub const ACPI_CNTL: u16 = 0x44;
    pub const ACPI_ENABLED: u32 = 1 << 7;
    /// Config: RCBA, the chipset configuration registers' memory (bits
    /// 31:14), on in bit 0.
    pub const RCBA: u16 = 0xF0;
    pub const RCBA_ENABLED: u32 = 1;
    pub const RCBA_MASK: u32 = 0xFFFF_C000;
    /// In the chipset registers: GCS, whose NO_REBOOT bit (5) makes the
    /// TCO's second timeout do nothing. Firmware leaves it set.
    pub const GCS: u64 = 0x3410;
    pub const GCS_NO_REBOOT: u32 = 1 << 5;
    /// The TCO registers: 0x60 into the ACPI ports.
    pub const TCO: u16 = 0x60;
    /// Writing anything reloads the timer.
    pub const TCO_RLD: u16 = 0x00;
    /// TCO1_STS: TIMEOUT (bit 3), cleared by writing 1.
    pub const TCO1_STS: u16 = 0x04;
    pub const TCO1_TIMEOUT: u16 = 1 << 3;
    /// TCO2_STS: SECOND_TO_STS (bit 1) - the TCO reset the machine -
    /// and BOOT_STS (bit 2); both cleared by writing 1.
    pub const TCO2_STS: u16 = 0x06;
    pub const TCO2_SECOND_TO: u16 = 1 << 1;
    pub const TCO2_BOOT: u16 = 1 << 2;
    /// TCO1_CNT: TCO_TMR_HLT (bit 11) holds the timer.
    pub const TCO1_CNT: u16 = 0x08;
    pub const TCO1_HALT: u16 = 1 << 11;
    pub const TCO_TMR: u16 = 0x12;

    /// The TCO's first port, from PMBASE and ACPI_CNTL as read: None if
    /// the ACPI ports are off or not placed.
    pub fn tco_ports(pmbase: u32, acpi_cntl: u32) -> Option<u16> {
        let base = pmbase & PMBASE_MASK;
        (acpi_cntl & ACPI_ENABLED != 0 && base != 0).then(|| base as u16 + TCO)
    }

    /// The chipset registers' physical address, from RCBA as read: None
    /// if off.
    pub fn chipset_registers(rcba: u32) -> Option<u64> {
        (rcba & RCBA_ENABLED != 0 && rcba & RCBA_MASK != 0).then(|| u64::from(rcba & RCBA_MASK))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_is_half_the_wait_in_steps_within_the_register() {
        assert_eq!(tco_steps(HARDWARE_MS), 20); // 12 s, twice
        assert_eq!(tco_steps(RESET_SOON_MS), 2);
        assert_eq!(tco_steps(0), 2, "at least 2");
        assert_eq!(tco_steps(10_000_000), 0x3FF, "at most 10 bits");
        assert!(u64::from(tco_steps(HARDWARE_MS)) * 2 * TCO_STEP_MS >= HARDWARE_MS);
    }

    #[test]
    fn the_hardware_waits_past_the_first_layer() {
        assert!(HARDWARE_MS > HUNG_MS + 2 * LOOK_MS + RESET_SOON_MS * 2);
    }

    #[test]
    fn a_ticking_cpu_silent_past_the_limit_is_hung_an_idle_one_never() {
        let now = 100_000;
        assert_eq!(hung(now, [Cpu::Since(now - 50), Cpu::Since(now - 20)]), None);
        assert_eq!(hung(now, [Cpu::Since(now - 50), Cpu::Quiet, Cpu::Since(now - 10_001)]), Some((2, 10_001)));
        assert_eq!(hung(now, [Cpu::Quiet, Cpu::Quiet]), None, "idle for ever is not hung");
        assert_eq!(hung(now, [Cpu::Since(now - HUNG_MS)]), None, "the limit itself is not past it");
        assert_eq!(hung(5, [Cpu::Since(9)]), None, "a beat after now (another CPU's clock read) is not hung");
    }

    /// schedbench at 128 CPUs (watchdog-128): CPU 88 stopped its ticks
    /// to idle before the watching began, and stayed idle; 10 s later it
    /// was "hung". A quiet CPU stays quiet through `start`.
    #[test]
    fn a_cpu_idle_before_the_watching_starts_is_not_hung_later() {
        let beats = Beats::new();
        let (start, cpus) = (5_000, 4);
        // CPU 0 and 2 ran (and stopped beating before the watching: their
        // words are old); CPU 1 and 3 went idle.
        beats.ticking(0, || 100);
        beats.ticking(1, || 100);
        beats.ticking(2, || 200);
        beats.quiet(1);
        beats.start(start, cpus);
        assert_eq!(beats.states(cpus).collect::<std::vec::Vec<_>>(), [Cpu::Since(start), Cpu::Quiet, Cpu::Since(start), Cpu::Quiet]);
        // CPU 0 beats on; CPU 2 stops its ticks; CPU 1 and 3 idle on.
        let later = start + HUNG_MS + 1;
        beats.beat(0, later);
        beats.quiet(2);
        assert_eq!(hung(later, beats.states(cpus)), None, "idle since before the start is not hung");
        // But a ticking CPU that the start counted from, silent since,
        // still is: the start does not hide a real hang.
        beats.ticking(2, || start);
        assert_eq!(hung(later, beats.states(cpus)), Some((2, HUNG_MS + 1)));
    }

    #[test]
    fn ticking_keeps_the_first_time_and_quiet_clears_it() {
        let beats = Beats::new();
        beats.ticking(7, || 10);
        beats.ticking(7, || unreachable!("ticks that never stopped: no clock read"));
        assert_eq!(beats.states(8).nth(7), Some(Cpu::Since(10)));
        beats.quiet(7);
        assert_eq!(beats.states(8).nth(7), Some(Cpu::Quiet));
        // Out of range: nothing, no panic.
        beats.beat(crate::smp::MAX_CPUS, 1);
        beats.quiet(crate::smp::MAX_CPUS);
        beats.ticking(crate::smp::MAX_CPUS, || 1);
    }

    #[test]
    fn a_cpu_sees_itself_hung_by_the_same_rule() {
        let now = 50_000;
        assert_eq!(stuck(now, Cpu::Since(now - HUNG_MS - 1)), Some(HUNG_MS + 1));
        assert_eq!(stuck(now, Cpu::Since(now - HUNG_MS)), None, "the limit itself is not past it");
        assert_eq!(stuck(now, Cpu::Quiet), None, "idle, its ticks stopped: not hung");
        assert_eq!(stuck(now, Cpu::Since(now + 3)), None, "a beat read after now");
    }

    #[test]
    fn a_hang_is_left_to_the_beats_while_another_cpu_still_beats() {
        let now = 80_000;
        let hung = Cpu::Since(now - HUNG_MS - 5);
        assert!(others_look(now, 1, [Cpu::Since(now - 3), hung]), "CPU 0 ticks: it will look");
        assert!(!others_look(now, 1, [Cpu::Quiet, hung]), "CPU 0 idle, its ticks stopped: nobody looks");
        assert!(!others_look(now, 1, [Cpu::Since(now - HUNG_MS - 9), hung]), "CPU 0 hung too: every CPU at once");
        assert!(!others_look(now, 1, [Cpu::Since(now - LOOKING_MS - 1), hung]), "a beat too old to count on");
        assert!(others_look(now, 1, [Cpu::Since(now - LOOKING_MS), hung]), "the limit itself counts");
        assert!(!others_look(now, 0, [hung]), "one CPU: nobody else");
        assert!(!others_look(now, 0, [Cpu::Since(now)]), "this CPU's own beat never counts");
        assert!(others_look(now, 0, [hung, Cpu::Quiet, Cpu::Since(now + 2)]), "a beat read after now");
    }

    #[test]
    fn the_counters_are_used_only_as_the_sdm_describes_them() {
        // KVM's vPMU on a recent Intel CPU: version 2, 4 counters of 48
        // bits, 7 events, all offered.
        assert_eq!(pmu::decode(0x0730_0402, 0), Ok(pmu::Arch { version: 2, width: 48 }));
        assert_eq!(pmu::decode(0, 0), Err(pmu::Missing::NoCounters), "TCG, AMD");
        assert_eq!(pmu::decode(0x0730_0002, 0), Err(pmu::Missing::NoGeneral));
        assert_eq!(pmu::decode(0x0730_0402, 1), Err(pmu::Missing::NoCycles), "cycles not offered");
        assert_eq!(pmu::decode(0x0030_0402, 0), Err(pmu::Missing::NoCycles), "no events described");
        assert_eq!(pmu::decode(0x0718_0402, 0), Err(pmu::Missing::Width), "24 bits");
        assert_eq!(pmu::decode(0x0750_0402, 0), Err(pmu::Missing::Width), "80 bits");
        assert_eq!(pmu::decode(0x0730_0401, 2), Ok(pmu::Arch { version: 1, width: 48 }), "other events missing: still usable");
    }

    #[test]
    fn the_period_is_the_wanted_time_within_what_the_counter_takes() {
        // 1 GHz: 2 s is 2e9 counts, under 2^31.
        assert_eq!(pmu::period(1_000_000_000, pmu::NMI_MS, 48), 2_000_000_000);
        // 3 GHz: 6e9 is past a legacy write's reach - capped, so its NMI
        // comes every ~0.7 s instead, still well under HUNG_MS.
        assert_eq!(pmu::period(3_000_000_000, pmu::NMI_MS, 48), pmu::LEGACY_MAX);
        assert!(pmu::period_ms(pmu::period(5_000_000_000, pmu::NMI_MS, 48), 5_000_000_000) * 4 < HUNG_MS);
        // A 32-bit counter: under 2^31 too, or its top bit would not start set.
        assert_eq!(pmu::period(3_000_000_000, pmu::NMI_MS, 32), (1 << 31) - 1);
        assert_eq!(pmu::period(0, pmu::NMI_MS, 48), 1, "a TSC rate not known: at least 1");
        assert_eq!(pmu::period(u64::MAX, u64::MAX, 64), pmu::LEGACY_MAX, "no overflow on the way");
    }

    #[test]
    fn a_preloaded_counter_overflows_after_its_period_and_not_before() {
        for width in [32u8, 40, 48, 64] {
            for period in [1u64, 1000, pmu::LEGACY_MAX] {
                let start = pmu::preload(period, width);
                let mask = if width == 64 { u64::MAX } else { (1u64 << width) - 1 };
                assert!(!pmu::overflowed(start, width), "set: not overflowed ({width} bits, {period})");
                let before = start.wrapping_add(period - 1) & mask;
                assert!(!pmu::overflowed(before, width), "one count short ({width} bits, {period})");
                let after = start.wrapping_add(period) & mask;
                assert_eq!(after, 0, "wrapped to 0 at its period");
                assert!(pmu::overflowed(after, width));
                // A legacy write: bits 31:0, sign-extended to the width.
                let low = start as u32;
                let extended = (i64::from(low as i32) as u64) & mask;
                assert_eq!(extended, start, "a legacy write sets the same value ({width} bits, {period})");
            }
        }
    }

    #[test]
    fn the_cycles_event_counts_everywhere_and_interrupts() {
        assert_eq!(pmu::CYCLES_EVENT & 0xFF, 0x3C);
        assert_eq!(pmu::CYCLES_EVENT >> 8 & 0xFF, 0, "umask 0");
        assert_eq!(pmu::CYCLES_EVENT, 0x0053_003C);
    }

    #[test]
    fn amds_counters_are_chosen_by_what_cpuid_says() {
        use pmu::{amd, Global};
        // "AuthenticAMD" as leaf 0 gives it: EBX "Auth", EDX "enti", ECX "cAMD".
        assert!(amd::is_amd(0x6874_7541, 0x6974_6E65, 0x444D_4163));
        assert!(amd::is_amd(0x6F67_7948, 0x6E65_476E, 0x656E_6975), "HygonGenuine");
        assert!(!amd::is_amd(0x756E_6547, 0x4965_6E69, 0x6C65_746E), "GenuineIntel");
        // Zen 3 (no PerfMonV2): the core counters, no global control.
        let zen3 = amd::choose(0x8000_0021, amd::PERF_CTR_EXT_CORE, 0);
        assert_eq!((zen3.control, zen3.counter, zen3.global), (0xC001_0200, 0xC001_0201, Global::None));
        // Zen 4: and PerfMonV2's global control.
        let zen4 = amd::choose(0x8000_0028, amd::PERF_CTR_EXT_CORE, 1);
        assert_eq!((zen4.control, zen4.counter, zen4.global), (0xC001_0200, 0xC001_0201, Global::Amd));
        assert_eq!(Global::Amd.registers(), Some((0xC000_0301, 0xC000_0302)));
        // A K8, or KVM offering only the legacy four: K7's MSRs.
        let k8 = amd::choose(0x8000_0018, 0, 0);
        assert_eq!((k8.control, k8.counter, k8.global), (0xC001_0000, 0xC001_0004, Global::None));
        // Leaf 0x8000_0022 past the maximum: its EAX means nothing.
        assert_eq!(amd::choose(0x8000_0021, amd::PERF_CTR_EXT_CORE, 1).global, Global::None);
        // Leaf 0x8000_0001 past the maximum: its ECX means nothing.
        assert_eq!(amd::choose(0x8000_0000, amd::PERF_CTR_EXT_CORE, 0).control, amd::LEGACY_CONTROL);
        // Cycles not halted, everywhere, interrupting, on.
        assert_eq!(amd::CYCLES_EVENT, 0x0053_0076);
    }

    #[test]
    fn amds_full_width_counters_take_the_whole_period() {
        use pmu::amd;
        let zen = amd::choose(0x8000_0021, amd::PERF_CTR_EXT_CORE, 0);
        // 3 GHz, 2 s: 6e9, past Intel's legacy cap, whole here.
        assert_eq!(pmu::period_for(&zen, 3_000_000_000, pmu::NMI_MS), 6_000_000_000);
        assert_eq!(pmu::period_for(&zen, u64::MAX, u64::MAX), (1 << 47) - 1, "under the top bit");
        assert_eq!(pmu::period_for(&zen, 0, pmu::NMI_MS), 1);
        // And it overflows after it, as Intel's.
        let period = 6_000_000_000;
        let start = pmu::preload(period, zen.width);
        assert!(!pmu::overflowed(start, zen.width));
        assert!(!pmu::overflowed((start + period - 1) & ((1 << 48) - 1), zen.width));
        assert!(pmu::overflowed((start + period) & ((1 << 48) - 1), zen.width));
        // Intel's choice is unchanged: the legacy cap, its global by version.
        let intel = pmu::intel(pmu::Arch { version: 2, width: 48 });
        assert_eq!((intel.control, intel.counter, intel.event), (0x186, 0xC1, pmu::CYCLES_EVENT));
        assert_eq!(pmu::period_for(&intel, 3_000_000_000, pmu::NMI_MS), pmu::LEGACY_MAX);
        assert_eq!(intel.global, pmu::Global::Intel);
        assert_eq!(pmu::intel(pmu::Arch { version: 1, width: 40 }).global, pmu::Global::None);
    }

    #[test]
    fn the_ports_and_registers_are_found_only_when_on() {
        assert_eq!(ich9::tco_ports(0x0601, 0x80), Some(0x660));
        assert_eq!(ich9::tco_ports(0x0601, 0x00), None, "ACPI ports off");
        assert_eq!(ich9::tco_ports(0x0001, 0x80), None, "not placed");
        assert_eq!(ich9::chipset_registers(0xFED1_C001), Some(0xFED1_C000));
        assert_eq!(ich9::chipset_registers(0xFED1_C000), None, "off");
    }
}
