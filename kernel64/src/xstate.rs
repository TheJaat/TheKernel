//! How a thread switch saves the floating-point and vector registers
//! (K254, sched-15, k254-fpu-1): which instruction, which parts, how big
//! a block - decided from CPUID, here, so that it is tested on the host;
//! the save and load themselves are `arch::x86_64::context`'s.
//!
//! - **FXSAVE** (no XSAVE): x87 and SSE, 512 bytes.
//! - **XSAVE** (sched-6): every part XCR0 has, in the standard layout -
//!   each part at its fixed place, written whether or not it was used.
//! - **XSAVEC** (sched-15, where CPUID 0xD,1:EAX bit 1 says so): the
//!   same parts in the compacted layout, and with the init optimization:
//!   a part still in its initial state (XINUSE clear: AVX's upper
//!   halves after a `vzeroupper`, AVX-512's registers in a thread that
//!   never used them, which is most threads) is not written at all,
//!   only marked so in XSTATE_BV; XRSTOR loads it as at reset.
//! - **XSAVEOPT** (k254-fpu-1, where CPUID 0xD,1:EAX bit 0 says so;
//!   preferred): the standard layout, the init optimization, and the
//!   **modified optimization**: a part not changed since the last
//!   XRSTOR on this CPU *from the same address* (at the same privilege
//!   level, in the same VMX mode) is not written
//!   either: the block already holds it. This is K254's "save only what
//!   was used since, by XSAVEOPT's own tracking": a thread that used
//!   only its general registers since it arrived (most threads, between
//!   two waits) stores nothing of its x87, SSE or AVX state at all.
//! - **XSAVES** (small-kernel-1, where CPUID 0xD,1:EAX bit 3 says so;
//!   preferred over XSAVEOPT): the compacted layout with both of
//!   XSAVEOPT's optimizations, loaded by XRSTORS - and the supervisor
//!   parts, the kernel's own state the CPU keeps for a thread (IA32_XSS:
//!   Processor Trace, CET's shadow stack pointers, ...), saved with the
//!   rest once the kernel turns one on. None is on yet (`SUPERVISOR` is
//!   0, IA32_XSS written 0 on every CPU), so today it saves what
//!   XSAVEOPT saves, in the smaller compacted block (AVX-512: 2496 bytes
//!   rather than 2688), tracked the same way (the CPU's XRSTOR_INFO: the
//!   last XRSTORS's address, privilege level, VMX mode and XCOMP_BV).
//!   A CPU without it keeps the order below: XSAVEOPT, XSAVEC, XSAVE,
//!   FXSAVE.
//!
//! Until k254-fpu-1 the block was on the thread's kernel stack, below
//! switch_context's frame, at whatever depth the switch was called from,
//! and the stack is reused between a switch in and the next switch
//! out, so the modified optimization would have saved a skipped part as
//! whatever the stack held by then (sched-15 chose XSAVEC for that
//! reason). Now each thread that uses these registers has its own block
//! in its record, at one address for its whole life, written only by
//! the save at its switches (and filled once, at creation). That is what
//! makes the modified optimization right; `context` lists every reader
//! and writer of the block, and the journal (k254-fpu-1) why each stays
//! right. XSAVES (above) keeps the same block and the same rules.

/// XCR0's parts (Intel SDM vol. 1, 13.1), as `context` has them.
pub const X87: u64 = 1 << 0;
pub const SSE: u64 = 1 << 1;
pub const AVX: u64 = 1 << 2;
pub const AVX512: u64 = (1 << 5) | (1 << 6) | (1 << 7);

/// fxsave64's block.
pub const LEGACY_AREA: u64 = 512;
/// The legacy area and the 64-byte header: the least an XSAVE block is.
pub const HEADER_END: u64 = 576;
/// XCOMP_BV's bit 63: the block is in the compacted form (XRSTOR reads
/// it so).
pub const COMPACTED: u64 = 1 << 63;

/// CPUID leaf 1, ECX: XSAVE; AVX.
const CPUID_XSAVE: u32 = 1 << 26;
const CPUID_AVX: u32 = 1 << 28;
/// CPUID leaf 0xD, sub-leaf 1, EAX: XSAVEOPT; XSAVEC.
const CPUID_XSAVEOPT: u32 = 1 << 0;
const CPUID_XSAVEC: u32 = 1 << 1;
/// And bit 3: XSAVES, XRSTORS and the IA32_XSS register.
const CPUID_XSAVES: u32 = 1 << 3;

/// The supervisor parts XSAVES saves (IA32_XSS): none - the kernel uses
/// no Processor Trace, CET or other state the CPU would keep per thread.
/// Turning one on is a bit here, and every block grows to hold it:
/// CPUID 0xD,1:EBX, the compacted size, counts XCR0's and IA32_XSS's
/// parts (read after both are written).
pub const SUPERVISOR: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Fxsave,
    Xsave,
    Xsavec,
    Xsaveopt,
    Xsaves,
}

/// What CPUID says, as `plan` reads it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cpuid {
    pub leaf1_ecx: u32,
    /// Leaf 0xD, sub-leaf 0: EAX and EDX (the parts XCR0 may have).
    pub can: u64,
    /// Leaf 0xD, sub-leaf 1: EAX (XSAVEOPT, XSAVEC, ...).
    pub leaf13_1_eax: u32,
    /// Leaf 0's vendor is AMD ("AuthenticAMD").
    pub amd: bool,
    /// Leaf 0's vendor is Hygon ("HygonGenuine"): AMD's Zen 1, licensed.
    pub hygon: bool,
    /// Leaf 1's family, with its extension (`energy::Cpuid::from_leaf1`).
    pub family: u32,
}

/// AMD's erratum 1386: on family 17h (Zen 1 and Zen 2) XSAVES may fail
/// to save the XMM registers' state in some conditions, and not every
/// part has the microcode that fixes it; Linux clears XSAVES on every
/// family-17h AMD CPU for it ("x86/cpu/amd: Disable XSAVES on AMD family
/// 0x17", 2023). Those parts have no supervisor state, so XSAVEC or
/// XSAVEOPT lose nothing. Hygon's family 18h is the same Zen 1 silicon:
/// skipped too, to be safe - the fallback costs nothing measurable, and
/// being wrong the other way corrupts XMM registers.
pub fn xsaves_erratum(cpuid: &Cpuid) -> bool {
    (cpuid.amd && cpuid.family == 0x17) || (cpuid.hygon && cpuid.family == 0x18)
}

/// The parts XCR0 is to have: x87 and SSE, AVX where the CPU has it,
/// AVX-512 where it has all three of its parts too.
pub fn parts(cpuid: &Cpuid) -> u64 {
    let mut xcr0 = X87 | SSE;
    if cpuid.leaf1_ecx & CPUID_AVX != 0 && cpuid.can & AVX != 0 {
        xcr0 |= AVX;
        if cpuid.can & AVX512 == AVX512 {
            xcr0 |= AVX512;
        }
    }
    xcr0
}

/// Which instruction saves: XSAVES where the CPU has it (XSAVEOPT's
/// optimizations, the compacted form, the supervisor parts), else
/// XSAVEOPT (it skips the parts unchanged since they were loaded as well
/// as the initial ones), else XSAVEC (the initial ones only), else
/// XSAVE, else (no XSAVE at all) FXSAVE.
///
/// Not XSAVES on a CPU with AMD's erratum 1386 (`xsaves_erratum`).
pub fn how(cpuid: &Cpuid) -> How {
    if cpuid.leaf1_ecx & CPUID_XSAVE != 0 && cpuid.leaf13_1_eax & CPUID_XSAVES != 0 && !xsaves_erratum(cpuid) {
        How::Xsaves
    } else {
        how_without_xsaves(cpuid)
    }
}

/// `how`'s choice among the others: what a CPU whose XSAVES is not
/// used (the erratum, or a size CPUID does not add up to - `xsaves_area`)
/// saves with.
pub fn how_without_xsaves(cpuid: &Cpuid) -> How {
    if cpuid.leaf1_ecx & CPUID_XSAVE == 0 {
        How::Fxsave
    } else if cpuid.leaf13_1_eax & CPUID_XSAVEOPT != 0 {
        How::Xsaveopt
    } else if cpuid.leaf13_1_eax & CPUID_XSAVEC != 0 {
        How::Xsavec
    } else {
        How::Xsave
    }
}

/// The block's size for `how`, a multiple of 64: for XSAVE and XSAVEOPT,
/// CPUID 0xD,0 EBX once XCR0 is set (the standard layout's size); for
/// XSAVEC and XSAVES, CPUID 0xD,1 EBX (the compacted size of XCR0's and
/// IA32_XSS's parts - XSAVEC writes only XCR0's, which fit). Never below
/// what the form itself needs. CPUID's words alone: `block_size` checks
/// them against the parts' own sizes, and is what `context` allocates by
/// (bugfix-3-1).
pub fn area(how: How, standard: u32, compacted: u32) -> u64 {
    area_of(how, standard, u64::from(compacted))
}

/// The compacted form's size for `parts` (XCR0 | IA32_XSS), added up
/// from each part's own CPUID sub-leaf (SDM vol. 1, 13.4.3): the legacy
/// area and the header (576 bytes), then each part i >= 2 that `parts`
/// has, in order - `sub(i)` gives sub-leaf i's EAX (its size) and ECX
/// (bit 1: it starts on a 64-byte boundary in the compacted form).
pub fn compacted_size(parts: u64, sub: impl Fn(u32) -> (u32, u32)) -> u64 {
    let mut end = HEADER_END;
    for i in 2..63 {
        if parts & (1 << i) == 0 {
            continue;
        }
        let (size, ecx) = sub(i);
        if ecx & 2 != 0 {
            end = end.next_multiple_of(64);
        }
        end += u64::from(size);
    }
    end
}

/// The XSAVES block's size: CPUID 0xD,1:EBX (`reported`, read with XCR0
/// and IA32_XSS set) checked against the parts' own sizes added up
/// (`computed`, `compacted_size`) - the larger, rounded to 64. None (do
/// not use XSAVES) if EBX is 0 or smaller than the parts need: a CPUID
/// (a hypervisor's, say) that does not add up is not trusted with a
/// block XSAVES would write past.
pub fn xsaves_area(reported: u32, computed: u64) -> Option<u64> {
    let reported = u64::from(reported);
    if reported == 0 || reported < computed {
        return None;
    }
    Some(reported.max(computed).max(HEADER_END).next_multiple_of(64))
}

fn area_of(how: How, standard: u32, compacted: u64) -> u64 {
    let size = match how {
        How::Fxsave => LEGACY_AREA,
        How::Xsave | How::Xsaveopt => u64::from(standard).max(HEADER_END),
        How::Xsavec | How::Xsaves => compacted.max(HEADER_END),
    };
    size.next_multiple_of(64)
}

/// The standard form's size for `parts` (XCR0), from each part's own
/// CPUID sub-leaf (bugfix-3-1): XSAVE and XSAVEOPT write each part at
/// its fixed offset (sub-leaf i's EBX), so the block reaches the end of
/// the furthest one - at least the legacy area and the header. `sub(i)`
/// gives sub-leaf i's EAX (its size) and EBX (its offset).
pub fn standard_size(parts: u64, sub: impl Fn(u32) -> (u32, u32)) -> u64 {
    let mut end = HEADER_END;
    for i in 2..63 {
        if parts & (1 << i) == 0 {
            continue;
        }
        let (size, offset) = sub(i);
        end = end.max(u64::from(offset) + u64::from(size));
    }
    end
}

/// A save form's block: its `size` (what `context` allocates, a
/// multiple of 64), and what it was made from - CPUID's word for it
/// (`reported`) and the parts' own sizes (`computed`), for the log when
/// CPUID's is the shorter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub size: u64,
    pub reported: u64,
    pub computed: u64,
}

impl Block {
    /// CPUID's word was short of what the parts need (a hypervisor's,
    /// say): the parts' size was taken.
    pub fn short(&self) -> bool {
        self.reported < self.computed
    }
}

/// The block for `how` (bugfix-3-1; followups-1 did XSAVEC alone): never
/// smaller than what its save instruction writes, whatever CPUID says.
///
/// - FXSAVE: 512 bytes.
/// - XSAVE, XSAVEOPT (the standard form): the larger of `standard`
///   (CPUID 0xD,0:EBX, read once XCR0 is set) and `standard_size(parts)`.
/// - XSAVEC (the compacted form): the larger of `compacted` (CPUID
///   0xD,1:EBX, which counts XCR0 | IA32_XSS) and `compacted_size(parts)`.
///   Never 0xD,0:EBX: once IA32_XSS has parts, a compacted block is
///   larger than the standard one.
///
/// - XSAVES (small-kernel-1): the compacted rule, with `parts` XCR0 |
///   IA32_XSS - after `xsaves_area` has accepted CPUID's word.
///
/// `parts` is what the instruction saves: XCR0 for XSAVEC (it never
/// writes IA32_XSS's parts); XCR0 | IA32_XSS for XSAVES. `sub(i)` gives sub-leaf i's EAX (size), EBX
/// (standard offset) and ECX (bit 1: aligned to 64 when compacted).
/// At most u32::MAX before the rounding to 64: never wraps.
pub fn block_size(how: How, parts: u64, standard: u32, compacted: u32, sub: impl Fn(u32) -> (u32, u32, u32)) -> Block {
    let (reported, computed) = match how {
        How::Fxsave => (LEGACY_AREA, LEGACY_AREA),
        How::Xsave | How::Xsaveopt => (u64::from(standard), standard_size(parts, |i| {
            let (size, offset, _) = sub(i);
            (size, offset)
        })),
        How::Xsavec | How::Xsaves => (u64::from(compacted), compacted_size(parts, |i| {
            let (size, _, ecx) = sub(i);
            (size, ecx)
        })),
    };
    let size = reported.max(computed).min(u64::from(u32::MAX)).next_multiple_of(64);
    Block { size, reported, computed }
}

/// The largest block the kernel makes (the review of bugfix-3-1): 16 KiB.
/// The largest any real CPU needs is Sapphire Rapids' with AMX on, 11008
/// bytes in the standard form (10752 compacted); the kernel turns on at
/// most AVX-512 (2688, 2696 with PKRU), and supervisor parts add a few
/// hundred bytes (Intel PT, CET, arch LBR's ~800). 16 KiB holds all of
/// them with room for parts to come. A CPUID claiming more - a broken or
/// hostile hypervisor's, up to 4 GiB now that the parts' own sizes are
/// believed - is not: every thread's block would be that big (the heap
/// refuses it, at the first thread), and hibernate_save's on its stack.
pub const BLOCK_MAX: u64 = 16 * 1024;

/// What XCR0 is to keep and the block to make (`block_size`, checked
/// against BLOCK_MAX): over it, only x87 and SSE are kept - a block of
/// 576 bytes in either form, the legacy area and the header, whose size
/// needs no CPUID at all - and `too_big` says what CPUID claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub parts: u64,
    pub block: Block,
    pub too_big: Option<Block>,
}

/// The plan for `how` with `parts` on (`block_size`'s arguments).
pub fn plan_block(how: How, parts: u64, standard: u32, compacted: u32, sub: impl Fn(u32) -> (u32, u32, u32)) -> Plan {
    let block = block_size(how, parts, standard, compacted, sub);
    if block.size <= BLOCK_MAX {
        return Plan { parts, block, too_big: None };
    }
    let legacy = Block { size: HEADER_END, reported: HEADER_END, computed: HEADER_END };
    Plan { parts: parts & (X87 | SSE), block: legacy, too_big: Some(block) }
}

/// A new thread's header words (XSTATE_BV, XCOMP_BV): x87 and SSE as
/// written in the legacy area (the reset values), every other part as
/// at reset; in the compacted form, XCOMP_BV names the form and XCR0's
/// parts, as XSAVEC would have written it - and for XSAVES the
/// supervisor parts too (`SUPERVISOR`), as XSAVES writes it and XRSTORS
/// requires (a part in XSTATE_BV or XCOMP_BV that XCR0 | IA32_XSS lacks
/// is a #GP).
pub fn initial_header(how: How, xcr0: u64) -> (u64, u64) {
    match how {
        How::Fxsave => (0, 0),
        How::Xsave | How::Xsaveopt => (X87 | SSE, 0),
        How::Xsavec => (X87 | SSE, COMPACTED | xcr0),
        How::Xsaves => (X87 | SSE, COMPACTED | xcr0 | SUPERVISOR),
    }
}

/// Offsets in the block, and the reset values: the x87 control word
/// (every exception masked, 64-bit precision, round to nearest) and
/// MXCSR (the same, for SSE). The first 512 bytes are the same in every
/// form; XSAVE's header follows them: XSTATE_BV (which parts the block
/// holds - the others are loaded as at reset), XCOMP_BV (0 for the
/// standard form; bit 63 and XCR0's parts for the compacted one), and
/// reserved bytes that must stay 0 (XRSTOR faults otherwise).
pub const FCW: usize = 0;
pub const FCW_DEFAULT: u16 = 0x037F;
pub const MXCSR: usize = 24;
pub const MXCSR_DEFAULT: u32 = 0x1F80;
pub const XSTATE_BV: usize = 512;
pub const XCOMP_BV: usize = 520;

/// Fills a new thread's block: the state the CPU has after a reset -
/// nothing in the FPU, every exception masked, the vector registers 0 -
/// with the header for `how` (`initial_header`). Every byte is written:
/// the header's reserved bytes 0 among them, which no save instruction
/// ever writes again (XSAVE and XSAVEOPT write XSTATE_BV's bits for
/// XCR0's parts only, XSAVEC XSTATE_BV and XCOMP_BV), so they stay 0
/// for the block's life - the switch no longer zeroes the header at each
/// save, as it had to while the block was stack (sched-6's bug 2).
pub fn init_block(block: &mut [u8], how: How, xcr0: u64) {
    block.fill(0);
    block[FCW..FCW + 2].copy_from_slice(&FCW_DEFAULT.to_le_bytes());
    block[MXCSR..MXCSR + 4].copy_from_slice(&MXCSR_DEFAULT.to_le_bytes());
    if how != How::Fxsave {
        let (xstate_bv, xcomp_bv) = initial_header(how, xcr0);
        block[XSTATE_BV..XSTATE_BV + 8].copy_from_slice(&xstate_bv.to_le_bytes());
        block[XCOMP_BV..XCOMP_BV + 8].copy_from_slice(&xcomp_bv.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKYLAKE_CLIENT: Cpuid = Cpuid { leaf1_ecx: CPUID_XSAVE | CPUID_AVX, can: X87 | SSE | AVX, leaf13_1_eax: 0b1111, amd: false, hygon: false, family: 6 };
    const SERVER_512: Cpuid = Cpuid { leaf1_ecx: CPUID_XSAVE | CPUID_AVX, can: X87 | SSE | AVX | AVX512, leaf13_1_eax: 0b0111, amd: false, hygon: false, family: 6 };

    #[test]
    fn no_xsaves_on_amd_family_17h() {
        let zen2 = Cpuid { amd: true, family: 0x17, ..SKYLAKE_CLIENT };
        assert!(xsaves_erratum(&zen2));
        assert_eq!(how(&zen2), How::Xsaveopt, "erratum 1386: XSAVEOPT instead");
        let zen3 = Cpuid { amd: true, family: 0x19, ..SKYLAKE_CLIENT };
        assert_eq!(how(&zen3), How::Xsaves, "Zen 3 (19h) keeps XSAVES");
        let zen1_no_opt = Cpuid { leaf13_1_eax: 0b1010, ..zen2 };
        assert_eq!(how(&zen1_no_opt), How::Xsavec, "then XSAVEC");
        let dhyana = Cpuid { hygon: true, family: 0x18, ..SKYLAKE_CLIENT };
        assert!(xsaves_erratum(&dhyana), "Hygon 18h: Zen 1");
        assert_eq!(how(&dhyana), How::Xsaveopt);
        let hygon_17 = Cpuid { hygon: true, family: 0x17, ..SKYLAKE_CLIENT };
        assert_eq!(how(&hygon_17), How::Xsaves, "Hygon's family 18h only");
        let amd_18 = Cpuid { amd: true, family: 0x18, ..SKYLAKE_CLIENT };
        assert_eq!(how(&amd_18), How::Xsaves, "AMD's family 17h only");
        let intel_17 = Cpuid { amd: false, family: 0x17, ..SKYLAKE_CLIENT };
        assert_eq!(how(&intel_17), How::Xsaves, "AMD's erratum only");
        assert_eq!(how_without_xsaves(&SKYLAKE_CLIENT), How::Xsaveopt);
        assert_eq!(how_without_xsaves(&Cpuid::default()), How::Fxsave);
    }

    #[test]
    fn the_xsaves_size_adds_up() {
        // AVX (part 2): 256 bytes, no alignment - right after the header.
        let avx = |i: u32| match i {
            2 => (256, 0),
            _ => panic!("sub-leaf {i} asked for a part not in the set"),
        };
        assert_eq!(compacted_size(X87 | SSE | AVX, avx), 832);
        assert_eq!(compacted_size(X87 | SSE, avx), 576, "x87 and SSE: the legacy area and the header");
        // AVX-512 (5: 64, 6: 512, 7: 1024), as Skylake-SP: 832 + 64 +
        // 512 + 1024 = 2432; with part 5 aligned (bit 1) 832 is already
        // a multiple of 64. A part after an odd end, aligned: rounded.
        let server = |i: u32| match i {
            2 => (256, 0),
            5 => (64, 0),
            6 => (512, 0),
            7 => (1024, 0),
            8 => (8, 0),
            9 => (8, 2),
            _ => panic!("sub-leaf {i}"),
        };
        assert_eq!(compacted_size(X87 | SSE | AVX | AVX512, server), 2432);
        assert_eq!(compacted_size(X87 | SSE | AVX | AVX512 | (1 << 8) | (1 << 9), server), 2432 + 8 + 56 + 8, "part 9 starts on 64");
        assert_eq!(xsaves_area(832, 832), Some(832));
        assert_eq!(xsaves_area(2440, 2432), Some(2496), "the larger, rounded to 64");
        assert_eq!(xsaves_area(0, 832), None, "EBX 0: not trusted");
        assert_eq!(xsaves_area(800, 832), None, "EBX short of the parts: not trusted");
        assert_eq!(xsaves_area(576, 576), Some(576));
    }

    #[test]
    fn the_cpu_decides_the_instruction_and_the_parts() {
        assert_eq!(how(&Cpuid::default()), How::Fxsave, "no XSAVE");
        assert_eq!(how(&SKYLAKE_CLIENT), How::Xsaves, "XSAVES first (small-kernel-1)");
        assert_eq!(how(&SERVER_512), How::Xsaveopt, "no XSAVES (bit 3): XSAVEOPT (k254-fpu-1)");
        let xsaves_only = Cpuid { leaf13_1_eax: 0b1000, ..SKYLAKE_CLIENT };
        assert_eq!(how(&xsaves_only), How::Xsaves, "XSAVES alone is enough");
        let xsaves_no_xsave = Cpuid { leaf1_ecx: CPUID_AVX, ..xsaves_only };
        assert_eq!(how(&xsaves_no_xsave), How::Fxsave, "nor XSAVES without XSAVE");
        let old = Cpuid { leaf13_1_eax: 0b0001, ..SKYLAKE_CLIENT }; // XSAVEOPT only
        assert_eq!(how(&old), How::Xsaveopt, "XSAVEOPT alone is enough");
        let compact_only = Cpuid { leaf13_1_eax: 0b0010, ..SKYLAKE_CLIENT };
        assert_eq!(how(&compact_only), How::Xsavec, "no XSAVEOPT: XSAVEC");
        let plain = Cpuid { leaf13_1_eax: 0, ..SKYLAKE_CLIENT };
        assert_eq!(how(&plain), How::Xsave);
        let no_xsave = Cpuid { leaf1_ecx: CPUID_AVX, ..SKYLAKE_CLIENT };
        assert_eq!(how(&no_xsave), How::Fxsave, "sub-leaf 1 means nothing without XSAVE");
        assert_eq!(parts(&SKYLAKE_CLIENT), X87 | SSE | AVX);
        assert_eq!(parts(&SERVER_512), X87 | SSE | AVX | AVX512);
        let half_512 = Cpuid { can: X87 | SSE | AVX | (1 << 5), ..SERVER_512 };
        assert_eq!(parts(&half_512), X87 | SSE | AVX, "AVX-512 all three or none");
        let no_avx = Cpuid { leaf1_ecx: CPUID_XSAVE, ..SERVER_512 };
        assert_eq!(parts(&no_avx), X87 | SSE);
    }

    #[test]
    fn block_sizes_and_new_threads_headers() {
        assert_eq!(area(How::Fxsave, 0, 0), 512);
        assert_eq!(area(How::Xsave, 832, 0), 832);
        assert_eq!(area(How::Xsavec, 2696, 2440), 2496, "AVX-512's compacted, rounded to 64");
        assert_eq!(area(How::Xsave, 0, 0), 576, "never below the header's end");
        assert_eq!(area(How::Xsaveopt, 2688, 2440), 2688, "XSAVEOPT: the standard form's size");
        assert_eq!(initial_header(How::Xsaveopt, X87 | SSE | AVX), (X87 | SSE, 0), "XSAVEOPT: the standard form");
        assert_eq!(initial_header(How::Xsave, X87 | SSE | AVX), (X87 | SSE, 0));
        assert_eq!(initial_header(How::Xsavec, X87 | SSE | AVX), (X87 | SSE, COMPACTED | X87 | SSE | AVX));
        assert_eq!(area(How::Xsaves, 2696, 2440), 2496, "XSAVES: the compacted size, rounded to 64");
        assert_eq!(area(How::Xsaves, 832, 832), 832);
        assert_eq!(area(How::Xsaves, 0, 0), 576, "never below the header's end");
        assert_eq!(
            initial_header(How::Xsaves, X87 | SSE | AVX),
            (X87 | SSE, COMPACTED | X87 | SSE | AVX | SUPERVISOR),
            "XSAVES: compacted, XCR0's and the supervisor parts"
        );
        assert_eq!(SUPERVISOR, 0, "no supervisor part is on yet: IA32_XSS stays 0");
    }

    /// followups-1: XSAVEC's block is the larger of CPUID 0xD,1:EBX and
    /// XCR0's parts added up (`compacted_size`, small-kernel-1's), so a
    /// CPUID whose EBX is short or 0 never gives a block XSAVEC writes
    /// past.
    #[test]
    fn the_xsavec_size_is_the_larger_of_cpuid_and_the_parts() {
        let avx = |i: u32| match i {
            2 => (256, 0),
            _ => panic!("sub-leaf {i} asked for a part not in the set"),
        };
        assert_eq!(compacted_size(X87 | SSE | AVX, avx), 832);
        assert_eq!(compacted_size(X87 | SSE, avx), 576, "x87 and SSE: the legacy area and the header");
        // AVX-512 (5: 64, 6: 512, 7: 1024), as Skylake-SP; a part after
        // an odd end, aligned (ECX bit 1): rounded up to 64 first.
        let server = |i: u32| match i {
            2 => (256, 0),
            5 => (64, 0),
            6 => (512, 0),
            7 => (1024, 0),
            8 => (8, 0),
            9 => (8, 2),
            _ => panic!("sub-leaf {i}"),
        };
        let full = compacted_size(X87 | SSE | AVX | AVX512, server);
        assert_eq!(full, 2432);
        assert_eq!(compacted_size(X87 | SSE | AVX | AVX512 | (1 << 8) | (1 << 9), server), 2432 + 8 + 56 + 8, "part 9 starts on 64");
        assert_eq!(compacted_size(X87 | SSE | AVX | (1 << 9), server), 832 + 8, "832 is already on 64");
        let subs = |i: u32| {
            let (size, ecx) = server(i);
            (size, 0, ecx)
        };
        let size = |reported| block_size(How::Xsavec, X87 | SSE | AVX | AVX512, 0, reported, subs).size;
        assert_eq!(size(2440), 2496, "EBX the larger: it, rounded to 64");
        assert_eq!(size(832), 2432, "EBX short of the parts: the parts'");
        assert_eq!(size(0), 2432, "EBX 0: the parts'");
        assert_eq!(block_size(How::Xsavec, X87 | SSE, 0, 0, subs).size, 576);
        assert_eq!(size(2432), 2432);
        let huge = |_| (u32::MAX, 0, 0);
        assert_eq!(block_size(How::Xsavec, X87 | SSE | AVX | AVX512, 100, 100, huge).size, 1 << 32, "never wraps");
        assert_eq!(block_size(How::Xsave, X87 | SSE | AVX, 100, 100, |_| (u32::MAX, u32::MAX, 0)).size, 1 << 32);
        assert_eq!(block_size(How::Xsavec, X87 | SSE, u32::MAX, u32::MAX, subs).size, 1 << 32);
    }

    /// One CPU's CPUID as `block_size` reads it, once XCR0 (and
    /// IA32_XSS) are set: the parts saved, 0xD,0:EBX, 0xD,1:EBX, and each
    /// sub-leaf i >= 2 as (i, EAX size, EBX standard offset, ECX).
    struct Table {
        name: &'static str,
        cpuid: Cpuid,
        xcr0: u64,
        xss: u64,
        standard: u32,
        compacted: u32,
        subs: &'static [(u32, u32, u32, u32)],
    }

    impl Table {
        fn sub(&self) -> impl Fn(u32) -> (u32, u32, u32) + '_ {
            move |i| {
                let &(_, eax, ebx, ecx) = self.subs.iter().find(|s| s.0 == i).unwrap_or_else(|| panic!("{}: sub-leaf {i} asked for a part not there", self.name));
                (eax, ebx, ecx)
            }
        }
    }

    const AVX_SUB: (u32, u32, u32, u32) = (2, 256, 576, 0);
    const AVX512_SUBS: [(u32, u32, u32, u32); 3] = [(5, 64, 1088, 0), (6, 512, 1152, 0), (7, 1024, 1664, 0)];

    /// bugfix-3-1: CPUID tables shaped like real CPUs'. The standard and
    /// compacted sizes of the x87/SSE/AVX/AVX-512/PKRU/AMX parts are the
    /// SDM's fixed layout (vol. 1, 13.4); the supervisor parts' sizes
    /// (Intel PT, CET) are illustrative, as the CPU reports them per model.
    const TABLES: [Table; 6] = [
        // XSAVE only: no XSAVEOPT, no XSAVEC, so no compacted size (0xD,1:EBX
        // 0) - as QEMU's SandyBridge with xsaveopt off.
        Table { name: "XSAVE only", cpuid: Cpuid { leaf1_ecx: CPUID_XSAVE | CPUID_AVX, can: X87 | SSE | AVX, leaf13_1_eax: 0, amd: false, hygon: false, family: 6 }, xcr0: X87 | SSE | AVX, xss: 0, standard: 832, compacted: 0, subs: &[AVX_SUB] },
        // Skylake client: XSAVEOPT, XSAVEC, XSAVES; MPX not turned on.
        Table { name: "Skylake client", cpuid: SKYLAKE_CLIENT, xcr0: X87 | SSE | AVX, xss: 0, standard: 832, compacted: 832, subs: &[AVX_SUB, (3, 64, 960, 0), (4, 64, 1024, 0)] },
        // Skylake-SP: AVX-512 - standard 2688, compacted 2432.
        Table { name: "Skylake-SP", cpuid: SERVER_512, xcr0: X87 | SSE | AVX | AVX512, xss: 0, standard: 2688, compacted: 2432, subs: &[AVX_SUB, AVX512_SUBS[0], AVX512_SUBS[1], AVX512_SUBS[2], (9, 8, 2688, 0)] },
        // A CPU with supervisor parts on in IA32_XSS: Intel PT (8), CET's
        // user and supervisor state (11, 12) - ECX bit 0 says supervisor,
        // no standard offset. 0xD,1:EBX counts them: 576 + 256 + 128 +
        // 16 + 24 = 1000, past the standard form's 832.
        Table { name: "supervisor parts", cpuid: SKYLAKE_CLIENT, xcr0: X87 | SSE | AVX, xss: (1 << 8) | (1 << 11) | (1 << 12), standard: 832, compacted: 1000, subs: &[AVX_SUB, (8, 128, 0, 1), (11, 16, 0, 1), (12, 24, 0, 1)] },
        // Sapphire Rapids' AMX parts (were XCR0 to have them: `parts`
        // leaves them off): XTILEDATA (18) starts on 64 when compacted.
        Table { name: "AMX", cpuid: SERVER_512, xcr0: X87 | SSE | AVX | AVX512 | (1 << 9) | (1 << 17) | (1 << 18), xss: 0, standard: 11008, compacted: 10752, subs: &[AVX_SUB, AVX512_SUBS[0], AVX512_SUBS[1], AVX512_SUBS[2], (9, 8, 2688, 0), (17, 64, 2752, 0), (18, 8192, 2816, 2)] },
        // Zen 2: XSAVEOPT, XSAVEC, XSAVES (not used: erratum 1386); AVX only.
        Table { name: "Zen 2", cpuid: Cpuid { leaf1_ecx: CPUID_XSAVE | CPUID_AVX, can: X87 | SSE | AVX, leaf13_1_eax: 0b1111, amd: true, hygon: false, family: 0x17 }, xcr0: X87 | SSE | AVX, xss: 0, standard: 832, compacted: 832, subs: &[AVX_SUB] },
    ];

    #[test]
    fn every_form_on_real_cpus_tables_is_never_short() {
        for t in &TABLES {
            let sub = t.sub();
            // The parts' own sizes agree with what each CPU reports.
            assert_eq!(standard_size(t.xcr0, |i| { let (a, b, _) = sub(i); (a, b) }), u64::from(t.standard), "{}: standard", t.name);
            if t.compacted != 0 {
                assert_eq!(compacted_size(t.xcr0 | t.xss, |i| { let (a, _, c) = sub(i); (a, c) }), u64::from(t.compacted), "{}: compacted", t.name);
            }
            for how in [How::Fxsave, How::Xsave, How::Xsaveopt, How::Xsavec, How::Xsaves] {
                let need = match how {
                    How::Fxsave => 512,
                    How::Xsave | How::Xsaveopt => u64::from(t.standard),
                    // XSAVEC saves XCR0's parts; the compacted block of
                    // XCR0 alone (its EBX may count IA32_XSS's too).
                    How::Xsavec | How::Xsaves => compacted_size(t.xcr0, |i| { let (a, _, c) = sub(i); (a, c) }),
                };
                // CPUID right, short, 0, or one byte short: never a
                // block below what the instruction writes; always a
                // multiple of 64; CPUID's word when it is the larger.
                for cut in [0, 1, 64, u32::MAX] {
                    let block = block_size(how, t.xcr0, t.standard.saturating_sub(cut), t.compacted.saturating_sub(cut), &sub);
                    assert!(block.size >= need, "{}: {how:?} with CPUID {cut} short: {} < {need}", t.name, block.size);
                    assert_eq!(block.size % 64, 0);
                    assert_eq!(block.size, block.reported.max(block.computed).next_multiple_of(64));
                    assert_eq!(block.short(), block.reported < need, "{}: {how:?} {cut}", t.name);
                }
                assert!(block_size(how, t.xcr0, t.standard, t.compacted, &sub).size >= need);
            }
        }
        let table = |name| TABLES.iter().find(|t| t.name == name).unwrap();
        let size = |t: &Table, how| block_size(how, t.xcr0, t.standard, t.compacted, t.sub()).size;
        // The form each CPU gets, and its block.
        let xsave_only = table("XSAVE only");
        assert_eq!(how(&xsave_only.cpuid), How::Xsave);
        assert_eq!(size(xsave_only, How::Xsave), 832);
        let sp = table("Skylake-SP");
        assert_eq!(how(&sp.cpuid), How::Xsaveopt);
        assert_eq!(size(sp, How::Xsaveopt), 2688);
        assert_eq!(size(sp, How::Xsavec), 2432, "compacted: smaller than the standard 2688");
        assert_eq!(size(table("Skylake client"), How::Xsaveopt), 832);
        assert_eq!(how(&table("Skylake client").cpuid), How::Xsaves, "small-kernel-1: XSAVES first");
        assert_eq!(size(table("Skylake client"), How::Xsaves), 832);
        assert_eq!(how(&table("Zen 2").cpuid), How::Xsaveopt, "erratum 1386: no XSAVES");
        assert_eq!(size(table("Zen 2"), How::Xsaveopt), 832);
        // Supervisor parts: the compacted block (EBX 1000, rounded 1024)
        // is larger than the standard (832) - a compacted block sized
        // from 0xD,0:EBX would be 168 bytes short for XSAVES; XSAVEC
        // itself needs only XCR0's 832, and is given CPUID's 1024.
        let sv = table("supervisor parts");
        assert_eq!(size(sv, How::Xsavec), 1024);
        assert_eq!(size(sv, How::Xsave), 832);
        let parts = sv.xcr0 | sv.xss;
        assert_eq!(block_size(How::Xsavec, parts, sv.standard, 0, sv.sub()).size, 1024, "XSAVES's parts, EBX 0: the sum, 1000, rounded");
        assert_eq!(block_size(How::Xsaves, parts, sv.standard, sv.compacted, sv.sub()).size, 1024, "XSAVES itself: XCR0 | IA32_XSS");
        assert_eq!(xsaves_area(sv.compacted, compacted_size(parts, |i| { let (a, _, c) = sv.sub()(i); (a, c) })), Some(1024));
        assert_eq!(xsaves_area(sv.standard, 1000), None, "a compacted word that is the standard size: XSAVES refused");
        assert!(block_size(How::Xsavec, parts, sv.standard, 0, sv.sub()).computed > u64::from(sv.standard));
        // AMX: XTILEDATA aligned to 64 at 2560, so 10752; standard 11008.
        let amx = table("AMX");
        assert_eq!(size(amx, How::Xsavec), 10752);
        assert_eq!(size(amx, How::Xsaveopt), 11008);
        // A hypervisor reporting XSAVEOPT's EBX short (the standard form,
        // not checked before bugfix-3-1): the parts' end.
        let block = block_size(How::Xsaveopt, sp.xcr0, 832, 0, sp.sub());
        assert_eq!((block.size, block.short()), (2688, true));
    }

    /// The review of bugfix-3-1: a part's sub-leaf claiming nearly 4 GiB
    /// (in any form), or CPUID's own word doing so, gives no such block:
    /// x87 and SSE alone, 576 bytes, said; a real CPU's sizes, up to
    /// AMX's, pass as they are.
    #[test]
    fn a_block_past_16_kib_keeps_x87_and_sse_only() {
        for t in &TABLES {
            for how in [How::Xsave, How::Xsaveopt, How::Xsavec, How::Xsaves] {
                let plan = plan_block(how, t.xcr0, t.standard, t.compacted, t.sub());
                assert_eq!((plan.parts, plan.too_big), (t.xcr0, None), "{}: {how:?}", t.name);
                assert_eq!(plan.block, block_size(how, t.xcr0, t.standard, t.compacted, t.sub()));
            }
        }
        let hostile = |i: u32| match i {
            2 => (256, 576, 0),
            5 => (0xFFFF_FF00, 1088, 0),
            6 => (512, 0xFFFF_0000, 0),
            7 => (1024, 1664, 0),
            _ => panic!(),
        };
        let parts = X87 | SSE | AVX | AVX512;
        for how in [How::Xsave, How::Xsaveopt, How::Xsavec, How::Xsaves] {
            let plan = plan_block(how, parts, 2688, 2432, hostile);
            assert_eq!(plan.parts, X87 | SSE, "{how:?}");
            assert_eq!(plan.block.size, 576);
            assert!(plan.too_big.is_some_and(|b| b.size > BLOCK_MAX));
        }
        // CPUID's word alone too big, the parts fine.
        let sp = TABLES.iter().find(|t| t.name == "Skylake-SP").unwrap();
        let plan = plan_block(How::Xsaveopt, sp.xcr0, u32::MAX, 0, sp.sub());
        assert_eq!((plan.parts, plan.block.size), (X87 | SSE, 576));
        // At the bound, kept; one 64 past it, not.
        let at = |size: u32| move |i: u32| if i == 2 { (size, 576, 0) } else { panic!() };
        assert_eq!(plan_block(How::Xsave, X87 | SSE | AVX, 0, 0, at(16384 - 576)).too_big, None);
        assert!(plan_block(How::Xsave, X87 | SSE | AVX, 0, 0, at(16384 - 576 + 1)).too_big.is_some());
        assert_eq!(plan_block(How::Fxsave, X87 | SSE, u32::MAX, u32::MAX, at(0)).block.size, 512, "FXSAVE reads no CPUID");
    }

    #[test]
    fn a_new_threads_block_is_the_reset_state() {
        // Stale bytes first: every one must be written.
        let mut block = [0xAAu8; 832];
        init_block(&mut block, How::Xsaveopt, X87 | SSE | AVX);
        assert_eq!(&block[FCW..FCW + 2], &[0x7F, 0x03], "x87: every exception masked");
        assert_eq!(&block[MXCSR..MXCSR + 4], &[0x80, 0x1F, 0, 0], "SSE: every exception masked");
        assert_eq!(&block[XSTATE_BV..XSTATE_BV + 8], &(X87 | SSE).to_le_bytes());
        assert!(block[XCOMP_BV..].iter().all(|&b| b == 0), "standard form; reserved bytes 0; AVX's part 0");
        assert!(block[2..MXCSR].iter().all(|&b| b == 0) && block[MXCSR + 4..XSTATE_BV].iter().all(|&b| b == 0), "registers 0");
        let mut block = [0xAAu8; 832];
        init_block(&mut block, How::Xsavec, X87 | SSE | AVX);
        assert_eq!(&block[XCOMP_BV..XCOMP_BV + 8], &(COMPACTED | X87 | SSE | AVX).to_le_bytes());
        assert!(block[XCOMP_BV + 8..].iter().all(|&b| b == 0));
        let mut block = [0xAAu8; 832];
        init_block(&mut block, How::Xsaves, X87 | SSE | AVX);
        assert_eq!(&block[XSTATE_BV..XSTATE_BV + 8], &(X87 | SSE).to_le_bytes());
        assert_eq!(&block[XCOMP_BV..XCOMP_BV + 8], &(COMPACTED | X87 | SSE | AVX).to_le_bytes(), "XSAVES: XRSTORS needs bit 63");
        assert!(block[XCOMP_BV + 8..].iter().all(|&b| b == 0), "reserved bytes and the parts 0");
        assert_eq!(&block[FCW..FCW + 2], &[0x7F, 0x03]);
        let mut block = [0xAAu8; 512];
        init_block(&mut block, How::Fxsave, X87 | SSE);
        assert_eq!(&block[MXCSR..MXCSR + 4], &[0x80, 0x1F, 0, 0]);
        assert!(block[MXCSR + 4..].iter().all(|&b| b == 0), "FXSAVE: no header written past 512");
    }

    /// bugfix-3-1: the host's own CPUID (a real CPU, or WSL's hypervisor's
    /// view of one), with the host OS's XCR0: the parts' standard end is
    /// CPUID's 0xD,0:EBX exactly, and XSAVEC's sum of XCR0's parts is
    /// within 0xD,1:EBX (which counts the host's IA32_XSS parts too).
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn the_hosts_cpuid_adds_up() {
        if !std::arch::is_x86_feature_detected!("xsave") {
            eprintln!("no XSAVE on this host: skipped");
            return;
        }
        use core::arch::x86_64::__cpuid_count;
        let xcr0 = unsafe { core::arch::x86_64::_xgetbv(0) };
        let sub = |i| {
            let r = __cpuid_count(13, i);
            (r.eax, r.ebx, r.ecx)
        };
        let (standard, compacted) = (__cpuid_count(13, 0).ebx, __cpuid_count(13, 1).ebx);
        let block = block_size(How::Xsave, xcr0, standard, compacted, sub);
        assert_eq!(block.computed, u64::from(standard), "XCR0 {xcr0:#x}");
        assert!(!block.short());
        if std::arch::is_x86_feature_detected!("xsavec") {
            let block = block_size(How::Xsavec, xcr0, standard, compacted, sub);
            assert!(block.computed <= u64::from(compacted) && !block.short(), "XCR0 {xcr0:#x}: {block:?}");
            eprintln!("host: XCR0 {xcr0:#x}, standard {standard}, compacted {compacted}, XCR0's parts compacted {}", block.computed);
        }
    }

    /// The host's own XSAVEOPT and XRSTOR (both run in user mode), on a
    /// block made as the kernel makes a thread's (`init_block`), at one
    /// address throughout - as a thread's block now is: a value saved,
    /// clobbered and loaded back; a value changed after the load (the
    /// part modified: it must be written); and nothing changed after
    /// the load (the part unmodified: XSAVEOPT may skip it, and the
    /// block must still give the value back). Each case is one `asm!`
    /// so that no compiled code touches the registers in between.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn xsaveopt_round_trip_on_the_host() {
        if !(std::arch::is_x86_feature_detected!("xsaveopt") && std::arch::is_x86_feature_detected!("avx")) {
            eprintln!("no XSAVEOPT or AVX on this host: skipped");
            return;
        }
        #[repr(C, align(64))]
        struct Block([u8; 4096]);
        // In this process XCR0 is the host OS's; the standard size of
        // its parts (leaf 0xD,0 EBX), as `area` takes it.
        let xcr0 = unsafe { core::arch::x86_64::_xgetbv(0) };
        let size = area(How::Xsaveopt, core::arch::x86_64::__cpuid_count(13, 0).ebx, 0) as usize;
        if size > 4096 {
            eprintln!("XCR0 {xcr0:#x} needs {size} bytes (AMX?): skipped");
            return;
        }
        let mut block = Block([0xAA; 4096]);
        init_block(&mut block.0[..size], How::Xsaveopt, xcr0);
        let first = [1u64, 2, 3, 4];
        let second = [5u64, 6, 7, 8];
        let mut after = [0u64; 4];
        // SAFETY (each asm! below): XSAVEOPT and XRSTOR on a 64-byte
        // aligned block of `size` bytes, made by init_block; every
        // register written is declared clobbered.
        unsafe {
            core::arch::asm!(
                "vmovdqu ymm1, [{values}]",
                "mov eax, -1",
                "mov edx, -1",
                "xsaveopt64 [{block}]",
                "vpxor ymm1, ymm1, ymm1",
                "xrstor64 [{block}]",
                "vmovdqu [{after}], ymm1",
                values = in(reg) first.as_ptr(),
                block = in(reg) block.0.as_mut_ptr(),
                after = in(reg) after.as_mut_ptr(),
                out("eax") _, out("edx") _, out("ymm1") _,
            );
        }
        assert_eq!(after, first, "saved, clobbered, loaded back");
        // Loaded from the block, then changed: XSAVEOPT must write it.
        // SAFETY: as above.
        unsafe {
            core::arch::asm!(
                "mov eax, -1",
                "mov edx, -1",
                "xrstor64 [{block}]",
                "vmovdqu ymm1, [{values}]",
                "xsaveopt64 [{block}]",
                "vpxor ymm1, ymm1, ymm1",
                "xrstor64 [{block}]",
                "vmovdqu [{after}], ymm1",
                values = in(reg) second.as_ptr(),
                block = in(reg) block.0.as_mut_ptr(),
                after = in(reg) after.as_mut_ptr(),
                out("eax") _, out("edx") _, out("ymm1") _,
            );
        }
        assert_eq!(after, second, "changed after the load: written");
        // Loaded and left alone: whatever XSAVEOPT skips, the block
        // still holds it.
        // SAFETY: as above.
        unsafe {
            core::arch::asm!(
                "mov eax, -1",
                "mov edx, -1",
                "xrstor64 [{block}]",
                "xsaveopt64 [{block}]",
                "vpxor ymm1, ymm1, ymm1",
                "xrstor64 [{block}]",
                "vmovdqu [{after}], ymm1",
                block = in(reg) block.0.as_mut_ptr(),
                after = in(reg) after.as_mut_ptr(),
                out("eax") _, out("edx") _, out("ymm1") _,
            );
        }
        assert_eq!(after, second, "unchanged after the load: still there");
        let word = |b: &Block, at: usize| u64::from_le_bytes(b.0[at..at + 8].try_into().unwrap());
        assert_eq!(word(&block, XCOMP_BV), 0, "the standard form");
        assert!(block.0[XCOMP_BV + 8..576].iter().all(|&b| b == 0), "the reserved bytes still 0, never zeroed again");
        assert_eq!(word(&block, XSTATE_BV) & !xcr0, 0, "no part XCR0 lacks");
        eprintln!("XSAVEOPT: standard size {size} bytes for XCR0 {xcr0:#x}");
    }

    /// The host's own XSAVEC and XRSTOR (both run in user mode), on a
    /// block made as `context`'s switch makes it: values in XMM and YMM
    /// registers survive the round trip; a thread whose upper halves are
    /// in their initial state has no AVX part written at all; and the
    /// bytes saved, both ways. Skipped where the host lacks them.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn xsavec_round_trip_on_the_host() {
        if !(std::arch::is_x86_feature_detected!("xsavec") && std::arch::is_x86_feature_detected!("avx")) {
            eprintln!("no XSAVEC or AVX on this host: skipped");
            return;
        }
        #[repr(C, align(64))]
        struct Block([u8; 4096]);
        let size = core::arch::x86_64::__cpuid_count(13, 1).ebx as usize;
        assert!(size <= 4096);
        // In this process XCR0 is the host OS's: save its parts.
        let xcr0 = unsafe { core::arch::x86_64::_xgetbv(0) };
        // Stale bytes, as on a stack - but for the header, which the
        // switch zeroes first: XRSTOR faults on anything but 0 in its
        // reserved bytes, and XSAVEC does not write them (found here:
        // without the zeroing, this test died of a #GP).
        let mut block = Block([0xAA; 4096]);
        block.0[512..576].fill(0);
        let mut after = [0u64; 4];
        let mut low = 0u64;
        // SAFETY: XSAVEC and XRSTOR on a 64-byte aligned block of 4 KiB,
        // more than CPUID's compacted size; the registers named are
        // declared clobbered.
        unsafe {
            core::arch::asm!(
                // ymm1 = 1, 2, 3, 4 (its upper half in use).
                "vmovdqu ymm1, [{values}]",
                "mov eax, -1",
                "mov edx, -1",
                "xsavec64 [{block}]",
                // Clobbered, then loaded back from the block.
                "vpxor ymm1, ymm1, ymm1",
                "mov eax, -1",
                "mov edx, -1",
                "xrstor64 [{block}]",
                "vmovdqu [{after}], ymm1",
                values = in(reg) [1u64, 2, 3, 4].as_ptr(),
                block = in(reg) block.0.as_mut_ptr(),
                after = in(reg) after.as_mut_ptr(),
                out("eax") _, out("edx") _, out("ymm1") _,
            );
        }
        assert_eq!(after, [1, 2, 3, 4], "ymm1 whole after the round trip");
        let word = |b: &Block, at: usize| u64::from_le_bytes(b.0[at..at + 8].try_into().unwrap());
        assert_eq!(word(&block, 520) & COMPACTED, COMPACTED, "XCOMP_BV names the compacted form");
        assert_ne!(word(&block, 512) & AVX, 0, "AVX in use: its part written");
        // After vzeroupper the upper halves are initial: not written.
        let mut quiet = Block([0xAA; 4096]);
        quiet.0[512..576].fill(0);
        // SAFETY: as above.
        unsafe {
            core::arch::asm!(
                "vzeroupper",
                "mov eax, -1",
                "mov edx, -1",
                "xsavec64 [{block}]",
                "movq {low}, xmm1",
                block = in(reg) quiet.0.as_mut_ptr(),
                low = out(reg) low,
                out("eax") _, out("edx") _,
            );
        }
        let _ = low;
        assert_eq!(word(&quiet, 512) & AVX, 0, "initial: marked so in XSTATE_BV");
        // The compacted AVX part sits right after the header (x87 and
        // SSE are in the legacy area): it was left as it was, 0xAA.
        if xcr0 & AVX != 0 {
            assert!(quiet.0[576..576 + 256].iter().all(|&b| b == 0xAA), "nothing written for the initial AVX part");
        }
        eprintln!("XSAVEC: compacted size {size} bytes for XCR0 {xcr0:#x}");
    }

    /// The switch's two saves timed on the host, a thread with its upper
    /// halves initial (most threads): `--ignored --nocapture`.
    #[test]
    #[ignore]
    #[cfg(target_arch = "x86_64")]
    fn xsave_against_xsavec_on_the_host() {
        if !std::arch::is_x86_feature_detected!("xsavec") {
            return;
        }
        #[repr(C, align(64))]
        struct Block([u8; 4096]);
        let mut block = Block([0; 4096]);
        let rounds = 1_000_000u64;
        // Alternating, ten trials each, the fastest kept: the host is
        // busy with other work, and the least disturbed trial is the
        // instruction's own cost.
        let mut best = [f64::MAX; 2];
        for trial in 0..20 {
            let compacted = trial % 2 == 1;
            let start = std::time::Instant::now();
            for _ in 0..rounds {
                // SAFETY: a 64-byte aligned 4 KiB block; the header
                // zeroed first for both, as the switch does.
                unsafe {
                    core::ptr::write_bytes(block.0.as_mut_ptr().add(512), 0, 64);
                    if compacted {
                        core::arch::asm!("vzeroupper", "mov eax, -1", "mov edx, -1", "xsavec64 [{b}]", "xrstor64 [{b}]", b = in(reg) block.0.as_mut_ptr(), out("eax") _, out("edx") _);
                    } else {
                        core::arch::asm!("vzeroupper", "mov eax, -1", "mov edx, -1", "xsave64 [{b}]", "xrstor64 [{b}]", b = in(reg) block.0.as_mut_ptr(), out("eax") _, out("edx") _);
                    }
                }
            }
            let ns = start.elapsed().as_nanos() as f64 / rounds as f64;
            best[usize::from(compacted)] = best[usize::from(compacted)].min(ns);
        }
        eprintln!("xsave64 + xrstor64: {:.1} ns a round; xsavec64 + xrstor64: {:.1} ns (fastest of 10 trials each)", best[0], best[1]);
    }
}
