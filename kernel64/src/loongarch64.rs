//! LoongArch64 (K170): the numbers the kernel's LoongArch code is built
//! on - where the image goes, the control and status registers (CSRs)
//! and their bits, the direct-map windows, what an exception's code
//! means, the timer's rate, and how QEMU hands over the device tree -
//! as plain values, tested on the host like the rest of the library
//! (arch/loongarch64 is the code that uses them).
//!
//! The names are the LoongArch Reference Manual's (volume 1, 1.10).
//! What QEMU does is cited by file and function, from QEMU 10.2's
//! sources; those citations are what the first boot checks (the
//! journal's Risks list them).

/// Where the kernel is linked: the top 2 GiB, as on the other CPUs.
/// With 48 bits of virtual address (QEMU's la464: VALEN 48), the top
/// half is translated through PGDH, the kernel's own root.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// Where the image is loaded, physically, and how far into the window
/// it starts: 2 MiB, where QEMU loads Linux's LoongArch kernel - its
/// ELF loader takes each segment's physical address (the linker script
/// sets them, `AT`), through `cpu_loongarch_virt_to_phys`
/// (hw/loongarch/boot.c, `load_kernel_info`), which keeps the low 48
/// bits. Low memory on QEMU's `virt` starts at 0 (hw/loongarch/virt.c,
/// `VIRT_LOWMEM_BASE`), and the firmware's tables sit below 2 MiB.
pub const TEXT_OFFSET: u64 = 0x20_0000;

/// The last GiB of the address space: devices the kernel needs before
/// it has a memory manager (its console), in 2 MiB pages.
pub const DEVICE_WINDOW: u64 = 0xFFFF_FFFF_C000_0000;
pub const BLOCK_SIZE: u64 = 2 << 20;
pub const DEVICE_SLOTS: usize = 512;

/// How much of the image the boot tables map: 32 MiB, as RISC-V's.
pub const KERNEL_REACH: u64 = 32 << 20;

/// A program's FP registers: when they are saved, restored, cleared.
pub mod fp;

/// The CSRs by number (`csrrd`, `csrwr`, `csrxchg`).
pub mod csr {
    /// Current mode: privilege, interrupts, direct or paged addresses.
    pub const CRMD: u32 = 0x0;
    /// The mode before the exception, which `ertn` restores.
    pub const PRMD: u32 = 0x1;
    /// Extended units on: the FPU's bit.
    pub const EUEN: u32 = 0x2;
    /// Which interrupts are let in (LIE), and the entries' spacing.
    pub const ECFG: u32 = 0x4;
    /// Interrupts pending (IS) and the exception's code.
    pub const ESTAT: u32 = 0x5;
    /// Where the exception came from.
    pub const ERA: u32 = 0x6;
    /// The address at fault.
    pub const BADV: u32 = 0x7;
    /// The entry of every exception but the TLB refill.
    pub const EENTRY: u32 = 0xC;
    pub const ASID: u32 = 0x18;
    /// The low half's root (programs), the high half's (the kernel's),
    /// and the one for the address at fault.
    pub const PGDL: u32 = 0x19;
    pub const PGDH: u32 = 0x1A;
    pub const PGD: u32 = 0x1B;
    /// The TLB's page size for its main part.
    pub const STLBPS: u32 = 0x1E;
    pub const CPUID: u32 = 0x20;
    /// Scratch registers, the kernel's: SAVE0 for the exception entry,
    /// SAVE1 for the CPU's block; SAVE7 and SAVE8 for the TLB refill
    /// only, which may come in the middle of the entry.
    pub const SAVE0: u32 = 0x30;
    pub const SAVE1: u32 = 0x31;
    pub const SAVE7: u32 = 0x37;
    pub const SAVE8: u32 = 0x38;
    /// The constant timer: its setting, what is left, and its clear.
    pub const TCFG: u32 = 0x41;
    pub const TVAL: u32 = 0x42;
    pub const TICLR: u32 = 0x44;
    /// The TLB refill's own: its entry (physical), the address, its
    /// return, a scratch register, the two halves and the high part.
    pub const TLBRENTRY: u32 = 0x88;
    pub const TLBRBADV: u32 = 0x89;
    pub const TLBRERA: u32 = 0x8A;
    pub const TLBRSAVE: u32 = 0x8B;
    pub const TLBRELO0: u32 = 0x8C;
    pub const TLBRELO1: u32 = 0x8D;
    pub const TLBREHI: u32 = 0x8E;
    /// The direct-map windows.
    pub const DMW0: u32 = 0x180;
    pub const DMW1: u32 = 0x181;
}

/// CRMD and PRMD.
pub mod crmd {
    /// The privilege level: 0 the kernel, 3 programs.
    pub const PLV_MASK: u64 = 3;
    pub const PLV_USER: u64 = 3;
    /// Interrupts on.
    pub const IE: u64 = 1 << 2;
    /// Direct addresses (DA), or paged (PG) - one of the two.
    pub const DA: u64 = 1 << 3;
    pub const PG: u64 = 1 << 4;
    /// The kind of memory fetches and accesses are in direct mode
    /// (DATF, DATM): 1, coherent cached.
    pub const DIRECT_CACHED: u64 = 1 << 5 | 1 << 7;
    /// Paged, interrupts off, privilege 0, cached in direct mode too.
    pub const PAGED: u64 = PG | DIRECT_CACHED;
    /// PRMD: the previous privilege level (PPLV) and interrupt flag (PIE).
    pub const PPLV_MASK: u64 = 3;
    pub const PIE: u64 = 1 << 2;
}

/// Interrupt lines (ECFG.LIE, ESTAT.IS), by bit.
pub mod interrupt {
    /// SWI0, SWI1: software, set by `csrxchg` on ESTAT.
    pub const SOFTWARE: u64 = 1 << 0;
    /// HWI0-7: the eight hardware lines (the EIOINTC's on `virt`).
    pub const HARDWARE: u64 = 0xFF << 2;
    /// The constant timer.
    pub const TIMER: u64 = 1 << 11;
    /// An inter-processor interrupt.
    pub const IPI: u64 = 1 << 12;
}

/// ESTAT's parts.
pub mod estat {
    pub const fn pending(estat: u64) -> u64 {
        estat & 0x1FFF
    }
    pub const fn code(estat: u64) -> u64 {
        (estat >> 16) & 0x3F
    }
    pub const fn subcode(estat: u64) -> u64 {
        (estat >> 22) & 0x1FF
    }
}

/// Exception codes (ESTAT.Ecode).
pub mod code {
    pub const INTERRUPT: u64 = 0x0;
    /// Page invalid for a load, a store, a fetch (PIL, PIS, PIF).
    pub const PAGE_INVALID_LOAD: u64 = 0x1;
    pub const PAGE_INVALID_STORE: u64 = 0x2;
    pub const PAGE_INVALID_FETCH: u64 = 0x3;
    /// A store to a page without D (PME).
    pub const PAGE_MODIFIED: u64 = 0x4;
    /// A load from a page marked not readable, a fetch from one not
    /// executable (PNR, PNX).
    pub const PAGE_NOT_READABLE: u64 = 0x5;
    pub const PAGE_NOT_EXECUTABLE: u64 = 0x6;
    /// A page above the running privilege (PPI).
    pub const PAGE_PRIVILEGE: u64 = 0x7;
    /// An address that is no address (ADE), a misaligned access (ALE).
    pub const ADDRESS_ERROR: u64 = 0x8;
    pub const MISALIGNED: u64 = 0x9;
    pub const SYSCALL: u64 = 0xB;
    pub const BREAK: u64 = 0xC;
    pub const INSTRUCTION_INVALID: u64 = 0xD;
    pub const INSTRUCTION_PRIVILEGE: u64 = 0xE;
    pub const FPU_DISABLED: u64 = 0xF;
    pub const FLOATING_POINT: u64 = 0x12;

    /// What an exception code is called, for a report.
    pub const fn name(code: u64) -> &'static str {
        match code {
            INTERRUPT => "interrupt",
            PAGE_INVALID_LOAD => "page fault (load)",
            PAGE_INVALID_STORE => "page fault (store)",
            PAGE_INVALID_FETCH => "page fault (fetch)",
            PAGE_MODIFIED => "write to a read-only page",
            PAGE_NOT_READABLE => "read of an unreadable page",
            PAGE_NOT_EXECUTABLE => "execute of a non-executable page",
            PAGE_PRIVILEGE => "page privilege violation",
            ADDRESS_ERROR => "address error",
            MISALIGNED => "misaligned access",
            SYSCALL => "system call",
            BREAK => "breakpoint",
            INSTRUCTION_INVALID => "invalid instruction",
            INSTRUCTION_PRIVILEGE => "privileged instruction",
            FPU_DISABLED => "floating point disabled",
            FLOATING_POINT => "floating-point exception",
            _ => "exception",
        }
    }

    /// Whether a fault is one the page tables might answer: no page, or
    /// a store to a page not (yet) writable.
    pub const fn is_page_fault(code: u64) -> bool {
        matches!(code, PAGE_INVALID_LOAD | PAGE_INVALID_STORE | PAGE_INVALID_FETCH | PAGE_MODIFIED)
    }

    /// Whether it was a write.
    pub const fn is_write(code: u64) -> bool {
        matches!(code, PAGE_INVALID_STORE | PAGE_MODIFIED)
    }

    /// The signal a program gets for it.
    pub const fn signal(code: u64) -> u64 {
        match code {
            PAGE_INVALID_LOAD | PAGE_INVALID_STORE | PAGE_INVALID_FETCH | PAGE_MODIFIED | PAGE_NOT_READABLE | PAGE_NOT_EXECUTABLE | PAGE_PRIVILEGE | ADDRESS_ERROR => {
                abi::signal::SIGSEGV
            }
            MISALIGNED => abi::signal::SIGBUS,
            BREAK => abi::signal::SIGTRAP,
            FLOATING_POINT => abi::signal::SIGFPE,
            _ => abi::signal::SIGILL,
        }
    }
}

/// A direct-map window (DMW0-3): virtual addresses whose top four bits
/// are `segment` are the physical address in their low bits (PALEN of
/// them), for privilege 0, with memory kind `kind` (MAT: 0 uncached
/// strongly ordered, 1 cached).
pub const fn dmw(segment: u64, kind: u64) -> u64 {
    segment << 60 | kind << 4 | 1
}

/// The boot window: segment 0 - every low address is its physical
/// address, cached. The entry runs on it until the kernel's tables are
/// in, as RISC-V's boot tables map the image's GiB low.
pub const BOOT_WINDOW: u64 = dmw(0, 1);

/// The TLB refill's work on a leaf: the bits the TLB takes (TLBELO's V,
/// D, PLV, MAT, G, the address, NR, NX, RPLV), not the kernel's own
/// (bits 7-11: paging.rs's BIG and OWNED).
pub const TLB_BITS: u64 = 0xE000_FFFF_FFFF_F07F;

/// What the refill puts in TLBRELO0 and TLBRELO1 for `address` when the
/// level-2 entry is a 2 MiB page (`big`): the two 4 KiB pages of the
/// pair inside it. (The TLB's pair covers two pages of STLBPS's size -
/// 4 KiB here - so a big page is filled a pair at a time.)
pub const fn big_pair(big: u64, address: u64) -> (u64, u64) {
    let flags = big & TLB_BITS & !0x0000_FFFF_FFFF_F000;
    let even = (big & 0x0000_FFFF_FFE0_0000) + (address & 0x1F_E000);
    (flags | even, flags | (even + 0x1000))
}

/// The stable counter's rate (`rdtime.d`, and the constant timer's):
/// CPUCFG word 4 is the crystal's (CC_FREQ), word 5 the multiplier and
/// divider (CC_MUL, CC_DIV). QEMU's la464: 100 MHz, 1, 1
/// (target/loongarch/cpu.c, `loongarch_la464_initfn`).
pub const fn counter_hz(cpucfg4: u64, cpucfg5: u64) -> u64 {
    let multiplier = cpucfg5 & 0xFFFF;
    let divider = (cpucfg5 >> 16) & 0xFFFF;
    if multiplier == 0 || divider == 0 {
        return cpucfg4;
    }
    cpucfg4 * multiplier / divider
}

/// TCFG for one interrupt `ticks` from now: on (En), not periodic, the
/// count a multiple of four (the low two bits are En and Periodic), at
/// least four.
pub const fn timer_once(ticks: u64) -> u64 {
    let count = if ticks < 4 { 4 } else { ticks & !3 };
    count | 1
}

/// How EENTRY and TLBRENTRY must be aligned: their low twelve bits are
/// not part of the address (the vectors' spacing lives there), whatever
/// the kernel's page size.
pub const ENTRY_ALIGN: u64 = 1 << 12;

/// TLBREHI's page size field (PS, bits 5-0): 12, 4 KiB.
pub const PAGE_SHIFT: u64 = 12;

/// The UEFI system table QEMU builds for a kernel it starts itself, and
/// where it put the device tree in it (hw/loongarch/boot.c, `init_systab`:
/// a configuration table entry with the device tree's GUID). The kernel
/// gets the table's physical address in a2 (`reset_load_elf`: a0, a1,
/// a2 from `boot_info`), as Linux's LoongArch entry does.
pub mod efi {
    /// "IBI SYST", the table's signature.
    pub const SIGNATURE: u64 = 0x5453_5953_2049_4249;
    /// Where the count and the configuration tables' address are.
    pub const TABLES_COUNT: u64 = 104;
    pub const TABLES: u64 = 112;
    /// A configuration table entry: a GUID and an address.
    pub const ENTRY: u64 = 24;
    /// The device tree's GUID, b1b621d5-f19c-41a5-830b-d9152c69aae0, as
    /// two little-endian words.
    pub const DEVICE_TREE: [u64; 2] = [0x41A5_F19C_B1B6_21D5, 0xE0AA_692C_15D9_0B83];
    /// More entries than any table here has: a count beyond it is
    /// garbage, not a table.
    pub const ENTRIES_MAX: u64 = 64;

    /// The device tree's physical address, from the system table at
    /// `table`; `read` reads a word of physical memory (None: not
    /// readable).
    pub fn device_tree(table: u64, read: impl Fn(u64) -> Option<u64>) -> Result<u64, &'static str> {
        if table == 0 || table % 8 != 0 {
            return Err("no UEFI system table");
        }
        if read(table).ok_or("the UEFI system table cannot be read")? != SIGNATURE {
            return Err("no UEFI system table signature");
        }
        let count = read(table + TABLES_COUNT).ok_or("the UEFI system table cannot be read")?;
        let entries = read(table + TABLES).ok_or("the UEFI system table cannot be read")?;
        if count > ENTRIES_MAX || entries == 0 || entries % 8 != 0 {
            return Err("the UEFI system table's configuration tables are not there");
        }
        for n in 0..count {
            let at = entries + n * ENTRY;
            let guid = [read(at).ok_or("a configuration table cannot be read")?, read(at + 8).ok_or("a configuration table cannot be read")?];
            if guid == DEVICE_TREE {
                return read(at + 16).filter(|&address| address != 0).ok_or("the device tree's entry has no address");
            }
        }
        Err("no device tree among the UEFI configuration tables")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    #[test]
    fn the_kernel_window_is_the_high_half() {
        // Bit 47 set and every bit above it: PGDH's half, and no
        // direct-map window's segment (the top four bits, 0xF, are
        // never a window here).
        assert_eq!(KERNEL_WINDOW >> 47, 0x1_FFFF);
        assert_eq!(DEVICE_WINDOW - KERNEL_WINDOW, 1 << 30);
        assert_eq!((KERNEL_WINDOW + TEXT_OFFSET) & ((1 << 48) - 1), 0xFFFF_8020_0000, "not the load address: the linker script gives physical ones");
    }

    #[test]
    fn windows_are_the_manuals() {
        assert_eq!(BOOT_WINDOW, 0x11);
        assert_eq!(dmw(0x9, 1), 0x9000_0000_0000_0011);
        assert_eq!(dmw(0x8, 0), 0x8000_0000_0000_0001);
    }

    #[test]
    fn exception_codes_are_read() {
        let estat = 0x4 << 16 | 1 << 22 | interrupt::TIMER;
        assert_eq!(estat::code(estat), code::PAGE_MODIFIED);
        assert_eq!(estat::subcode(estat), 1);
        assert_eq!(estat::pending(estat), interrupt::TIMER);
        assert!(code::is_page_fault(code::PAGE_MODIFIED) && code::is_write(code::PAGE_MODIFIED));
        assert!(!code::is_page_fault(code::ADDRESS_ERROR));
        assert_eq!(code::signal(code::MISALIGNED), abi::signal::SIGBUS);
        assert_eq!(code::signal(code::INSTRUCTION_INVALID), abi::signal::SIGILL);
        assert_eq!(code::name(code::SYSCALL), "system call");
    }

    #[test]
    fn a_big_page_is_filled_a_pair_at_a_time() {
        // A 2 MiB page at 0x4000_0000: V, D, MAT 1, G, BIG (7), NX.
        let big = 1 << 62 | 0x4000_0000 | 0x80 | 0x53;
        let (even, odd) = big_pair(big, 0xFFFF_FFFF_8023_5678);
        assert_eq!(even, 1 << 62 | 0x4003_4000 | 0x53, "BIG cleared, the pair's even page");
        assert_eq!(odd, 1 << 62 | 0x4003_5000 | 0x53);
        // The kernel's own bits never reach the TLB.
        assert_eq!(TLB_BITS & 0xF80, 0);
    }

    #[test]
    fn the_counter_rate_is_crystal_times_ratio() {
        assert_eq!(counter_hz(100_000_000, 1 << 16 | 1), 100_000_000);
        assert_eq!(counter_hz(25_000_000, 2 << 16 | 8), 100_000_000);
        assert_eq!(counter_hz(100_000_000, 0), 100_000_000);
    }

    #[test]
    fn the_timer_counts_in_fours() {
        assert_eq!(timer_once(1000), 1001);
        assert_eq!(timer_once(1003), 1001);
        assert_eq!(timer_once(0), 5);
    }

    /// QEMU's table as `init_systab` lays it out: three configuration
    /// tables, the device tree's second.
    fn systab() -> BTreeMap<u64, u64> {
        let mut memory = BTreeMap::new();
        let table = 0x1000;
        memory.insert(table, efi::SIGNATURE);
        memory.insert(table + efi::TABLES_COUNT, 3);
        memory.insert(table + efi::TABLES, 0x2000);
        let entries = [([0x1111, 0x2222], 0x5000), (efi::DEVICE_TREE, 0x10_0000), ([0x3333, 0x4444], 0x6000)];
        for (n, (guid, address)) in entries.iter().enumerate() {
            let at = 0x2000 + n as u64 * efi::ENTRY;
            memory.insert(at, guid[0]);
            memory.insert(at + 8, guid[1]);
            memory.insert(at + 16, *address);
        }
        memory
    }

    #[test]
    fn the_device_tree_is_found_in_the_systab() {
        let memory = systab();
        assert_eq!(efi::device_tree(0x1000, |at| memory.get(&at).copied()), Ok(0x10_0000));
    }

    #[test]
    fn a_wrong_systab_is_said() {
        let mut memory = systab();
        assert_eq!(efi::device_tree(0, |at| memory.get(&at).copied()), Err("no UEFI system table"));
        assert_eq!(efi::device_tree(0x1004, |at| memory.get(&at).copied()), Err("no UEFI system table"));
        memory.insert(0x2000 + efi::ENTRY, 0);
        assert_eq!(efi::device_tree(0x1000, |at| memory.get(&at).copied()), Err("no device tree among the UEFI configuration tables"));
        memory.insert(0x1000 + efi::TABLES_COUNT, 1000);
        assert_eq!(efi::device_tree(0x1000, |at| memory.get(&at).copied()), Err("the UEFI system table's configuration tables are not there"));
        memory.insert(0x1000, 0);
        assert_eq!(efi::device_tree(0x1000, |at| memory.get(&at).copied()), Err("no UEFI system table signature"));
    }
}
