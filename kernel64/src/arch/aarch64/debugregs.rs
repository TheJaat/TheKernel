//! The debug registers (TheTaaJ K262, the debugger's hardware slots and
//! single-step): DBGBVR/DBGBCR the breakpoints, DBGWVR/DBGWCR the
//! watchpoints, MDSCR_EL1 whether they and single-stepping are on.
//! `kernel64::hwdebug` works out the values; this only writes them, for
//! `debug.rs`.
//!
//! Every slot matches at EL0 only, and MDSCR_EL1.KDE stays clear: the
//! kernel never takes a debug exception of a program's making.
//! Single-stepping is MDSCR_EL1.SS on this CPU together with the
//! program's saved PSTATE.SS (`UserFrame::set_step`); with SS set here
//! and not in the program's state, the step exception would come before
//! its first instruction, so SS is set only while the CPU runs the
//! thread that steps (debug.rs loads it at the switch and at the way
//! back).

use core::arch::asm;
use kernel64::hwdebug::{self, Slots, WATCH_BASE};

pub const CPU: hwdebug::Cpu = hwdebug::Cpu::Aarch64;

/// MDSCR_EL1: single-step, and breakpoints and watchpoints on.
const SS: u64 = 1 << 0;
const MDE: u64 = 1 << 15;

/// Once on each CPU: the OS lock open (it starts locked on some CPUs,
/// and while locked no breakpoint, watchpoint or step happens), and
/// nothing on.
pub fn init_this_cpu() {
    // SAFETY: OSLAR_EL1 = 0 unlocks the debug registers for the kernel;
    // MDSCR_EL1 = 0 turns every debug event off. Neither touches memory.
    unsafe {
        asm!("msr oslar_el1, xzr", "msr mdscr_el1, xzr", "isb", options(nomem, nostack, preserves_flags));
    }
}

/// How many breakpoints and watchpoints this CPU has (ID_AA64DFR0_EL1's
/// BRPs and WRPs, each one less than the count).
pub fn slot_counts() -> (usize, usize) {
    let features: u64;
    // SAFETY: an ID register, read-only.
    unsafe { asm!("mrs {}, id_aa64dfr0_el1", out(reg) features, options(nomem, nostack, preserves_flags)) };
    ((((features >> 12) & 0xf) + 1) as usize, (((features >> 20) & 0xf) + 1) as usize)
}

macro_rules! write_slot {
    ($n:literal, $value:expr, $control:expr, $vr:literal, $cr:literal) => {
        // SAFETY: the slot's control off first, then its value, then its
        // control: never a half-written slot. The values come from
        // hwdebug (EL0 only), so the kernel never matches.
        unsafe {
            asm!(concat!("msr ", $cr, ", xzr"), options(nomem, nostack, preserves_flags));
            asm!(concat!("msr ", $vr, ", {}"), in(reg) $value, options(nomem, nostack, preserves_flags));
            asm!(concat!("msr ", $cr, ", {}"), in(reg) $control, options(nomem, nostack, preserves_flags));
        }
    };
}

fn breakpoint(n: usize, value: u64, control: u64) {
    match n {
        0 => write_slot!(0, value, control, "dbgbvr0_el1", "dbgbcr0_el1"),
        1 => write_slot!(1, value, control, "dbgbvr1_el1", "dbgbcr1_el1"),
        2 => write_slot!(2, value, control, "dbgbvr2_el1", "dbgbcr2_el1"),
        3 => write_slot!(3, value, control, "dbgbvr3_el1", "dbgbcr3_el1"),
        _ => {}
    }
}

fn watchpoint(n: usize, value: u64, control: u64) {
    match n {
        0 => write_slot!(0, value, control, "dbgwvr0_el1", "dbgwcr0_el1"),
        1 => write_slot!(1, value, control, "dbgwvr1_el1", "dbgwcr1_el1"),
        2 => write_slot!(2, value, control, "dbgwvr2_el1", "dbgwcr2_el1"),
        3 => write_slot!(3, value, control, "dbgwvr3_el1", "dbgwcr3_el1"),
        _ => {}
    }
}

/// The process's slots into the registers (None: all off), and
/// single-stepping on or off for the thread about to run.
pub fn apply(slots: Option<&Slots>, step: bool) {
    let (breakpoints, watchpoints) = slot_counts();
    let none: Slots = [None; hwdebug::SLOTS];
    let set = slots.unwrap_or(&none);
    for n in 0..breakpoints.min(WATCH_BASE) {
        match set[n] {
            Some(slot) => breakpoint(n, slot.address, hwdebug::bcr()),
            None => breakpoint(n, 0, 0),
        }
    }
    for n in 0..watchpoints.min(hwdebug::SLOTS - WATCH_BASE) {
        match set[WATCH_BASE + n] {
            Some(slot) => {
                let (value, control) = hwdebug::watch(&slot);
                watchpoint(n, value, control);
            }
            None => watchpoint(n, 0, 0),
        }
    }
    let any = set.iter().any(Option::is_some);
    let mdscr = if any { MDE } else { 0 } | if step { SS } else { 0 };
    // SAFETY: MDSCR_EL1 with KDE clear: debug events at EL0 only.
    unsafe { asm!("msr mdscr_el1, {}", "isb", in(reg) mdscr, options(nomem, nostack, preserves_flags)) };
}
