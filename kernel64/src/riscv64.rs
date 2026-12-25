//! RISC-V 64 (K169): the numbers the kernel's RISC-V code is built on -
//! where the image goes, how a page-table entry and `satp` are made,
//! the supervisor registers' bits, what a trap's cause means - as plain
//! values, so that they are tested on the host like the rest of the
//! library (arch/riscv64 is the code that uses them).
//!
//! The names are the privileged manual's.

/// Where the kernel is linked: the top 2 GiB, as on the other CPUs.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// How far into the window the image starts: 2 MiB. OpenSBI, the
/// firmware that runs below the kernel (in machine mode), keeps the
/// first 2 MiB of memory for itself and puts the kernel after it - at
/// 0x8020_0000 on QEMU's `virt`. The boot tables map the image in
/// 2 MiB pages, the first of them window + 2 MiB.
pub const TEXT_OFFSET: u64 = 0x20_0000;

/// The last GiB of the address space: devices the kernel needs before
/// it has a memory manager (its console), in 2 MiB pages.
pub const DEVICE_WINDOW: u64 = 0xFFFF_FFFF_C000_0000;
/// The size of one of those pages, and how many the GiB has.
pub const BLOCK_SIZE: u64 = 2 << 20;
pub const DEVICE_SLOTS: usize = 512;

/// How much of the image the boot tables map: 32 MiB, sixteen 2 MiB
/// pages. The image is some 6 MiB, `.bss` included; one that outgrows
/// this stops at once rather than run unmapped.
pub const KERNEL_REACH: u64 = 32 << 20;

/// `satp`: the root of the page tables, and how to read them.
pub mod satp {
    /// Sv48: four levels, 48-bit addresses - the same halves as x86's
    /// four-level tables, so the same layout (mm.rs) fits.
    pub const MODE_SV48: u64 = 9 << 60;
    /// Where the address-space tag (ASID) goes: bits 44-59.
    pub const ASID_SHIFT: u32 = 44;

    /// The value that makes the table at physical `root` the CPU's,
    /// tagged `asid`.
    pub const fn sv48(root: u64, asid: u16) -> u64 {
        MODE_SV48 | ((asid as u64) << ASID_SHIFT) | (root >> 12)
    }
}

/// Page-table entries, as the boot tables need them (paging.rs makes
/// all the others).
pub mod pte {
    pub const VALID: u64 = 1 << 0;
    pub const READ: u64 = 1 << 1;
    pub const WRITE: u64 = 1 << 2;
    pub const EXECUTE: u64 = 1 << 3;
    pub const GLOBAL: u64 = 1 << 5;
    pub const ACCESSED: u64 = 1 << 6;
    pub const DIRTY: u64 = 1 << 7;
    /// A page the kernel reads, writes and runs, in every address
    /// space, with A and D set (a CPU may fault rather than set them).
    pub const KERNEL_LEAF: u64 = VALID | READ | WRITE | EXECUTE | GLOBAL | ACCESSED | DIRTY;
    /// The same for a device: never run.
    pub const DEVICE_LEAF: u64 = VALID | READ | WRITE | GLOBAL | ACCESSED | DIRTY;

    /// An entry pointing at `physical` (a table, or a page with `flags`).
    pub const fn entry(physical: u64, flags: u64) -> u64 {
        (physical >> 12) << 10 | flags
    }

    /// Where an entry points.
    pub const fn address(entry: u64) -> u64 {
        ((entry >> 10) & ((1 << 44) - 1)) << 12
    }
}

/// The index of `virt` in the table of each level of Sv48: 3 is the
/// root (bits 47-39), 0 the last (bits 20-12).
pub const fn index(virt: u64, level: u32) -> usize {
    ((virt >> (12 + 9 * level)) & 0x1FF) as usize
}

/// `sstatus` bits.
pub mod sstatus {
    /// Supervisor interrupts on.
    pub const SIE: u64 = 1 << 1;
    /// What SIE was before the trap; `sret` puts it back.
    pub const SPIE: u64 = 1 << 5;
    /// The trap came from supervisor mode (else from a program).
    pub const SPP: u64 = 1 << 8;
    /// The floating-point state: 0 off, so a program's first FP
    /// instruction traps.
    pub const FS: u64 = 3 << 13;
    /// The kernel may touch user pages ("supervisor user memory").
    /// Off: the RISC-V form of PAN and SMAP.
    pub const SUM: u64 = 1 << 18;
}

/// `sie` and `sip`: which interrupts are let in, and which are waiting.
pub mod interrupt {
    /// A software interrupt: another CPU's poke.
    pub const SOFTWARE: u64 = 1 << 1;
    /// The timer.
    pub const TIMER: u64 = 1 << 5;
    /// A device, through the PLIC.
    pub const EXTERNAL: u64 = 1 << 9;
}

/// What `scause` says.
pub mod cause {
    /// Set for an interrupt; clear for an exception.
    pub const INTERRUPT: u64 = 1 << 63;
    pub const SOFTWARE: u64 = 1;
    pub const TIMER: u64 = 5;
    pub const EXTERNAL: u64 = 9;

    pub const INSTRUCTION_MISALIGNED: u64 = 0;
    pub const INSTRUCTION_ACCESS: u64 = 1;
    pub const ILLEGAL_INSTRUCTION: u64 = 2;
    pub const BREAKPOINT: u64 = 3;
    pub const LOAD_MISALIGNED: u64 = 4;
    pub const LOAD_ACCESS: u64 = 5;
    pub const STORE_MISALIGNED: u64 = 6;
    pub const STORE_ACCESS: u64 = 7;
    pub const USER_CALL: u64 = 8;
    pub const SUPERVISOR_CALL: u64 = 9;
    pub const INSTRUCTION_PAGE_FAULT: u64 = 12;
    pub const LOAD_PAGE_FAULT: u64 = 13;
    pub const STORE_PAGE_FAULT: u64 = 15;

    /// What a cause is called, for a fault report.
    pub fn name(scause: u64) -> &'static str {
        if scause & INTERRUPT != 0 {
            return match scause & !INTERRUPT {
                SOFTWARE => "software interrupt",
                TIMER => "timer interrupt",
                EXTERNAL => "external interrupt",
                _ => "unknown interrupt",
            };
        }
        match scause {
            INSTRUCTION_MISALIGNED => "instruction address misaligned",
            INSTRUCTION_ACCESS => "instruction access fault",
            ILLEGAL_INSTRUCTION => "illegal instruction",
            BREAKPOINT => "breakpoint",
            LOAD_MISALIGNED => "load address misaligned",
            LOAD_ACCESS => "load access fault",
            STORE_MISALIGNED => "store address misaligned",
            STORE_ACCESS => "store access fault",
            USER_CALL => "system call from a program",
            SUPERVISOR_CALL => "environment call from the kernel",
            INSTRUCTION_PAGE_FAULT => "instruction page fault",
            LOAD_PAGE_FAULT => "load page fault",
            STORE_PAGE_FAULT => "store page fault",
            _ => "unknown exception",
        }
    }

    /// The signal a program's exception means (POSIX's choices, as
    /// Linux makes them on RISC-V): a bad instruction SIGILL, a
    /// breakpoint SIGTRAP, a misaligned access SIGBUS, an access or
    /// page fault SIGSEGV; anything else SIGILL.
    pub fn signal(scause: u64) -> u64 {
        use abi::signal::{SIGBUS, SIGILL, SIGSEGV, SIGTRAP};
        match scause {
            ILLEGAL_INSTRUCTION => SIGILL,
            BREAKPOINT => SIGTRAP,
            INSTRUCTION_MISALIGNED | LOAD_MISALIGNED | STORE_MISALIGNED => SIGBUS,
            INSTRUCTION_ACCESS | LOAD_ACCESS | STORE_ACCESS | INSTRUCTION_PAGE_FAULT | LOAD_PAGE_FAULT | STORE_PAGE_FAULT => SIGSEGV,
            _ => SIGILL,
        }
    }

    /// Whether a cause is a page fault, and if so whether a write.
    pub fn page_fault(scause: u64) -> Option<bool> {
        match scause {
            INSTRUCTION_PAGE_FAULT | LOAD_PAGE_FAULT => Some(false),
            STORE_PAGE_FAULT => Some(true),
            _ => None,
        }
    }
}

/// The length of the instruction whose first two bytes are `low`: 2 if
/// it is a compressed one (its low two bits not both set), else 4. For
/// stepping over an `ebreak`, which may be either.
pub const fn instruction_length(low: u16) -> u64 {
    if low & 0b11 == 0b11 {
        4
    } else {
        2
    }
}

pub mod aia;
pub mod asid;
pub mod cbom;
pub mod fp;
pub mod harts;
pub mod spurious;

/// The SBI - the firmware's interface, called with `ecall`: an
/// extension number in a7, a function in a6.
pub mod sbi {
    /// The console, one byte at a time (legacy extension 1): for when
    /// the tree describes no serial port the kernel knows.
    pub const LEGACY_PUTCHAR: u64 = 0x01;
    /// The timer ("TIME"): set the next interrupt.
    pub const TIMER: u64 = 0x5449_4D45;
    /// Inter-processor interrupts ("sPI").
    pub const IPI: u64 = 0x0073_5049;
    /// Harts: starting the others ("HSM").
    pub const HSM: u64 = 0x0048_534D;
    pub const HSM_HART_START: u64 = 0;
    pub const HSM_HART_GET_STATUS: u64 = 2;
    /// Fences done on other harts for the kernel ("RFNC"): `fence.i`,
    /// and `sfence.vma` for a range. The call returns once each named
    /// hart has done it.
    pub const RFENCE: u64 = 0x5246_4E43;
    pub const RFENCE_FENCE_I: u64 = 0;
    pub const RFENCE_SFENCE_VMA: u64 = 1;
    /// `sfence.vma` for a range under one ASID (rv-asid-1): the SBI
    /// specification's `sbi_remote_sfence_vma_asid`, function 2.
    pub const RFENCE_SFENCE_VMA_ASID: u64 = 2;
    /// Resetting or switching off the system ("SRST").
    pub const RESET: u64 = 0x5352_5354;
    /// The base extension: what the firmware has.
    pub const BASE: u64 = 0x10;
    pub const BASE_PROBE: u64 = 3;
    pub const BASE_IMPLEMENTATION: u64 = 1;
    pub const BASE_VERSION: u64 = 0;

    /// SRST's kinds and reasons.
    pub const RESET_SHUTDOWN: u64 = 0;
    pub const RESET_COLD: u64 = 1;

    /// Who wrote the firmware (BASE_IMPLEMENTATION's answer).
    pub fn implementation(id: u64) -> &'static str {
        match id {
            0 => "Berkeley Boot Loader",
            1 => "OpenSBI",
            2 => "Xvisor",
            3 => "KVM",
            4 => "RustSBI",
            5 => "Diosix",
            6 => "Coffer",
            _ => "an unknown firmware",
        }
    }
}

/// SiFive's test device (QEMU `virt`): one register; these values in
/// it switch the machine off, or reset it.
pub mod test_device {
    pub const PASS: u32 = 0x5555;
    pub const RESET: u32 = 0x7777;
}

/// The PLIC's registers, as offsets from its base: a priority per line,
/// a pending bit per line, an enable bit per line per context, and per
/// context a threshold and the claim register.
pub mod plic {
    pub const fn priority(line: u32) -> u64 {
        4 * line as u64
    }
    pub const fn enable(context: u32, line: u32) -> u64 {
        0x2000 + 0x80 * context as u64 + 4 * (line / 32) as u64
    }
    pub const fn threshold(context: u32) -> u64 {
        0x20_0000 + 0x1000 * context as u64
    }
    pub const fn claim(context: u32) -> u64 {
        threshold(context) + 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_fits() {
        // The window, its 2 MiB pages from TEXT_OFFSET on, and the
        // device window are in one table of the top GiBs: entries 510
        // and 511 of the high GiB table.
        assert_eq!(index(KERNEL_WINDOW, 3), 511);
        assert_eq!(index(KERNEL_WINDOW, 2), 510);
        assert_eq!(index(DEVICE_WINDOW, 2), 511);
        assert_eq!(index(KERNEL_WINDOW + TEXT_OFFSET, 1), 1);
        assert!(TEXT_OFFSET + KERNEL_REACH <= 1 << 30);
        assert_eq!(DEVICE_SLOTS as u64 * BLOCK_SIZE, 1 << 30);
    }

    #[test]
    fn entries_and_satp() {
        let entry = pte::entry(0x8020_0000, pte::KERNEL_LEAF);
        assert_eq!(entry, 0x2008_0000 | 0xEF);
        assert_eq!(pte::address(entry), 0x8020_0000);
        assert_eq!(satp::sv48(0x8040_1000, 0), 9 << 60 | 0x80401);
        assert_eq!(satp::sv48(0, 3) >> satp::ASID_SHIFT & 0xFFFF, 3);
    }

    #[test]
    fn causes() {
        assert_eq!(cause::name(cause::BREAKPOINT), "breakpoint");
        assert_eq!(cause::name(cause::INTERRUPT | cause::TIMER), "timer interrupt");
        assert_eq!(cause::page_fault(cause::STORE_PAGE_FAULT), Some(true));
        assert_eq!(cause::page_fault(cause::ILLEGAL_INSTRUCTION), None);
        assert_eq!(cause::signal(cause::ILLEGAL_INSTRUCTION), abi::signal::SIGILL);
        assert_eq!(cause::signal(cause::STORE_PAGE_FAULT), abi::signal::SIGSEGV);
        assert_eq!(cause::signal(cause::LOAD_ACCESS), abi::signal::SIGSEGV);
        assert_eq!(cause::signal(cause::LOAD_MISALIGNED), abi::signal::SIGBUS);
        assert_eq!(cause::signal(cause::BREAKPOINT), abi::signal::SIGTRAP);
        assert_eq!(instruction_length(0x9002), 2); // c.ebreak
        assert_eq!(instruction_length(0x0073), 4); // ebreak's low half
    }

    #[test]
    fn plic_registers() {
        // Context 1 is hart 0's supervisor context on QEMU's virt.
        assert_eq!(plic::enable(1, 10), 0x2080);
        assert_eq!(plic::threshold(1), 0x20_1000);
        assert_eq!(plic::claim(1), 0x20_1004);
        assert_eq!(plic::priority(10), 40);
    }
}
