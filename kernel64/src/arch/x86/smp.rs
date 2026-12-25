//! The other CPUs on i686: x86_64's start through the local APIC (INIT,
//! SIPI, a trampoline into 32-bit protected mode this time) is
//! k175-5b's. One CPU until then.

use core::sync::atomic::{AtomicBool, Ordering};

static STOPPING: AtomicBool = AtomicBool::new(false);

pub fn release() {}

/// No other CPU started: tlb.rs's shootdowns have nobody to ask.
pub fn started() -> bool {
    false
}

/// The state dump (K222): no NMI to the others - there are none.
pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// A CPU's APIC id: only the boot CPU's is known (CPUID's, k175-5b).
pub fn apic_id_of(_cpu: usize) -> Option<u32> {
    None
}
