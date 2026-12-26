//! Speculation (K110): what a program can learn of the kernel, or of
//! another program, from what the CPU did ahead of time and undid.
//!
//! A CPU guesses where a branch goes and runs on before it knows. A
//! wrong guess is undone, but not its traces in the caches, which can be
//! timed. Three of the known ways in are closed here, each only on a
//! CPU that has the hole and the means to close it:
//!
//!   - **Branch target injection** (Spectre v2): a program trains the
//!     CPU's guesses for indirect branches, and the kernel then follows
//!     them. With *enhanced IBRS* (IA32_ARCH_CAPABILITIES bit 1), one
//!     bit set once per CPU (SPEC_CTRL.IBRS) keeps the guesses of less
//!     privileged code out of the kernel's. Without it, the cure is
//!     retpolines - a compiler's rewrite of every indirect branch - which
//!     the pinned Rust does not offer: such a CPU is reported as not
//!     covered.
//!   - **One program training another's guesses**: the guesses are
//!     dropped (IBPB, a write to PRED_CMD) when a CPU switches from one
//!     program to a different one.
//!   - **Microarchitectural data sampling** (MDS): data left in the CPU's
//!     internal buffers, sampled by the next code to run. `verw`, on a
//!     CPU with MD_CLEAR, empties them; it runs on every return to a
//!     program, unless the CPU says it has no such leak (MDS_NO).
//!
//! What the CPU says: CPUID leaf 7's EDX, and IA32_ARCH_CAPABILITIES if
//! leaf 7 says it is there. A CPU from before these existed says
//! nothing, and is taken at its word: nothing is done.

use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::smp::MAX_CPUS;

use super::mmu::{read_msr, write_msr};

const SPEC_CTRL: u32 = 0x48;
const PRED_CMD: u32 = 0x49;
const ARCH_CAPABILITIES: u32 = 0x10A;

// CPUID leaf 7, EDX.
const MD_CLEAR: u32 = 1 << 10;
const IBRS_IBPB: u32 = 1 << 26;
const HAS_ARCH_CAPABILITIES: u32 = 1 << 29;

// IA32_ARCH_CAPABILITIES.
const RDCL_NO: u64 = 1 << 0;
const IBRS_ALL: u64 = 1 << 1;
const MDS_NO: u64 = 1 << 5;

/// What this machine's CPUs have, as the boot CPU found it.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub intel: bool,
    pub enhanced_ibrs: bool,
    pub ibpb: bool,
    pub clear_buffers: bool,
    /// Kernel memory readable from a program (Meltdown): an Intel CPU
    /// that does not say RDCL_NO. For K94.
    pub meltdown: bool,
}

/// Every return to a program empties the CPU's buffers (`verw`): read by
/// the exits' assembly (syscall.rs, idt.rs).
#[no_mangle]
pub static TAAJ_CLEAR_BUFFERS: AtomicBool = AtomicBool::new(false);
/// What `verw` is given: a selector it may check, the kernel's data.
#[no_mangle]
pub static TAAJ_VERW_SELECTOR: u16 = super::gdt::KERNEL_DATA;

static IBPB_ON: AtomicBool = AtomicBool::new(false);

/// Asks the CPU.
fn ask() -> Found {
    let vendor = __cpuid(0);
    // "GenuineIntel", in EBX, EDX, ECX.
    let intel = vendor.ebx == 0x756e_6547 && vendor.edx == 0x4965_6e69 && vendor.ecx == 0x6c65_746e;
    let edx = if vendor.eax >= 7 { __cpuid_count(7, 0).edx } else { 0 };
    // SAFETY: the MSR is there when CPUID says so.
    let capabilities = if edx & HAS_ARCH_CAPABILITIES != 0 { unsafe { read_msr(ARCH_CAPABILITIES) } } else { 0 };
    Found {
        intel,
        enhanced_ibrs: capabilities & IBRS_ALL != 0,
        ibpb: edx & IBRS_IBPB != 0,
        clear_buffers: edx & MD_CLEAR != 0 && capabilities & MDS_NO == 0 && intel,
        meltdown: intel && capabilities & RDCL_NO == 0,
    }
}

/// What this CPU says. Every CPU of a machine says the same.
pub fn found() -> Found {
    ask()
}

/// Whether this CPU has SPEC_CTRL at all (s3-msrs-1): reading it
/// otherwise faults. Intel: CPUID leaf 7's EDX says IBRS (26) or SSBD
/// (31); AMD: leaf 0x8000_0008's EBX says IBRS (14) or SSBD (24) - the
/// bits Linux's X86_FEATURE_MSR_SPEC_CTRL comes from.
pub fn has_spec_ctrl() -> bool {
    let top = __cpuid(0).eax;
    let intel = top >= 7 && __cpuid_count(7, 0).edx & (IBRS_IBPB | 1 << 31) != 0;
    let extended = __cpuid(0x8000_0000).eax;
    let amd = extended >= 0x8000_0008 && __cpuid(0x8000_0008).ebx & (1 << 14 | 1 << 24) != 0;
    intel || amd
}

/// Sets up the CPU this runs on: the boot CPU first, then each other as
/// it starts. Says what was done, on the boot CPU.
pub fn init_cpu(boot: bool) {
    let found = found();
    if found.enhanced_ibrs {
        // SAFETY: the CPU has IBRS (enhanced IBRS implies it); setting
        // the bit only changes how it guesses.
        unsafe { write_msr(SPEC_CTRL, read_msr(SPEC_CTRL) | 1) };
    }
    if !boot {
        return;
    }
    IBPB_ON.store(found.ibpb, Ordering::Relaxed);
    TAAJ_CLEAR_BUFFERS.store(found.clear_buffers, Ordering::Relaxed);
    kprintln!(
        "[cpu] speculation: the kernel's branches {}; guesses dropped between programs: {}; buffers emptied on return to a program: {}",
        if found.enhanced_ibrs { "kept from programs' guesses (enhanced IBRS)" } else { "not kept from programs' guesses (no enhanced IBRS, and no retpolines)" },
        if found.ibpb { "yes (IBPB)" } else { "no (no IBPB)" },
        if found.clear_buffers { "yes (verw)" } else if found.intel { "not needed (MDS_NO, or no MD_CLEAR)" } else { "not needed" },
    );
}

/// The process whose tables each CPU last ran, by root: a switch back to
/// it from the kernel's own threads needs no IBPB.
static LAST: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// A CPU switched off and started again (K256): whose tables it last
/// ran is forgotten, so the first program it runs gets an IBPB.
pub fn cpu_started_again(cpu: usize) {
    LAST[cpu].store(0, Ordering::Relaxed);
}

/// IBPBs done, for the report.
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// This CPU is about to run the process whose tables are at `root`.
pub fn entering(cpu: usize, root: u64) {
    // The flag first (k252-wake-2): set once at boot, and without IBPB
    // `LAST` is never needed - its swap was a write, at every switch, to a
    // line eight CPUs' words share.
    if IBPB_ON.load(Ordering::Relaxed) && LAST[cpu].swap(root, Ordering::Relaxed) != root {
        // SAFETY: the CPU has IBPB; the write only drops its guesses.
        unsafe { write_msr(PRED_CMD, 1) };
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether IBPBs are done (for the report).
pub fn dropping() -> bool {
    IBPB_ON.load(Ordering::Relaxed)
}
