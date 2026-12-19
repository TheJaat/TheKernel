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
    fn the_ports_and_registers_are_found_only_when_on() {
        assert_eq!(ich9::tco_ports(0x0601, 0x80), Some(0x660));
        assert_eq!(ich9::tco_ports(0x0601, 0x00), None, "ACPI ports off");
        assert_eq!(ich9::tco_ports(0x0001, 0x80), None, "not placed");
        assert_eq!(ich9::chipset_registers(0xFED1_C001), Some(0xFED1_C000));
        assert_eq!(ich9::chipset_registers(0xFED1_C000), None, "off");
    }
}
