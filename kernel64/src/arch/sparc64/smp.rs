//! The other CPUs: none - QEMU's sun4u has one. And switching the
//! machine off or resetting it: OpenBIOS's `power-off` and `reset-all`,
//! through its client interface (firmware.rs), with its own trap table
//! back for the call.

use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::devicetree::Machine;

static STOPPING: AtomicBool = AtomicBool::new(false);

/// The boot CPU is the only one: always the first.
pub fn boot_place(_machine: &Machine) -> usize {
    0
}

/// Nothing to start.
///
/// # Safety
/// None needed: it starts nothing. (`unsafe` as on the other CPUs.)
pub unsafe fn start(_machine: &Machine) {
    kprintln!("[smp] sun4u has one CPU: nothing more to start");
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

/// Off (or reset) by OpenBIOS: `power-off` - which QEMU's sun4u honours
/// by ending - or `reset-all`, which with `-no-reboot` ends QEMU too.
/// If neither does anything, the CPU stops.
pub fn system_power(reset: bool) -> ! {
    crate::console::drain();
    super::disable_interrupts();
    super::timer::silence();
    if !reset {
        super::firmware::interpret("power-off");
    }
    super::firmware::interpret("reset-all");
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
