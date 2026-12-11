//! Speculation (K110): the kernel knows of no LoongArch leak to guard
//! against, and there is no firmware to ask; so it says that, and does
//! nothing on entering a program - as on RISC-V.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] LoongArch: no firmware call for speculation, and no known leak to guard against");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
