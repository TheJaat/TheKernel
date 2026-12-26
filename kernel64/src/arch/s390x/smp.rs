//! The other CPUs: not started yet (K172's first steps run on one). On
//! s390x they wait stopped until `sigp` restarts them (with a prefix of
//! their own set first) - the next step's work.

use core::sync::atomic::{AtomicBool, Ordering};

static STOPPING: AtomicBool = AtomicBool::new(false);

/// Says how many CPUs are left stopped.
///
/// # Safety
/// None needed: it starts nothing. (`unsafe` as on the other CPUs.)
pub unsafe fn start(cpus: u16) {
    let others = cpus.saturating_sub(1);
    if others > 0 {
        kprintln!("[smp] {others} more CPU(s) configured: left stopped - s390x runs on one CPU so far");
    }
}

pub fn release() {}

/// The state dump (K222): no NMI here, as on AArch64.
pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// Switches the machine off - a disabled wait at the address QEMU takes
/// as "off" (kernel64::s390x::psw::POWER_OFF_ADDRESS) - or resets it
/// (`diag 0x308`, subcode 1: a normal re-IPL, hw/s390x/diag.c). A
/// machine that takes neither stops this CPU.
pub fn system_power(reset: bool) -> ! {
    super::disable_interrupts();
    if reset {
        // SAFETY: asks the machine to reset; returns only if it would not.
        unsafe { core::arch::asm!(".insn rs, 0x83000000, {address}, {subcode}, 0x308", address = in(reg) 0u64, subcode = in(reg) 1u64, options(nostack)) };
    } else {
        super::disabled_wait(kernel64::s390x::psw::POWER_OFF_ADDRESS);
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
