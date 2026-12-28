//! AArch64: the numbers the architecture defines, and how to read them.
//!
//! Nothing here touches a register. It is the part of the AArch64 port
//! that is arithmetic - which bits make a page-table entry, what the
//! CPU's report of an exception means - kept in the library so that it
//! is tested on the host like everything else here. The code that puts
//! these numbers into registers is in `arch/aarch64/`.
//!
//! Words used below:
//!
//! - **exception level (EL)**: the privilege the CPU runs at. EL0 is
//!   for programs, EL1 for a kernel, EL2 for a hypervisor, EL3 for
//!   firmware. (x86 counts the other way: ring 0 is the kernel.)
//! - **system register**: a register that configures the CPU, read and
//!   written with the `mrs` and `msr` instructions. Each has a name
//!   ending in the level it belongs to: `TCR_EL1`, `ESR_EL1`.
//! - **translation table**: AArch64's name for a page table.

/// Where the kernel's addresses begin: the top 2 GiB of the address
/// space, the same as on x86_64. The linker script repeats it.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// How far into a 2 MiB step the image is loaded, and linked. Half a
/// megabyte is what every AArch64 loader has always used (it is where
/// a Raspberry Pi's firmware puts a kernel too).
pub const TEXT_OFFSET: u64 = 0x8_0000;

/// The top 1 GiB of the address space, kept for devices the kernel
/// must reach before it has a memory manager: 512 steps of 2 MiB.
pub const DEVICE_WINDOW: u64 = 0xFFFF_FFFF_C000_0000;

/// The page size as a shift: 12, or 14 and 16 with `pages-16k` and
/// `pages-64k` (K205). A table is one page of 8-byte entries, so each
/// level of tables resolves `INDEX_BITS` bits: 9, 11 or 13.
pub const PAGE_SHIFT: u32 = crate::memory::addr::PAGE_SIZE.trailing_zeros();
pub const INDEX_BITS: u32 = PAGE_SHIFT - 3;

/// What one entry of a level 2 table maps: 2 MiB with 4 KiB pages,
/// 32 MiB with 16 KiB, 512 MiB with 64 KiB. The boot tables' unit
/// (entry.rs), and the early device window's.
pub const BLOCK_SHIFT: u32 = PAGE_SHIFT + INDEX_BITS;
pub const BLOCK_SIZE: u64 = 1 << BLOCK_SHIFT;

/// How many blocks the early device window has: its 1 GiB in blocks.
/// 512 with 4 KiB pages, 32 with 16 KiB, 2 with 64 KiB (mmu.rs shares
/// a block between devices that are in the same one).
pub const DEVICE_SLOTS: usize = ((1u64 << 30) / BLOCK_SIZE) as usize;

/// The image header's flags (entry.rs): bit 3, "load me anywhere in
/// memory"; bits 1-2, the page size the kernel uses (1 = 4 KiB,
/// 2 = 16 KiB, 3 = 64 KiB), which a loader may check; bit 0 clear,
/// little-endian.
pub const HEADER_FLAGS: u64 = 1 << 3
    | match PAGE_SHIFT {
        14 => 2,
        16 => 3,
        _ => 1,
    } << 1;

/// Which entry of the table at `level` (0 to 3) translates `address`,
/// with 4 KiB pages: nine bits of the address per level, the lowest
/// twelve being the offset inside the page. (Only for the tests of the
/// 4 KiB layout below; entry.rs works out the other page sizes' from
/// `PAGE_SHIFT` and `INDEX_BITS`, and paging.rs's `Format::index` is
/// what the kernel uses.)
pub const fn index(level: u32, address: u64) -> usize {
    ((address >> (39 - 9 * level)) & 0x1FF) as usize
}

/// The bits of a translation table entry.
pub mod descriptor {
    /// An entry that points at the next level's table.
    pub const TABLE: u64 = 0b11;
    /// An entry at level 1 or 2 that maps memory itself: 1 GiB or 2 MiB
    /// in one step, with no table below it.
    pub const BLOCK: u64 = 0b01;
    /// An entry at level 3 that maps one page.
    pub const PAGE: u64 = 0b11;
    /// Which of the kinds of memory in `MAIR` this is: ordinary.
    pub const NORMAL: u64 = 0 << 2;
    /// ...or a device's registers.
    pub const DEVICE: u64 = 1 << 2;
    /// Other CPUs may hold this memory in their caches too.
    pub const SHARED: u64 = 0b11 << 8;
    /// "Has been used." With it clear the first use is a fault, which
    /// is how a kernel can learn what is used; this one sets it at once.
    pub const ACCESSED: u64 = 1 << 10;
    /// The kernel may not execute this.
    pub const NO_KERNEL_EXECUTE: u64 = 1 << 53;
    /// Programs may not execute this.
    pub const NO_USER_EXECUTE: u64 = 1 << 54;

    /// Ordinary memory for the kernel: read, write and - until the
    /// kernel makes tables of its own - execute.
    pub const NORMAL_BLOCK: u64 = BLOCK | NORMAL | SHARED | ACCESSED | NO_USER_EXECUTE;
    /// The same, one page (the boot tables with 16 or 64 KiB pages map
    /// the image page by page: entry.rs).
    pub const NORMAL_PAGE: u64 = PAGE | NORMAL | SHARED | ACCESSED | NO_USER_EXECUTE;
    /// A device's registers: never executed, never cached.
    pub const DEVICE_BLOCK: u64 = BLOCK | DEVICE | ACCESSED | NO_USER_EXECUTE | NO_KERNEL_EXECUTE;
}

/// `MAIR_EL1`: the kinds of memory a descriptor chooses between, one
/// byte each. Kind 0 (`0xFF`) is ordinary memory, cached for reading
/// and writing; kind 1 (`0x00`) is a device: every access happens, in
/// order, once; kind 2 (`0x44`) is ordinary memory that is not cached,
/// for a screen's pixels, which should reach the screen. The
/// page-table code (`paging.rs`) chooses between them by these numbers.
pub const MEMORY_KINDS: u64 = 0x0044_00FF;

/// `SCTLR_EL1` ("system control") with the MMU off: only the bits the
/// architecture says must be 1.
pub const CONTROL_MMU_OFF: u64 = 0x30D0_0800;

/// ...and with it on: the MMU (bit 0), the data cache (2), a check that
/// the stack pointer is 16-byte aligned whenever it is used - the
/// kernel's (3) and a program's (4) - and the instruction cache (12).
pub const CONTROL_MMU_ON: u64 = CONTROL_MMU_OFF | 1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 12;

/// `TCR_EL1` ("translation control"): how addresses are translated.
///
/// Each half of the address space gets 48 bits (64 - 16), pages of the
/// kernel's size (4 KiB, or 16 or 64 KiB with `pages-16k`/`pages-64k`,
/// K205), and tables that are read through the cache. `physical_range`
/// is what the CPU reports it can address (`ID_AA64MMFR0_EL1`, bits 0-3:
/// 0 is 32 bits, 5 is 48); the kernel passes it straight back, and never
/// more than 5, since 48 bits is all these tables can express.
///
/// The ASID is TTBR1's (A1, bit 22; K94, arch/aarch64/split.rs): with
/// separate tables the kernel's tree and its ASID then change in one
/// write, and no ASID ever sees two trees. Set for every kernel, so that
/// there is one way of switching tags, K94 on or off. 8-bit ASIDs (AS,
/// bit 36, clear).
pub const fn translation_control(physical_range: u64) -> u64 {
    let range = if physical_range > 5 { 5 } else { physical_range };
    let size = 16; // 64 - 48
    let (low_granule, high_granule) = granule_codes(crate::memory::addr::PAGE_SIZE);
    let low = size | 1 << 8 | 1 << 10 | 0b11 << 12 | low_granule << 14; // TTBR0: size, cached, shared, granule
    let high = size << 16 | 1 << 24 | 1 << 26 | 0b11 << 28 | high_granule << 30; // TTBR1 likewise
    low | high | 1 << 22 | range << 32
}

/// The granule's codes in `TCR_EL1`, for TTBR0 (TG0) and TTBR1 (TG1):
/// the two fields number the same three sizes differently.
pub const fn granule_codes(page_size: u64) -> (u64, u64) {
    match page_size {
        0x4000 => (0b10, 0b01),  // 16 KiB
        0x10000 => (0b01, 0b11), // 64 KiB
        _ => (0b00, 0b10),       // 4 KiB
    }
}

/// Whether this CPU can use the kernel's granule (`ID_AA64MMFR0_EL1`):
/// TGran4 (bits 28-31) and TGran64 (24-27) are 0xF for "no", TGran16
/// (20-23) is 0 for "no" - the architecture counts them differently.
/// A cortex-a72 has 4 and 64 KiB, not 16 (K205). entry.rs makes the
/// same test in assembly, before it builds any table.
pub const fn has_granule(memory_features: u64, page_size: u64) -> bool {
    match page_size {
        0x4000 => (memory_features >> 20) & 0xF != 0,
        0x10000 => (memory_features >> 24) & 0xF != 0xF,
        _ => (memory_features >> 28) & 0xF != 0xF,
    }
}

/// Whether this CPU sets a page's access flag itself (FEAT_HAFDBS,
/// `ID_AA64MMFR1_EL1` bits 0-3: 1 the access flag, 2 also the dirty
/// state), once asked to (`TRANSLATION_HARDWARE_ACCESS`). Without it a
/// use of a page whose flag is clear is an access flag fault. A
/// cortex-a72 has it not; QEMU's `max` CPU has it (reclaim-recency-1).
pub const fn hardware_access_flag(memory_features_1: u64) -> bool {
    memory_features_1 & 0xF >= 1
}

/// `TCR_EL1.HA` (bit 39): the CPU sets the access flag of an entry it
/// uses, rather than fault. Only where `hardware_access_flag`; the bit
/// is RES0 elsewhere.
pub const TRANSLATION_HARDWARE_ACCESS: u64 = 1 << 39;

/// How many bits of physical address a `physical_range` code means.
pub const fn physical_bits(physical_range: u64) -> u32 {
    match physical_range {
        0 => 32,
        1 => 36,
        2 => 40,
        3 => 42,
        4 => 44,
        5 => 48,
        _ => 52,
    }
}

/// What `ESR_EL1` (the "exception syndrome register") says about an
/// exception: the CPU's own account of why it stopped what it was
/// doing. The top six bits are the *class* - the kind of thing that
/// happened - and the low 25 are details whose meaning depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Syndrome(pub u64);

/// What a data or instruction abort was trying to do, and why it could
/// not. ("Abort" is AArch64's word for what x86 calls a page fault.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abort {
    /// From a program (EL0) rather than the kernel.
    pub from_user: bool,
    pub access: Access,
    pub cause: Cause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// No table maps the address; the walk stopped at this level.
    NotMapped { level: u8 },
    /// Mapped, but not for this kind of access.
    NotAllowed { level: u8 },
    /// Mapped, but its "accessed" bit is clear.
    NotYetAccessed { level: u8 },
    /// The address has more bits than the tables are set up for.
    AddressTooLarge { level: u8 },
    /// Anything else, by its number.
    Other(u8),
}

impl Syndrome {
    pub const BREAKPOINT: u8 = 0x3C;
    pub const SYSTEM_CALL: u8 = 0x15;
    /// The debug events of a lower level (a program's, K262): a hardware
    /// breakpoint, a software step done, a watchpoint.
    pub const HARDWARE_BREAKPOINT_LOWER: u8 = 0x30;
    pub const SOFTWARE_STEP_LOWER: u8 = 0x32;
    pub const WATCHPOINT_LOWER: u8 = 0x34;
    /// A software step done at the same level: the kernel's, under the
    /// gdb stub (k225-rest-1).
    pub const SOFTWARE_STEP_CURRENT: u8 = 0x33;
    /// An instruction the CPU does not know, or will not run here: a
    /// program's `mrs` of an ID register, on a CPU without FEAT_IDST.
    pub const UNKNOWN: u8 = 0x00;
    /// A system register's access trapped (FEAT_IDST's class for a
    /// program's `mrs` of an ID register).
    pub const SYSTEM_REGISTER: u8 = 0x18;

    /// The exception class: bits 26 to 31.
    pub const fn class(self) -> u8 {
        ((self.0 >> 26) & 0x3F) as u8
    }

    /// The details: bits 0 to 24.
    pub const fn details(self) -> u32 {
        (self.0 & 0x01FF_FFFF) as u32
    }

    pub const fn class_name(self) -> &'static str {
        match self.class() {
            0x00 => "unknown reason",
            0x01 => "trapped wait instruction",
            0x07 => "floating point used while it is switched off",
            0x0E => "illegal execution state",
            0x15 => "system call",
            0x18 => "trapped system register access",
            0x20 => "instruction abort in a program",
            0x21 => "instruction abort",
            0x22 => "misaligned program counter",
            0x24 => "data abort in a program",
            0x25 => "data abort",
            0x26 => "misaligned stack pointer",
            0x2F => "system error",
            0x3C => "breakpoint",
            _ => "exception",
        }
    }

    /// The reading of an abort (classes 0x20, 0x21, 0x24, 0x25), or
    /// None for any other class.
    pub const fn abort(self) -> Option<Abort> {
        let class = self.class();
        let instruction = match class {
            0x20 | 0x21 => true,
            0x24 | 0x25 => false,
            _ => return None,
        };
        let access = if instruction {
            Access::Execute
        } else if self.0 & (1 << 6) != 0 {
            // "WnR": write, not read.
            Access::Write
        } else {
            Access::Read
        };
        // The fault status code: its top four bits say what, and - for
        // the faults that come from walking the tables - the low two
        // say at which level.
        let status = (self.0 & 0x3F) as u8;
        let level = status & 0b11;
        let cause = match status >> 2 {
            0b0000 => Cause::AddressTooLarge { level },
            0b0001 => Cause::NotMapped { level },
            0b0010 => Cause::NotYetAccessed { level },
            0b0011 => Cause::NotAllowed { level },
            _ => Cause::Other(status),
        };
        Some(Abort { from_user: class == 0x20 || class == 0x24, access, cause })
    }
}

impl core::fmt::Display for Abort {
    /// "kernel read", "user write" - the same words as on x86_64.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let who = if self.from_user { "user" } else { "kernel" };
        let access = match self.access {
            Access::Read => "read",
            Access::Write => "write",
            Access::Execute => "instruction fetch",
        };
        write!(f, "{who} {access}")
    }
}

impl core::fmt::Display for Cause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Cause::NotMapped { level } => write!(f, "not mapped (the level {level} table has no entry)"),
            Cause::NotAllowed { level } => write!(f, "protection violation (at level {level})"),
            Cause::NotYetAccessed { level } => write!(f, "accessed bit clear (at level {level})"),
            Cause::AddressTooLarge { level } => write!(f, "address too large (at level {level})"),
            Cause::Other(status) => write!(f, "fault status {status:#x}"),
        }
    }
}

/// The names of the sixteen entries of the exception vector table, in
/// the table's order: four sources, and four kinds from each.
pub const fn vector_name(vector: u64) -> (&'static str, &'static str) {
    let kind = match vector % 4 {
        0 => "synchronous exception",
        1 => "interrupt (IRQ)",
        2 => "fast interrupt (FIQ)",
        _ => "system error",
    };
    let source = match vector / 4 {
        0 => "the kernel, on the program stack pointer",
        1 => "the kernel",
        2 => "a 64-bit program",
        _ => "a 32-bit program",
    };
    (kind, source)
}

/// The `MIDR_EL1` register: who designed this CPU, and which one it is.
pub const fn cpu_name(midr: u64) -> &'static str {
    let implementer = (midr >> 24) & 0xFF;
    let part = (midr >> 4) & 0xFFF;
    match (implementer, part) {
        (0x41, 0xD03) => "Arm Cortex-A53",
        (0x41, 0xD07) => "Arm Cortex-A57",
        (0x41, 0xD08) => "Arm Cortex-A72",
        (0x41, 0xD0B) => "Arm Cortex-A76",
        (0x41, 0xD40) => "Arm Neoverse V1",
        (0x41, _) => "an Arm design",
        (0x61, _) => "an Apple design",
        (0x51, _) => "a Qualcomm design",
        (0x00, 0x051) => "QEMU's own (\"max\")",
        _ => "an unknown design",
    }
}

/// Whether this CPU reads kernel memory for a program ahead of the
/// check that refuses it (Meltdown), and so whether the kernel keeps
/// its tables from programs (K94's AArch64 half, arch/aarch64/split.rs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meltdown {
    /// ID_AA64PFR0_EL1.CSV3 is 1: the CPU says it does not.
    SafeBySaying,
    /// A design known not to (Linux's `kpti_safe_list`).
    SafeByDesign,
    /// Not known to be safe: tables kept apart, as Linux keeps them.
    /// The Cortex-A75 is the one Arm design known to leak; any other
    /// CPU that neither says CSV3 nor is on the list is treated alike.
    Leaks,
    /// A Cavium ThunderX with erratum 27456: separate tables corrupt
    /// its instruction cache (Linux refuses them there too), so they
    /// stay off even when asked for.
    CannotSeparate,
}

/// The designs known not to leak, as (implementer, part) from MIDR_EL1:
/// Linux's `kpti_safe_list` (arch/arm64/kernel/cpufeature.c, v6.6).
/// Older CPUs say nothing in CSV3 whatever they are.
pub const MELTDOWN_SAFE: [(u64, u64); 15] = [
    (0x43, 0x0AF), // Cavium ThunderX2
    (0x42, 0x516), // Broadcom Vulcan
    (0x42, 0x100), // Broadcom Brahma-B53
    (0x41, 0xD04), // Cortex-A35
    (0x41, 0xD03), // Cortex-A53
    (0x41, 0xD05), // Cortex-A55
    (0x41, 0xD07), // Cortex-A57
    (0x41, 0xD08), // Cortex-A72
    (0x41, 0xD09), // Cortex-A73
    (0x48, 0xD01), // HiSilicon TSV110
    (0x4E, 0x004), // NVIDIA Carmel
    (0x51, 0x800), // Qualcomm Kryo 2xx gold
    (0x51, 0x801), // Qualcomm Kryo 2xx silver
    (0x51, 0x803), // Qualcomm Kryo 3xx silver
    (0x51, 0x805), // Qualcomm Kryo 4xx silver
];

/// K94's decision from MIDR_EL1 and ID_AA64PFR0_EL1, as Linux makes it
/// (`unmap_kernel_at_el0`).
pub const fn meltdown(midr: u64, pfr0: u64) -> Meltdown {
    let implementer = (midr >> 24) & 0xFF;
    let part = (midr >> 4) & 0xFFF;
    let variant = (midr >> 20) & 0xF;
    let revision = midr & 0xF;
    // Erratum 27456 (Linux's cpu_errata.c): ThunderX T88 pass 1.x to
    // 2.1, `MIDR_RANGE(.., 0, 0, 1, 1)` - variant and revision compared
    // as one number, r0p0 to r1p1, so r0p2-r0p15 are in it too
    // (k94-a64-2: the first version took variant <= 1 and revision <= 1,
    // and left them out) - and T81 pass 1.0 (r0p0 only).
    let pass = variant << 4 | revision;
    if implementer == 0x43 && ((part == 0x0A1 && pass <= 0x11) || (part == 0x0A2 && pass == 0)) {
        return Meltdown::CannotSeparate;
    }
    if (pfr0 >> 60) & 0xF != 0 {
        return Meltdown::SafeBySaying;
    }
    let mut n = 0;
    while n < MELTDOWN_SAFE.len() {
        if MELTDOWN_SAFE[n].0 == implementer && MELTDOWN_SAFE[n].1 == part {
            return Meltdown::SafeByDesign;
        }
        n += 1;
    }
    Meltdown::Leaks
}

/// Qualcomm's erratum 1003 (Falkor v1 and the first Kryo; Linux's
/// `qcom_erratum_1003_list`, cpu_errata.c, v6.6): after an ASID change
/// the CPU may use a walk-cache entry made under the old one, tagged as
/// the new. Falkor v1 is r0p0 of part 0x800; Kryo is every part 0x2XX
/// (`is_kryo_midr`: implementer, architecture and the part's top four
/// bits, variant and revision ignored). (Part 0x800 in other variants is
/// the Kryo 2XX gold, on the safe list above.) With separate tables such
/// a CPU forgets the new ASID's entries after each switch (K94,
/// arch/aarch64/split.rs, k94-a64-2).
pub const fn falkor_e1003(midr: u64) -> bool {
    let midr = midr & 0xFFFF_FFFF;
    let falkor_v1 = 0x51 << 24 | 0xF << 16 | 0x800 << 4;
    let kryo = 0x51 << 24 | 0xF << 16 | 0x200 << 4;
    midr == falkor_v1 || midr & (0xFF << 24 | 0xF00 << 4 | 0xF << 16) == kryo
}

/// Whether a CPU found `found` must be left out, the kernel's tables
/// being kept apart (`separated`) or not - decided on the boot CPU, before
/// the others run (k94-a64-2). Another CPU's MIDR_EL1 and ID registers
/// can only be read on it, and the decision cannot change once the
/// kernel's tables are made: so, as Linux does with a CPU that comes
/// late, one that would leak into tables that are not kept apart is
/// refused - and so is one that cannot run with them kept apart.
pub const fn refuse_cpu(found: Meltdown, separated: bool) -> bool {
    match found {
        Meltdown::Leaks => !separated,
        Meltdown::CannotSeparate => separated,
        Meltdown::SafeBySaying | Meltdown::SafeByDesign => false,
    }
}

/// A program's read of the CPU's ID registers (K181's AArch64 half):
/// what the kernel shows it, as Linux does.
///
/// A program cannot read ID_AA64ISAR0_EL1 and the rest itself: at EL0
/// an `mrs` of the feature ID space - sys_reg(3, 0, 0, CRm, op2), CRm 1
/// to 7 - is trapped to the kernel. With FEAT_IDST the trap says which
/// register and which x register (class 0x18). Without it (Cortex-A72,
/// A53 and other ARMv8.0 cores) it is "unknown" (class 0), and the
/// instruction itself must be read. The kernel answers with each
/// register's value as every CPU of the machine has it: only the fields
/// a program may act on, at the lowest any CPU has (big.LITTLE's cores
/// may differ). The rest reads 0, as Linux's do. Then the program goes
/// on at the next instruction. A crypto library learns this way whether
/// it may use the CPU's AES, PMULL and SHA instructions.
pub mod id_registers {
    /// (CRm, op2) of the registers shown, in sys_reg(3, 0, 0, CRm, op2).
    pub const PFR0: (u8, u8) = (4, 0);
    pub const ISAR0: (u8, u8) = (6, 0);
    pub const ISAR1: (u8, u8) = (6, 1);
    /// The three, in the order the kernel keeps them.
    pub const SHOWN: [(u8, u8); 3] = [PFR0, ISAR0, ISAR1];

    /// One `mrs` of the feature ID space: which register, into which x
    /// register (31 is xzr: the value is dropped).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Read {
        pub crm: u8,
        pub op2: u8,
        pub rt: u8,
    }

    /// The `mrs` of the feature ID space, or None for anything else
    /// (a write, another register: the program ends as before).
    fn in_space(read: bool, op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32) -> Option<Read> {
        (read && op0 == 3 && op1 == 0 && crn == 0 && (1..=7).contains(&crm)).then_some(Read { crm: crm as u8, op2: op2 as u8, rt: rt as u8 })
    }

    /// From a trapped system register access (class 0x18): its
    /// details' direction (bit 0, 1 a read), CRm (4:1), Rt (9:5), CRn
    /// (13:10), Op1 (16:14), Op2 (19:17), Op0 (21:20).
    pub fn from_trap(details: u32) -> Option<Read> {
        let field = |at: u32, bits: u32| (details >> at) & ((1 << bits) - 1);
        in_space(details & 1 == 1, field(20, 2), field(14, 3), field(10, 4), field(1, 4), field(17, 3), field(5, 5))
    }

    /// From the instruction itself (class 0, no FEAT_IDST). MRS is
    /// 1101 0101 0011 o0 op1 CRn CRm op2 Rt: bits 31 to 20 fixed, op0
    /// 2 + o0 (bit 19), op1 18:16, CRn 15:12, CRm 11:8, op2 7:5, Rt 4:0.
    pub fn from_instruction(instruction: u32) -> Option<Read> {
        if instruction >> 20 != 0xD53 {
            return None;
        }
        let field = |at: u32, bits: u32| (instruction >> at) & ((1 << bits) - 1);
        in_space(true, 2 + field(19, 1), field(16, 3), field(12, 4), field(8, 4), field(5, 3), field(0, 5))
    }

    /// The 4-bit fields shown of each register, as a mask; every other
    /// field reads 0.
    /// - PFR0: EL0 and EL1 (3:0, 7:4), FP and AdvSIMD (19:16, 23:20),
    ///   DIT (51:48), CSV2 and CSV3 (59:56, 63:60). Not EL2 and EL3, the
    ///   GIC, RAS, SVE (the kernel saves no SVE state: a program that
    ///   used it would lose its registers), MPAM, AMU, RME.
    /// - ISAR0: AES, SHA1, SHA2, CRC32, Atomic, RDM, SHA3, SM3, SM4, DP,
    ///   FHM, TS, RNDR. Not TME or TLB (the kernel's).
    /// - ISAR1: DPB, JSCVT, FCMA, LRCPC, FRINTTS, SB, BF16, DGH, I8MM.
    ///   Not pointer authentication (APA, API, GPA, GPI: the kernel sets
    ///   no keys), SPECRES, XS or LS64.
    pub fn mask(register: (u8, u8)) -> u64 {
        let fields: &[u32] = match register {
            PFR0 => &[0, 1, 4, 5, 12, 14, 15],
            ISAR0 => &[1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 15],
            ISAR1 => &[0, 3, 4, 5, 8, 9, 11, 12, 13],
            _ => &[],
        };
        fields.iter().fold(0, |mask, &field| mask | 0xF << (4 * field))
    }

    /// PFR0's FP and AdvSIMD are signed: 0xF (-1) is "none", below 0.
    fn signed(register: (u8, u8), field: u32) -> bool {
        register == PFR0 && (field == 4 || field == 5)
    }

    /// Linux's AT_HWCAP and AT_HWCAP2 for arm64 (hwcap-1): what libc's
    /// `getauxval` answers, and the CPU_FEATURES call. Worked out only
    /// from the values shown (`shown`, lowest over every CPU), so a bit
    /// never promises what `mrs` would deny: SVE, pointer authentication,
    /// BTI, MTE, SSBS and USCAT (PFR1, MMFR2 - not shown) are never set.
    /// The bit numbers are Linux's (arch/arm64/include/uapi/asm/hwcap.h);
    /// CPUID (11) is set because the kernel answers a program's `mrs` of
    /// the ID registers (K181).
    pub fn hwcaps(pfr0: u64, isar0: u64, isar1: u64) -> [u64; 2] {
        let field = |value: u64, n: u32| (value >> (4 * n)) & 0xF;
        // PFR0's FP and AdvSIMD: 0xF is none, 0 is there, 1 is there with
        // half precision.
        let (fp, simd) = (field(pfr0, 4), field(pfr0, 5));
        let (aes, sha2, atomic, ts) = (field(isar0, 1), field(isar0, 3), field(isar0, 5), field(isar0, 13));
        let (dpb, lrcpc) = (field(isar1, 0), field(isar1, 5));
        let bits1: [(u32, bool); 28] = [
            (0, fp != 0xF),               // FP
            (1, simd != 0xF),             // ASIMD
            (3, aes >= 1),                // AES
            (4, aes >= 2),                // PMULL
            (5, field(isar0, 2) >= 1),    // SHA1
            (6, sha2 >= 1),               // SHA2
            (7, field(isar0, 4) >= 1),    // CRC32
            (8, atomic >= 2),             // ATOMICS
            (9, fp == 1),                 // FPHP
            (10, simd == 1),              // ASIMDHP
            (11, true),                   // CPUID
            (12, field(isar0, 7) >= 1),   // ASIMDRDM
            (13, field(isar1, 3) >= 1),   // JSCVT
            (14, field(isar1, 4) >= 1),   // FCMA
            (15, lrcpc >= 1),             // LRCPC
            (16, dpb >= 1),               // DCPOP
            (17, field(isar0, 8) >= 1),   // SHA3
            (18, field(isar0, 9) >= 1),   // SM3
            (19, field(isar0, 10) >= 1),  // SM4
            (20, field(isar0, 11) >= 1),  // ASIMDDP
            (21, sha2 >= 2),              // SHA512
            (23, field(isar0, 12) >= 1),  // ASIMDFHM
            (24, field(pfr0, 12) >= 1),   // DIT
            (26, lrcpc >= 2),             // ILRCPC
            (27, ts >= 1),                // FLAGM
            (29, field(isar1, 9) >= 1),   // SB
            // 22 SVE, 25 USCAT, 28 SSBS, 30 PACA, 31 PACG: never.
            (2, false),                   // EVTSTRM: no event stream
            (22, false),
        ];
        let bits2: [(u32, bool); 7] = [
            (0, dpb >= 2),                // DCPODP
            (7, ts >= 2),                 // FLAGM2
            (8, field(isar1, 8) >= 1),    // FRINT
            (13, field(isar1, 13) >= 1),  // I8MM
            (14, field(isar1, 11) >= 1),  // BF16
            (15, field(isar1, 12) >= 1),  // DGH
            (16, field(isar0, 15) >= 1),  // RNG
        ];
        let fold = |bits: &[(u32, bool)]| bits.iter().fold(0u64, |word, &(bit, on)| word | (on as u64) << bit);
        [fold(&bits1), fold(&bits2)]
    }

    /// The value shown for `register`, from one CPU's `hardware` value.
    pub fn shown(register: (u8, u8), hardware: u64) -> u64 {
        hardware & mask(register)
    }

    /// Two CPUs' shown values made one: each field the lower of the two,
    /// so a program never uses what one CPU lacks.
    pub fn lowest(register: (u8, u8), a: u64, b: u64) -> u64 {
        (0..16).fold(0, |value, field| {
            let (x, y) = ((a >> (4 * field)) & 0xF, (b >> (4 * field)) & 0xF);
            let low = if signed(register, field) {
                // Sign-extend the 4 bits: 0xF is -1.
                if ((x as i8) << 4 >> 4) <= ((y as i8) << 4 >> 4) { x } else { y }
            } else {
                x.min(y)
            };
            value | low << (4 * field)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HAFDBS 0 is a cortex-a72 (faults); 1 and 2 set the flag; the
    /// fields above it say nothing here.
    #[test]
    fn the_hardware_access_flag_is_hafdbs_one_or_more() {
        assert!(!hardware_access_flag(0));
        assert!(!hardware_access_flag(0xFFFF_FFF0));
        assert!(hardware_access_flag(1));
        assert!(hardware_access_flag(2));
        assert!(hardware_access_flag(0x10_0002));
        assert_eq!(TRANSLATION_HARDWARE_ACCESS, 1 << 39);
        assert_eq!(translation_control(5) & TRANSLATION_HARDWARE_ACCESS, 0, "off unless asked for");
    }

    #[test]
    fn falkor_erratum_1003_is_matched_as_linux_matches_it() {
        let midr = |imp: u64, var: u64, arch: u64, part: u64, rev: u64| imp << 24 | var << 20 | arch << 16 | part << 4 | rev;
        // Falkor v1: r0p0 only. Its part number in other variants is
        // the Kryo 2XX gold, not affected.
        assert!(falkor_e1003(midr(0x51, 0, 0xF, 0x800, 0)));
        assert!(!falkor_e1003(midr(0x51, 0, 0xF, 0x800, 1)));
        assert!(!falkor_e1003(midr(0x51, 0xA, 0xF, 0x800, 2)));
        assert!(!falkor_e1003(midr(0x51, 1, 0xF, 0x800, 0)));
        // Kryo: any 0x2XX part, any variant and revision.
        assert!(falkor_e1003(midr(0x51, 0, 0xF, 0x201, 0)));
        assert!(falkor_e1003(midr(0x51, 2, 0xF, 0x205, 1)));
        assert!(falkor_e1003(midr(0x51, 1, 0xF, 0x211, 3)));
        // Not: the later Falkor, the Kryo 3XX/4XX, another implementer
        // with the same part, an architecture field other than 0xF.
        assert!(!falkor_e1003(midr(0x51, 0, 0xF, 0xC00, 0)));
        assert!(!falkor_e1003(midr(0x51, 7, 0xF, 0x803, 0)));
        assert!(!falkor_e1003(midr(0x51, 0xD, 0xF, 0x805, 0xE)));
        assert!(!falkor_e1003(midr(0x41, 0, 0xF, 0x201, 0)));
        assert!(!falkor_e1003(midr(0x51, 0, 0xE, 0x201, 0)));
        // The upper half of the register is not part of it.
        assert!(falkor_e1003(1 << 40 | midr(0x51, 0, 0xF, 0x800, 0)));
    }

    #[test]
    fn a_cpu_is_refused_when_it_does_not_fit_the_boot_cpus_decision() {
        // SDM845 (k94-a64-2's review): booted on a Kryo 3xx silver core
        // (safe), tables not kept apart; a gold core (0x802, not on the
        // list, no CSV3) must not run.
        let midr = |imp: u64, part: u64| imp << 24 | 0xF << 16 | part << 4;
        let silver = meltdown(midr(0x51, 0x803), 0x11);
        let gold = meltdown(midr(0x51, 0x802), 0x11);
        assert_eq!((silver, gold), (Meltdown::SafeByDesign, Meltdown::Leaks));
        assert!(!refuse_cpu(silver, false));
        assert!(refuse_cpu(gold, false));
        // Booted on the gold core: tables apart, every core may run.
        assert!(!refuse_cpu(gold, true) && !refuse_cpu(silver, true));
        // Saying CSV3 never refuses; erratum 27456 refuses only apart.
        assert!(!refuse_cpu(Meltdown::SafeBySaying, false) && !refuse_cpu(Meltdown::SafeBySaying, true));
        assert!(refuse_cpu(Meltdown::CannotSeparate, true) && !refuse_cpu(Meltdown::CannotSeparate, false));
    }

    #[test]
    fn meltdown_is_decided_as_linux_decides_it() {
        // MIDR: implementer 31-24, variant 23-20, part 15-4, revision 3-0.
        let midr = |imp: u64, var: u64, part: u64, rev: u64| imp << 24 | var << 20 | 0xF << 16 | part << 4 | rev;
        let csv3 = 1u64 << 60;
        // The Cortex-A75: leaks, unless it says CSV3 (it does not).
        assert_eq!(meltdown(midr(0x41, 0, 0xD0A, 0), 0x11), Meltdown::Leaks);
        // QEMU's cortex-a72 and a53: safe by design, CSV3 0.
        assert_eq!(meltdown(midr(0x41, 0, 0xD08, 3), 0x11), Meltdown::SafeByDesign);
        assert_eq!(meltdown(midr(0x41, 0, 0xD03, 4), 0x11), Meltdown::SafeByDesign);
        // Every entry of the list, and only by implementer and part.
        for (imp, part) in MELTDOWN_SAFE {
            assert_eq!(meltdown(midr(imp, 3, part, 7), 0), Meltdown::SafeByDesign);
            assert_eq!(meltdown(midr(imp ^ 1, 3, part, 7), 0), Meltdown::Leaks);
        }
        // QEMU's max (implementer 0) says CSV3; without it, unknown leaks.
        assert_eq!(meltdown(midr(0, 0, 0x051, 0), csv3 | 0x11), Meltdown::SafeBySaying);
        assert_eq!(meltdown(midr(0, 0, 0x051, 0), 0x11), Meltdown::Leaks);
        // CSV3 only from bits 60-63: CSV2 (56-59) says nothing of it.
        assert_eq!(meltdown(midr(0x41, 0, 0xD0A, 0), 1 << 56), Meltdown::Leaks);
        assert_eq!(meltdown(midr(0x41, 0, 0xD0A, 0), csv3), Meltdown::SafeBySaying);
        // ThunderX erratum 27456: T88 r0p0 to r1p1 as one number (r0p2
        // to r0p15 in it), T81 r0p0 only - before CSV3 is looked at.
        assert_eq!(meltdown(midr(0x43, 0, 0x0A1, 0), 0), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 0, 0x0A1, 2), 0), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 0, 0x0A1, 0xF), 0), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 1, 0x0A1, 0), 0), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 1, 0x0A1, 1), csv3), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 1, 0x0A1, 2), 0), Meltdown::Leaks);
        assert_eq!(meltdown(midr(0x43, 2, 0x0A1, 0), 0), Meltdown::Leaks);
        assert_eq!(meltdown(midr(0x43, 0, 0x0A2, 0), 0), Meltdown::CannotSeparate);
        assert_eq!(meltdown(midr(0x43, 0, 0x0A2, 1), 0), Meltdown::Leaks);
        assert_eq!(meltdown(midr(0x43, 0, 0x0A3, 0), 0), Meltdown::Leaks);
    }

    #[test]
    fn hwcaps_follow_the_shown_fields_and_linuxs_bit_numbers() {
        use super::id_registers::{hwcaps, shown, ISAR0, ISAR1, PFR0};
        // QEMU's cortex-a72: FP and AdvSIMD (0), AES 2 (PMULL too), SHA1,
        // SHA2 1, CRC32 1, nothing of v8.1 on.
        let pfr0 = 0x0000_0000_0000_0011;
        let isar0 = 0x0000_0000_0001_1120;
        let [hwcap, hwcap2] = hwcaps(shown(PFR0, pfr0), shown(ISAR0, isar0), 0);
        // FP, ASIMD, AES, PMULL, SHA1, SHA2, CRC32, CPUID.
        assert_eq!(hwcap, 0b1000_1111_1011);
        assert_eq!(hwcap2, 0);
        // No FP at all (0xF): neither FP nor FPHP; no AdvSIMD: neither.
        assert_eq!(hwcaps(0xFF << 16, 0, 0)[0] & 0b110_0000_0011, 0);
        // Half precision (1): FP and FPHP, ASIMD and ASIMDHP.
        assert_eq!(hwcaps(0x11 << 16, 0, 0)[0] & 0b110_0000_0011, 0b110_0000_0011);
        // Atomics are LSE at 2, not 1; SHA512 is SHA2 at 2.
        assert_eq!(hwcaps(0, 1 << 20, 0)[0] & 1 << 8, 0);
        assert_eq!(hwcaps(0, 2 << 20, 0)[0] & 1 << 8, 1 << 8);
        assert_eq!(hwcaps(0, 2 << 12, 0)[0] & (1 << 6 | 1 << 21), 1 << 6 | 1 << 21);
        // LRCPC 2 is ILRCPC too; DPB 2 is DCPODP in HWCAP2; TS 2 FLAGM2.
        assert_eq!(hwcaps(0, 0, 2 << 20)[0] & (1 << 15 | 1 << 26), 1 << 15 | 1 << 26);
        assert_eq!(hwcaps(0, 0, 2)[1] & 1, 1);
        assert_eq!(hwcaps(0, 2 << 52, 0)[1] & 1 << 7, 1 << 7);
        // RNDR, BF16, I8MM, DGH, FRINTTS in HWCAP2.
        assert_eq!(hwcaps(0, 1 << 60, 0)[1], 1 << 16);
        assert_eq!(hwcaps(0, 0, 1 << 44 | 1 << 52 | 1 << 48 | 1 << 32)[1], 1 << 14 | 1 << 13 | 1 << 15 | 1 << 8);
        // Everything a CPU could say, through `shown`: never SVE (22),
        // USCAT (25), SSBS (28), PACA or PACG (30, 31), EVTSTRM (2).
        let all = hwcaps(shown(PFR0, u64::MAX & !(0xFF << 16)), shown(ISAR0, u64::MAX), shown(ISAR1, u64::MAX));
        assert_eq!(all[0] & (1 << 2 | 1 << 22 | 1 << 25 | 1 << 28 | 1 << 30 | 1 << 31), 0);
        // And PFR0's SVE field (35:32) set changes nothing: not shown.
        assert_eq!(hwcaps(shown(PFR0, 1 << 32), 0, 0), hwcaps(0, 0, 0));
    }

    #[test]
    fn the_kernel_window_is_one_entry_of_the_top_tables() {
        let first = KERNEL_WINDOW + TEXT_OFFSET;
        assert_eq!(index(0, first), 511);
        assert_eq!(index(1, first), 510);
        assert_eq!(index(2, first), 0);
        assert_eq!(index(3, first), 0x80);
        // The whole window, to its last byte, is under the same level 1 entry.
        assert_eq!(index(1, KERNEL_WINDOW + (1 << 30) - 1), 510);
        assert_eq!(index(2, KERNEL_WINDOW + (1 << 30) - 1), 511);
    }

    #[test]
    fn the_device_window_is_the_entry_after_it() {
        assert_eq!(index(0, DEVICE_WINDOW), 511);
        assert_eq!(index(1, DEVICE_WINDOW), 511);
        assert_eq!(index(2, DEVICE_WINDOW + 3 * BLOCK_SIZE), 3);
        assert_eq!(DEVICE_WINDOW, KERNEL_WINDOW + (1 << 30));
    }

    #[test]
    fn a_low_address_uses_the_first_entry_at_the_top() {
        // QEMU's virt machine: memory starts at 1 GiB.
        assert_eq!(index(0, 0x4008_0000), 0);
        assert_eq!(index(1, 0x4008_0000), 1);
    }

    #[test]
    fn block_descriptors_have_the_bits_the_manual_asks_for() {
        assert_eq!(descriptor::NORMAL_BLOCK, 0x0040_0000_0000_0701);
        assert_eq!(descriptor::DEVICE_BLOCK, 0x0060_0000_0000_0405);
        // Neither sets a bit an address would occupy (12 to 47).
        assert_eq!(descriptor::NORMAL_BLOCK & 0x0000_FFFF_FFFF_F000, 0);
        assert_eq!(descriptor::DEVICE_BLOCK & 0x0000_FFFF_FFFF_F000, 0);
    }

    #[test]
    fn translation_control_for_a_cortex_a72() {
        // 44 bits of physical address is code 4.
        let tcr = translation_control(4);
        assert_eq!(tcr & 0x3F, 16, "the low half is 48 bits");
        assert_eq!((tcr >> 16) & 0x3F, 16, "the high half is 48 bits");
        assert_eq!((tcr >> 14) & 0b11, 0b00, "4 KiB pages below");
        assert_eq!((tcr >> 30) & 0b11, 0b10, "4 KiB pages above (a different code)");
        assert_eq!((tcr >> 32) & 0b111, 4);
        assert_eq!((tcr >> 22) & 1, 1, "the ASID is TTBR1's (K94)");
        assert_eq!((tcr >> 36) & 1, 0, "8-bit ASIDs");
        assert_eq!(tcr, 0x4_B550_3510);
    }

    #[test]
    fn a_cpu_with_more_physical_bits_than_the_tables_gets_48() {
        assert_eq!((translation_control(6) >> 32) & 0b111, 5);
        assert_eq!(physical_bits(4), 44);
        assert_eq!(physical_bits(6), 52);
    }

    #[test]
    fn control_values() {
        assert_eq!(CONTROL_MMU_ON, 0x30D0_181D);
        assert_eq!(CONTROL_MMU_ON & 1, 1);
        assert_eq!(CONTROL_MMU_OFF & 1, 0);
    }

    #[test]
    fn a_breakpoint_is_recognised() {
        // `brk #0`, as the CPU reports it.
        let syndrome = Syndrome(0xF200_0000);
        assert_eq!(syndrome.class(), Syndrome::BREAKPOINT);
        assert_eq!(syndrome.class_name(), "breakpoint");
        assert_eq!(syndrome.details(), 0);
        assert_eq!(syndrome.abort(), None);
        // `brk #7`: the number is in the details.
        assert_eq!(Syndrome(0xF200_0007).details(), 7);
    }

    #[test]
    fn a_kernel_read_of_unmapped_memory() {
        let abort = Syndrome(0x9600_0005).abort().expect("class 0x25 is an abort");
        assert_eq!(abort, Abort { from_user: false, access: Access::Read, cause: Cause::NotMapped { level: 1 } });
        assert_eq!(format!("{abort}"), "kernel read");
        assert_eq!(format!("{}", abort.cause), "not mapped (the level 1 table has no entry)");
    }

    #[test]
    fn a_kernel_write_that_is_not_allowed() {
        let abort = Syndrome(0x9600_004F).abort().unwrap();
        assert_eq!(abort.access, Access::Write);
        assert_eq!(abort.cause, Cause::NotAllowed { level: 3 });
        assert_eq!(format!("{abort}"), "kernel write");
    }

    #[test]
    fn aborts_from_programs_and_from_fetching() {
        let user = Syndrome(0x9200_0046).abort().unwrap(); // class 0x24
        assert!(user.from_user);
        assert_eq!(format!("{user}"), "user write");

        let fetch = Syndrome(0x8600_000F).abort().unwrap(); // class 0x21
        assert_eq!(fetch.access, Access::Execute);
        assert_eq!(format!("{fetch}"), "kernel instruction fetch");
        // An instruction abort has no "write" bit; bit 6 means nothing.
        assert_eq!(Syndrome(0x8600_004F).abort().unwrap().access, Access::Execute);

        assert_eq!(Syndrome(0x9600_0010).abort().unwrap().cause, Cause::Other(0x10));
        assert_eq!(Syndrome(0x9600_0000).abort().unwrap().cause, Cause::AddressTooLarge { level: 0 });
        assert_eq!(Syndrome(0x9600_000A).abort().unwrap().cause, Cause::NotYetAccessed { level: 2 });
    }

    #[test]
    fn every_vector_has_a_name() {
        assert_eq!(vector_name(4), ("synchronous exception", "the kernel"));
        assert_eq!(vector_name(5).0, "interrupt (IRQ)");
        assert_eq!(vector_name(8), ("synchronous exception", "a 64-bit program"));
        assert_eq!(vector_name(15), ("system error", "a 32-bit program"));
        assert_eq!(vector_name(0).1, "the kernel, on the program stack pointer");
    }

    #[test]
    fn cpus_are_named() {
        assert_eq!(cpu_name(0x410F_D083), "Arm Cortex-A72");
        assert_eq!(cpu_name(0x410F_D034), "Arm Cortex-A53");
        assert_eq!(cpu_name(0x4100_0000), "an Arm design");
        assert_eq!(cpu_name(0x000F_0510), "QEMU's own (\"max\")");
        assert_eq!(cpu_name(0x7700_0000), "an unknown design");
    }

    #[test]
    fn a_programs_read_of_the_id_registers_is_decoded_both_ways() {
        use super::id_registers::*;
        // mrs x3, id_aa64isar0_el1: op0 3, op1 0, CRn 0, CRm 6, op2 0.
        assert_eq!(from_instruction(0xD538_0603), Some(Read { crm: 6, op2: 0, rt: 3 }));
        // mrs x0, id_aa64pfr0_el1; mrs xzr, id_aa64isar1_el1.
        assert_eq!(from_instruction(0xD538_0400), Some(Read { crm: 4, op2: 0, rt: 0 }));
        assert_eq!(from_instruction(0xD538_063F), Some(Read { crm: 6, op2: 1, rt: 31 }));
        // Not the feature space: midr_el1 (CRm 0), sctlr_el1 (CRn 1),
        // ctr_el0 (op1 3), a write (msr), not a system instruction.
        assert_eq!(from_instruction(0xD538_0000), None);
        assert_eq!(from_instruction(0xD538_1000), None);
        assert_eq!(from_instruction(0xD53B_0020), None);
        assert_eq!(from_instruction(0xD518_0603), None);
        assert_eq!(from_instruction(0xD503_201F), None); // nop
        // The same reads, as FEAT_IDST's trap gives them.
        let trap = |op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32, read: u32| {
            op0 << 20 | op2 << 17 | op1 << 14 | crn << 10 | rt << 5 | crm << 1 | read
        };
        assert_eq!(from_trap(trap(3, 0, 0, 6, 0, 3, 1)), Some(Read { crm: 6, op2: 0, rt: 3 }));
        assert_eq!(from_trap(trap(3, 0, 0, 7, 2, 9, 1)), Some(Read { crm: 7, op2: 2, rt: 9 }));
        assert_eq!(from_trap(trap(3, 0, 0, 6, 0, 3, 0)), None, "a write");
        assert_eq!(from_trap(trap(3, 0, 0, 0, 0, 3, 1)), None, "midr_el1");
        assert_eq!(from_trap(trap(3, 3, 0, 0, 1, 3, 1)), None, "ctr_el0");
    }

    #[test]
    fn only_the_fields_a_program_may_use_are_shown() {
        use super::id_registers::*;
        // QEMU's cortex-a72: ID_AA64ISAR0_EL1 0x11120 - AES with PMULL
        // (2), SHA1, SHA2, CRC32: all shown.
        assert_eq!(shown(ISAR0, 0x0001_1120), 0x0001_1120);
        // TLB (59:56) and TME (27:24) hidden.
        assert_eq!(shown(ISAR0, 0x0200_0000_0F00_0000 | 0x20), 0x20);
        // PFR0 with SVE (35:32) and the GIC (27:24): neither shown; FP,
        // AdvSIMD, EL0 and EL1 are.
        assert_eq!(shown(PFR0, 0x0000_0001_0100_0011), 0x11);
        // Pointer authentication hidden; JSCVT and LRCPC shown.
        assert_eq!(shown(ISAR1, 0x0010_1110 | 0x0100_0000 | 0x10 | 0x100), 0x0010_1000);
        // Registers not shown read 0.
        assert_eq!(shown((5, 0), u64::MAX), 0);
        assert_eq!(shown((7, 2), u64::MAX), 0);
    }

    #[test]
    fn two_cpus_show_what_both_have() {
        use super::id_registers::*;
        // One core with SHA3 (35:32) and AES 2, one with AES 1 only.
        assert_eq!(lowest(ISAR0, 0x1_0000_0020, 0x10), 0x10);
        // FP: 1 (with half precision) and 0 (plain) -> 0; 0 and 0xF
        // (none) -> 0xF, since 0xF is -1.
        assert_eq!(lowest(PFR0, 0x1_0000, 0x0_0000), 0);
        assert_eq!(lowest(PFR0, 0x0_0000, 0xF_0000), 0xF_0000);
        assert_eq!(lowest(PFR0, 0x11_0011, 0x11_0011), 0x11_0011);
    }
}
