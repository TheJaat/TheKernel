//! Speculation (K110): the kernel guards against no s390x leak yet
//! (Linux's expolines and its branch-prediction blocking are for real
//! machines' firmware facilities, which QEMU's CPU does not report); it
//! says so, and does nothing on entering a program - as on RISC-V.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] s390x: no speculation guard set up, and none asked of the machine");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
