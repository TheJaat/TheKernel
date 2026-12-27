//! The CPU's features for programs, as Linux's auxiliary vector gives
//! them (hwcap-1, CPU_FEATURES): AT_HWCAP and AT_HWCAP2, in Linux's bit
//! layout for each architecture, so libc's `getauxval` - and code
//! written for Linux, which picks a fast path by them (zlib-ng's CRC,
//! TheJat-WSL's mail 280) - reads them as they are. Only what every CPU
//! has and the kernel lets programs use.

use abi::cpu_features::{HWCAP, HWCAP2};
use abi::Error;

/// CPU_FEATURES: the word `which` names.
pub fn word(which: u64) -> Result<u64, Error> {
    let [hwcap, hwcap2] = words();
    match which {
        HWCAP => Ok(hwcap),
        HWCAP2 => Ok(hwcap2),
        _ => Err(Error::InvalidArgument),
    }
}

/// x86_64: AT_HWCAP is CPUID leaf 1's EDX, as Linux gives it (the boot
/// CPU's; every CPU here is the same model). AT_HWCAP2: Linux's two
/// bits are ring-3 MWAIT (bit 0), which the kernel never turns on, and
/// FSGSBASE (bit 1), set when the kernel turned it on (K252,
/// k252-rest-1): a program may then use `rdfsbase` and the rest, which
/// fault otherwise.
#[cfg(target_arch = "x86_64")]
fn words() -> [u64; 2] {
    // Safe to call in this Rust (it needs no `unsafe`): CPUID leaf 1
    // exists on every x86_64 CPU, and reads only.
    let edx = core::arch::x86_64::__cpuid(1).edx;
    let hwcap2 = if crate::arch::context::fsgsbase_on() { HWCAP2_FSGSBASE } else { 0 };
    [u64::from(edx), hwcap2]
}

/// Linux's AT_HWCAP2 bit for FSGSBASE on x86 (asm/hwcap2.h).
#[cfg(target_arch = "x86_64")]
const HWCAP2_FSGSBASE: u64 = 1 << 1;

/// AArch64: from the ID registers as programs read them (K181) - the
/// lowest of every CPU, only the fields shown - so a bit never promises
/// what `mrs` denies (`kernel64::aarch64::id_registers::hwcaps`).
#[cfg(target_arch = "aarch64")]
fn words() -> [u64; 2] {
    use crate::arch::id_registers::value;
    use kernel64::aarch64::id_registers::{hwcaps, ISAR0, ISAR1, PFR0};
    hwcaps(value(PFR0), value(ISAR0), value(ISAR1))
}

/// RISC-V: Linux's AT_HWCAP is a bit for each single-letter extension
/// (bit 0 'a', bit 25 'z'). Programs are built for rv64gc and the kernel
/// keeps their F and D registers (context.rs): I, M, A, F, D and C.
/// Linux gives no AT_HWCAP2 here.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
fn words() -> [u64; 2] {
    let letter = |c: u8| 1u64 << (c - b'a');
    [b"imafdc".iter().fold(0, |word, &c| word | letter(c)), 0]
}

/// LoongArch: only HWCAP_LOONGARCH_CPUCFG (bit 0) - `cpucfg` answers a
/// program itself. The kernel never turns the FPU on (EUEN 0), so not
/// FPU, LSX or LASX.
#[cfg(target_arch = "loongarch64")]
fn words() -> [u64; 2] {
    [1, 0]
}

/// s390x: Linux's HWCAP_S390 bits for what every program here is built
/// for (z10, k172-1): ZARCH (2), STFLE (4), LDISP (16), EIMM (32), and
/// HIGH_GPRS (512) - the 64-bit registers are whole; and VXRS (2048)
/// where the kernel keeps v0-v31 (k172-6: the vector facility, on).
#[cfg(target_arch = "s390x")]
fn words() -> [u64; 2] {
    [kernel64::s390x::hwcap::word(crate::arch::context::vectors_on()), 0]
}

/// MIPS64 (K173): Linux gives MIPS programs no AT_HWCAP bits a
/// release-2 core has (they name release 6, MSA, CRC and the like).
#[cfg(any(target_arch = "mips64", target_arch = "sparc64"))]
fn words() -> [u64; 2] {
    [0, 0]
}

/// i686 (K175): nothing said yet - Linux's i386 AT_HWCAP is CPUID 1's
/// edx, which the kernel reads with the rest of the CPU in k175-5b-2.
#[cfg(target_arch = "x86")]
fn words() -> [u64; 2] {
    [0, 0]
}

/// PowerPC64 (K171).
#[cfg(target_arch = "powerpc64")]
fn words() -> [u64; 2] {
    // Linux's PPC_FEATURE_* (AT_HWCAP) and PPC_FEATURE2_* (AT_HWCAP2) for
    // what the kernel lets programs use (K171): 64-bit, FPU, AltiVec,
    // VSX, ISA 2.06/2.07/3.00, true little-endian; no HTM, no MMA.
    const FEATURE_64: u64 = 0x4000_0000;
    const HAS_ALTIVEC: u64 = 0x1000_0000;
    const HAS_FPU: u64 = 0x0800_0000;
    const HAS_MMU: u64 = 0x0400_0000;
    const TRUE_LE: u64 = 0x0000_0002;
    const ARCH_2_06: u64 = 0x0000_0100;
    const HAS_VSX: u64 = 0x0000_0080;
    const ARCH_2_07: u64 = 0x8000_0000;
    const ARCH_3_00: u64 = 0x0080_0000;
    [FEATURE_64 | HAS_ALTIVEC | HAS_FPU | HAS_MMU | TRUE_LE | ARCH_2_06 | HAS_VSX, ARCH_2_07 | ARCH_3_00]
}

/// ARMv7-A (K175, k175-armv7-1): Linux's ARM bits for what every
/// ARMv7-A with a VFPv3 has and the kernel keeps - HALF (1), THUMB (2),
/// FAST_MULT (4), VFP (6), EDSP (7), VFPv3 (13), TLS (15, TPIDRURO),
/// LPAE (20) - and VFPD32 (19) where the switch keeps d16-d31. Not NEON
/// or IDIV, which the kernel has not asked the CPU about yet.
#[cfg(target_arch = "arm")]
fn words() -> [u64; 2] {
    let bits = [1, 2, 4, 6, 7, 13, 15, 20].iter().fold(0u64, |word, bit| word | 1 << bit);
    [bits | u64::from(crate::arch::context::d32()) << 19, 0]
}
