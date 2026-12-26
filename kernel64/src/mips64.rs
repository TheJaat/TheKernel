//! MIPS64 (K173): the numbers the kernel's MIPS code is built on - where
//! the image goes, the coprocessor 0 (CP0) registers and their bits,
//! what an exception's code means, how a page-table leaf becomes what
//! the TLB takes, how QEMU's Malta hands over the memory size - as plain
//! values, tested on the host like the rest of the library
//! (arch/mips64 is the code that uses them).
//!
//! The names are the MIPS64 Architecture's (volume III, the privileged
//! resource architecture, release 2). The machine is QEMU's `malta`
//! with a 64-bit core whose virtual addresses have 48 bits (SEGBITS):
//! `-cpu Loongson-3A1000`. QEMU's generic MIPS64 cores (`5KEf`,
//! `MIPS64R2-generic`) have 42, which would not hold the system's user
//! layout (the stack's top is just under 2^47, abi::stack::TOP); real
//! MIPS64 cores of the last fifteen years (Loongson 3, Octeon, the
//! I6400) have 48 or more.
//!
//! # The address space
//!
//! MIPS64 fixes most of it in the architecture:
//!
//! ```text
//!   0x0000_0000_0000_0000  xuseg: programs, mapped by the TLB (2^48)
//!   0x9800_0000_0000_0000  xkphys, cached: all physical memory, no TLB
//!                          - the kernel's direct map (mm::DIRECT_MAP)
//!   0xC000_0000_0000_0000  xkseg: the kernel's mapped half - its heap,
//!                          thread stacks and devices (mm.rs), at the
//!                          same low 48 bits as on the other CPUs
//!   0xFFFF_FFFF_8000_0000  ckseg0: the first 512 MiB of physical
//!                          memory, cached, no TLB - the kernel's image
//!   0xFFFF_FFFF_A000_0000  ckseg1: the same, uncached - early devices
//! ```
//!
//! So the image and the direct map need no page tables: a TLB miss is
//! only ever for a program's address or the kernel's xkseg.

/// Where the kernel is linked: ckseg0, the top 2 GiB, as on the other
/// CPUs - here the architecture's unmapped, cached window onto the
/// first 512 MiB of physical memory.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// ckseg1: the same 512 MiB, uncached - device registers before the
/// memory manager.
pub const UNCACHED_WINDOW: u64 = 0xFFFF_FFFF_A000_0000;

/// xkphys with cache mode 3 (cacheable, write-back): every physical
/// address, with no TLB - the direct map.
pub const CACHED_PHYSICAL: u64 = 0x9800_0000_0000_0000;

/// xkphys with cache mode 2 (uncached): every physical address, for
/// device registers past ckseg1's 512 MiB (k173-8: loongson3-virt's
/// interrupt controller and mailboxes at 0x3FF0_xxxx).
pub const UNCACHED_PHYSICAL: u64 = 0x9000_0000_0000_0000;

/// xkseg, the kernel's mapped half: bits 63-62 both set (EntryHi.R 3).
pub const KERNEL_MAPPED: u64 = 0xC000_0000_0000_0000;

/// Where the image is loaded, physically, and so how far into the
/// window it starts: 2 MiB. QEMU's Malta keeps its boot arguments (the
/// "environment" at 0x2000) in the first MiB.
pub const TEXT_OFFSET: u64 = 0x20_0000;

/// How much of physical memory ckseg0 and ckseg1 reach.
pub const WINDOW_SIZE: u64 = 512 << 20;

/// The CP0 registers by number and select (`mfc0 rt, $reg, sel`).
pub mod cp0 {
    pub const INDEX: (u32, u32) = (0, 0);
    pub const RANDOM: (u32, u32) = (1, 0);
    pub const ENTRY_LO0: (u32, u32) = (2, 0);
    pub const ENTRY_LO1: (u32, u32) = (3, 0);
    pub const CONTEXT: (u32, u32) = (4, 0);
    pub const USER_LOCAL: (u32, u32) = (4, 2);
    pub const PAGE_MASK: (u32, u32) = (5, 0);
    pub const WIRED: (u32, u32) = (6, 0);
    pub const HWRENA: (u32, u32) = (7, 0);
    pub const BAD_VADDR: (u32, u32) = (8, 0);
    pub const COUNT: (u32, u32) = (9, 0);
    pub const ENTRY_HI: (u32, u32) = (10, 0);
    pub const COMPARE: (u32, u32) = (11, 0);
    pub const STATUS: (u32, u32) = (12, 0);
    pub const CAUSE: (u32, u32) = (13, 0);
    pub const EPC: (u32, u32) = (14, 0);
    pub const PRID: (u32, u32) = (15, 0);
    pub const EBASE: (u32, u32) = (15, 1);
    pub const CONFIG: (u32, u32) = (16, 0);
    pub const CONFIG1: (u32, u32) = (16, 1);
    pub const CONFIG3: (u32, u32) = (16, 3);
    pub const XCONTEXT: (u32, u32) = (20, 0);
    pub const ERROR_EPC: (u32, u32) = (30, 0);
}

/// Status's bits.
pub mod status {
    /// Interrupts on.
    pub const IE: u64 = 1 << 0;
    /// In an exception: kernel mode, interrupts off, EPC kept.
    pub const EXL: u64 = 1 << 1;
    /// In an error (reset, NMI): as EXL, and xuseg's low 2 GiB is
    /// physical memory, unmapped and uncached.
    pub const ERL: u64 = 1 << 2;
    /// The mode outside EXL and ERL: 0 kernel, 2 user.
    pub const KSU_MASK: u64 = 3 << 3;
    pub const KSU_USER: u64 = 2 << 3;
    /// 64-bit addresses for user, supervisor and kernel mode (the
    /// x-segments, and the XTLB refill for their misses).
    pub const UX: u64 = 1 << 5;
    pub const SX: u64 = 1 << 6;
    pub const KX: u64 = 1 << 7;
    /// The interrupt mask: IM0-IM7, one per Cause.IP line.
    pub const IM_SHIFT: u32 = 8;
    pub const IM_MASK: u64 = 0xFF << 8;
    /// Exception vectors in the boot ROM (reset leaves it set).
    pub const BEV: u64 = 1 << 22;
    /// 32 64-bit FP registers (n64 needs it).
    pub const FR: u64 = 1 << 26;
    /// Coprocessor 1 (the FPU) usable.
    pub const CU1: u64 = 1 << 29;

    /// The kernel's Status: kernel mode, 64-bit everywhere, interrupts
    /// off, no lines let in yet, the FPU off (the kernel is soft-float;
    /// a program's first FP instruction turns it on for its thread).
    pub const KERNEL: u64 = UX | SX | KX | FR;

    /// Whether the mode before the exception was user mode.
    pub const fn from_user(status: u64) -> bool {
        status & KSU_MASK == KSU_USER
    }
}

/// Cause's parts.
pub mod cause {
    /// The exception's code (ExcCode, bits 6-2).
    pub const fn code(cause: u64) -> u64 {
        (cause >> 2) & 0x1F
    }
    /// The interrupts pending (IP7-IP0, bits 15-8).
    pub const fn pending(cause: u64) -> u64 {
        (cause >> 8) & 0xFF
    }
    /// Which coprocessor a "coprocessor unusable" was for (CE, 29-28).
    pub const fn coprocessor(cause: u64) -> u64 {
        (cause >> 28) & 3
    }
    /// Whether the exception was in a delay slot (bit 31; a 32-bit
    /// register, read sign-extended).
    pub const fn in_delay_slot(cause: u64) -> bool {
        cause & (1 << 31) != 0
    }
}

/// Interrupt lines (Status.IM, Cause.IP), by bit of `cause::pending`.
pub mod interrupt {
    /// IP0, IP1: software.
    pub const SOFTWARE: u64 = 3;
    /// IP2: Malta's i8259 pair (through the GT-64120).
    pub const I8259: u64 = 1 << 2;
    /// IP2 on loongson3-virt (k173-8): its LIOINTC, every input routed
    /// there.
    pub const LIOINTC: u64 = 1 << 2;
    /// IP6 on loongson3-virt: the core's IPI status word.
    pub const IPI: u64 = 1 << 6;
    /// IP7: the CP0 timer (Count reached Compare).
    pub const TIMER: u64 = 1 << 7;
}

/// Exception codes (Cause.ExcCode).
pub mod code {
    pub const INTERRUPT: u64 = 0;
    /// A store to a page whose entry lacks D ("TLB modified").
    pub const TLB_MODIFIED: u64 = 1;
    /// A load or fetch (TLBL), a store (TLBS) through an entry that is
    /// not valid. (A miss with no entry at all is the XTLB refill's,
    /// entry.rs, which fills an invalid pair for an unmapped address -
    /// so a fault always arrives here as one of these.)
    pub const TLB_LOAD: u64 = 2;
    pub const TLB_STORE: u64 = 3;
    /// An address that is not the mode's to use, or misaligned (AdEL,
    /// AdES).
    pub const ADDRESS_LOAD: u64 = 4;
    pub const ADDRESS_STORE: u64 = 5;
    pub const BUS_FETCH: u64 = 6;
    pub const BUS_DATA: u64 = 7;
    pub const SYSCALL: u64 = 8;
    pub const BREAK: u64 = 9;
    pub const RESERVED_INSTRUCTION: u64 = 10;
    pub const COPROCESSOR_UNUSABLE: u64 = 11;
    pub const OVERFLOW: u64 = 12;
    pub const TRAP: u64 = 13;
    pub const FLOATING_POINT: u64 = 15;

    /// What an exception code is called, for a report.
    pub const fn name(code: u64) -> &'static str {
        match code {
            INTERRUPT => "interrupt",
            TLB_MODIFIED => "write to a read-only page",
            TLB_LOAD => "page fault (load or fetch)",
            TLB_STORE => "page fault (store)",
            ADDRESS_LOAD => "address error (load or fetch)",
            ADDRESS_STORE => "address error (store)",
            BUS_FETCH => "bus error (fetch)",
            BUS_DATA => "bus error (data)",
            SYSCALL => "system call",
            BREAK => "breakpoint",
            RESERVED_INSTRUCTION => "reserved instruction",
            COPROCESSOR_UNUSABLE => "coprocessor unusable",
            OVERFLOW => "arithmetic overflow",
            TRAP => "trap",
            FLOATING_POINT => "floating-point exception",
            _ => "exception",
        }
    }

    /// Whether a fault is one the page tables might answer: no page, or
    /// a store to a page not (yet) writable.
    pub const fn is_page_fault(code: u64) -> bool {
        matches!(code, TLB_MODIFIED | TLB_LOAD | TLB_STORE)
    }

    /// Whether it was a write.
    pub const fn is_write(code: u64) -> bool {
        matches!(code, TLB_MODIFIED | TLB_STORE)
    }

    /// The signal a program gets for it.
    pub const fn signal(code: u64) -> u64 {
        match code {
            TLB_MODIFIED | TLB_LOAD | TLB_STORE => abi::signal::SIGSEGV,
            // A kernel address from user mode is AdEL/AdES too, as is a
            // misaligned access: SIGSEGV, as Linux gives for the first;
            // misalignment would be SIGBUS, but the two are one code.
            ADDRESS_LOAD | ADDRESS_STORE => abi::signal::SIGSEGV,
            BUS_FETCH | BUS_DATA => abi::signal::SIGBUS,
            BREAK | TRAP => abi::signal::SIGTRAP,
            OVERFLOW | FLOATING_POINT => abi::signal::SIGFPE,
            _ => abi::signal::SIGILL,
        }
    }
}

/// A page-table leaf as paging.rs writes it for MIPS (`Format::Mips`),
/// and what the XTLB refill (arch/mips64/entry.rs) makes of it.
///
/// The leaf is laid out so that one shift gives EntryLo: the physical
/// address in bits 47-12 (as on every other CPU), and EntryLo's own
/// low six bits - G, V, D, C - in bits 11-6, so that `leaf >> 6` puts
/// the page frame number at bit 6 and those bits at 5-0. The kernel's
/// own bits are 5-0, which the shift drops: PRESENT (bit 0, as on every
/// CPU here), BIG, OWNED, USER, NO_EXECUTE.
pub mod leaf {
    /// The kernel's: the entry is in use (any level).
    pub const PRESENT: u64 = 1 << 0;
    /// The kernel's: a 2 MiB page above the last level.
    pub const BIG: u64 = 1 << 1;
    /// The kernel's: the frame belongs to the address space.
    pub const OWNED: u64 = 1 << 2;
    /// The kernel's: a program's page. MIPS has no per-page privilege -
    /// user mode reaches xuseg only, the kernel everything - so it is
    /// kept for reading back, not enforced.
    pub const USER: u64 = 1 << 3;
    /// The kernel's: not executable. Kept, not enforced: EntryLo's XI
    /// needs Config3.RXI, which the cores here lack.
    pub const NO_EXECUTE: u64 = 1 << 4;
    /// EntryLo's, shifted up by six: G (global), V (valid), D (dirty:
    /// writes allowed), C (the cache mode, three bits).
    pub const GLOBAL: u64 = 1 << 6;
    pub const VALID: u64 = 1 << 7;
    pub const DIRTY: u64 = 1 << 8;
    pub const CACHE_SHIFT: u32 = 9;
    pub const CACHE_MASK: u64 = 7 << 9;
    /// The cache modes: 2 uncached (devices), 3 cacheable write-back,
    /// 7 uncached accelerated (write-combining, a framebuffer; on cores
    /// without it, uncached).
    pub const UNCACHED: u64 = 2 << 9;
    pub const CACHED: u64 = 3 << 9;
    pub const ACCELERATED: u64 = 7 << 9;
    /// The physical address.
    pub const ADDRESS_MASK: u64 = 0x0000_FFFF_FFFF_F000;

    /// EntryLo for a 4 KiB leaf (0 for an empty one: not valid).
    pub const fn entry_lo(leaf: u64) -> u64 {
        if leaf & PRESENT == 0 {
            return 0;
        }
        (leaf & (ADDRESS_MASK | 0xFC0)) >> 6
    }

    /// EntryLo0 and EntryLo1 for `address` inside the 2 MiB page `big`:
    /// the even and odd 4 KiB pages of the pair it is in. (The TLB here
    /// holds 4 KiB pairs - PageMask 0 - so a big page is filled a pair
    /// at a time.)
    pub const fn big_pair(big: u64, address: u64) -> (u64, u64) {
        let flags = big & 0xFC0;
        let even = (big & ADDRESS_MASK & !0x1F_FFFF) + (address & 0x1F_E000);
        let lo0 = (even | flags) >> 6;
        (lo0, lo0 + (0x1000 >> 6))
    }
}

/// The primary instruction cache's geometry, from Config1 (CP0 16,
/// select 1): IL (bits 21-19) the line, 2 << IL bytes, 0 for no cache;
/// IS (24-22) the sets a way, 64 << IS (7: 32); IA (18-16) the ways,
/// IA + 1. None without an instruction cache. What an index operation
/// must step over to reach every set of every way (ports-64-jit-1:
/// `mmu::instruction_cache_dropped`, through `index_addresses`).
pub const fn instruction_cache(config1: u32) -> Option<CacheGeometry> {
    let il = (config1 >> 19) & 7;
    if il == 0 {
        return None;
    }
    let line = 2u64 << il;
    let is = (config1 >> 22) & 7;
    let sets = if is == 7 { 32 } else { 64u64 << is };
    let ways = ((config1 >> 16) & 7) as u64 + 1;
    Some(CacheGeometry { line, sets, ways })
}

/// A cache's line in bytes, its sets a way and its ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheGeometry {
    pub line: u64,
    pub sets: u64,
    pub ways: u64,
}

impl CacheGeometry {
    pub const fn size(self) -> u64 {
        self.line * self.sets * self.ways
    }
}

/// Whether PRId (CP0 15) names a Loongson-3 (Loongson64: legacy company
/// 0, implementation 0x61, 0x63 or 0xC0 - Linux's PRID_IMP_LOONGSON_64R,
/// 64C and 64G), whose index cache operations take the way from the
/// address's lowest bits, not from above the way's size.
pub const fn is_loongson64(prid: u32) -> bool {
    let (company, implementation) = ((prid >> 16) & 0xFF, (prid >> 8) & 0xFF);
    company == 0 && matches!(implementation, 0x61 | 0x63 | 0xC0)
}

/// The addresses, from `base`, an index operation is given to reach
/// every set of every way once (ports-64-jit-1, from review). The
/// release 2 rule: the way is the index's next bits above the set, so
/// the whole cache is one run of lines. Loongson-3's (Linux's c-r4k.c,
/// `waybit = 0`): each set's address with the way in its lowest bits -
/// the run above reached way 0 only there.
pub fn index_addresses(cache: CacheGeometry, base: u64, loongson: bool) -> impl Iterator<Item = u64> {
    let way_size = cache.line * cache.sets;
    let (ways, way_step, way_span) = if loongson { (cache.ways, 1, way_size) } else { (1, 0, cache.size()) };
    (0..ways).flat_map(move |way| (0..way_span / cache.line).map(move |n| base + n * cache.line + way * way_step))
}

/// How many spurious kernel faults in a row (traps.rs): `last` the one
/// before as (address, EPC, tick) and `run` its count, `this` the new
/// one. The same address and EPC within a tick of the last adds one;
/// anything else starts a run of one.
pub const fn spurious_run(last: (u64, u64, u64), run: u64, this: (u64, u64, u64)) -> u64 {
    if last.0 == this.0 && last.1 == this.1 && this.2.wrapping_sub(last.2) <= 1 {
        run.saturating_add(1)
    } else {
        1
    }
}

/// EntryHi's region bits (R, 63-62) for an address: 0 xuseg, 3 xkseg -
/// which root the refill walks.
pub const fn is_kernel_mapped(address: u64) -> bool {
    address >> 62 == 3
}

/// The number of bits each of the four levels takes, and where: as on
/// x86_64's four levels (47-39, 38-30, 29-21, 20-12). xkseg's tree
/// takes the same 48 low bits, so the kernel's heap at
/// 0xC000_C000_0000_0000 lands where the other CPUs' at
/// 0xFFFF_C000_0000_0000 does.
pub const fn index(address: u64, level: u32) -> u64 {
    (address >> (12 + 9 * (level - 1))) & 0x1FF
}

/// The memory QEMU's Malta has below 256 MiB: a3 at the kernel's entry
/// (hw/mips/malta.c, `write_bootloader`: "a3 = RAM size", the low
/// part), capped at 256 MiB - above that the board's I/O begins
/// (0x1000_0000), and memory beyond it is elsewhere ("ememsize").
pub const fn low_memory(a3: u64) -> u64 {
    const LOW_MAX: u64 = 256 << 20;
    let size = a3 & 0xFFFF_FFFF;
    if size > LOW_MAX { LOW_MAX } else { size }
}

/// A pointer in the boot code's argument table (YAMON's convention, as
/// QEMU's Malta writes it at 0x2000: 32-bit ckseg0 addresses), as a
/// 64-bit address - if it is one into the low memory: sign-extended,
/// in ckseg0, below 256 MiB of it. The command line (`-append`) is
/// argv[1], the word just before envp (k173-4).
pub const fn boot_pointer(word: u32) -> Option<u64> {
    let address = word as i32 as i64 as u64;
    if address >= KERNEL_WINDOW && address < KERNEL_WINDOW + (256 << 20) { Some(address) } else { None }
}

/// Malta's ISA I/O space, through the GT-64120 (QEMU's bootloader sets
/// its window there): an ISA port's physical address.
pub const ISA_IO: u64 = 0x1800_0000;

/// Malta's 16550 (the PIIX4's first serial port, ISA 0x3f8).
pub const UART: u64 = ISA_IO + 0x3F8;

/// Malta's FPGA "software reset" register: 0x42 written resets the
/// board (QEMU's `malta_fpga`, `SOFTRES`) - and with `-no-reboot`, ends
/// QEMU. Malta has no "off" that QEMU honours without firmware having
/// set up the PIIX4's power management, so off is a reset there.
pub const SOFTWARE_RESET: u64 = 0x1F00_0500;
pub const RESET_VALUE: u32 = 0x42;

/// The i8254 timer chip, for measuring Count's rate: its input clock,
/// and its ports.
pub const PIT_HZ: u64 = 1_193_182;
pub const PIT_CHANNEL0: u64 = 0x40;
pub const PIT_COMMAND: u64 = 0x43;

/// Count's rate from a measurement: `counted` Count ticks while the PIT
/// counted down `pit_ticks`. Rounded to the nearest kHz: the
/// measurement is good to a few parts in ten thousand, and a rate that
/// is a round number is easier to recognise in a report.
pub const fn count_hz(counted: u64, pit_ticks: u64) -> u64 {
    if pit_ticks == 0 {
        return 0;
    }
    let hz = (counted as u128 * PIT_HZ as u128 / pit_ticks as u128) as u64;
    (hz + 500) / 1000 * 1000
}

/// Compare for one interrupt `ticks` from `now`: Count and Compare are
/// 32 bits, so the low half of the sum; at least a few hundred ticks
/// ahead, so that the write does not land after Count has passed it
/// (the interrupt would then wait 2^32 ticks).
pub const fn compare_after(now: u64, ticks: u64) -> u32 {
    let ticks = if ticks < 256 { 256 } else if ticks > 0x7FFF_FFFF { 0x7FFF_FFFF } else { ticks };
    now.wrapping_add(ticks) as u32
}

/// Whether Count (`count`) has already passed `compare`, so that the
/// interrupt would come only after a whole turn: the two within half a
/// turn of each other, and Compare not ahead (k173-8). Equal is passed:
/// the match may have been missed in the very write.
pub const fn compare_passed(compare: u32, count: u32) -> bool {
    (compare.wrapping_sub(count) as i32) <= 0
}

/// A 64-bit count from the 32-bit Count register: `last` the previous
/// 64-bit value (from this CPU), `count` what Count says now. Correct
/// while it is read at least once per 2^32 ticks (21 s at 200 MHz) -
/// the tick does, HZ times a second.
pub const fn extend_count(last: u64, count: u32) -> u64 {
    let low = last as u32;
    let high = last & !0xFFFF_FFFF;
    if count >= low { high | count as u64 } else { (high + (1 << 32)) | count as u64 }
}

/// The instructions the kernel emulates for programs on cores without
/// them: `rdhwr $rt, $29` (UserLocal, the thread pointer: Config3.ULRI
/// clear on the cores here). The register it writes, if `word` is one.
pub const fn rdhwr_user_local(word: u32) -> Option<u32> {
    // SPECIAL3 (0x1f), rs 0, rd 29, function RDHWR (0x3b); rt free.
    if word & 0xFFE0_FFFF == 0x7C00_E83B {
        Some((word >> 16) & 0x1F)
    } else {
        None
    }
}

/// The second board, QEMU's `loongson3-virt` (k173-8): SMP, a PCI
/// Express host, LEFI's tables.
pub mod loongson;

/// The kernel's number for a CPU, kept in CP0 Context's PTEBase field
/// (bits 63-23, which software owns: the CPU writes only BadVPN2 below
/// them), as Linux's MIPS SMP keeps it there - not EBase.CPUNum, which on
/// loongson3-virt is not 0 for the boot CPU (k173-8: QEMU makes its CPUs
/// last first). Set at each CPU's first instruction.
pub const CPU_NUMBER_SHIFT: u32 = 23;

/// Context's value for CPU `number`.
pub const fn context_for(number: u64) -> u64 {
    number << CPU_NUMBER_SHIFT
}

/// The CPU number in a Context value.
pub const fn cpu_number(context: u64) -> u64 {
    context >> CPU_NUMBER_SHIFT
}

/// Malta's interrupt controllers (k173-4): the PIIX4's i8259 pair, the
/// PC's, its output on the CPU's line IP2 (`interrupt::I8259`). The
/// kernel reaches the ports through the ISA window, uncached. What
/// is to be written and read is decided here, where the host tests
/// see it; arch/mips64/i8259.rs only does the port accesses.
pub mod i8259 {
    pub const MASTER_COMMAND: u64 = 0x20;
    pub const MASTER_DATA: u64 = 0x21;
    pub const SLAVE_COMMAND: u64 = 0xA0;
    pub const SLAVE_DATA: u64 = 0xA1;
    /// The master's input the slave's output is wired to.
    pub const CASCADE: u8 = 2;
    /// Lines in all, the slave's after the master's.
    pub const LINES: u8 = 16;
    /// OCW3's poll command: the next read of the command port answers
    /// the highest line asking (bit 7 set, the line in 2-0), and takes
    /// it as acknowledged - as the CPU's INTA cycle would on a PC. So
    /// no vector, and no GT-64120 acknowledge cycle, is needed.
    pub const POLL: u8 = 0x0C;
    /// OCW2's non-specific end of interrupt.
    pub const END_OF_INTERRUPT: u8 = 0x20;

    /// The setting-up writes, in order: ICW1 (edge, cascade, ICW4
    /// follows), ICW2 (vectors: unused when polled, the PC's 0x20 and
    /// 0x28 all the same), ICW3 (the slave on master line 2, and its
    /// identity 2), ICW4 (8086 mode, normal end of interrupt); then
    /// every line masked but the cascade.
    pub const fn setup() -> [(u64, u8); 10] {
        [
            (MASTER_COMMAND, 0x11),
            (SLAVE_COMMAND, 0x11),
            (MASTER_DATA, 0x20),
            (SLAVE_DATA, 0x28),
            (MASTER_DATA, 1 << CASCADE),
            (SLAVE_DATA, CASCADE),
            (MASTER_DATA, 0x01),
            (SLAVE_DATA, 0x01),
            (MASTER_DATA, mask_bytes(ALL_MASKED).0),
            (SLAVE_DATA, mask_bytes(ALL_MASKED).1),
        ]
    }

    /// Every line masked: the 16 mask bits, master's low.
    pub const ALL_MASKED: u16 = 0xFFFF;

    /// The two mask registers' values for the 16 bits `mask`: the
    /// cascade always open on the master - a slave line's own bit
    /// masks it.
    pub const fn mask_bytes(mask: u16) -> (u8, u8) {
        ((mask as u8) & !(1 << CASCADE), (mask >> 8) as u8)
    }

    /// `mask` with line `line` masked (`on` false) or let through.
    pub const fn with_line(mask: u16, line: u8, on: bool) -> u16 {
        let bit = 1u16 << (line & 15);
        if on { mask & !bit } else { mask | bit }
    }

    /// Whether `line` is one a device may be given: a line of the pair,
    /// not the cascade, not the timer's (IRQ 0, which the kernel
    /// measures Count with and never lets in) - and so never 0, which
    /// interrupts.rs reserves for "no wired source".
    pub const fn is_device_line(line: u32) -> bool {
        line > 0 && line < LINES as u32 && line != CASCADE as u32
    }

    /// What a poll read: the line asking, if one is.
    pub const fn polled(byte: u8) -> Option<u8> {
        if byte & 0x80 != 0 { Some(byte & 7) } else { None }
    }

    /// The end-of-interrupt writes for `line`, in order: the slave's
    /// first for one of its lines, then the master's (the cascade's
    /// acknowledgement). The second is None for a master line.
    pub const fn end_of(line: u8) -> [Option<u64>; 2] {
        if line >= 8 { [Some(SLAVE_COMMAND), Some(MASTER_COMMAND)] } else { [Some(MASTER_COMMAND), None] }
    }
}

/// Malta's PCI pins (k173-6): the four PCI interrupt lines, PIRQA-D,
/// reach the i8259 pair through the PIIX4's routing registers, and the
/// board wires each slot's pins to them (`pirq`). Linux and YAMON route
/// A and B to IRQ 10, C and D to 11; the kernel does the same, and makes
/// those two lines level-triggered in the ELCR - a PCI pin is a level,
/// shared, and an edge would be lost while another device holds it up.
pub mod piix4 {
    /// The PIIX4's ISA bridge, bus 0's device 10, function 0; its four
    /// routing registers (PIRQRC[A:D]), each an IRQ in bits 3-0 and
    /// bit 7 set to route nothing.
    pub const DEVICE: u8 = 10;
    pub const PIRQ_ROUTE: u8 = 0x60;
    pub const NOT_ROUTED: u8 = 0x80;
    /// The IRQ each of PIRQA-D is routed to.
    pub const ROUTE: [u8; 4] = [10, 10, 11, 11];
    /// The two edge/level control registers (the master's, the slave's):
    /// a set bit makes that IRQ level-triggered.
    pub const ELCR_MASTER: u64 = 0x4D0;
    pub const ELCR_SLAVE: u64 = 0x4D1;

    /// Which PIRQ (0-3: A-D) `pin` (1-4: INTA#-INTD#) of bus 0's `slot`
    /// is wired to, as Malta's board does it: the PIIX4's USB (slot 10)
    /// to D, the on-board Ethernet (11) to B, the audio (12) to C; the
    /// four PCI slots (18-21) rotated, a slot's INTA# on its own PIRQ;
    /// anything else straight through. None for no pin.
    pub const fn pirq(slot: u8, pin: u8) -> Option<u8> {
        if pin == 0 || pin > 4 {
            return None;
        }
        Some(match slot {
            10 => 3,
            11 => 1,
            12 => 2,
            18..=21 => (slot - 18 + pin - 1) & 3,
            _ => pin - 1,
        })
    }

    /// The IRQ `slot`'s `pin` arrives on, once routed.
    pub const fn irq(slot: u8, pin: u8) -> Option<u8> {
        match pirq(slot, pin) {
            Some(pirq) => Some(ROUTE[pirq as usize]),
            None => None,
        }
    }

    /// The ELCR pair with ROUTE's lines level-triggered as well as what
    /// `master` and `slave` had: (master's byte, slave's byte).
    pub const fn elcr(master: u8, slave: u8) -> (u8, u8) {
        let mut bits = (master as u16) | (slave as u16) << 8;
        let mut i = 0;
        while i < ROUTE.len() {
            bits |= 1 << ROUTE[i];
            i += 1;
        }
        (bits as u8, (bits >> 8) as u8)
    }
}

/// Malta's PCI bus (k173-5): the GT-64120 system controller is its host
/// bridge. Configuration cycles through its two registers, as a PC's
/// 0xCF8/0xCFC; its windows put the bus's ports and memory in the CPU's
/// physical addresses. QEMU's boot code (`write_bootloader`, as YAMON
/// would) moves its registers to 0x1BE0_0000 and opens the port window
/// at ISA_IO - the PIIX4's ISA ports are the bus's - but leaves the
/// memory window shut: the kernel opens it (`MEMORY_DECODE`).
pub mod gt64120 {
    use crate::pci::Address;

    /// The registers, where the boot code left them (physical).
    pub const REGISTERS: u64 = 0x1BE0_0000;
    /// The configuration address and data registers.
    pub const CONFIG_ADDRESS: u64 = 0xCF8;
    pub const CONFIG_DATA: u64 = 0xCFC;
    /// PCI_0 Memory 0's low and high decode registers: the window's first
    /// and last 2 MiB, as CPU address bits 35-21.
    pub const MEMORY_LOW: u64 = 0x058;
    pub const MEMORY_HIGH: u64 = 0x060;
    /// The memory window: 128 MiB at 0x1000_0000, the bus's addresses the
    /// CPU's (YAMON's choice, and Linux's for Malta).
    pub const MEMORY_START: u64 = 0x1000_0000;
    pub const MEMORY_SIZE: u64 = 0x0800_0000;
    /// The ports: the bus's port 0 at the CPU's ISA_IO, 64 KiB of them.
    pub const PORT_ZERO: u64 = super::ISA_IO;
    pub const PORTS_END: u64 = 0x1_0000;
    /// The ports given to BARs: from 0x2000, a page of them each - below
    /// are the PC's legacy ones and the PIIX4's SMBus (0x1100); from
    /// 0xA000 its ACPI events (0xAFE0), both where QEMU's PIIX4 puts
    /// them.
    pub const FIRST_PORT: u64 = 0x2000;
    pub const LAST_PORT: u64 = 0xA000;
    /// The devices on the bus that are the board's own: the GT-64120
    /// itself (0) and the PIIX4 (10, its ISA bridge, IDE, USB and power
    /// functions) - the kernel's, behind init's back: the serial port,
    /// the interrupt controller and the timer are the PIIX4's.
    pub const BOARD_DEVICES: [u8; 2] = [0, 10];

    /// The configuration address register's value for `offset` of
    /// `address`'s space: enable, bus, device, function, the word.
    pub const fn config_address(address: Address, offset: u8) -> u32 {
        0x8000_0000 | (address.bus as u32) << 16 | ((address.device & 0x1F) as u32) << 11 | ((address.function & 7) as u32) << 8 | (offset & 0xFC) as u32
    }

    /// The decode registers' values for a window `start..start + size`:
    /// its first and last 2 MiB.
    pub const fn decode(start: u64, size: u64) -> (u32, u32) {
        ((start >> 21) as u32, ((start + size - 1) >> 21) as u32)
    }

    /// A configuration word with `width` bytes (1 or 2) at `offset`'s
    /// lanes replaced by `value`: the data register takes only words, so
    /// a narrow write is the word read, merged, and written (k173-6).
    pub const fn merge(word: u32, offset: u8, width: u8, value: u32) -> u32 {
        let shift = (offset & (4 - width)) as u32 * 8;
        let mask = if width == 1 { 0xFF } else { 0xFFFF };
        (word & !(mask << shift)) | (value & mask) << shift
    }

    /// Whether `device` on bus 0 is the board's own.
    pub fn is_board_device(device: u8) -> bool {
        BOARD_DEVICES.contains(&device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_segments_are_the_architectures() {
        assert_eq!(KERNEL_WINDOW + TEXT_OFFSET, 0xFFFF_FFFF_8020_0000);
        assert_eq!(UNCACHED_WINDOW - KERNEL_WINDOW, WINDOW_SIZE);
        // xkphys: bits 63-62 = 2, the cache mode in 61-59 (3).
        assert_eq!(CACHED_PHYSICAL >> 62, 2);
        assert_eq!((CACHED_PHYSICAL >> 59) & 7, 3);
        assert_eq!((UNCACHED_PHYSICAL >> 62, (UNCACHED_PHYSICAL >> 59) & 7), (2, 2), "xkphys, uncached");
        assert!(is_kernel_mapped(KERNEL_MAPPED) && is_kernel_mapped(0xC000_C000_0000_0000));
        assert!(!is_kernel_mapped(0x7FFF_FFFF_0000) && !is_kernel_mapped(CACHED_PHYSICAL));
        // ckseg0 is not xkseg: it never reaches the refill.
        assert!(is_kernel_mapped(KERNEL_WINDOW), "ckseg0 has R = 3 too; entry.rs never sees it, the CPU does not translate it");
    }

    #[test]
    fn the_kernel_half_has_the_other_cpus_indices() {
        // The heap: 0xFFFF_C000_0000_0000 on x86_64, 0xC000_C000_0000_0000 here.
        assert_eq!(index(0xC000_C000_0000_0000, 4), index(0xFFFF_C000_0000_0000, 4));
        assert_eq!(index(0xC000_C000_0000_0000, 4), 0x180);
        assert_eq!(index(0x0000_7FFF_FFFF_0000, 4), 0xFF, "the user stack's top: the low half");
        assert_eq!(index(0x40_0000, 2), 2);
        assert_eq!(index(0x40_3000, 1), 3);
    }

    #[test]
    fn a_narrow_configuration_write_is_a_word_merged() {
        let word = 0x8080_8080;
        assert_eq!(gt64120::merge(word, 0x60, 1, 10), 0x8080_800A);
        assert_eq!(gt64120::merge(word, 0x61, 1, 10), 0x8080_0A80);
        assert_eq!(gt64120::merge(word, 0x63, 1, 0x1FF), 0xFF80_8080, "a byte's value: its low eight bits");
        assert_eq!(gt64120::merge(word, 0x60, 1, 0x1FF), 0x8080_80FF, "nothing of the value past its width reaches the next lane");
        assert_eq!(gt64120::merge(word, 0x04, 2, 0x1_0001), 0x8080_0001);
        assert_eq!(gt64120::merge(word, 0x04, 2, 0x0547), 0x8080_0547);
        assert_eq!(gt64120::merge(word, 0x06, 2, 0xFFFF), 0xFFFF_8080);
        assert_eq!(gt64120::merge(word, 0x07, 2, 0x1234), 0x1234_8080, "a half-word at its even lanes");
        assert_eq!(gt64120::merge(0, 0x3D, 1, 1), 0x0000_0100);
    }

    #[test]
    fn the_pci_pins_are_routed() {
        // QEMU's malta_pci_slot_get_pirq, and the board's.
        assert_eq!(piix4::pirq(19, 1), Some(1), "slot 19 (00:13.0), the test's disk: INTA# on PIRQB");
        assert_eq!(piix4::pirq(18, 1), Some(0));
        assert_eq!(piix4::pirq(18, 4), Some(3));
        assert_eq!(piix4::pirq(21, 1), Some(3));
        assert_eq!(piix4::pirq(21, 2), Some(0), "rotated past D back to A");
        assert_eq!(piix4::pirq(10, 4), Some(3));
        assert_eq!(piix4::pirq(11, 1), Some(1));
        assert_eq!(piix4::pirq(12, 1), Some(2));
        assert_eq!(piix4::pirq(5, 3), Some(2), "straight through");
        assert_eq!(piix4::pirq(19, 0), None);
        assert_eq!(piix4::pirq(19, 5), None);
        assert_eq!(piix4::irq(19, 1), Some(10));
        assert_eq!(piix4::irq(18, 3), Some(11));
        assert_eq!(piix4::irq(20, 2), Some(11), "slot 20's INTB#: PIRQD");
        assert_eq!(piix4::irq(19, 0), None);
        for irq in piix4::ROUTE {
            assert!(i8259::is_device_line(u32::from(irq)) && irq >= 8, "on the slave, a device line");
        }
        // IRQ 10 and 11 are the slave's bits 2 and 3; the master's left.
        assert_eq!(piix4::elcr(0, 0), (0, 0x0C));
        assert_eq!(piix4::elcr(0x20, 0x01), (0x20, 0x0D));
    }

    #[test]
    fn status_and_cause_are_read() {
        assert!(status::from_user(status::KSU_USER | status::EXL));
        assert!(!status::from_user(status::KERNEL));
        assert_eq!(status::KERNEL & (status::IE | status::EXL | status::ERL | status::BEV | status::CU1), 0);
        let cause = 0xFFFF_FFFF_8000_8000u64 | code::TLB_STORE << 2;
        assert_eq!(cause::code(cause), code::TLB_STORE);
        assert_eq!(cause::pending(cause), interrupt::TIMER);
        assert!(cause::in_delay_slot(cause));
        assert!(!cause::in_delay_slot(code::SYSCALL << 2));
        assert_eq!(cause::coprocessor(1 << 28 | code::COPROCESSOR_UNUSABLE << 2), 1);
    }

    #[test]
    fn exception_codes_are_named_and_signalled() {
        assert!(code::is_page_fault(code::TLB_MODIFIED) && code::is_write(code::TLB_MODIFIED));
        assert!(code::is_page_fault(code::TLB_LOAD) && !code::is_write(code::TLB_LOAD));
        assert!(!code::is_page_fault(code::ADDRESS_LOAD));
        assert_eq!(code::signal(code::TLB_STORE), abi::signal::SIGSEGV);
        assert_eq!(code::signal(code::BREAK), abi::signal::SIGTRAP);
        assert_eq!(code::signal(code::RESERVED_INSTRUCTION), abi::signal::SIGILL);
        assert_eq!(code::signal(code::BUS_DATA), abi::signal::SIGBUS);
        assert_eq!(code::name(code::SYSCALL), "system call");
    }

    #[test]
    fn a_leaf_shifted_is_entry_lo() {
        // 0x1234_5000, valid, dirty, cached, global: EntryLo has the
        // frame number (0x12345) at bit 6, C 3 at 5-3, D, V, G.
        let leaf = 0x1234_5000 | leaf::PRESENT | leaf::GLOBAL | leaf::VALID | leaf::DIRTY | leaf::CACHED | leaf::OWNED | leaf::NO_EXECUTE;
        assert_eq!(leaf::entry_lo(leaf), 0x12345 << 6 | 3 << 3 | 1 << 2 | 1 << 1 | 1);
        // The kernel's own bits never reach the TLB.
        assert_eq!(leaf::entry_lo(0x1000 | leaf::PRESENT | leaf::USER | leaf::BIG | leaf::OWNED) & 0x3F, 0);
        // Empty: nothing valid.
        assert_eq!(leaf::entry_lo(0), 0);
        assert_eq!(leaf::entry_lo(0x1000 | leaf::VALID), 0, "not PRESENT: empty, whatever else is in it");
    }

    #[test]
    fn a_big_page_is_filled_a_pair_at_a_time() {
        let big = 0x4000_0000 | leaf::PRESENT | leaf::BIG | leaf::VALID | leaf::DIRTY | leaf::CACHED | leaf::GLOBAL;
        let (even, odd) = leaf::big_pair(big, 0xC000_C000_0023_5678);
        assert_eq!(even, 0x40034 << 6 | 3 << 3 | 0b111, "the pair's even page, BIG and PRESENT gone");
        assert_eq!(odd, 0x40035 << 6 | 3 << 3 | 0b111);
        let (even, _) = leaf::big_pair(big, 0x1F_F000);
        assert_eq!(even >> 6, 0x401FE, "the last pair of the big page");
    }

    #[test]
    fn maltas_memory_is_its_low_part() {
        assert_eq!(low_memory(0x1000_0000), 256 << 20);
        assert_eq!(low_memory(0x0800_0000), 128 << 20);
        assert_eq!(low_memory(0x8000_0000), 256 << 20, "more than 256 MiB: the rest is not below the I/O");
        assert_eq!(low_memory(0xFFFF_FFFF_0800_0000), 128 << 20, "a3 sign-extended by the 32-bit bootloader");
    }

    #[test]
    fn counts_rate_is_measured_against_the_pit() {
        // 50 ms of the PIT (59659 ticks) and 5,000,000 counts: 100 MHz.
        assert_eq!(count_hz(5_000_000, 59_659), 100_000_000);
        assert_eq!(count_hz(1, 0), 0);
        assert_eq!(count_hz(10_000_000, 59_659), 200_000_000);
        // To the nearest kHz, not down: 1_000_700 Count ticks in one
        // second of the PIT's is 1_001_000 Hz; 1_000_400 is 1_000_000.
        assert_eq!(count_hz(1_000_700, PIT_HZ), 1_001_000);
        assert_eq!(count_hz(1_000_400, PIT_HZ), 1_000_000);
    }

    #[test]
    fn compare_is_set_ahead_and_wraps() {
        assert_eq!(compare_after(1000, 500), 1500);
        assert_eq!(compare_after(0xFFFF_FFF0, 0x200), 0x1F0, "past the 32-bit top");
        assert_eq!(compare_after(1000, 1), 1256, "never too close");
        assert_eq!(compare_after(0, u64::MAX), 0x7FFF_FFFF, "never half a turn or more");
    }

    #[test]
    fn a_compare_count_has_passed_is_known() {
        assert!(!compare_passed(1500, 1000));
        assert!(compare_passed(1000, 1500), "Count went past while the write waited");
        assert!(compare_passed(1000, 1000));
        assert!(!compare_passed(0x10, 0xFFFF_FFF0), "ahead, past the 32-bit top");
        assert!(compare_passed(0xFFFF_FFF0, 0x10), "behind, Count wrapped");
        assert!(!compare_passed(compare_after(5, 0x7FFF_FFFF), 5), "the farthest compare_after sets is still ahead");
    }

    #[test]
    fn the_count_is_extended_to_64_bits() {
        assert_eq!(extend_count(0, 5), 5);
        assert_eq!(extend_count(0x1_0000_0010, 0x20), 0x1_0000_0020);
        assert_eq!(extend_count(0x1_FFFF_FFF0, 0x10), 0x2_0000_0010, "Count wrapped");
        assert_eq!(extend_count(0x1_0000_0010, 0x10), 0x1_0000_0010, "no time passed");
    }

    #[test]
    fn rdhwr_of_user_local_is_known() {
        // rdhwr $3, $29: what n64 code reads its thread pointer with.
        assert_eq!(rdhwr_user_local(0x7C03_E83B), Some(3));
        assert_eq!(rdhwr_user_local(0x7C04_E83B), Some(4));
        assert_eq!(rdhwr_user_local(0x7C03_103B), None, "rdhwr $3, $2: the counter, not UserLocal");
        assert_eq!(rdhwr_user_local(0), None);
    }

    #[test]
    fn the_cpus_number_is_in_contexts_software_bits() {
        assert_eq!(context_for(3), 3 << 23);
        assert_eq!(cpu_number(context_for(5) | 0x7F_FFF0), 5, "BadVPN2, the CPU's half, does not change it");
        assert_eq!(cpu_number(context_for(255)), 255);
        assert_eq!(cpu_number(0), 0);
    }

    /// Config1's instruction cache (ports-64-jit-1): Loongson-3A's 64 KiB,
    /// four ways of 512 sets of 32-byte lines (IS 3, IL 4, IA 3); IS 7
    /// is 32 sets; IL 0 is no cache, whatever the rest says.
    #[test]
    fn config1_gives_the_instruction_cache() {
        let geometry = |config1| instruction_cache(config1).map(|cache| (cache.line, cache.size()));
        assert_eq!(geometry(3 << 22 | 4 << 19 | 3 << 16), Some((32, 64 << 10)));
        assert_eq!(geometry(7 << 22 | 1 << 19), Some((4, 4 * 32)), "IS 7: 32 sets; IA 0: one way");
        assert_eq!(geometry(5 << 22 | 2 << 16), None, "IL 0: no instruction cache");
        assert_eq!(geometry(0xFFFF_FFFF & !(7 << 19)), None);
        assert_eq!(geometry(2 << 22 | 5 << 19 | 1 << 16 | 0x8000_0000), Some((64, 64 * 256 * 2)), "the bits around are not read");
        assert_eq!(instruction_cache(3 << 22 | 4 << 19 | 3 << 16), Some(CacheGeometry { line: 32, sets: 512, ways: 4 }));
    }

    /// ports-64-jit-1 (from review): a run of spurious faults grows only
    /// at the same address and EPC, a tick apart at most.
    #[test]
    fn spurious_faults_counted_in_a_row() {
        let mut run = 0;
        let mut last = (0, 0, 0);
        for tick in [5, 5, 6, 6, 7, 8, 8, 9] {
            run = spurious_run(last, run, (0xC000_0000_1000, 0x8000_2000, tick));
            last = (0xC000_0000_1000, 0x8000_2000, tick);
        }
        assert_eq!(run, 8);
        assert_eq!(spurious_run(last, run, (0xC000_0000_2000, 0x8000_2000, 9)), 1, "another address");
        assert_eq!(spurious_run(last, run, (0xC000_0000_1000, 0x8000_2004, 9)), 1, "another instruction");
        assert_eq!(spurious_run(last, run, (0xC000_0000_1000, 0x8000_2000, 11)), 1, "two ticks later");
        assert_eq!(spurious_run((0, 0, 0), 0, (0, 0, 0)), 1, "the first is a run of one");
        assert_eq!(spurious_run(last, u64::MAX, last), u64::MAX);
    }

    /// ports-64-jit-1 (from review): every set of every way once - the
    /// release 2 way bits above the set, Loongson-3's in the lowest bits.
    #[test]
    fn index_operations_reach_every_way() {
        use alloc::vec::Vec;
        let cache = CacheGeometry { line: 32, sets: 4, ways: 4 };
        let r2: Vec<u64> = index_addresses(cache, 0x1000, false).collect();
        assert_eq!(r2.len(), 16);
        assert_eq!((r2[0], r2[4], r2[15]), (0x1000, 0x1000 + 4 * 32, 0x1000 + 15 * 32), "way n from n times the way's size");
        let loongson: Vec<u64> = index_addresses(cache, 0x1000, true).collect();
        assert_eq!(loongson.len(), 16);
        for way in 0..4 {
            for set in 0..4 {
                assert!(loongson.contains(&(0x1000 + set * 32 + way)), "Loongson-3: set {set} of way {way}");
            }
        }
        assert!(loongson.iter().all(|&at| at < 0x1000 + 4 * 32), "never past one way's size");
        assert!(is_loongson64(0x6305), "QEMU's Loongson-3A1000");
        assert!(is_loongson64(0x6308) && is_loongson64(0xC001) && is_loongson64(0x6100));
        assert!(!is_loongson64(0x0001_8000), "a MIPS 4Kc: company 1");
        assert!(!is_loongson64(0x0001_9300), "a 24K");
    }

    #[test]
    fn boot_pointers_are_ckseg0_ones() {
        assert_eq!(boot_pointer(0x8000_2010), Some(0xFFFF_FFFF_8000_2010));
        assert_eq!(boot_pointer(0x8FFF_FFFF), Some(0xFFFF_FFFF_8FFF_FFFF));
        assert_eq!(boot_pointer(0x9000_0000), None, "past 256 MiB");
        assert_eq!(boot_pointer(0x0000_2010), None, "a physical address, not ckseg0");
        assert_eq!(boot_pointer(0x7FFF_FFFF), None);
        assert_eq!(boot_pointer(0xA000_2010), None, "ckseg1");
    }

    #[test]
    fn the_i8259_pair_is_set_up_as_a_pcs() {
        use super::i8259::*;
        let writes = setup();
        assert_eq!(writes[0], (MASTER_COMMAND, 0x11));
        assert_eq!(writes[1], (SLAVE_COMMAND, 0x11));
        assert_eq!(writes[4], (MASTER_DATA, 0x04), "the slave on master line 2");
        assert_eq!(writes[5], (SLAVE_DATA, 0x02), "the slave's identity");
        assert_eq!(writes[6], (MASTER_DATA, 0x01));
        assert_eq!(writes[8], (MASTER_DATA, 0xFB), "all masked but the cascade");
        assert_eq!(writes[9], (SLAVE_DATA, 0xFF));
    }

    #[test]
    fn i8259_lines_are_masked_and_let_through() {
        use super::i8259::*;
        let mask = with_line(ALL_MASKED, 4, true);
        assert_eq!(mask, 0xFFEF);
        assert_eq!(mask_bytes(mask), (0xEB, 0xFF));
        assert_eq!(with_line(mask, 4, false), ALL_MASKED);
        let slave = with_line(ALL_MASKED, 12, true);
        assert_eq!(mask_bytes(slave), (0xFB, 0xEF), "a slave line: the slave's bit, the cascade open");
        assert_eq!(mask_bytes(0), (0, 0));
        assert_eq!(with_line(0, 3, true), 0, "on twice is on");
    }

    #[test]
    fn i8259_polls_and_ends_are_read() {
        use super::i8259::*;
        assert_eq!(polled(0x84), Some(4));
        assert_eq!(polled(0x87), Some(7));
        assert_eq!(polled(0xFC), Some(4), "bits 6-3 are not the line's");
        assert_eq!(polled(0x04), None, "nothing asking");
        assert_eq!(polled(0x00), None);
        assert_eq!(end_of(4), [Some(MASTER_COMMAND), None]);
        assert_eq!(end_of(7), [Some(MASTER_COMMAND), None]);
        assert_eq!(end_of(8), [Some(SLAVE_COMMAND), Some(MASTER_COMMAND)]);
        assert!(is_device_line(4) && is_device_line(1) && is_device_line(15) && is_device_line(3));
        assert!(!is_device_line(0) && !is_device_line(2) && !is_device_line(16));
    }

    #[test]
    fn the_pci_bus_is_reached_through_the_gt64120() {
        use super::gt64120::*;
        use crate::pci::Address;
        let piix4_ide = Address { bus: 0, device: 10, function: 1 };
        assert_eq!(config_address(piix4_ide, 0x10), 0x8000_5110);
        assert_eq!(config_address(piix4_ide, 0x13), 0x8000_5110, "the word, not the byte");
        assert_eq!(config_address(Address { bus: 2, device: 31, function: 7 }, 0xFC), 0x8002_FFFC);
        assert_eq!(config_address(Address { bus: 0, device: 0x2A, function: 0 }, 0), 0x8000_5000, "a device number is five bits: 0x2a is 10");
        assert_eq!(decode(MEMORY_START, MEMORY_SIZE), (0x80, 0xBF), "YAMON's window: 0x1000_0000 to 0x17FF_FFFF");
        assert_eq!(decode(0x1800_0000, 0x20_0000), (0xC0, 0xC0), "one 2 MiB step");
        assert!(MEMORY_START + MEMORY_SIZE <= PORT_ZERO, "the memory window ends where the ports begin");
        assert!(FIRST_PORT > 0x1100 && LAST_PORT <= 0xAFE0 && FIRST_PORT.is_multiple_of(0x1000) && LAST_PORT.is_multiple_of(0x1000));
        assert!(is_board_device(0) && is_board_device(10) && !is_board_device(11) && !is_board_device(19));
    }
}
