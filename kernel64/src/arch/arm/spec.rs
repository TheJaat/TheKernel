//! Speculation (K110) on ARMv7-A (k175-armv7-1): nothing asked of the
//! firmware yet (SMCCC's ARCH_WORKAROUND calls are AArch64's step), and
//! nothing done on entering a program; the boot says so.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] ARMv7-A: no firmware workaround asked for; nothing done on entering a program");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
