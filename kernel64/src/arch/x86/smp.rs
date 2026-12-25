//! The other CPUs on i686: x86_64's start through the local APIC (INIT,
//! SIPI, a trampoline into 32-bit protected mode this time) is
//! k175-5b-2's. One CPU until then: a second one QEMU makes (`-smp 2`)
//! stays parked where the firmware left it.

use core::sync::atomic::{AtomicBool, Ordering};

static STOPPING: AtomicBool = AtomicBool::new(false);

/// How many CPUs the MADT lists, enabled, against the one started - for
/// the boot's line.
pub fn report(listed: usize) {
    if listed > 1 {
        kprintln!("[smp] {listed} CPUs listed; one runs - the others stay parked until k175-5b-2 starts them");
    } else {
        kprintln!("[smp] one CPU");
    }
}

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

/// A CPU's APIC id: none known but the boot CPU's, which callers take
/// from `platform::device_vector` when this says None.
pub fn apic_id_of(_cpu: usize) -> Option<u32> {
    None
}

/// "Choose again" to other CPUs (controller.rs, by path): there are none.
pub fn poke(_cpus: kernel64::smp::CpuSet) {}

/// A TLB flush on other CPUs: there are none.
pub fn send_tlb_flush(_cpus: kernel64::smp::CpuSet) {}
