//! Speculation (K110): the kernel guards against no PowerPC64 leak yet
//! (Linux's L1D flush on the way out, its count-cache flush and RFI
//! flush are asked of the hypervisor's H_GET_CPU_CHARACTERISTICS, which
//! is for real machines; QEMU's TCG needs none); it says so, and does
//! nothing on entering a program - as on s390x.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] PowerPC64: no speculation guard set up, and none asked of the machine");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
