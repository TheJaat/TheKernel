//! Speculation (K110): the kernel knows of no SPARC64 leak to guard
//! against, and OpenBIOS has no call to ask about it; so it says that, and does
//! nothing on entering a program - as on RISC-V.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] SPARC64: no firmware call for speculation, and no known leak to guard against");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
