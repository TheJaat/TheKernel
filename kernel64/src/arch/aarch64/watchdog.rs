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
