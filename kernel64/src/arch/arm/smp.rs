//! The other CPUs on ARMv7-A (K175, k175-armv7-1): one CPU so far. A
//! second one QEMU makes (`-smp 2`) stays off - PSCI's CPU_ON with the
//! secondary's entry is a later step. What is here: PSCI itself (its
//! 32-bit calls, by `hvc` or `smc` as the tree says) for switching the
//! machine off, and the answers the shared kernel asks of every port.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use kernel64::devicetree::{FirmwareCall, Machine};
use kernel64::psci;

static STOPPING: AtomicBool = AtomicBool::new(false);
/// The tree's conduit for PSCI: 0 none, 1 hvc, 2 smc.
static CONDUIT: AtomicU8 = AtomicU8::new(0);

/// A PSCI call (SMC Calling Convention, 32-bit: r0 the function, r1-r3
/// its arguments, the answer in r0; r0-r3 may change).
///
/// # Safety
/// `function` must be a PSCI function whose arguments these are.
pub(super) unsafe fn firmware(call: FirmwareCall, function: u64, first: u64, second: u64, third: u64) -> u64 {
    let answer: u32;
    // SAFETY: the caller's promise. SMCCC's 32-bit calls give back r4
    // to r14; r12 is taken as changed for good measure. (Not
    // clobber_abi("C"): on this soft-float kernel its VFP registers
    // cannot be named.)
    unsafe {
        match call {
            FirmwareCall::Hvc => asm!(
                ".arch_extension virt",
                "hvc #0",
                inout("r0") function as u32 => answer, inout("r1") first as u32 => _, inout("r2") second as u32 => _, inout("r3") third as u32 => _,
                lateout("r12") _, options(nostack),
            ),
            FirmwareCall::Smc => asm!(
                ".arch_extension sec",
                "smc #0",
                inout("r0") function as u32 => answer, inout("r1") first as u32 => _, inout("r2") second as u32 => _, inout("r3") third as u32 => _,
                lateout("r12") _, options(nostack),
            ),
        }
    }
    // PSCI's answers are signed 32-bit numbers: widened as such.
    answer as i32 as i64 as u64
}

pub fn conduit() -> Option<FirmwareCall> {
    match CONDUIT.load(Ordering::Relaxed) {
        1 => Some(FirmwareCall::Hvc),
        2 => Some(FirmwareCall::Smc),
        _ => None,
    }
}

/// Whether PSCI (1.0 or later) has `function`.
pub fn psci_has(call: FirmwareCall, function: u64) -> bool {
    // SAFETY: PSCI_VERSION and PSCI_FEATURES only answer.
    let version = unsafe { firmware(call, psci::VERSION, 0, 0, 0) };
    if psci::version(version).is_none_or(|(major, _)| major < 1) {
        return false;
    }
    // SAFETY: as above.
    let answer = unsafe { firmware(call, psci::FEATURES, function, 0, 0) };
    (answer as i64) >= 0
}

/// Notes the firmware's conduit and says how many CPUs there are.
///
/// # Safety
/// Once, on the boot CPU.
pub unsafe fn start(machine: &Machine) {
    CONDUIT.store(
        match machine.firmware_call {
            Some(FirmwareCall::Hvc) => 1,
            Some(FirmwareCall::Smc) => 2,
            None => 0,
        },
        Ordering::Relaxed,
    );
    if machine.cpu_count > 1 {
        kprintln!("[smp] {} CPUs listed; one runs - the others stay off until a later step starts them (PSCI CPU_ON)", machine.cpu_count);
    } else {
        kprintln!("[smp] 1 CPU: no others to start");
    }
}

pub fn release() {}

/// How many CPUs run: this one.
pub fn started() -> usize {
    1
}

pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// The machine off (or reset) through PSCI; if there is none, or it
/// returns, this CPU halts.
pub fn system_power(reset: bool) -> ! {
    if let Some(call) = conduit() {
        let function = if reset { psci::SYSTEM_RESET } else { psci::SYSTEM_OFF };
        // SAFETY: a PSCI function that takes no arguments.
        unsafe { firmware(call, function, 0, 0, 0) };
    }
    kprintln!("[kernel] no firmware switched the machine off: halting");
    super::halt_forever()
}
