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

/// x86-64: whether `code` starts with `mov ss, ...` (8E /2, after any
/// prefixes). A debug exception after it is held back until after the
/// next instruction - which, if that is a `syscall`, means in the
/// kernel, at its first instruction, with the program's stack and GS.
/// The debugger's STEP refuses to start one there.
pub fn moves_ss(code: &[u8]) -> bool {
    let mut bytes = code.iter().copied().skip_while(|b| matches!(b, 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3 | 0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65));
    let mut opcode = bytes.next();
    if opcode.is_some_and(|b| (0x40..=0x4f).contains(&b)) {
        opcode = bytes.next(); // REX
    }
    opcode == Some(0x8e) && bytes.next().is_some_and(|modrm| (modrm >> 3) & 7 == 2)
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

    #[test]
    fn mov_ss_is_seen_through_its_prefixes_and_nothing_else_is() {
        assert!(moves_ss(&[0x8e, 0xd0])); // mov ss, eax
        assert!(moves_ss(&[0x66, 0x8e, 0x13])); // mov ss, [rbx]
        assert!(moves_ss(&[0x41, 0x8e, 0xd0])); // mov ss, r8d
        assert!(moves_ss(&[0x64, 0x8e, 0x10]));
        assert!(!moves_ss(&[0x8e, 0xd8])); // mov ds, eax
        assert!(!moves_ss(&[0x8e, 0xe0])); // mov fs, eax
        assert!(!moves_ss(&[0x0f, 0x05])); // syscall
        assert!(!moves_ss(&[0x8e]));
        assert!(!moves_ss(&[]));
    }

    #[test]
    fn dr6_says_which_slot_and_whether_a_step() {
        assert_eq!(dr6_slots(0xffff_4ff4), 0b0100);
        assert_ne!(0xffff_4ff0u64 & DR6_STEP, 0);
    }
}
