//! Hardware breakpoints and watchpoints (the debugger's `op::HW_SET`,
//! TheTaaJ K262): what a request may be, and the register values that
//! say it - x86-64's DR0-DR3 and DR7, AArch64's DBGBVR/DBGBCR and
//! DBGWVR/DBGWCR. Kept apart from the CPUs, so that every rule is
//! tested on the host; the kernel's `debug.rs` keeps the slots and the
//! arch code writes the registers.
//!
//! Every slot matches only in user mode: DR7's local enables, and on
//! AArch64 the privilege bits set to EL0 only. On x86-64 a watchpoint
//! still fires when the kernel itself touches the address (copying to
//! or from the program): the kernel swallows those, and counts them.

use abi::debug::hw;
use abi::Error;

/// Slots kept per process: x86-64's four, or AArch64's first four
/// breakpoints and first four watchpoints (most CPUs have six and
/// four; four of each is what a debugger asks for).
pub const SLOTS: usize = 8;
/// Where AArch64's watchpoint slots start in `Slots`.
pub const WATCH_BASE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Execute,
    Write,
    ReadWrite,
}

/// One slot's request, checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub address: u64,
    pub kind: Kind,
    /// Bytes watched: 1, 2, 4 or 8 (execute: 1 on x86-64, 4 on AArch64).
    pub length: u64,
}

pub type Slots = [Option<Slot>; SLOTS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cpu {
    X86_64,
    Aarch64,
}

/// HW_SET's slot `a`, as an index into `Slots`, if the CPU has it:
/// `breakpoints` and `watchpoints` are how many it has of each.
pub fn index(cpu: Cpu, slot: u64, breakpoints: usize, watchpoints: usize) -> Option<usize> {
    match cpu {
        Cpu::X86_64 => (slot < 4).then_some(slot as usize),
        Cpu::Aarch64 => {
            let watch = hw::WATCH_SLOTS;
            if slot < watch {
                (slot < breakpoints.min(WATCH_BASE) as u64).then_some(slot as usize)
            } else {
                (slot - watch < watchpoints.min(SLOTS - WATCH_BASE) as u64).then(|| WATCH_BASE + (slot - watch) as usize)
            }
        }
    }
}

/// Checks HW_SET's request for slot `index` (from `index`): `address`
/// below `user_end`, aligned to its length; a kind and length this CPU
/// can watch; the kind one the slot is for (AArch64). Address 0 is not
/// checked here: it clears the slot.
pub fn check(cpu: Cpu, index: usize, address: u64, kind_and_length: u64, user_end: u64) -> Result<Slot, Error> {
    if kind_and_length >> 16 != 0 {
        return Err(Error::InvalidArgument);
    }
    let kind = match kind_and_length & 0xff {
        hw::EXECUTE => Kind::Execute,
        hw::WRITE => Kind::Write,
        hw::READ_WRITE => Kind::ReadWrite,
        _ => return Err(Error::InvalidArgument),
    };
    let asked = kind_and_length >> hw::LENGTH_SHIFT;
    let length = match (cpu, kind) {
        // An instruction: x86's length must be 1 (DR7's LEN 00); an
        // AArch64 instruction is 4 bytes. 0 asks for the CPU's.
        (Cpu::X86_64, Kind::Execute) if asked == 0 || asked == 1 => 1,
        (Cpu::Aarch64, Kind::Execute) if asked == 0 || asked == 4 => 4,
        (_, Kind::Execute) => return Err(Error::InvalidArgument),
        (_, _) if matches!(asked, 1 | 2 | 4 | 8) => asked,
        _ => return Err(Error::InvalidArgument),
    };
    if cpu == Cpu::Aarch64 && (kind == Kind::Execute) != (index < WATCH_BASE) {
        return Err(Error::InvalidArgument);
    }
    if address == 0 || !address.is_multiple_of(length) || address.checked_add(length).is_none_or(|end| end > user_end) {
        return Err(Error::InvalidArgument);
    }
    Ok(Slot { address, kind, length })
}

/// DR7 for x86-64's four slots (`slots[0..4]`): each set slot's local
/// enable, its R/W (00 execute, 01 write, 11 read or write) and its LEN
/// (00 one byte, 01 two, 11 four, 10 eight). GD stays off: a program's
/// slots must never stop the kernel touching the registers.
pub fn dr7(slots: &Slots) -> u64 {
    let mut value = 0;
    for (n, slot) in slots[..4].iter().enumerate() {
        let Some(slot) = slot else { continue };
        let rw = match slot.kind {
            Kind::Execute => 0b00,
            Kind::Write => 0b01,
            Kind::ReadWrite => 0b11,
        };
        let len = match slot.length {
            1 => 0b00,
            2 => 0b01,
            8 => 0b10,
            _ => 0b11,
        };
        value |= 1 << (2 * n) | (rw | len << 2) << (16 + 4 * n);
    }
    value
}

/// AArch64's breakpoint control (DBGBCR): enabled, EL0 only (PMC 10),
/// all four bytes of an A64 instruction (BAS 1111), unlinked address
/// match.
pub const fn bcr() -> u64 {
    1 | 0b10 << 1 | 0b1111 << 5
}

/// AArch64's watchpoint value and control (DBGWVR, DBGWCR) for `slot`:
/// the doubleword it is in, its bytes in it (BAS), EL0 only (PAC 10),
/// loads and stores or stores only (LSC 11, 10).
pub fn watch(slot: &Slot) -> (u64, u64) {
    let base = slot.address & !7;
    let bytes = ((1u64 << slot.length) - 1) << (slot.address & 7);
    let lsc = if slot.kind == Kind::Write { 0b10 } else { 0b11 };
    (base, 1 | 0b10 << 1 | lsc << 3 | (bytes & 0xff) << 5)
}

/// x86-64's DR6: which slots matched (B0-B3), and whether a single step
/// ended (BS).
pub fn dr6_slots(dr6: u64) -> u8 {
    (dr6 & 0xf) as u8
}

pub const DR6_STEP: u64 = 1 << 14;

/// x86-64: what the debug exception's entry (`debug_entry`, idt.rs) does
/// with a #DB that arrived in ring 0 - decided by the state the CPU is
/// really in, not by the saved CS alone (CVE-2018-8897).
///
/// The hole: a debug exception raised by `mov ss` or `pop ss` - the
/// trap flag a program set with `popf`, or a watchpoint on the word it
/// loads - is held back by the CPU until after the next instruction. If
/// that is `syscall`, or an `int3` or `int N`, the exception arrives at
/// the kernel's first instruction, in ring 0, before that has swapped
/// GS or loaded the kernel's tables (K94). A handler that trusts the
/// saved CS then runs the kernel with the program's GS.
///
/// The NMI's entry (`nmi_entry`, idt.rs) asks the same of an NMI that
/// arrived in ring 0 (r2-test-1): nothing holds an NMI back, so it can
/// land in those first instructions too, or in the last ones of the way
/// out, after the program's tables are loaded. It loads what this says,
/// for its handler, and puts the program's back before its `iretq`.
/// The double fault and the machine check take the NMI's way (K252):
/// neither is held back either.
///
/// The answer is a few bits:
/// - 0: the kernel's own GS and tables - the usual path (isr_common);
/// - `HELD_BACK`: the exception came before the kernel's entry did its
///   work. `debug_entry` swaps GS (`SWAP_GS`) and loads the kernel's
///   tables (`LOAD_TABLES`) if they are the program's, counts it,
///   clears DR6 and the trap flag, puts both back and returns - the
///   entry it interrupted then runs as if nothing had come.
///
/// `gs_base` and `kernel_gs_base` are the two GS MSRs; `block` is this
/// CPU's block as its GDT names it (gdt.rs, K252), 0 early in a CPU's
/// start, where no program has run. Until k252-rest-1 the block was
/// "whichever GS base is in the kernel's half": a program's never was,
/// with FSGSBASE off. With it on a program may set its GS base to any
/// address, a kernel one too, and then an NMI just after its `syscall`
/// would have run the kernel on the program's GS - so the block is
/// compared, never guessed. `cr3` as read; `user_cr3` (the program's
/// tables, as the way out loads them) and `flags`' SPLIT from the CPU's
/// block; IN_ENTRY if the interrupted instruction is in the entry code
/// (`.text.user_entry`, `__user_entry_start` to its end), as the stub
/// found it.
///
/// **The program's tables are loaded only if CR3 is exactly them, in
/// the entry code** (nmi-tables-1). In ring 0 a program's tables are
/// loaded only there: between the way in's start and its `mov cr3`, and
/// from the way out's `mov cr3` on - and then CR3 is this CPU's
/// `user_cr3`, written with `kernel_cr3` when it switched to the
/// process (`activate_space`).
///
/// The rule before (r2-test-1) was "CR3 is not `kernel_cr3`", and it
/// was wrong anywhere else. The idle thread, kernel threads and the
/// boot tables all run on the kernel's own tables, and `kernel_cr3` is
/// not written for them: it is 0 before this CPU's first process, or an
/// ended process's whose tables may have been freed. An NMI there loaded
/// it - CR3 0, or a freed root - and the next instruction fetch faulted,
/// a double fault, the machine reset. In round 3's full test that lost
/// seven fault tests and crashstop64, as the other CPUs were stopped
/// with NMIs. Asking only "in the entry code" was not enough either:
/// the interrupt stubs are there too, and an idle CPU woken by its
/// timer runs them on the kernel's tables (fault-stack, in the first
/// try of this fix). Comparing with `user_cr3` is exact: the kernel's
/// own tables are never a program's user tables. A #DB taken in the
/// kernel (a kernel watchpoint) had the same hole.
///
/// On the pages a program's tables map (`.text.user_entry`), because
/// `debug_entry` calls it before it knows which tables are loaded; it
/// touches nothing but its arguments.
#[cfg_attr(all(target_arch = "x86_64", target_os = "none"), link_section = ".text.user_entry")]
#[inline(never)]
pub extern "C" fn debug_entry(gs_base: u64, kernel_gs_base: u64, block: u64, cr3: u64, user_cr3: u64, flags: u64) -> u64 {
    // CR3 as read never has bit 63 (keep the TLB); the stored value may.
    const ROOT_AND_TAG: u64 = !(1 << 63);
    // No CPU block yet: no program has run on this CPU.
    if block == 0 {
        return 0;
    }
    // GS_BASE is the block: the kernel's, whatever KERNEL_GS_BASE holds
    // - also when a program set its own GS base to the block's address
    // (FSGSBASE), when both are, and either is right. Else the block
    // waits in KERNEL_GS_BASE: a swap.
    let swap = if gs_base == block {
        false
    } else if kernel_gs_base == block {
        true
    } else {
        return 0;
    };
    let split = flags & entry::SPLIT != 0;
    let in_entry = flags & entry::IN_ENTRY != 0;
    let tables = split && in_entry && user_cr3 != 0 && cr3 & ROOT_AND_TAG == user_cr3 & ROOT_AND_TAG;
    if !swap && !tables {
        return 0;
    }
    entry::HELD_BACK | if swap { entry::SWAP_GS } else { 0 } | if tables { entry::LOAD_TABLES } else { 0 }
}

/// `debug_entry`'s bits.
pub mod entry {
    pub const HELD_BACK: u64 = 1;
    pub const SWAP_GS: u64 = 2;
    pub const LOAD_TABLES: u64 = 4;
    /// The entries' flags for `debug_entry`: this CPU runs programs on
    /// separate tables (its block's `split`), and the interrupted
    /// instruction is in the entry code.
    pub const SPLIT: u64 = 1;
    pub const IN_ENTRY: u64 = 2;
}


#[cfg(test)]
mod tests {
    use super::*;

    const END: u64 = 0x8000_0000_0000;

    fn kl(kind: u64, length: u64) -> u64 {
        hw::kind_and_length(kind, length)
    }

    #[test]
    fn an_x86_breakpoint_is_one_byte_anywhere_in_the_program() {
        assert_eq!(check(Cpu::X86_64, 0, 0x401233, kl(hw::EXECUTE, 1), END), Ok(Slot { address: 0x401233, kind: Kind::Execute, length: 1 }));
        assert_eq!(check(Cpu::X86_64, 0, 0x401233, kl(hw::EXECUTE, 0), END).map(|s| s.length), Ok(1));
        assert_eq!(check(Cpu::X86_64, 0, 0x401234, kl(hw::EXECUTE, 4), END), Err(Error::InvalidArgument));
    }

    #[test]
    fn a_watchpoint_must_be_aligned_to_its_length_and_the_programs() {
        assert!(check(Cpu::X86_64, 1, 0x5008, kl(hw::WRITE, 8), END).is_ok());
        assert_eq!(check(Cpu::X86_64, 1, 0x5004, kl(hw::WRITE, 8), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::X86_64, 1, 0x5001, kl(hw::READ_WRITE, 2), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::X86_64, 1, 0x5000, kl(hw::WRITE, 3), END), Err(Error::InvalidArgument));
        // The kernel's half, and the last bytes below it, are not the
        // program's to watch.
        assert_eq!(check(Cpu::X86_64, 1, END, kl(hw::WRITE, 1), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::X86_64, 1, 0xffff_8000_0000_0000, kl(hw::WRITE, 8), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::X86_64, 1, u64::MAX - 7, kl(hw::WRITE, 8), END), Err(Error::InvalidArgument));
        assert!(check(Cpu::X86_64, 1, END - 8, kl(hw::WRITE, 8), END).is_ok());
    }

    #[test]
    fn kinds_lengths_and_spare_bits_not_known_are_refused() {
        assert_eq!(check(Cpu::X86_64, 0, 0x5000, kl(2, 4), END), Err(Error::InvalidArgument)); // I/O, x86's 10
        assert_eq!(check(Cpu::X86_64, 0, 0x5000, kl(hw::WRITE, 16), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::X86_64, 0, 0x5000, kl(hw::WRITE, 4) | 1 << 20, END), Err(Error::InvalidArgument));
    }

    #[test]
    fn aarch64_breakpoints_and_watchpoints_have_slots_of_their_own() {
        assert_eq!(index(Cpu::Aarch64, 0, 6, 4), Some(0));
        assert_eq!(index(Cpu::Aarch64, 3, 6, 4), Some(3));
        assert_eq!(index(Cpu::Aarch64, 4, 6, 4), None); // kept: four
        assert_eq!(index(Cpu::Aarch64, hw::WATCH_SLOTS, 6, 4), Some(WATCH_BASE));
        assert_eq!(index(Cpu::Aarch64, hw::WATCH_SLOTS + 1, 6, 2), Some(WATCH_BASE + 1));
        assert_eq!(index(Cpu::Aarch64, hw::WATCH_SLOTS + 2, 6, 2), None); // the CPU has two
        assert_eq!(index(Cpu::X86_64, 3, 0, 0), Some(3));
        assert_eq!(index(Cpu::X86_64, 4, 0, 0), None);
        // A breakpoint in a watchpoint's slot, or the other way, no.
        assert_eq!(check(Cpu::Aarch64, WATCH_BASE, 0x5000, kl(hw::EXECUTE, 4), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::Aarch64, 0, 0x5000, kl(hw::WRITE, 4), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::Aarch64, 0, 0x5002, kl(hw::EXECUTE, 4), END), Err(Error::InvalidArgument));
        assert_eq!(check(Cpu::Aarch64, 0, 0x5004, kl(hw::EXECUTE, 0), END).map(|s| s.length), Ok(4));
    }

    #[test]
    fn dr7_has_each_slots_enable_kind_and_length_and_never_gd() {
        let mut slots: Slots = [None; SLOTS];
        assert_eq!(dr7(&slots), 0);
        slots[0] = Some(Slot { address: 0x1000, kind: Kind::Execute, length: 1 });
        slots[2] = Some(Slot { address: 0x2000, kind: Kind::Write, length: 8 });
        slots[3] = Some(Slot { address: 0x3000, kind: Kind::ReadWrite, length: 4 });
        let value = dr7(&slots);
        assert_eq!(value & 0xff, 0b0101_0001); // L0, L2, L3
        assert_eq!((value >> 16) & 0xf, 0b0000); // execute, 1 byte
        assert_eq!((value >> 24) & 0xf, 0b1001); // write, 8 bytes
        assert_eq!((value >> 28) & 0xf, 0b1111); // read or write, 4 bytes
        assert_eq!(value & 1 << 13, 0); // GD
    }

    #[test]
    fn aarch64_watchpoints_cover_their_bytes_of_the_doubleword() {
        let (base, control) = watch(&Slot { address: 0x5006, kind: Kind::Write, length: 2 });
        assert_eq!(base, 0x5000);
        assert_eq!((control >> 5) & 0xff, 0b1100_0000);
        assert_eq!((control >> 3) & 3, 0b10); // stores
        assert_eq!((control >> 1) & 3, 0b10); // EL0 only
        assert_eq!(control & 1, 1);
        let (base, control) = watch(&Slot { address: 0x5008, kind: Kind::ReadWrite, length: 8 });
        assert_eq!((base, (control >> 5) & 0xff, (control >> 3) & 3), (0x5008, 0xff, 0b11));
        assert_eq!(bcr(), 0x1e5);
    }

    /// The entries' call, with the test's CPU block (`BLOCK`) as the
    /// GDT names it: (GS_BASE, KERNEL_GS_BASE, CR3, split, user_cr3,
    /// in the entry code).
    const BLOCK: u64 = 0xffff_8000_0123_4000;
    fn at(gs: u64, kernel_gs: u64, cr3: u64, split: u64, user_cr3: u64, in_entry: u64) -> u64 {
        let flags = if split != 0 { entry::SPLIT } else { 0 } | if in_entry != 0 { entry::IN_ENTRY } else { 0 };
        debug_entry(gs, kernel_gs, if gs == 0 && kernel_gs == 0 { 0 } else { BLOCK }, cr3, user_cr3, flags)
    }

    #[test]
    fn a_debug_exception_before_the_kernels_entry_is_seen_by_the_cpus_state() {
        use super::entry::*;
        let block = BLOCK; // a CPU's block
        let user_gs = 0; // a program's GS, never set
        let user_cr3 = 0x2000 | 5 | 1 << 11 | 1 << 63; // root, tag, the user bit, keep the TLB
        let loaded = 0x2000 | 5 | 1 << 11; // the same, as CR3 reads (never bit 63)
        // Kernel GS, kernel tables: the usual path - with or without
        // separate tables.
        assert_eq!(at(block, user_gs, 0x1000 | 5, 1, user_cr3, 1), 0);
        assert_eq!(at(block, user_gs, 0x1234_5000, 0, 0, 1), 0);
        // `syscall` after `mov ss`: the program's GS, its tables.
        assert_eq!(at(user_gs, block, loaded, 1, user_cr3, 1), HELD_BACK | SWAP_GS | LOAD_TABLES);
        // Without separate tables: only GS is the program's.
        assert_eq!(at(user_gs, block, 0x3000, 0, 0, 1), HELD_BACK | SWAP_GS);
        // A program GS that looks like a pointer into its own half.
        assert_eq!(at(0x7fff_ffff_f000, block, 0x3000, 0, 0, 1), HELD_BACK | SWAP_GS);
        // The kernel's GS, the program's tables (between the entry's
        // `swapgs` and its CR3 load, or the way out's).
        assert_eq!(at(block, user_gs, loaded, 1, user_cr3, 1), HELD_BACK | LOAD_TABLES);
        // No CPU block yet: nothing of a program's can be there.
        assert_eq!(at(0, 0, 0x1000, 0, 0, 1), 0);
        assert_eq!(debug_entry(0x1234, BLOCK, 0, 0x1000, 0, entry::IN_ENTRY), 0);
        // ... even where a GS base of 0 would match the missing block.
        assert_eq!(debug_entry(0, 0x1234, 0, loaded, user_cr3, entry::SPLIT | entry::IN_ENTRY), 0);
    }

    /// nmi-tables-1: the kernel's own tables are never taken for a
    /// program's - the NMIs that reset round 3's machines.
    #[test]
    fn an_nmi_on_the_kernels_own_tables_loads_nothing() {
        use super::entry::*;
        let block = BLOCK;
        let user_gs = 0;
        let user_cr3 = 0x2000 | 5 | 1 << 11 | 1 << 63;
        let boot_tables = 0x0f62_000;
        // The idle thread, before this CPU ran any process: no user_cr3.
        assert_eq!(at(block, user_gs, boot_tables, 1, 0, 0), 0);
        assert_eq!(at(block, user_gs, boot_tables, 1, 0, 1), 0);
        // The idle thread or a kernel thread after a process (user_cr3 an
        // ended process's): away from the entry code, and in an
        // interrupt's stub there (the timer waking an idle CPU).
        assert_eq!(at(block, user_gs, boot_tables, 1, user_cr3, 0), 0);
        assert_eq!(at(block, user_gs, boot_tables, 1, user_cr3, 1), 0);
        // A process's own kernel tables, in a stub: not its user tables.
        assert_eq!(at(block, user_gs, 0x2000 | 5, 1, user_cr3, 1), 0);
        // The program's tables but away from the entry code cannot
        // happen; were it to, nothing is loaded rather than a guess.
        assert_eq!(at(block, user_gs, 0x2000 | 5 | 1 << 11, 1, user_cr3, 0), 0);
        // GS is read from the CPU's MSRs wherever it came: unchanged.
        assert_eq!(at(user_gs, block, boot_tables, 1, user_cr3, 0), HELD_BACK | SWAP_GS);
    }

    /// K252 (k252-rest-1): with FSGSBASE a program sets its GS base to
    /// anything canonical - an address in the kernel's half too, even its
    /// CPU's block. The block the GDT names decides, never the half.
    #[test]
    fn a_program_gs_in_the_kernels_half_is_still_the_programs() {
        use super::entry::*;
        let other = 0xffff_8000_0123_5000; // another CPU's block, or any kernel address
        let user_cr3 = 0x2000 | 5 | 1 << 11 | 1 << 63;
        let loaded = 0x2000 | 5 | 1 << 11;
        let both = SPLIT | IN_ENTRY;
        // Just after `syscall`: GS_BASE the program's kernel-looking
        // value, the block waiting. The old rule (the kernel's half) took
        // the program's for the kernel's and swapped nothing.
        assert_eq!(debug_entry(other, BLOCK, BLOCK, loaded, user_cr3, both), HELD_BACK | SWAP_GS | LOAD_TABLES);
        assert_eq!(debug_entry(u64::MAX, BLOCK, BLOCK, 0x3000, 0, IN_ENTRY), HELD_BACK | SWAP_GS);
        // In the kernel, the program's kernel-looking GS waiting: no swap.
        assert_eq!(debug_entry(BLOCK, other, BLOCK, 0x1000 | 5, user_cr3, both), 0);
        // The program set its GS base to the block itself: both are it,
        // and the kernel's is in GS_BASE either way - no swap is right.
        assert_eq!(debug_entry(BLOCK, BLOCK, BLOCK, 0x3000, 0, IN_ENTRY), 0);
        assert_eq!(debug_entry(BLOCK, BLOCK, BLOCK, loaded, user_cr3, both), HELD_BACK | LOAD_TABLES);
        // Neither is the block (cannot happen in ring 0 once installed):
        // nothing done rather than a guess.
        assert_eq!(debug_entry(other, other, BLOCK, 0x3000, 0, IN_ENTRY), 0);
        // The flags: tables only with both SPLIT and IN_ENTRY.
        assert_eq!(debug_entry(other, BLOCK, BLOCK, loaded, user_cr3, SPLIT), HELD_BACK | SWAP_GS);
        assert_eq!(debug_entry(other, BLOCK, BLOCK, loaded, user_cr3, IN_ENTRY), HELD_BACK | SWAP_GS);
    }

    #[test]
    fn dr6_says_which_slot_and_whether_a_step() {
        assert_eq!(dr6_slots(0xffff_4ff4), 0b0100);
        assert_ne!(0xffff_4ff0u64 & DR6_STEP, 0);
    }
}
