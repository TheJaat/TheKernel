//! Pseudo-NMIs (K223, k223-arm-1): with a GICv3, the kernel turns
//! interrupts off by priority (ICC_PMR_EL1), not by PSTATE.I, so that
//! the stop, the dump and the watchdog's timer - given a higher priority
//! - still reach a CPU stuck with its interrupts off. The scheme and its
//! numbers: kernel64's `pnmi` (host-tested). This file reads and writes
//! the registers; the masking itself is in `mod.rs`
//! (`disable_interrupts` and the rest), the way in and out of an
//! exception in `vectors.rs`, and the NMIs' handling in `nmi` below.
//!
//! Where interrupts are masked, and how, with pseudo-NMIs on:
//! - the kernel's "interrupts off" (`disable_interrupts`): PMR_OFF;
//!   "on" (`enable_interrupts`): PMR_ON and PSTATE.I clear;
//! - every exception: the CPU sets PSTATE.I. An IRQ taken with
//!   interrupts on is acknowledged with PMR open and PSTATE.I set, then
//!   handled with PMR_OFF and PSTATE.I clear (an NMI can come during the
//!   handler); one taken while they were off by
//!   priority can only be an NMI, handled with PSTATE.I still set; a
//!   synchronous exception keeps PSTATE.I until its handler turns
//!   interrupts on. On the way out PSTATE.I is set again and PMR put
//!   back as the interrupted code had it (`kernel64::pnmi::exit_pmr`);
//! - the idle loop's `wfi` (`halt_masked`): PSTATE.I set and PMR_ON
//!   around it - an interrupt held back by PMR does not wake `wfi`;
//! - a program's first entry (`enter_user`): PMR_ON before the `eret`;
//! - `halt_forever`: PSTATE.I set, so a stopped CPU takes nothing more.
//!
//! With a GICv2, or `pseudo_nmi=0`, nothing here is used and PSTATE.I
//! is the kernel's mask, as before.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use kernel64::pnmi::{self, Refusal, PMR_OFF, PMR_ON};

/// `pseudo_nmi=0` not given.
static WANTED: AtomicBool = AtomicBool::new(true);
/// Masking by priority, from `decide` on.
static ON: AtomicBool = AtomicBool::new(false);
/// The private interrupts that are NMIs (`pnmi::nmis`); 0 while off.
static NMIS: AtomicU32 = AtomicU32::new(0);

/// `pseudo_nmi=0` on the command line: PSTATE.I as the mask, as with a
/// GICv2 - for a GIC whose priorities misbehave. Before `decide`.
pub fn turn_off() {
    WANTED.store(false, Ordering::Relaxed);
}

/// Masking by priority.
#[inline(always)]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The private interrupts that are NMIs, a bit for each (0 while off):
/// `gic::enable` gives them their priority.
pub fn nmis() -> u32 {
    NMIS.load(Ordering::Relaxed)
}

/// This CPU's priority mask.
#[inline(always)]
pub fn read_pmr() -> u8 {
    let value: u64;
    // SAFETY: only called with pseudo-NMIs on, so on a GICv3 whose
    // system registers `wake_v3` enabled (ICC_SRE_EL1.SRE); reading the
    // mask changes nothing.
    unsafe { asm!("mrs {}, icc_pmr_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as u8
}

/// Sets this CPU's priority mask. A write that masks takes effect at
/// once (writes to PMR are self-synchronising, as the GICv3 architecture
/// describes ICC_PMR_EL1 - Linux needs no
/// barrier there either); one that unmasks is followed by `dsb sy`, so
/// that an interrupt held back meanwhile is signalled now, as Linux's
/// `pmr_sync` does.
#[inline(always)]
pub fn write_pmr(value: u8) {
    // SAFETY: as `read_pmr`; the mask is this CPU's own. Not `nomem`: as
    // `msr daifset` was not for the compiler (sched.rs's note on
    // `disable_interrupts`), the ordering that matters is the locks'.
    unsafe {
        asm!("msr icc_pmr_el1, {}", in(reg) u64::from(value), options(nostack, preserves_flags));
        if value == PMR_ON {
            asm!("dsb sy", options(nostack, preserves_flags));
        }
    }
}

/// Decides, once, on the boot CPU, after `gic::init` and before any
/// interrupt is enabled (so each gets its priority from the start): on
/// a GICv3 with one security state, masking by priority from here.
/// `watchdog_timer`: the physical timer's PPI, the watchdog's NMI.
/// Interrupts masked (PSTATE.I, as since the kernel's first line).
pub fn decide(version: u8, distributor_control: u32, watchdog_timer: u32) -> Result<(), Refusal> {
    pnmi::usable(version, distributor_control, WANTED.load(Ordering::Relaxed))?;
    NMIS.store(pnmi::nmis(Some(watchdog_timer)), Ordering::Relaxed);
    ON.store(true, Ordering::Release);
    setup_here();
    Ok(())
}

/// A started CPU's first step once it is wanted (`secondary_main`,
/// k223-arm-2): the GIC's system registers switched on for EL1
/// (ICC_SRE_EL1.SRE), as `wake_v3` does again later. Everything that
/// masks interrupts reads or writes ICC_PMR_EL1 once pseudo-NMIs are on
/// - the console's lock in a panic, `halt_forever` - and until SRE is
/// set that access is UNDEFINED, or traps to EL2, on a real GICv3. QEMU
/// and KVM give every CPU SRE already, so no boot here shows it (TheJat-
/// WSL's review). Linux has the same order: its secondary CPUs write PMR
/// (`local_daif_restore`) before the GIC driver's per-CPU setup. Only
/// this CPU's own register; the GIC itself is untouched until
/// `gic::init_here`. Nothing without pseudo-NMIs (a GICv2 may have no
/// such register at all).
pub fn system_registers_here() {
    if !on() {
        return;
    }
    // SAFETY: SRE on for this CPU's EL1, as `wake_v3`; EL2's enable was
    // set on the way down (`leave_el2`), and PSTATE.DAIF is all set.
    unsafe {
        asm!(
            "mrs {t}, icc_sre_el1",
            "orr {t}, {t}, #1",
            "msr icc_sre_el1, {t}",
            "isb",
            t = out(reg) _,
            options(nomem, nostack, preserves_flags),
        )
    };
}

/// This CPU's side: the binary point at its least, so that an NMI's
/// group priority is above an ordinary interrupt's and preempts its
/// handler (BPR1 0 is the least there is, raised to the minimum the GIC
/// has; Linux writes 0 too); and the mask at "off" - PSTATE.I is still
/// set, so nothing changes until the kernel turns interrupts on. On the
/// boot CPU from `decide`, on the others (and one started again) from
/// `gic::init_here`, interrupts masked.
pub fn setup_here() {
    if !on() {
        return;
    }
    // SAFETY: ICC_BPR1_EL1 only decides when one interrupt preempts
    // another; this CPU's own, with interrupts masked.
    unsafe { asm!("msr icc_bpr1_el1, xzr", "isb", options(nomem, nostack, preserves_flags)) };
    write_pmr(PMR_OFF);
}

/// Before an ordinary interrupt's handler acknowledges the next one
/// (`interrupt`, `pnmi::Entry::Irq`): PSTATE.I set, so nothing is taken,
/// and PMR open, so the GIC hands over an ordinary interrupt - it hands
/// over only one that PMR lets through. Nothing without pseudo-NMIs.
#[inline(always)]
pub fn before_acknowledge() {
    if on() {
        // SAFETY: sets PSTATE.I only.
        unsafe { asm!("msr daifset, #2", options(nostack, preserves_flags)) };
        write_pmr(PMR_ON);
    }
}

/// An interrupt acknowledged (or none left): ordinary interrupts masked
/// by priority, PSTATE.I cleared - an NMI may now preempt the handler.
/// After the vectors saved ELR and SPSR in the frame, so a nested
/// exception loses nothing. Nothing without pseudo-NMIs.
#[inline(always)]
pub fn after_acknowledge() {
    if on() {
        write_pmr(PMR_OFF);
        // SAFETY: clears PSTATE.I only; PMR now holds back all but NMIs.
        unsafe { asm!("msr daifclr, #2", options(nostack, preserves_flags)) };
    }
}

/// The way out of any exception: PSTATE.I set first - nothing may come
/// between this and the `eret`, which takes PSTATE from SPSR - then the
/// mask as the interrupted code is to have it.
#[inline(always)]
pub fn leaving(pmr: u8) {
    // SAFETY: sets PSTATE.I; the `eret` that follows sets it as SPSR says.
    unsafe { asm!("msr daifset, #2", options(nostack, preserves_flags)) };
    write_pmr(pmr);
}

/// A program's first entry (`enter_user`): PSTATE.I set, then PMR_ON -
/// the `eret` clears PSTATE.I, and the program must be interruptible.
pub fn before_first_entry() {
    if on() {
        leaving(PMR_ON);
    }
}

/// The idle loop's `wfi` (`halt_masked`), called and returning with
/// interrupts masked. A pending interrupt that PMR holds back is not
/// signalled to the CPU and does not end `wfi`: so PSTATE.I is set, PMR
/// opened, and both put back after - as Linux's
/// `__cpu_do_idle_irqprio`. An interrupt that came meanwhile is taken
/// when the idle loop turns interrupts on.
pub fn halt_masked() {
    let daif: u64;
    // SAFETY: reads PSTATE's masks.
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    let pmr = read_pmr();
    // SAFETY: masks by PSTATE.I, opens PMR (nothing is taken with I set),
    // waits, and puts both back. `wfi` changes no register, writes no
    // memory; not `nomem` for the idle loop's reads (mod.rs).
    unsafe {
        asm!("msr daifset, #2", options(nostack, preserves_flags));
        write_pmr(PMR_ON);
        asm!("wfi", options(nostack, preserves_flags));
        write_pmr(pmr);
        asm!("msr daif, {}", in(reg) daif, options(nostack, preserves_flags));
    }
}
