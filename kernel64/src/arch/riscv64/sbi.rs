//! Calls to the firmware below the kernel (the SBI, "supervisor binary
//! interface"): `ecall` from supervisor mode traps to machine mode,
//! where OpenSBI does what is asked - set the timer, poke another hart,
//! start one, switch the machine off - and returns an error code in a0
//! and a value in a1.

use core::arch::asm;

pub use kernel64::riscv64::sbi::*;
use kernel64::riscv64::harts;

/// One call: extension `eid`, function `fid`, up to three arguments.
/// Returns (error, value); error 0 is success.
pub fn call(eid: u64, fid: u64, a0: u64, a1: u64, a2: u64) -> (i64, u64) {
    call5(eid, fid, [a0, a1, a2, 0, 0])
}

/// As `call`, with five arguments (the remote fences take four).
///
/// On RV32 (K175) the registers are 32 bits: each argument is cut to
/// them, and the answers widened (the error signed).
pub fn call5(eid: u64, fid: u64, arguments: [u64; 5]) -> (i64, u64) {
    let (error, value): (isize, usize);
    // SAFETY: the SBI's calling convention: a0-a5 in, a0-a1 out, the
    // rest of the registers kept. The firmware touches no memory of the
    // kernel's for the calls this kernel makes.
    unsafe {
        asm!(
            "ecall",
            inlateout("a0") arguments[0] as usize => error,
            inlateout("a1") arguments[1] as usize => value,
            in("a2") arguments[2] as usize,
            in("a3") arguments[3] as usize,
            in("a4") arguments[4] as usize,
            in("a6") fid as usize,
            in("a7") eid as usize,
            options(nostack),
        );
    }
    (error as i64, value as u64)
}

/// Whether the firmware has extension `eid`.
pub fn has(eid: u64) -> bool {
    matches!(call(BASE, BASE_PROBE, eid, 0, 0), (0, value) if value != 0)
}

/// The legacy console: one byte, which the firmware writes to its own
/// serial port. Slow - a trap per byte - and only for a machine whose
/// tree names no port this kernel drives.
pub fn putchar(byte: u8) {
    let _ = call(LEGACY_PUTCHAR, 0, u64::from(byte), 0, 0);
}

/// Sets this hart's timer to interrupt when `time` reaches `at` (and
/// clears one that is waiting). For a CPU without Sstc.
///
/// On RV32 the time is in two registers, its low half in a0 and its
/// high one in a1 (the SBI's rule for a u64 argument).
pub fn set_timer(at: u64) {
    #[cfg(target_arch = "riscv64")]
    let _ = call(TIMER, 0, at, 0, 0);
    #[cfg(target_arch = "riscv32")]
    let _ = call(TIMER, 0, at & 0xFFFF_FFFF, at >> 32, 0);
}

/// A software interrupt to each hart whose bit is set in `mask`, the
/// harts counted from `base`.
pub fn send_ipi(mask: u64, base: u64) {
    let _ = call(IPI, 0, mask, base, 0);
}

/// Starts hart `hart` at physical `start`, in supervisor mode, with
/// `opaque` in a1 (and its id in a0).
pub fn hart_start(hart: u64, start: u64, opaque: u64) -> Result<(), harts::Error> {
    harts::result(call(HSM, HSM_HART_START, hart, start, opaque).0)
}

/// Where hart `hart` is: stopped, started, on its way.
pub fn hart_state(hart: u64) -> Result<harts::State, harts::Error> {
    let (error, value) = call(HSM, HSM_HART_GET_STATUS, hart, 0, 0);
    harts::result(error).map(|()| harts::State::from_status(value))
}

/// `fence.i` on each hart named by `mask` and `base`; returns once all
/// have done it.
pub fn remote_fence_i(mask: u64, base: u64) {
    let _ = call(RFENCE, RFENCE_FENCE_I, mask, base, 0);
}

/// `sfence.vma` for `size` bytes from `start` (every address if `size`
/// is all ones) on each hart named; returns once all have done it.
pub fn remote_sfence_vma(mask: u64, base: u64, start: u64, size: u64) {
    let _ = call5(RFENCE, RFENCE_SFENCE_VMA, [mask, base, start, size, 0]);
}

/// `sfence.vma` for `size` bytes from `start` under one ASID on each
/// hart named; returns once all have done it (rv-asid-1). Global
/// entries - the kernel's - are kept.
pub fn remote_sfence_vma_asid(mask: u64, base: u64, start: u64, size: u64, asid: u16) {
    let _ = call5(RFENCE, RFENCE_SFENCE_VMA_ASID, [mask, base, start, size, u64::from(asid)]);
}

/// Switches the machine off, or resets it. Returns only if the firmware
/// cannot.
pub fn system_reset(reset: bool) -> i64 {
    let kind = if reset { RESET_COLD } else { RESET_SHUTDOWN };
    call(RESET, 0, kind, 0, 0).0
}

/// The firmware: who made it, and which version of the SBI it speaks.
pub fn firmware() -> (&'static str, u64, u64) {
    let (_, id) = call(BASE, BASE_IMPLEMENTATION, 0, 0, 0);
    let (_, version) = call(BASE, BASE_VERSION, 0, 0, 0);
    (implementation(id), version >> 24 & 0x7F, version & 0xFF_FFFF)
}
