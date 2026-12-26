//! s390x (K172): the numbers the kernel's s390x code is built on - where
//! the image goes, the PSW's bits, the lowcore's places, the control
//! registers' bits, what an interruption code means, the address-space
//! control element (ASCE), the TOD clock's rate, and the SCLP's
//! requests and answers - as plain values and functions, tested on the
//! host like the rest of the library (arch/s390x is the code that uses
//! them).
//!
//! Bits are named as the z/Architecture Principles of Operation numbers
//! them, bit 0 the most significant: bit `b` of a 64-bit register is
//! `1 << (63 - b)` here. What QEMU does is cited by file, from QEMU
//! 10.2's sources (hw/s390x, target/s390x); the boot checks it.

/// Where the kernel is linked: the top 2 GiB, as on the other CPUs.
/// With a region-first table at the top, every 64-bit address
/// translates: no hole, no sign rule.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// Where the image is loaded, physically: 1 MiB, a segment's boundary.
/// QEMU's `-kernel` loads an ELF file's segments at their physical
/// addresses and starts the CPU at its entry (hw/s390x/ipl.c,
/// `s390_ipl_realize`); below 1 MiB is the lowcore (8 KiB) and nothing
/// else of the kernel's.
pub const TEXT_OFFSET: u64 = 0x10_0000;

/// The boot tables map the first 128 MiB twice: at 0 (where the first
/// instructions run, and where the lowcore is) and at `KERNEL_WINDOW`
/// (where the kernel is linked) - in pages of 4 KiB, as every s390x has
/// them (1 MiB pages need EDAT-1, which QEMU's TCG does not have):
/// 128 page tables, 256 KiB.
pub const BOOT_REACH: u64 = 128 << 20;

/// The lowcore: each CPU's first 8 KiB of real memory (moved by its
/// prefix register), where the CPU keeps old and new PSWs and the
/// interruption's details. The kernel's tables map it at virtual 0, so
/// that the entry's first instructions reach it with no register (a
/// displacement from base 0); programs run on tables of their own,
/// which never map it.
pub const LOWCORE_SIZE: u64 = 8 * 1024;

/// The channel subsystem: subchannels, channel programs, their status
/// (k172-3).
pub mod css;

/// The PSW's first doubleword (the mask). The second is the address.
pub mod psw {
    /// Program event recording.
    pub const PER: u64 = 1 << 62;
    /// Dynamic address translation on.
    pub const DAT: u64 = 1 << 58;
    /// I/O interruptions let in.
    pub const IO: u64 = 1 << 57;
    /// External interruptions let in.
    pub const EXTERNAL: u64 = 1 << 56;
    /// Machine checks let in.
    pub const MACHINE_CHECK: u64 = 1 << 50;
    /// The wait state: no instructions until an interruption.
    pub const WAIT: u64 = 1 << 49;
    /// The problem state: a program's.
    pub const PROBLEM: u64 = 1 << 48;
    /// The address-space control: primary (00) or home (11).
    pub const SPACE_MASK: u64 = 3 << 46;
    pub const HOME: u64 = 3 << 46;
    /// The condition code.
    pub const CC_MASK: u64 = 3 << 44;
    /// The program mask (fixed-point and decimal overflow, exponent
    /// underflow, significance).
    pub const PROGRAM_MASK: u64 = 0xF << 40;
    /// The 64-bit addressing mode: both bits.
    pub const EXTENDED: u64 = 1 << 32;
    pub const BASIC: u64 = 1 << 31;
    pub const ADDRESSING_64: u64 = EXTENDED | BASIC;

    /// The kernel's: translation on, through the home space (control
    /// register 13: the kernel's own tables), 64-bit, every
    /// interruption masked. Every new PSW is this.
    pub const KERNEL: u64 = DAT | HOME | ADDRESSING_64;

    /// A program's: translation on, through the primary space (control
    /// register 1: the process's tables), the problem state, 64-bit, I/O
    /// and external interruptions let in.
    pub const USER: u64 = DAT | IO | EXTERNAL | PROBLEM | ADDRESSING_64;

    /// What a program may change of its PSW when a signal handler
    /// returns: the condition code and the program mask. Everything else
    /// is the kernel's (`user_mask`).
    pub const USER_CHANGEABLE: u64 = CC_MASK | PROGRAM_MASK;

    /// A program's PSW mask, from what a signal context asks: its
    /// condition code and program mask, everything else `USER`.
    pub const fn user_mask(asked: u64) -> u64 {
        USER | (asked & USER_CHANGEABLE)
    }

    /// Whether a saved PSW is a program's.
    pub const fn from_program(mask: u64) -> bool {
        mask & PROBLEM != 0
    }

    /// The address QEMU takes as "switch the machine off" when a
    /// disabled wait PSW names it (target/s390x/helper.c,
    /// `is_special_wait_psw`: the low 32 bits 0xfff).
    pub const POWER_OFF_ADDRESS: u64 = 0xFFF;
}

/// Places in the lowcore, by real address (and so by the kernel's
/// virtual address: the lowcore is mapped at 0).
pub mod lowcore {
    /// External interruption: its parameter, the CPU address that
    /// signalled, and the code (u32, u16, u16).
    pub const EXTERNAL_PARAMETER: u64 = 0x80;
    pub const EXTERNAL_CODE: u64 = 0x86;
    /// SVC: the instruction's length code and the number in it (u16
    /// each).
    pub const SVC_LENGTH: u64 = 0x88;
    pub const SVC_CODE: u64 = 0x8A;
    /// Program interruption: the length code and the code (u16 each).
    pub const PROGRAM_LENGTH: u64 = 0x8C;
    pub const PROGRAM_CODE: u64 = 0x8E;
    /// The translation-exception identification: the address at fault
    /// and how it was used (`teid`).
    pub const TRANSLATION: u64 = 0xA8;
    /// I/O interruption: the subchannel's id, its parameter, the
    /// interruption word (u32 each).
    pub const SUBCHANNEL_ID: u64 = 0xB8;
    pub const IO_PARAMETER: u64 = 0xBC;
    pub const IO_WORD: u64 = 0xC0;
    /// The old PSWs (where the CPU was), 16 bytes each.
    pub const RESTART_OLD: u64 = 0x120;
    pub const EXTERNAL_OLD: u64 = 0x130;
    pub const SVC_OLD: u64 = 0x140;
    pub const PROGRAM_OLD: u64 = 0x150;
    pub const MACHINE_CHECK_OLD: u64 = 0x160;
    pub const IO_OLD: u64 = 0x170;
    /// The new PSWs (where the CPU goes), 16 bytes each.
    pub const RESTART_NEW: u64 = 0x1A0;
    pub const EXTERNAL_NEW: u64 = 0x1B0;
    pub const SVC_NEW: u64 = 0x1C0;
    pub const PROGRAM_NEW: u64 = 0x1D0;
    pub const MACHINE_CHECK_NEW: u64 = 0x1E0;
    pub const IO_NEW: u64 = 0x1F0;

    /// The kernel's own places, from 0x200: past the 512 bytes that
    /// low-address protection keeps from stores (control register 0
    /// bit 35), as Linux puts its save areas there.
    ///
    /// The entry's first store: all 16 registers, 128 bytes.
    pub const SAVE_AREA: u64 = 0x200;
    /// The PSW a return loads (`lpswe`, which reaches only 4 KiB from
    /// base 0).
    pub const RETURN_PSW: u64 = 0x280;
    /// The top of the kernel stack a program's interruption lands on:
    /// the running thread's (threads.rs, at every switch).
    pub const KERNEL_STACK: u64 = 0x290;
    /// The kernel's number for this CPU.
    pub const CPU: u64 = 0x298;
    /// A byte for `stnsm`/`stosm`, which must store the old mask.
    pub const MASK_SCRATCH: u64 = 0x2A0;
    /// The top of this CPU's stack for a kernel stack that has run out.
    pub const OVERFLOW_STACK: u64 = 0x2A8;
    /// What a CPU being started (k172-4, arch/s390x/smp.rs) loads before
    /// translation is on, read by its first instructions from its own
    /// lowcore at real 0: control register 0, the kernel's ASCE (for 1,
    /// 7 and 13) and the top of its stack.
    pub const START_CONTROL0: u64 = 0x2B0;
    pub const START_ASCE: u64 = 0x2B8;
    pub const START_STACK: u64 = 0x2C0;
    /// The kernel's restart new PSW, which those instructions put in
    /// place of theirs while low-address protection is still off.
    pub const START_RESTART: u64 = 0x2D0;
    /// The interruption's details, copied by the entry from 0x80 into
    /// the frame: up to the I/O interruption word, inclusive.
    pub const DETAILS_START: u64 = EXTERNAL_PARAMETER;
    pub const DETAILS_END: u64 = IO_WORD + 4;

    /// Where class `n`'s old PSW is (0 restart .. 5 I/O).
    pub const fn old_psw(class: u64) -> u64 {
        RESTART_OLD + 16 * class
    }
    /// Where class `n`'s new PSW is.
    pub const fn new_psw(class: u64) -> u64 {
        RESTART_NEW + 16 * class
    }
}

/// SIGNAL PROCESSOR (`sigp`, k172-4): one CPU asks another, by its CPU
/// address, to do an order.
pub mod sigp {
    use super::cr0;

    pub const SENSE: u64 = 0x01;
    pub const EXTERNAL_CALL: u64 = 0x02;
    pub const EMERGENCY_SIGNAL: u64 = 0x03;
    pub const START: u64 = 0x04;
    pub const STOP: u64 = 0x05;
    pub const RESTART: u64 = 0x06;
    pub const INITIAL_CPU_RESET: u64 = 0x0B;
    pub const SET_PREFIX: u64 = 0x0D;

    /// The status bits stored when an order is refused (condition code
    /// 1): the two this kernel can meet.
    pub const STATUS_INVALID_ORDER: u32 = 0x0000_0002;
    pub const STATUS_INCORRECT_STATE: u32 = 0x0000_0200;
    pub const STATUS_INVALID_PARAMETER: u32 = 0x0000_0100;
    /// SENSE's status bit for a CPU in the stopped state (k172-5: a CPU
    /// taken offline stops itself, and is waited for by this).
    pub const STATUS_STOPPED: u32 = 0x0000_0040;

    /// What came of an order.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Answer {
        /// Accepted (condition code 0).
        Done,
        /// Refused, with the status the CPU stored (1).
        Refused(u32),
        /// The CPU addressed is busy with an order: ask again (2).
        Busy,
        /// No CPU at that address (3).
        NoCpu,
    }

    pub fn answer(cc: u64, status: u32) -> Answer {
        match cc & 3 {
            0 => Answer::Done,
            1 => Answer::Refused(status),
            2 => Answer::Busy,
            _ => Answer::NoCpu,
        }
    }

    /// Whether SENSE's answer says the CPU is stopped: refused, with the
    /// stopped bit in its status. A running CPU accepts SENSE with no
    /// status (condition code 0); a busy one is asked again.
    pub fn stopped(sense: Answer) -> bool {
        matches!(sense, Answer::Refused(status) if status & STATUS_STOPPED != 0)
    }

    /// Where a prefix area may be: 8 KiB aligned, in the first 2 GiB
    /// (the prefix register's bits 33-50).
    pub fn prefix_ok(address: u64) -> bool {
        address % super::LOWCORE_SIZE == 0 && address < 1 << 31 && address != 0
    }

    /// Control register 0 for a CPU being started, from the boot CPU's:
    /// the same protections and facilities, and the emergency signal let
    /// in (the pokes); the service signal let in later, on every CPU
    /// once the console's input is wanted (k172-6, sclp.rs's
    /// `service_here`), the clock comparator to the CPU's own timer,
    /// once released.
    pub fn secondary_control0(boot: u64) -> u64 {
        (boot | cr0::EMERGENCY_SIGNAL) & !(cr0::SERVICE_SIGNAL | cr0::CLOCK_COMPARATOR | cr0::EXTERNAL_CALL)
    }
}

/// The interruption classes, as the entry numbers them: their order in
/// the lowcore.
pub mod class {
    pub const RESTART: u64 = 0;
    pub const EXTERNAL: u64 = 1;
    pub const SVC: u64 = 2;
    pub const PROGRAM: u64 = 3;
    pub const MACHINE_CHECK: u64 = 4;
    pub const IO: u64 = 5;
}

/// Control register 0's bits.
pub mod cr0 {
    /// Low-address protection: stores to 0-511 and 4096-4607 refused.
    pub const LOW_ADDRESS_PROTECTION: u64 = 1 << (63 - 35);
    /// EDAT-1: 1 MiB pages in a segment table.
    pub const EDAT: u64 = 1 << (63 - 40);
    /// Instruction-execution protection: a page entry's bit 55 is "no
    /// execute".
    pub const EXECUTE_PROTECTION: u64 = 1 << (63 - 43);
    /// The additional floating-point registers (f1, f3, f5, f7-f15) and
    /// the FPC's own instructions.
    pub const AFP: u64 = 1 << (63 - 45);
    /// The vector registers (v0-v31) and the vector instructions, where
    /// the machine has the vector facility (k172-6). Off, a vector
    /// instruction is a data exception (DXC 0xFE).
    pub const VECTOR: u64 = 1 << (63 - 46);
    /// External interruption subclasses.
    pub const EMERGENCY_SIGNAL: u64 = 1 << (63 - 49);
    pub const EXTERNAL_CALL: u64 = 1 << (63 - 50);
    pub const CLOCK_COMPARATOR: u64 = 1 << (63 - 52);
    pub const CPU_TIMER: u64 = 1 << (63 - 53);
    pub const SERVICE_SIGNAL: u64 = 1 << (63 - 54);
}

/// Control register 6: the I/O interruption subclass masks (bits 32-39),
/// one per subclass 0-7.
pub mod cr6 {
    pub const fn subclass(n: u32) -> u64 {
        1 << (63 - 32 - n)
    }

    /// The eight subclass masks; the rest of the register is reserved.
    pub const SUBCLASSES: u64 = 0xFF << (63 - 39);

    /// Control register 6 from `current` with only `wanted`'s subclasses
    /// let in (k172-5: every CPU the same - an I/O interruption is
    /// floating, and taken by any CPU that lets its subclass in - or one
    /// CPU's masked, for the check that another takes it). Bits outside
    /// the masks are kept as they are.
    pub const fn with_subclasses(current: u64, wanted: u64) -> u64 {
        (current & !SUBCLASSES) | (wanted & SUBCLASSES)
    }
}

/// External interruption codes (lowcore 0x86).
pub mod external {
    pub const EMERGENCY_SIGNAL: u16 = 0x1201;
    pub const EXTERNAL_CALL: u16 = 0x1202;
    pub const CLOCK_COMPARATOR: u16 = 0x1004;
    pub const CPU_TIMER: u16 = 0x1005;
    pub const SERVICE_SIGNAL: u16 = 0x2401;
}

/// Program interruption codes (lowcore 0x8e). The code's low 7 bits are
/// the exception; 0x80 says a PER event came too, 0x200 a transaction.
pub mod program {
    pub const OPERATION: u16 = 0x01;
    pub const PRIVILEGED: u16 = 0x02;
    pub const EXECUTE: u16 = 0x03;
    pub const PROTECTION: u16 = 0x04;
    pub const ADDRESSING: u16 = 0x05;
    pub const SPECIFICATION: u16 = 0x06;
    pub const DATA: u16 = 0x07;
    pub const FIXED_OVERFLOW: u16 = 0x08;
    pub const FIXED_DIVIDE: u16 = 0x09;
    pub const DECIMAL_OVERFLOW: u16 = 0x0A;
    pub const DECIMAL_DIVIDE: u16 = 0x0B;
    pub const HFP_EXPONENT_OVERFLOW: u16 = 0x0C;
    pub const HFP_EXPONENT_UNDERFLOW: u16 = 0x0D;
    pub const HFP_SIGNIFICANCE: u16 = 0x0E;
    pub const HFP_DIVIDE: u16 = 0x0F;
    pub const SEGMENT_TRANSLATION: u16 = 0x10;
    pub const PAGE_TRANSLATION: u16 = 0x11;
    pub const TRANSLATION_SPECIFICATION: u16 = 0x12;
    pub const SPECIAL_OPERATION: u16 = 0x13;
    pub const ASCE_TYPE: u16 = 0x38;
    pub const REGION_FIRST: u16 = 0x39;
    pub const REGION_SECOND: u16 = 0x3A;
    pub const REGION_THIRD: u16 = 0x3B;
    pub const MONITOR: u16 = 0x40;

    /// The exception alone, without the PER and transaction bits.
    pub const fn exception(code: u16) -> u16 {
        code & 0x7F
    }

    /// "Nothing is mapped there": the walk found an invalid entry at
    /// some level, or an address past a table's length. The PSW points
    /// at the instruction (nullified): fill the page and run it again.
    pub const fn is_missing(code: u16) -> bool {
        matches!(exception(code), SEGMENT_TRANSLATION | PAGE_TRANSLATION | REGION_FIRST | REGION_SECOND | REGION_THIRD)
    }

    /// A page mapped, but not for this: a store to a read-only page, or
    /// (with execute protection) an instruction fetched from a page that
    /// may not run. Suppressed or nullified: the PSW points at the
    /// instruction.
    pub const fn is_protection(code: u16) -> bool {
        exception(code) == PROTECTION
    }

    /// What it is called, for the log.
    pub const fn name(code: u16) -> &'static str {
        match exception(code) {
            OPERATION => "operation exception",
            PRIVILEGED => "privileged-operation exception",
            EXECUTE => "execute exception",
            PROTECTION => "protection exception",
            ADDRESSING => "addressing exception",
            SPECIFICATION => "specification exception",
            DATA => "data exception",
            FIXED_OVERFLOW => "fixed-point overflow",
            FIXED_DIVIDE => "fixed-point divide exception",
            DECIMAL_OVERFLOW => "decimal overflow",
            DECIMAL_DIVIDE => "decimal divide exception",
            HFP_EXPONENT_OVERFLOW | HFP_EXPONENT_UNDERFLOW | HFP_SIGNIFICANCE | HFP_DIVIDE => "hexadecimal floating-point exception",
            SEGMENT_TRANSLATION => "segment-translation exception",
            PAGE_TRANSLATION => "page-translation exception",
            TRANSLATION_SPECIFICATION => "translation-specification exception",
            SPECIAL_OPERATION => "special-operation exception",
            ASCE_TYPE => "ASCE-type exception",
            REGION_FIRST => "region-first-translation exception",
            REGION_SECOND => "region-second-translation exception",
            REGION_THIRD => "region-third-translation exception",
            MONITOR => "monitor event",
            _ => "program exception",
        }
    }

    /// The signal a program gets for it, as Linux's s390x gives them
    /// (arch/s390/kernel/traps.c): SIGILL for an instruction it may not
    /// run, SIGFPE for arithmetic, SIGSEGV for memory, SIGBUS for an
    /// address with no memory behind it. The numbers are abi's.
    pub const fn signal(code: u16) -> u64 {
        match exception(code) {
            OPERATION | PRIVILEGED | EXECUTE | SPECIFICATION | SPECIAL_OPERATION | MONITOR => abi::signal::SIGILL,
            DATA | FIXED_OVERFLOW | FIXED_DIVIDE | DECIMAL_OVERFLOW | DECIMAL_DIVIDE => abi::signal::SIGFPE,
            HFP_EXPONENT_OVERFLOW | HFP_EXPONENT_UNDERFLOW | HFP_SIGNIFICANCE | HFP_DIVIDE => abi::signal::SIGFPE,
            ADDRESSING => abi::signal::SIGBUS,
            _ => abi::signal::SIGSEGV,
        }
    }
}

/// The translation-exception identification (lowcore 0xa8): the page
/// at fault in bits 0-51, how it was touched in bits 52-53 (with the
/// suppression-on-protection facility, which QEMU gives: 0b10 a fetch,
/// 0b01 a store - target/s390x's `FS_READ`, `FS_WRITE`), the address
/// space in bits 62-63.
pub mod teid {
    pub const STORE: u64 = 0x400;
    pub const FETCH: u64 = 0x800;

    /// The page at fault.
    pub const fn address(teid: u64) -> u64 {
        teid & !0xFFF
    }

    /// Whether the access was a store.
    pub const fn is_store(teid: u64) -> bool {
        teid & (STORE | FETCH) == STORE
    }
}

/// Address-space control elements: a root table, its type and length,
/// as control registers 1 (primary), 7 (secondary) and 13 (home) hold
/// them. Every tree here is five levels: a region-first table at the top
/// (paging.rs's `Format::S390x`).
pub mod asce {
    /// Designation type 11: the root is a region-first table.
    pub const REGION_FIRST: u64 = 0x0C;
    /// Table length 3: all four 4 KiB parts of the root (2048 entries).
    pub const FULL_LENGTH: u64 = 0x03;

    /// The element for the tree whose root is at physical `root` (16 KiB
    /// aligned, as the frame allocator gives a root).
    pub const fn for_root(root: u64) -> u64 {
        (root & !0xFFF) | REGION_FIRST | FULL_LENGTH
    }

    /// The root an element names.
    pub const fn root(element: u64) -> u64 {
        element & !0xFFF
    }
}

/// The TOD clock: bit 51 counts microseconds, so the whole 64-bit value
/// steps 4096 times a microsecond.
pub const CLOCK_HZ: u64 = 4_096_000_000;

/// Seconds from the TOD clock's epoch (1 January 1900, UTC) to Unix's.
const TOD_TO_UNIX: u64 = 2_208_988_800;

/// The date a TOD clock value says, in seconds since 1970 (k172-4): the
/// machine's loader sets the clock to the time of day (QEMU from the
/// host's), so it is the machine's real-time clock. None for a clock
/// before 2000 - one never set, counting from 1900 since the machine
/// started, says no date.
pub fn tod_unix_seconds(tod: u64) -> Option<u64> {
    let seconds = (tod >> 12) / 1_000_000;
    seconds.checked_sub(TOD_TO_UNIX).filter(|&unix| unix >= 946_684_800)
}

/// Whether facility `bit` is in a list `stfle` stored (doubleword `bit /
/// 64`, bit `bit % 64` from the left).
pub fn facility(list: &[u64], bit: usize) -> bool {
    list.get(bit / 64).is_some_and(|word| word & (1 << (63 - bit % 64)) != 0)
}

/// The facilities the kernel looks for.
pub mod facilities {
    /// EDAT-1: 1 MiB pages.
    pub const EDAT: usize = 8;
    /// The store-facility-list-extended instruction itself.
    pub const STFLE: usize = 7;
    /// Instruction-execution protection.
    pub const EXECUTE_PROTECTION: usize = 130;
    /// The vector facility (z13).
    pub const VECTOR: usize = 129;
}

/// Linux's AT_HWCAP bits on s390x (arch/s390/include/asm/elf.h) for
/// what programs here may use: ZARCH (2), STFLE (4), LDISP (16), EIMM
/// (32) and HIGH_GPRS (512) on every machine (z10, k172-1); VXRS (2048)
/// where the kernel keeps v0-v31 for them (k172-6: the vector facility
/// found, control register 0's bit set, the registers saved at every
/// switch). libc's signal entry reads it to keep the vectors too.
pub mod hwcap {
    pub const ZARCH: u64 = 2;
    pub const STFLE: u64 = 4;
    pub const LDISP: u64 = 16;
    pub const EIMM: u64 = 32;
    pub const HIGH_GPRS: u64 = 512;
    pub const VXRS: u64 = 2048;

    pub const fn word(vectors: bool) -> u64 {
        let base = ZARCH | STFLE | LDISP | EIMM | HIGH_GPRS;
        if vectors {
            base | VXRS
        } else {
            base
        }
    }
}

/// A thread's floating-point and vector registers while it is not
/// running (k172-6): v0-v31, 16 bytes each, in register order, then the
/// FPC. f0-f15 are v0-v15's leftmost 8 bytes, so a machine without the
/// vector facility keeps f`n` where v`n`'s first half would be, and the
/// area is laid out the same on both: `vstm` stores v0-v15 at 0 and
/// v16-v31 at 256, `std` f`n` at `16 * n`, `stfpc` the FPC at 512.
pub mod fp_area {
    /// Doublewords: 64 for the vectors, one for the FPC (its 4 bytes
    /// first, as `stfpc` stores them; the rest 0).
    pub const WORDS: usize = 65;
    /// Byte offsets.
    pub const HIGH_VECTORS: usize = 256;
    pub const FPC: usize = 512;

    /// Where f`n` (v`n`'s leftmost half) is, in bytes.
    pub const fn fp(n: usize) -> usize {
        16 * n
    }

    /// Where v`n` is, in bytes.
    pub const fn vector(n: usize) -> usize {
        16 * n
    }
}

/// The service-call logical processor (SCLP): the machine's own
/// console and its description, reached by `servc` with a control block
/// (an SCCB) in the first 2 GiB of real memory. Every number is
/// big-endian, as the CPU is: these functions write bytes, so the host
/// tests read the same layout.
pub mod sclp {
    /// Commands (`servc`'s first register).
    pub const READ_SCP_INFO: u32 = 0x0002_0001;
    pub const READ_SCP_INFO_FORCED: u32 = 0x0012_0001;
    pub const WRITE_EVENT_DATA: u32 = 0x0076_0005;
    pub const READ_EVENT_DATA: u32 = 0x0077_0005;
    pub const WRITE_EVENT_MASK: u32 = 0x0078_0005;

    /// The header: length (u16), function code, control mask (3 bytes),
    /// response code (u16).
    pub const HEADER: usize = 8;
    /// The response code's place, and the codes that mean done.
    pub const RESPONSE: usize = 6;
    pub const NORMAL_COMPLETION: u16 = 0x0020;
    pub const INFO_STORED: u16 = 0x0010;
    /// An SCCB the kernel makes is at most a page.
    pub const SCCB_MAX: usize = 4096;

    /// Event types: the VT220 console's (QEMU's default `sclpconsole`,
    /// hw/char/sclpconsole.c) and the line-mode console's.
    pub const EVENT_VT220: u8 = 0x1A;
    pub const EVENT_MESSAGE: u8 = 0x02;
    /// An event buffer's header: length (u16), type, flags, two bytes.
    pub const EVENT_HEADER: usize = 6;
    /// The most text one write carries.
    pub const WRITE_MAX: usize = SCCB_MAX - HEADER - EVENT_HEADER;

    /// The bit for event type `kind` in a 4-byte event mask (type 1 is
    /// the leftmost bit).
    pub const fn mask_bit(kind: u8) -> u32 {
        0x8000_0000 >> (kind - 1)
    }

    fn put16(sccb: &mut [u8], at: usize, value: u16) {
        sccb[at..at + 2].copy_from_slice(&value.to_be_bytes());
    }

    fn put32(sccb: &mut [u8], at: usize, value: u32) {
        sccb[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn get16(sccb: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([sccb[at], sccb[at + 1]])
    }

    fn get32(sccb: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(sccb[at..at + 4].try_into().expect("four bytes"))
    }

    /// The response code the SCLP wrote.
    pub fn response(sccb: &[u8]) -> u16 {
        get16(sccb, RESPONSE)
    }

    /// Writes a header for an SCCB of `length` bytes, response 0.
    fn header(sccb: &mut [u8], length: usize) {
        sccb[..HEADER].fill(0);
        put16(sccb, 0, length as u16);
    }

    /// A write-event-mask request: the kernel receives `receive` and
    /// sends `send` (4-byte masks). Its length.
    pub fn event_mask(sccb: &mut [u8], receive: u32, send: u32) -> usize {
        const LENGTH: usize = HEADER + 4 + 4 * 4;
        sccb[..LENGTH].fill(0);
        header(sccb, LENGTH);
        put16(sccb, HEADER + 2, 4);
        put32(sccb, HEADER + 4, receive);
        put32(sccb, HEADER + 8, send);
        LENGTH
    }

    /// What the SCLP said it sends and receives, from an answered
    /// write-event-mask request: (receive, send).
    pub fn event_mask_answer(sccb: &[u8]) -> (u32, u32) {
        (get32(sccb, HEADER + 12), get32(sccb, HEADER + 16))
    }

    /// A write-event-data request carrying `text` as one VT220 event:
    /// as much of it as fits (`WRITE_MAX`). Returns the SCCB's length
    /// and how many bytes of `text` it holds.
    pub fn vt220_write(sccb: &mut [u8], text: &[u8]) -> (usize, usize) {
        assert!(sccb.len() >= HEADER + EVENT_HEADER, "an SCCB too short for an event");
        let taken = text.len().min(WRITE_MAX).min(sccb.len().saturating_sub(HEADER + EVENT_HEADER));
        let length = HEADER + EVENT_HEADER + taken;
        header(sccb, length);
        put16(sccb, HEADER, (EVENT_HEADER + taken) as u16);
        sccb[HEADER + 2] = EVENT_VT220;
        sccb[HEADER + 3] = 0;
        put16(sccb, HEADER + 4, 0);
        sccb[HEADER + EVENT_HEADER..length].copy_from_slice(&text[..taken]);
        (length, taken)
    }

    /// A read-SCP-info request: a whole page for the answer, which lists
    /// every CPU after the fixed part.
    pub fn read_info(sccb: &mut [u8]) -> usize {
        sccb[..SCCB_MAX].fill(0);
        header(sccb, SCCB_MAX);
        SCCB_MAX
    }

    /// What read-SCP-info said: the memory's size in bytes, how many
    /// CPUs are configured, and the load parameter (k172-3: QEMU's
    /// `-M s390-ccw-virtio,loadparm=`, bytes 24-31 in EBCDIC - as its own
    /// firmware reads it, pc-bios/s390-ccw/sclp.c), in ASCII, blank if
    /// none was given.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Info {
        pub memory: u64,
        pub cpus: u16,
        pub loadparm: [u8; 8],
    }

    impl Info {
        /// The load parameter, its trailing blanks dropped.
        pub fn loadparm(&self) -> &[u8] {
            let end = self.loadparm.iter().rposition(|&b| b != b' ' && b != 0).map_or(0, |at| at + 1);
            &self.loadparm[..end]
        }
    }

    /// An EBCDIC byte of a load parameter in ASCII: the letters, the
    /// digits, the blank and the dot (all a load parameter may hold);
    /// '?' for anything else.
    pub fn ebcdic(byte: u8) -> u8 {
        match byte {
            0xC1..=0xC9 => b'A' + (byte - 0xC1),
            0xD1..=0xD9 => b'J' + (byte - 0xD1),
            0xE2..=0xE9 => b'S' + (byte - 0xE2),
            0xF0..=0xF9 => b'0' + (byte - 0xF0),
            0x40 | 0x00 => b' ',
            0x4B => b'.',
            _ => b'?',
        }
    }

    /// No event was waiting: a read-event-data request's answer (QEMU's
    /// SCLP_RC_NO_EVENT_BUFFERS_STORED).
    pub const NO_EVENTS: u16 = 0x60F0;

    /// A read-event-data request (unconditional: every event type the
    /// kernel receives, `event_mask`): a whole page for the answer. Its
    /// length.
    pub fn read_events(sccb: &mut [u8]) -> usize {
        let length = sccb.len().min(SCCB_MAX);
        sccb[..length].fill(0);
        header(sccb, length);
        length
    }

    /// The VT220 console's input in an answered read-event-data request:
    /// each byte, in order, to `byte`. Other events are passed over; an
    /// event buffer whose length leaves the block ends the walk. How
    /// many bytes.
    pub fn vt220_input(sccb: &[u8], mut byte: impl FnMut(u8)) -> usize {
        if sccb.len() < HEADER || response(sccb) != NORMAL_COMPLETION {
            return 0;
        }
        let end = usize::from(get16(sccb, 0)).min(sccb.len());
        let mut at = HEADER;
        let mut count = 0;
        while at + EVENT_HEADER <= end {
            let length = usize::from(get16(sccb, at));
            if length < EVENT_HEADER || at + length > end {
                break;
            }
            if sccb[at + 2] == EVENT_VT220 {
                for &b in &sccb[at + EVENT_HEADER..at + length] {
                    byte(b);
                    count += 1;
                }
            }
            at += length;
        }
        count
    }

    /// The answer's memory: increments of `rnsize` MiB (byte 10; or the
    /// u32 at 100 when 0), `rnmax` of them (the u16 at 8; or the u64 at
    /// 104 when 0) - QEMU's `read_SCP_info` (hw/s390x/sclp.c) fills both
    /// pairs. The CPUs: the u16 at 16. None if the answer is not one, or
    /// says nothing.
    pub fn info(sccb: &[u8]) -> Option<Info> {
        if sccb.len() < 112 || !matches!(response(sccb), NORMAL_COMPLETION | INFO_STORED) {
            return None;
        }
        let rnsize = match u64::from(sccb[10]) {
            0 => u64::from(get32(sccb, 100)),
            size => size,
        };
        let rnmax = match u64::from(get16(sccb, 8)) {
            0 => u64::from_be_bytes(sccb[104..112].try_into().expect("eight bytes")),
            max => max,
        };
        let memory = rnsize.checked_mul(rnmax)?.checked_mul(1 << 20)?;
        if memory == 0 {
            return None;
        }
        let mut loadparm = [b' '; 8];
        for (to, &from) in loadparm.iter_mut().zip(&sccb[24..32]) {
            *to = ebcdic(from);
        }
        Some(Info { memory, cpus: get16(sccb, 16), loadparm })
    }
}

/// The system-call convention (k172-1, user/src/lib.rs): `svc 0`, the
/// number in r1, six arguments in r2-r7, the answer in r2; every other
/// register comes back as it was.
pub mod syscall {
    pub const NUMBER: usize = 1;
    pub const FIRST_ARGUMENT: usize = 2;
    pub const ANSWER: usize = 2;
    /// What `svc 0` is, for the instruction-length code: 2 bytes.
    pub const LENGTH: u64 = 2;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tod_clock_says_the_date_from_1900() {
        // 2026-12-25 00:00:00 UTC: 1798156800 s since 1970, 4007145600 since
        // 1900 (70 years and 17 leap days from the TOD clock's epoch).
        assert_eq!(TOD_TO_UNIX, (70 * 365 + 17) * 86_400);
        let at = 4_007_145_600 * CLOCK_HZ;
        assert_eq!(tod_unix_seconds(at), Some(1_798_156_800));
        assert_eq!(tod_unix_seconds(at + CLOCK_HZ - 1), Some(1_798_156_800));
        assert_eq!(tod_unix_seconds(at + CLOCK_HZ), Some(1_798_156_801));
        // A clock never set: seconds since 1900.
        assert_eq!(tod_unix_seconds(5 * CLOCK_HZ), None);
        assert_eq!(tod_unix_seconds((TOD_TO_UNIX + 946_684_799) * CLOCK_HZ), None);
        assert_eq!(tod_unix_seconds((TOD_TO_UNIX + 946_684_800) * CLOCK_HZ), Some(946_684_800));
    }

    #[test]
    fn the_psw_bits_are_the_principles_of_operation() {
        assert_eq!(psw::DAT, 0x0400_0000_0000_0000);
        assert_eq!(psw::IO | psw::EXTERNAL, 0x0300_0000_0000_0000);
        assert_eq!(psw::WAIT, 0x0002_0000_0000_0000);
        assert_eq!(psw::PROBLEM, 0x0001_0000_0000_0000);
        assert_eq!(psw::HOME, 0x0000_C000_0000_0000);
        assert_eq!(psw::ADDRESSING_64, 0x0000_0001_8000_0000);
        assert_eq!(psw::KERNEL, 0x0400_C001_8000_0000);
        assert_eq!(psw::USER, 0x0701_0001_8000_0000);
        assert!(psw::from_program(psw::USER) && !psw::from_program(psw::KERNEL));
    }

    #[test]
    fn a_signal_handler_cannot_give_its_program_the_kernels_psw() {
        // Whatever it asks, a program's PSW comes back a program's:
        // problem state, translation through its own space, interrupts
        // let in; only the condition code and program mask are its own.
        for asked in [0, u64::MAX, psw::KERNEL, psw::WAIT | psw::HOME, psw::CC_MASK, 0x0000_2F00_0000_0000] {
            let mask = psw::user_mask(asked);
            assert_eq!(mask & !psw::USER_CHANGEABLE, psw::USER, "{asked:#x}");
            assert_eq!(mask & psw::USER_CHANGEABLE, asked & psw::USER_CHANGEABLE);
        }
        assert_eq!(psw::user_mask(0x0000_2F00_0000_0000) & psw::CC_MASK, 0x0000_2000_0000_0000);
    }

    #[test]
    fn the_lowcore_is_where_the_cpu_puts_things() {
        assert_eq!(lowcore::old_psw(class::EXTERNAL), 0x130);
        assert_eq!(lowcore::old_psw(class::SVC), 0x140);
        assert_eq!(lowcore::old_psw(class::PROGRAM), 0x150);
        assert_eq!(lowcore::old_psw(class::IO), 0x170);
        assert_eq!(lowcore::new_psw(class::RESTART), 0x1A0);
        assert_eq!(lowcore::new_psw(class::PROGRAM), 0x1D0);
        assert_eq!(lowcore::new_psw(class::IO), 0x1F0);
        // The kernel's places are past low-address protection's 512
        // bytes and inside the first page (lpswe's 12-bit reach), and do
        // not overlap.
        let places = [
            (lowcore::SAVE_AREA, 128),
            (lowcore::RETURN_PSW, 16),
            (lowcore::KERNEL_STACK, 8),
            (lowcore::CPU, 8),
            (lowcore::MASK_SCRATCH, 8),
            (lowcore::OVERFLOW_STACK, 8),
            (lowcore::START_CONTROL0, 8),
            (lowcore::START_ASCE, 8),
            (lowcore::START_STACK, 8),
            (lowcore::START_RESTART, 16),
        ];
        for (n, &(start, length)) in places.iter().enumerate() {
            assert!(start >= 512 && start + length <= 4096);
            for &(other, other_length) in &places[n + 1..] {
                assert!(start + length <= other || other + other_length <= start, "{start:#x} and {other:#x} overlap");
            }
        }
        assert_eq!(lowcore::DETAILS_END - lowcore::DETAILS_START, 0x44);
    }

    #[test]
    fn sigp_answers_and_a_started_cpus_registers() {
        assert_eq!(sigp::answer(0, 0x200), sigp::Answer::Done);
        assert_eq!(sigp::answer(1, sigp::STATUS_INCORRECT_STATE), sigp::Answer::Refused(0x200));
        assert_eq!(sigp::answer(2, 0), sigp::Answer::Busy);
        assert_eq!(sigp::answer(3, 0), sigp::Answer::NoCpu);
        assert_eq!(sigp::answer(0x13, 0), sigp::Answer::NoCpu);
        // Only the condition code's two bits: what `ipm` stored above it
        // (the program mask's place is below, shifted out) is not read.
        assert_eq!(sigp::answer(0xFFFF_FFF4, 0), sigp::Answer::Done);
        assert!(sigp::prefix_ok(0x2000) && sigp::prefix_ok(0x7FFF_E000));
        assert!(!sigp::prefix_ok(0) && !sigp::prefix_ok(0x1000) && !sigp::prefix_ok(1 << 31));
        let boot = cr0::AFP | cr0::LOW_ADDRESS_PROTECTION | cr0::CLOCK_COMPARATOR | cr0::SERVICE_SIGNAL | 0xE0;
        assert_eq!(sigp::secondary_control0(boot), cr0::AFP | cr0::LOW_ADDRESS_PROTECTION | cr0::EMERGENCY_SIGNAL | 0xE0);
        // k172-6: the vectors, where the boot CPU has them on, on every CPU.
        assert_eq!(sigp::secondary_control0(boot | cr0::VECTOR), cr0::AFP | cr0::VECTOR | cr0::LOW_ADDRESS_PROTECTION | cr0::EMERGENCY_SIGNAL | 0xE0);
        assert_eq!((sigp::SET_PREFIX, sigp::RESTART, sigp::INITIAL_CPU_RESET, sigp::EMERGENCY_SIGNAL), (0x0D, 6, 0x0B, 3));
    }

    #[test]
    fn a_stopped_cpu_by_sense() {
        assert_eq!(sigp::STOP, 5);
        // Stopped: refused, the stopped bit stored - alone, or with others.
        assert!(sigp::stopped(sigp::answer(1, 0x40)));
        assert!(sigp::stopped(sigp::answer(1, 0x40 | sigp::STATUS_INCORRECT_STATE)));
        // Running, busy, refused for another reason, or no CPU: not stopped.
        assert!(!sigp::stopped(sigp::answer(0, 0x40)));
        assert!(!sigp::stopped(sigp::answer(2, 0x40)));
        assert!(!sigp::stopped(sigp::answer(1, sigp::STATUS_INCORRECT_STATE | 0x80)));
        assert!(!sigp::stopped(sigp::answer(3, 0x40)));
    }

    #[test]
    fn io_subclasses_in_control_register_6() {
        assert_eq!(cr6::subclass(0), 0x8000_0000);
        assert_eq!(cr6::subclass(3), 0x1000_0000);
        assert_eq!(cr6::subclass(7), 0x0100_0000);
        assert_eq!(cr6::SUBCLASSES, 0xFF00_0000);
        // Let in on a CPU whose register was 0, and the rest kept.
        assert_eq!(cr6::with_subclasses(0, cr6::subclass(3)), 0x1000_0000);
        assert_eq!(cr6::with_subclasses(0xFFFF_FFFF_00FF_FFFF, cr6::subclass(3)), 0xFFFF_FFFF_10FF_FFFF);
        // Masked again: only that subclass's bit goes.
        assert_eq!(cr6::with_subclasses(0x1000_0001, 0), 1);
        assert_eq!(cr6::with_subclasses(0x9000_0000, cr6::subclass(0)), 0x8000_0000);
        // A wanted bit outside the masks is not set.
        assert_eq!(cr6::with_subclasses(0, 0x1_0000_0000 | 1), 0);
    }

    #[test]
    fn control_register_bits() {
        assert_eq!(cr0::EDAT, 0x0080_0000);
        assert_eq!(cr0::LOW_ADDRESS_PROTECTION, 0x1000_0000);
        assert_eq!(cr0::EXECUTE_PROTECTION, 0x0010_0000);
        assert_eq!(cr0::AFP, 0x0004_0000);
        assert_eq!(cr0::CLOCK_COMPARATOR, 0x800);
        assert_eq!(cr0::SERVICE_SIGNAL, 0x200);
        assert_eq!(cr0::EMERGENCY_SIGNAL, 0x4000);
        assert_eq!(cr6::subclass(0), 0x8000_0000);
        assert_eq!(cr6::subclass(7), 0x0100_0000);
    }

    #[test]
    fn program_codes() {
        assert!(program::is_missing(program::PAGE_TRANSLATION));
        assert!(program::is_missing(program::SEGMENT_TRANSLATION | 0x80)); // with PER
        assert!(program::is_missing(program::REGION_THIRD));
        assert!(!program::is_missing(program::PROTECTION));
        assert!(!program::is_missing(program::ASCE_TYPE));
        assert!(program::is_protection(program::PROTECTION));
        assert_eq!(program::name(program::PAGE_TRANSLATION), "page-translation exception");
        assert_eq!(program::signal(program::OPERATION), abi::signal::SIGILL);
        assert_eq!(program::signal(program::FIXED_DIVIDE), abi::signal::SIGFPE);
        assert_eq!(program::signal(program::PAGE_TRANSLATION), abi::signal::SIGSEGV);
        assert_eq!(program::signal(program::PROTECTION), abi::signal::SIGSEGV);
        assert_eq!(program::signal(program::ADDRESSING), abi::signal::SIGBUS);
    }

    #[test]
    fn the_teid_says_the_page_and_the_access() {
        assert_eq!(teid::address(0x4000_1234 | teid::STORE), 0x4000_1000);
        assert!(teid::is_store(0x4000_1000 | teid::STORE));
        assert!(!teid::is_store(0x4000_1000 | teid::FETCH));
        assert!(!teid::is_store(0x4000_1000));
        assert!(!teid::is_store(0x4000_1000 | teid::STORE | teid::FETCH));
    }

    #[test]
    fn an_asce_names_its_root() {
        assert_eq!(asce::for_root(0x12_3000), 0x12_300F);
        assert_eq!(asce::root(asce::for_root(0x12_3000)), 0x12_3000);
    }

    #[test]
    fn facility_bits_count_from_the_left() {
        let list = [0x0100_0000_0000_0000u64, 0x8000_0000_0000_0000, 0x2000_0000_0000_0000];
        assert!(facility(&list, 7));
        assert!(!facility(&list, 8));
        assert!(facility(&list, 64));
        assert!(facility(&list, 130));
        assert!(!facility(&list, 129));
        assert!(!facility(&list, 500));
    }

    #[test]
    fn the_vector_registers_bits_and_area() {
        // Control register 0's bit 46, right of AFP's 45 (Principles of
        // Operation, "Vector Enablement Control").
        assert_eq!(cr0::VECTOR, 0x0002_0000);
        assert_eq!(cr0::AFP, cr0::VECTOR << 1);
        // The facility's bit: 129, doubleword 2's second from the left.
        assert!(facility(&[0, 0, 0x4000_0000_0000_0000], facilities::VECTOR));
        assert!(!facility(&[0, 0, 0x8000_0000_0000_0000], facilities::VECTOR));
        // AT_HWCAP: VXRS only where the kernel keeps the vectors.
        assert_eq!(hwcap::word(false), 2 | 4 | 16 | 32 | 512);
        assert_eq!(hwcap::word(true), hwcap::word(false) | 2048);
        assert_eq!(hwcap::VXRS, 1 << 11);
        // The area: f_n in v_n's first half, v16 where `vstm`'s second
        // store begins, the FPC after the last vector, all in WORDS.
        assert_eq!((fp_area::fp(0), fp_area::fp(1), fp_area::fp(15)), (0, 16, 240));
        assert_eq!(fp_area::vector(16), fp_area::HIGH_VECTORS);
        assert_eq!(fp_area::vector(31) + 16, fp_area::FPC);
        assert_eq!(fp_area::FPC / 8 + 1, fp_area::WORDS);
    }

    #[test]
    fn the_sclp_event_mask_request() {
        let mut sccb = [0xAAu8; 64];
        let length = sclp::event_mask(&mut sccb, sclp::mask_bit(sclp::EVENT_VT220), sclp::mask_bit(sclp::EVENT_VT220) | sclp::mask_bit(sclp::EVENT_MESSAGE));
        assert_eq!(length, 28);
        assert_eq!(sclp::mask_bit(sclp::EVENT_VT220), 0x40);
        assert_eq!(sclp::mask_bit(sclp::EVENT_MESSAGE), 0x4000_0000);
        assert_eq!(&sccb[..28], &[0, 28, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0x40, 0x40, 0, 0, 0x40, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sccb[28], 0xAA, "past the request is left alone");
        sccb[20..28].copy_from_slice(&[0, 0, 0, 0x40, 0x40, 0, 0, 0x40]);
        assert_eq!(sclp::event_mask_answer(&sccb), (0x40, 0x4000_0040));
    }

    #[test]
    fn the_sclp_vt220_write() {
        let mut sccb = [0xAAu8; sclp::SCCB_MAX];
        let (length, taken) = sclp::vt220_write(&mut sccb, b"Hi\r\n");
        assert_eq!((length, taken), (18, 4));
        assert_eq!(&sccb[..18], &[0, 18, 0, 0, 0, 0, 0, 0, 0, 10, 0x1A, 0, 0, 0, b'H', b'i', b'\r', b'\n']);
        assert_eq!(sclp::response(&sccb), 0);
        let long = [b'x'; 5000];
        let (length, taken) = sclp::vt220_write(&mut sccb, &long);
        assert_eq!((length, taken), (sclp::SCCB_MAX, sclp::WRITE_MAX));
        assert_eq!(u16::from_be_bytes([sccb[8], sccb[9]]) as usize, sclp::WRITE_MAX + sclp::EVENT_HEADER);
        // A short buffer takes what fits.
        let mut small = [0u8; 20];
        assert_eq!(sclp::vt220_write(&mut small, b"0123456789"), (20, 6));
        assert_eq!(sclp::vt220_write(&mut small[..14], b"0123456789"), (14, 0));
    }

    #[test]
    fn the_sclp_info_answer() {
        let mut sccb = [0u8; sclp::SCCB_MAX];
        assert_eq!(sclp::read_info(&mut sccb), 4096);
        assert_eq!(&sccb[..8], &[0x10, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sclp::info(&sccb), None, "not answered");
        // QEMU's answer for -m 512M, 2 CPUs: 512 increments of 1 MiB.
        sccb[6..8].copy_from_slice(&0x0010u16.to_be_bytes());
        sccb[8..10].copy_from_slice(&512u16.to_be_bytes());
        sccb[10] = 1;
        sccb[16..18].copy_from_slice(&2u16.to_be_bytes());
        assert_eq!(sclp::info(&sccb), Some(sclp::Info { memory: 512 << 20, cpus: 2, loadparm: *b"        " }));
        assert_eq!(sclp::info(&sccb).unwrap().loadparm(), b"");
        // `loadparm=NOINIT`, in EBCDIC, blank-padded.
        sccb[24..32].copy_from_slice(&[0xD5, 0xD6, 0xC9, 0xD5, 0xC9, 0xE3, 0x40, 0x40]);
        assert_eq!(sclp::info(&sccb).unwrap().loadparm(), b"NOINIT");
        sccb[24..32].copy_from_slice(&[0xF0, 0xF9, 0x4B, 0xC1, 0xE9, 0xD1, 0xD9, 0xE2]);
        assert_eq!(sclp::info(&sccb).unwrap().loadparm, *b"09.AZJRS");
        // The wide pair, when the narrow one says 0.
        sccb[8..10].fill(0);
        sccb[10] = 0;
        sccb[100..104].copy_from_slice(&256u32.to_be_bytes());
        sccb[104..112].copy_from_slice(&64u64.to_be_bytes());
        assert_eq!(sclp::info(&sccb).map(|info| info.memory), Some(16 << 30));
        sccb[104..112].fill(0);
        assert_eq!(sclp::info(&sccb), None, "no memory said");
        sccb[104..112].copy_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(sclp::info(&sccb), None, "too much to be true");
        sccb[104..112].copy_from_slice(&64u64.to_be_bytes());
        sccb[6..8].copy_from_slice(&0x01F0u16.to_be_bytes());
        assert_eq!(sclp::info(&sccb), None, "an error answer");
    }

    #[test]
    fn the_vt220_consoles_input_is_read_from_its_events() {
        let mut sccb = [0u8; sclp::SCCB_MAX];
        assert_eq!(sclp::read_events(&mut sccb), 4096);
        assert_eq!(&sccb[..8], &[0x10, 0, 0, 0, 0, 0, 0, 0], "unconditional: function code 0");
        let mut got = Vec::new();
        assert_eq!(sclp::vt220_input(&sccb, |b| got.push(b)), 0, "not answered");
        // QEMU's answer (sclpconsole.c, read_event_data): a VT220 event
        // with "ls\r", after an event of another kind; the length the
        // events' end.
        let mut at = sclp::HEADER;
        for (kind, data) in [(sclp::EVENT_MESSAGE, &b"xy"[..]), (sclp::EVENT_VT220, &b"ls\r"[..])] {
            let length = sclp::EVENT_HEADER + data.len();
            sccb[at..at + 2].copy_from_slice(&(length as u16).to_be_bytes());
            sccb[at + 2] = kind;
            sccb[at + 3] = 0x80; // accepted
            sccb[at + sclp::EVENT_HEADER..at + length].copy_from_slice(data);
            at += length;
        }
        sccb[0..2].copy_from_slice(&(at as u16).to_be_bytes());
        sccb[6..8].copy_from_slice(&sclp::NORMAL_COMPLETION.to_be_bytes());
        assert_eq!(sclp::vt220_input(&sccb, |b| got.push(b)), 3);
        assert_eq!(got, b"ls\r");
        // No events: nothing read.
        sccb[6..8].copy_from_slice(&sclp::NO_EVENTS.to_be_bytes());
        assert_eq!(sclp::vt220_input(&sccb, |_| panic!("no byte")), 0);
        // An event whose length runs past the block's: the walk ends.
        sccb[6..8].copy_from_slice(&sclp::NORMAL_COMPLETION.to_be_bytes());
        sccb[0..2].copy_from_slice(&((at - 1) as u16).to_be_bytes());
        let mut got = Vec::new();
        assert_eq!(sclp::vt220_input(&sccb, |b| got.push(b)), 0);
        // A zero length would never end it: refused.
        sccb[0..2].copy_from_slice(&(at as u16).to_be_bytes());
        sccb[sclp::HEADER..sclp::HEADER + 2].fill(0);
        assert_eq!(sclp::vt220_input(&sccb, |_| panic!("no byte")), 0);
    }
}
