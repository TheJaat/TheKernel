//! Calls to the firmware below the kernel (the SBI, "supervisor binary
//! interface"): `ecall` from supervisor mode traps to machine mode,
//! where OpenSBI does what is asked - set the timer, poke another hart,
//! start one, switch the machine off - and returns an error code in a0
//! and a value in a1.

use core::arch::asm;

pub use kernel64::riscv64::sbi::*;

/// One call: extension `eid`, function `fid`, up to three arguments.
/// Returns (error, value); error 0 is success.
pub fn call(eid: u64, fid: u64, a0: u64, a1: u64, a2: u64) -> (i64, u64) {
    let (error, value): (i64, u64);
    // SAFETY: the SBI's calling convention: a0-a2 in, a0-a1 out, the
    // rest of the registers kept. The firmware touches no memory of the
    // kernel's for the calls this kernel makes.
    unsafe {
        asm!(
            "ecall",
            inlateout("a0") a0 => error,
            inlateout("a1") a1 => value,
            in("a2") a2,
            in("a6") fid,
            in("a7") eid,
            options(nostack),
        );
    }
    (error, value)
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
pub fn set_timer(at: u64) {
    let _ = call(TIMER, 0, at, 0, 0);
}

/// A software interrupt to each hart whose bit is set in `mask`, the
/// harts counted from `base`.
pub fn send_ipi(mask: u64, base: u64) {
    let _ = call(IPI, 0, mask, base, 0);
}

/// Starts hart `hart` at physical `start`, in supervisor mode, with
/// `opaque` in a1 (and its number in a0).
pub fn hart_start(hart: u64, start: u64, opaque: u64) -> i64 {
    call(HSM, 0, hart, start, opaque).0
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
