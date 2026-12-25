//! Speculation (K110) on i686: x86_64's mitigations (IBRS, the RSB
//! fill, separate tables) are k175-5b-2's; until then nothing is done on
//! entering a program - none runs yet.

use core::sync::atomic::AtomicU64;

pub fn init(_call: Option<kernel64::devicetree::FirmwareCall>) {
    kprintln!("[spec] i686: speculation mitigations not set up yet (k175-5b-2)");
}

pub static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn entering(_cpu: usize, _root: u64) {}

pub fn dropping() -> bool {
    false
}
