//! The other CPUs: none - QEMU's Malta has one core (`-smp` above 1
//! starts more only with a CPS-capable core, which the Loongson cores
//! here are not). And switching the machine off or resetting it:
//! Malta's FPGA software reset (kernel64::mips64::SOFTWARE_RESET).

use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::devicetree::Machine;
use kernel64::mips64::{RESET_VALUE, SOFTWARE_RESET, UNCACHED_WINDOW};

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
    kprintln!("[smp] Malta has one CPU: nothing more to start");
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

/// Resets the board through the FPGA's register - which, with QEMU's
/// `-no-reboot`, ends QEMU: that is "off" too, since Malta has no off
/// QEMU honours without firmware having set up the PIIX4's power
/// management. The register is in ckseg1 (uncached, no TLB), so this
/// works from anywhere, a fatal fault included. If nothing happens, the
/// CPU stops.
pub fn system_power(reset: bool) -> ! {
    if !reset {
        kprintln!("[power] Malta cannot be switched off: resetting it instead (QEMU's -no-reboot ends there)");
        crate::console::drain();
    }
    // SAFETY: the FPGA's software reset register, a 32-bit device
    // register in the uncached window.
    unsafe { ((UNCACHED_WINDOW + SOFTWARE_RESET) as *mut u32).write_volatile(RESET_VALUE) };
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
