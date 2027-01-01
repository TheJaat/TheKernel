//! The hardware watchdog where the kernel has none to drive (K223):
//! RISC-V, LoongArch, x86 (32-bit), ARMv7, MIPS64, PowerPC64, s390x and
//! SPARC64. The first layer - a hung CPU found by another
//! CPU's beat and reported (`kernel/watchdog.rs`) - works here as on
//! x86-64; the machine then stays stopped rather than resets. (AArch64's
//! was this file until k223-arm-1 gave it the SBSA watchdog and
//! pseudo-NMIs: `arch/aarch64/watchdog.rs`.)

/// How an NMI watchdog would be named in the log: there is none.
pub const NMI_WHAT: &str = "NMI watchdog";
pub const NMI_EVERY: &str = "each CPU raises an NMI";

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

/// No NMI a kernel can ask for: RISC-V's and LoongArch's interrupts have
/// no priority above the kernel's mask that the kernel controls.
pub fn nmi_plan() -> Result<u64, &'static str> {
    Err("no NMI on this architecture")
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
