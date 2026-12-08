//! Speculation (K110): what the CPU and its firmware guard against. The
//! RISC-V SBI has no interface for it, and the kernel knows nothing of
//! a RISC-V CPU's leaks; so it says that, and does nothing on entering a
//! program.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] RISC-V: no firmware call for speculation, and no known leak to guard against");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
