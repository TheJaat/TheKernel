//! Speculation (K110), on AArch64: what a program can learn from what the
//! CPU guessed and undid. x86's account is in arch/x86_64/spec.rs.
//!
//! The CPU says what it is safe from in ID_AA64PFR0_EL1:
//!
//!   CSV2 (bits 56-59)  its branch guesses cannot be trained by another
//!                      context (Spectre v2)
//!   CSV3 (bits 60-63)  it never reads kernel memory ahead of a check
//!                      that would refuse it (Meltdown; K94)
//!
//! Older CPUs leave the fields 0 whatever they are. For Spectre v2 the
//! cure is the firmware's: SMCCC's ARCH_WORKAROUND_1, a call that makes
//! the CPU forget its guesses, made here at each switch from one program
//! to another - if the firmware says it has it (SMCCC 1.1 or later, and
//! ARCH_FEATURES says yes). For Meltdown the only Arm design known to
//! leak is the Cortex-A75; on it, and on any CPU not known to be safe,
//! the kernel keeps its tables from programs (K94, split.rs).

use core::arch::asm;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use kernel64::aarch64::Meltdown;
use kernel64::devicetree::FirmwareCall;
use kernel64::smp::MAX_CPUS;

const SMCCC_VERSION: u64 = 0x8000_0000;
const SMCCC_ARCH_FEATURES: u64 = 0x8000_0001;
const ARCH_WORKAROUND_1: u64 = 0x8000_8000;

/// 0: no workaround; 1: by `hvc`; 2: by `smc`.
static WORKAROUND: AtomicU8 = AtomicU8::new(0);

fn field(register: u64, at: u32) -> u64 {
    (register >> at) & 0xF
}

/// Asks the CPU and the firmware, once, on the boot CPU; says what is
/// done.
pub fn init(call: Option<FirmwareCall>) {
    let pfr0: u64;
    let midr: u64;
    // SAFETY: reading ID registers changes nothing.
    unsafe {
        asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0, options(nomem, nostack, preserves_flags));
        asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack, preserves_flags));
    }
    let csv2 = field(pfr0, 56) != 0;
    // Arm's own designs: implementer 0x41; the Cortex-A75 is part 0xD0A.
    let a75 = (midr >> 24) & 0xFF == 0x41 && (midr >> 4) & 0xFFF == 0xD0A;
    let mut how = "not needed (CSV2)";
    if !csv2 {
        how = "no firmware call for it";
        if let Some(call) = call {
            // SAFETY: SMCCC_VERSION and ARCH_FEATURES only answer.
            let version = unsafe { super::smp::firmware(call, SMCCC_VERSION, 0, 0, 0) } as i32;
            // SAFETY: as above - asking whether the workaround is there
            // changes nothing.
            let has = version >= 0x1_0001 && (unsafe { super::smp::firmware(call, SMCCC_ARCH_FEATURES, ARCH_WORKAROUND_1, 0, 0) } as i32) >= 0;
            if has {
                WORKAROUND.store(if call == FirmwareCall::Hvc { 1 } else { 2 }, Ordering::Relaxed);
                how = "yes (the firmware's ARCH_WORKAROUND_1)";
            }
        }
    }
    kprintln!(
        "[cpu] speculation: guesses dropped between programs: {how}; kernel memory read ahead of a check (Meltdown): {}",
        // The same decision as split.rs's line (k94-a64-2: this said
        // "not known to" while separate tables were on for a CPU not
        // known to be safe).
        match (kernel64::aarch64::meltdown(midr, pfr0), super::split::decided()) {
            (Meltdown::SafeBySaying, _) => "no (CSV3)",
            (Meltdown::SafeByDesign, _) => "no (a design known not to)",
            (Meltdown::Leaks, true) if a75 => "YES - a Cortex-A75: the kernel's tables kept from programs (K94)",
            (Meltdown::Leaks, true) => "possibly - not known to be safe: the kernel's tables kept from programs (K94)",
            (Meltdown::Leaks, false) => "possibly - not known to be safe, and the kernel's tables NOT kept from programs",
            (Meltdown::CannotSeparate, _) => "possibly - a ThunderX with erratum 27456, where the kernel's tables cannot be kept apart",
        }
    );
}

/// The process whose tables each CPU last ran, by root.
static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// CPU `cpu` was switched off and started again (K256): whatever it
/// guessed before is gone with it, but what it runs first is to be
/// treated as new.
pub fn cpu_started_again(cpu: usize) {
    LAST[cpu].store(0, Ordering::Relaxed);
}

/// Workarounds called, for the report.
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// This CPU is about to run the process whose tables are at `root`.
pub fn entering(cpu: usize, root: u64) {
    let how = WORKAROUND.load(Ordering::Relaxed);
    if how == 0 || LAST[cpu].swap(root, Ordering::Relaxed) == root {
        return;
    }
    let call = if how == 1 { FirmwareCall::Hvc } else { FirmwareCall::Smc };
    // SAFETY: the firmware said it has the call; it only drops guesses.
    unsafe { super::smp::firmware(call, ARCH_WORKAROUND_1, 0, 0, 0) };
    DROPPED.fetch_add(1, Ordering::Relaxed);
}

/// Whether the workaround is called (for the report).
pub fn dropping() -> bool {
    WORKAROUND.load(Ordering::Relaxed) != 0
}
