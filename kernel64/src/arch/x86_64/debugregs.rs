//! The debug registers (TheTaaJ K262, the debugger's hardware slots):
//! DR0-DR3 the addresses, DR7 which of them are on and for what, DR6
//! what the last debug exception was for. `kernel64::hwdebug` works out
//! the values; this only reads and writes them, for `debug.rs`.
//!
//! Single-stepping needs nothing here: it is the trap flag in the
//! program's own saved flags (`UserFrame::set_step`).

use core::arch::asm;
use kernel64::hwdebug::{self, Slots};

pub const CPU: hwdebug::Cpu = hwdebug::Cpu::X86_64;

/// Breakpoints and watchpoints: the same four registers.
pub fn slot_counts() -> (usize, usize) {
    (4, 4)
}

/// What DR6 says, and DR6 back to "nothing" (its bits stay set until
/// cleared: the next exception would otherwise look like this one).
pub fn take_dr6() -> u64 {
    let value: u64;
    // SAFETY: DR6 is read and written in ring 0 only (GD is never set,
    // so this does not itself take a debug exception); writing its
    // reset value changes nothing but the status it reports.
    unsafe {
        asm!("mov {}, dr6", out(reg) value, options(nomem, nostack, preserves_flags));
        asm!("mov dr6, {}", in(reg) 0xffff_0ff0u64, options(nomem, nostack, preserves_flags));
    }
    value
}

/// The process's slots into DR0-DR3 and DR7 - or, for None, DR7 off:
/// no slot matches anything. `_step` is AArch64's (MDSCR_EL1.SS).
pub fn apply(slots: Option<&Slots>, _step: bool) {
    let Some(slots) = slots else {
        // SAFETY: DR7 = 0 turns every slot off; nothing else changes.
        unsafe { asm!("mov dr7, {}", in(reg) 0u64, options(nomem, nostack, preserves_flags)) };
        return;
    };
    let address = |n: usize| slots[n].map_or(0, |slot| slot.address);
    // SAFETY: DR7 off first, so that no half-written slot matches; the
    // addresses are the program's own (checked by hwdebug::check), and
    // DR7's local enables make them match in this process's threads
    // only - the switch turns them off for any other (debug.rs). GD
    // stays off.
    unsafe {
        asm!("mov dr7, {}", in(reg) 0u64, options(nomem, nostack, preserves_flags));
        asm!("mov dr0, {}", in(reg) address(0), options(nomem, nostack, preserves_flags));
        asm!("mov dr1, {}", in(reg) address(1), options(nomem, nostack, preserves_flags));
        asm!("mov dr2, {}", in(reg) address(2), options(nomem, nostack, preserves_flags));
        asm!("mov dr3, {}", in(reg) address(3), options(nomem, nostack, preserves_flags));
        asm!("mov dr7, {}", in(reg) hwdebug::dr7(slots), options(nomem, nostack, preserves_flags));
    }
}
