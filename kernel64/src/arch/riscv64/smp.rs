//! The other harts. Not started yet: K169 has reached one CPU. Starting
//! them is the SBI's HSM call (`sbi::hart_start`), each to an entry of
//! its own with its own stack - the port contract's step 8. Until then
//! the kernel says how many the tree has and runs on the boot hart.

use kernel64::devicetree::Machine;

/// # Safety
/// Once, on the boot CPU.
pub unsafe fn start(machine: &Machine) {
    let harts = machine.cpus().len();
    if harts > 1 {
        kprintln!("[smp] {harts} harts in the tree; this kernel runs on the boot hart only so far (RISC-V's SMP is the port's next step)");
    } else {
        kprintln!("[smp] one hart");
    }
}

pub fn release() {}

/// No other CPU runs, so none is ever poked.
pub fn poke(_cpus: kernel64::smp::CpuSet) {}

pub fn stop_others() {}

/// Switches the machine off (or resets it): SiFive's test device where
/// the tree has one (QEMU `virt`), else the firmware's SRST call.
pub fn system_power(reset: bool) -> ! {
    if let Some(device) = super::TEST_DEVICE.get() {
        use kernel64::riscv64::test_device::{PASS, RESET};
        // SAFETY: the test device's one register, mapped as device memory.
        unsafe { (device as *mut u32).write_volatile(if reset { RESET } else { PASS }) };
    }
    let error = super::sbi::system_reset(reset);
    kprintln!("[power] the firmware could not {} the machine (SBI error {error})", if reset { "reset" } else { "switch off" });
    super::halt_forever()
}
