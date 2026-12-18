//! The hardware watchdog on AArch64 (K223): none yet. QEMU's `virt`
//! has no watchdog device unless asked (`-device` an SBSA generic
//! watchdog is `sbsa-ref`'s); its driver is later. The first layer -
//! a hung CPU found and reported (`kernel/watchdog.rs`) - works here as
//! on x86; the machine then stays stopped rather than resets.

/// None here.
pub fn arm(_ms: u64) -> Option<(&'static str, u64)> {
    None
}

pub fn feed() {}

pub fn hold() {}

pub fn reset_soon(_ms: u64) -> Option<u64> {
    None
}

/// No reset without a firmware call at hand: the kernel stays stopped,
/// its record written, as after a panic.
pub fn reset_now_if_no_hardware() {}

/// The NMI watchdog (nmi-watchdog-1): none here yet. AArch64 has no NMI
/// as x86 has; Linux's pseudo-NMI gives the counter's interrupt (the
/// PMU's PPI) a higher priority in GICv3 and masks the others by
/// priority (ICC_PMR_EL1) instead of PSTATE.I - a change to how this
/// kernel turns interrupts off, everywhere, so later. (RISC-V and
/// LoongArch use this file too: neither has an NMI a kernel can ask.)
pub fn nmi_plan() -> Result<u64, &'static str> {
    Err("no NMI on this architecture yet (AArch64 would need GICv3's pseudo-NMIs)")
}

pub fn nmi_arm_here(_cpu: usize) {}

pub fn nmi_off_here(_cpu: usize) {}

pub fn nmi_forget() {}

pub fn nmi_counter(_cpu: usize) -> bool {
    false
}

pub fn nmi_held() -> bool {
    false
}
