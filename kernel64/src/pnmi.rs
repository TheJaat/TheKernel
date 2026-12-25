//! Pseudo-NMIs on AArch64 (K223, k223-arm-1): GICv3's priority mask
//! (ICC_PMR_EL1) as the kernel's "interrupts off", so that the few
//! interrupts given a higher priority still arrive - an NMI, as x86 has
//! one. What is decided here is host-tested; the kernel's
//! `arch/aarch64` does the reading and writing.
//!
//! The CPU's own mask, PSTATE.I, masks every interrupt. The GIC's
//! CPU interface signals an interrupt only if its priority is higher
//! (numerically lower) than the value in PMR. So the kernel turns
//! interrupts off by writing `PMR_OFF` - which the kernel's ordinary
//! interrupts (`IRQ_PRIORITY`) do not pass and the pseudo-NMIs
//! (`NMI_PRIORITY`) do - and on by writing `PMR_ON`, PSTATE.I clear
//! both times. PSTATE.I is still set by the CPU itself on every
//! exception, and by the few places that must hold back even an NMI
//! (`halt_forever`, the way into a program). Interrupts are on only
//! when both let ordinary ones through: `irqs_on`. This is Linux's
//! arm64 pseudo-NMI (`CONFIG_ARM64_PSEUDO_NMI`), with its numbers.
//!
//! Which interrupts are NMIs: the watchdog's (each CPU's physical
//! timer), and the two software interrupts the kernel sends a CPU that
//! may be stuck with its interrupts off - "stop" and "dump" - as x86
//! sends NMIs for both.

use crate::gic::{SOFTWARE_DUMP, SOFTWARE_STOP};

/// The priority of every ordinary interrupt (`gic::PRIORITY`).
pub const IRQ_PRIORITY: u8 = crate::gic::PRIORITY;
/// The pseudo-NMIs' priority: above `PMR_OFF`.
pub const NMI_PRIORITY: u8 = 0x20;
/// PMR with interrupts on: ordinary interrupts pass (Linux's
/// DEFAULT_PMR_VALUE).
pub const PMR_ON: u8 = 0xF0;
/// PMR with interrupts off: only `NMI_PRIORITY` passes (Linux's
/// GIC_PRIO_IRQOFF).
pub const PMR_OFF: u8 = 0x60;

// Each kind of interrupt is let through by the masks it must be and
// held back by the others: the whole scheme in four lines.
const _: () = assert!(NMI_PRIORITY < PMR_OFF && PMR_OFF <= IRQ_PRIORITY && IRQ_PRIORITY < PMR_ON);
// And all four are kept by a GIC with only 4 priority bits (the
// fewest the architecture allows; QEMU and KVM have 5): the low bits
// of a priority it does not implement read as zero.
const _: () = assert!(NMI_PRIORITY & 0x0F == 0 && PMR_OFF & 0x0F == 0 && IRQ_PRIORITY & 0x0F == 0 && PMR_ON & 0x0F == 0);

/// PSTATE.I as `mrs daif` shows it.
pub const DAIF_I: u64 = 1 << 7;

/// GICD_CTLR.DS: the GIC has one security state ("security disabled"),
/// so priorities read and write as they are, with no Non-secure view.
pub const DISTRIBUTOR_SECURITY_DISABLED: u32 = 1 << 6;

/// Whether the GIC's CPU interface signals an interrupt of `priority`
/// to a CPU whose mask is `pmr`: only if it is higher - numerically
/// lower (GICv3, 4.8).
pub fn passes(priority: u8, pmr: u8) -> bool {
    priority < pmr
}

/// Interrupts on, by both masks: PSTATE.I clear, and ordinary
/// interrupts through the priority mask.
pub fn irqs_on(daif: u64, pmr: u8) -> bool {
    daif & DAIF_I == 0 && passes(IRQ_PRIORITY, pmr)
}

/// Why pseudo-NMIs are not used on a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `pseudo_nmi=0` on the command line.
    Off,
    /// A GICv2: its mask is a memory-mapped register, not the CPU's, and
    /// the kernel keeps PSTATE.I there.
    NotGicV3,
    /// Two security states (GICD_CTLR.DS clear): a Non-secure kernel sees
    /// priorities shifted, and whether PMR is too depends on the firmware
    /// (SCR_EL3.FIQ) - Linux's `gic_prio_init` table. Not handled yet:
    /// QEMU's `virt` without `secure=on` and KVM's virtual GIC have one
    /// state.
    TwoSecurityStates,
}

impl Refusal {
    pub fn why(self) -> &'static str {
        match self {
            Refusal::Off => "pseudo_nmi=0",
            Refusal::NotGicV3 => "a GICv2, whose priority mask is not the CPU's",
            Refusal::TwoSecurityStates => "the GIC has two security states (GICD_CTLR.DS clear), whose shifted priorities are not handled yet",
        }
    }
}

/// Whether to mask by priority: a GICv3 (`version`) with one security
/// state (`distributor_control`, GICD_CTLR as read), and not turned off.
pub fn usable(version: u8, distributor_control: u32, wanted: bool) -> Result<(), Refusal> {
    if !wanted {
        return Err(Refusal::Off);
    }
    if version != 3 {
        return Err(Refusal::NotGicV3);
    }
    if distributor_control & DISTRIBUTOR_SECURITY_DISABLED == 0 {
        return Err(Refusal::TwoSecurityStates);
    }
    Ok(())
}

/// What an exception's way in does with the masks, by the vector slot it
/// came through and PMR as the interrupted code had it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// An interrupt taken while ordinary ones were masked by priority:
    /// it can only be a pseudo-NMI. Handled with PSTATE.I still set,
    /// taking no lock and switching no thread.
    NmiOnly,
    /// An ordinary interrupt (or an NMI that came while they were on):
    /// acknowledged with PMR open and PSTATE.I set - the GIC hands over
    /// only what PMR lets through - then handled with ordinary interrupts
    /// masked by priority and PSTATE.I cleared, so that an NMI still
    /// comes during the handler: a hang inside one is found too.
    Irq,
    /// A synchronous exception or an SError: PSTATE.I stays as the CPU
    /// set it, until the handler turns interrupts on - its syndrome
    /// (ESR_EL1, FAR_EL1) is read before anything could replace it.
    Other,
}

/// Slots 1, 5, 9 and 13 are IRQs (vectors.rs).
pub fn entry(vector: u64, entry_pmr: u8) -> Entry {
    if vector % 4 != 1 || vector >= 16 {
        Entry::Other
    } else if passes(IRQ_PRIORITY, entry_pmr) {
        Entry::Irq
    } else {
        Entry::NmiOnly
    }
}

/// PMR on the way out of an exception: as the interrupted code had it -
/// a thread switched away inside the handler comes back here with
/// whatever the thread that switched to it left - and always `PMR_ON` to
/// a program, which runs with interrupts on.
pub fn exit_pmr(entry_pmr: u8, to_program: bool) -> u8 {
    if to_program { PMR_ON } else { entry_pmr }
}

/// Which of the private interrupts (0-31: SGIs and PPIs) are NMIs: a bit
/// for each. The watchdog's timer is a PPI given by the device tree.
pub fn nmis(watchdog_timer: Option<u32>) -> u32 {
    let mut bits = 1 << SOFTWARE_STOP | 1 << SOFTWARE_DUMP;
    if let Some(id) = watchdog_timer.filter(|&id| id < 32) {
        bits |= 1 << id;
    }
    bits
}

/// The priority to give interrupt `id`: an NMI's if it is in `nmis` (and
/// pseudo-NMIs are on, else `nmis` is 0), the ordinary one otherwise.
pub fn priority_for(id: u32, nmis: u32) -> u8 {
    if id < 32 && nmis & (1 << id) != 0 { NMI_PRIORITY } else { IRQ_PRIORITY }
}

/// The watchdog's timer (each CPU's physical timer): how many counter
/// steps from now its next NMI is, for `ms` at `hz` - at least 1. The
/// compare value is 64 bits (CNTP_CVAL_EL0), so no cap is needed as
/// CNTP_TVAL_EL0's 32 would.
pub fn timer_period(hz: u64, ms: u64) -> u64 {
    let steps = u128::from(hz) * u128::from(ms) / 1000;
    u64::try_from(steps).unwrap_or(u64::MAX).max(1)
}

/// CNTP_CTL_EL0's bits: ENABLE (0), IMASK (1), ISTATUS (2).
pub mod timer_control {
    pub const ENABLE: u64 = 1;
    pub const MASKED: u64 = 1 << 1;
    pub const FIRED: u64 = 1 << 2;

    /// The timer's condition is met and it is on: its NMI is the
    /// watchdog's. (ISTATUS is set whatever IMASK says.)
    pub fn fired(control: u64) -> bool {
        control & ENABLE != 0 && control & FIRED != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_masks_ordinary_interrupts_and_lets_nmis_through() {
        // The whole point: with interrupts "off", only an NMI arrives.
        assert!(!passes(IRQ_PRIORITY, PMR_OFF));
        assert!(passes(NMI_PRIORITY, PMR_OFF));
        // With them on, both arrive.
        assert!(passes(IRQ_PRIORITY, PMR_ON));
        assert!(passes(NMI_PRIORITY, PMR_ON));
        // The boot's mask (0xFF, every priority) lets both through too.
        assert!(passes(IRQ_PRIORITY, 0xFF) && passes(NMI_PRIORITY, 0xFF));
        // Equal is not higher: a mask of exactly the priority holds it.
        assert!(!passes(IRQ_PRIORITY, IRQ_PRIORITY));
    }

    #[test]
    fn interrupts_are_on_only_when_both_masks_say_so() {
        assert!(irqs_on(0, PMR_ON));
        assert!(!irqs_on(DAIF_I, PMR_ON), "PSTATE.I alone is off");
        assert!(!irqs_on(0, PMR_OFF), "PMR alone is off");
        assert!(!irqs_on(DAIF_I, PMR_OFF));
        // The other DAIF bits (D, A, F) do not mask IRQs.
        assert!(irqs_on(0b1011 << 6 & !DAIF_I, PMR_ON));
        // A CPU still at the boot's 0xFF with PSTATE.I clear: on.
        assert!(irqs_on(0, 0xFF));
    }

    #[test]
    fn only_a_gicv3_with_one_security_state_and_not_turned_off_masks_by_priority() {
        let ds = DISTRIBUTOR_SECURITY_DISABLED;
        assert_eq!(usable(3, ds | 0x13, true), Ok(()));
        assert_eq!(usable(3, ds, false), Err(Refusal::Off));
        assert_eq!(usable(2, ds, true), Err(Refusal::NotGicV3));
        assert_eq!(usable(0, ds, true), Err(Refusal::NotGicV3));
        assert_eq!(usable(3, 0x13, true), Err(Refusal::TwoSecurityStates));
        // Turned off wins, whatever the GIC.
        assert_eq!(usable(2, 0, false), Err(Refusal::Off));
    }

    #[test]
    fn an_interrupt_taken_while_masked_by_priority_is_handled_as_an_nmi() {
        // Slots 1, 5, 9, 13: IRQs from the four places.
        for vector in [1, 5, 9, 13] {
            assert_eq!(entry(vector, PMR_ON), Entry::Irq);
            assert_eq!(entry(vector, 0xFF), Entry::Irq);
            assert_eq!(entry(vector, PMR_OFF), Entry::NmiOnly);
        }
        // Synchronous (0, 4, 8, 12), FIQ (2, ...), SError (3, ...) and the
        // stack's end (16): never an NMI, whatever PMR was.
        for vector in [0, 2, 3, 4, 6, 7, 8, 10, 11, 12, 14, 15, 16, 17] {
            assert_eq!(entry(vector, PMR_OFF), Entry::Other, "vector {vector}");
            assert_eq!(entry(vector, PMR_ON), Entry::Other, "vector {vector}");
        }
    }

    #[test]
    fn a_program_is_always_returned_to_with_interrupts_on() {
        assert_eq!(exit_pmr(PMR_OFF, true), PMR_ON);
        assert_eq!(exit_pmr(PMR_ON, true), PMR_ON);
        // The kernel gets back what it had.
        assert_eq!(exit_pmr(PMR_OFF, false), PMR_OFF);
        assert_eq!(exit_pmr(PMR_ON, false), PMR_ON);
    }

    #[test]
    fn the_stop_the_dump_and_the_watchdogs_timer_are_nmis_and_nothing_else() {
        let bits = nmis(Some(30));
        assert_eq!(priority_for(SOFTWARE_STOP, bits), NMI_PRIORITY);
        assert_eq!(priority_for(SOFTWARE_DUMP, bits), NMI_PRIORITY);
        assert_eq!(priority_for(30, bits), NMI_PRIORITY);
        // The reschedule SGI and the tick (the virtual timer) are not.
        assert_eq!(priority_for(crate::gic::SOFTWARE_RESCHEDULE, bits), IRQ_PRIORITY);
        assert_eq!(priority_for(27, bits), IRQ_PRIORITY);
        // A device's line, whatever its number.
        assert_eq!(priority_for(33, bits), IRQ_PRIORITY);
        assert_eq!(priority_for(30 + 32, bits), IRQ_PRIORITY);
        // No timer named, or one out of range: the SGIs only.
        assert_eq!(nmis(None), 1 << SOFTWARE_STOP | 1 << SOFTWARE_DUMP);
        assert_eq!(nmis(Some(40)), nmis(None));
        // Pseudo-NMIs off: everything ordinary.
        assert_eq!(priority_for(SOFTWARE_STOP, 0), IRQ_PRIORITY);
    }

    #[test]
    fn the_watchdogs_timer_comes_after_the_wanted_time() {
        // QEMU's 62.5 MHz counter, 2 s.
        assert_eq!(timer_period(62_500_000, 2_000), 125_000_000);
        // A 1 GHz counter (Armv8.6's): past what CNTP_TVAL's 32 bits
        // hold, kept whole.
        assert_eq!(timer_period(1_000_000_000, 2_000), 2_000_000_000);
        assert_eq!(timer_period(1_000_000_000, 5_000), 5_000_000_000);
        assert_eq!(timer_period(0, 2_000), 1);
        assert_eq!(timer_period(u64::MAX, u64::MAX), u64::MAX);
    }

    #[test]
    fn the_timers_nmi_is_its_own_only_when_it_is_on_and_has_fired() {
        use timer_control::*;
        assert!(fired(ENABLE | FIRED));
        assert!(fired(ENABLE | FIRED | MASKED));
        assert!(!fired(ENABLE));
        assert!(!fired(FIRED), "a timer switched off");
        assert!(!fired(0));
    }
}
