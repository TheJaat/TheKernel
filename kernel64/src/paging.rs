//! Page tables: the map from virtual to physical addresses.
//!
//! x86_64 and AArch64 walk the same kind of tree - four levels, 512
//! entries each, nine bits of the address per level - and differ only
//! in what the bits of one entry mean. So there is one implementation,
//! and a `Format` that says how to write an entry and how to read one
//! back, and the tree's shape (K162): how many levels (`levels`) and
//! how many bits of the address each takes (`index_bits`). x86_64 with
//! LA57 has five; RISC-V's Sv39, Sv48 and Sv57 three, four and five;
//! LoongArch64's four (K170), walked by the kernel's own TLB refill.
//! Callers ask for what they want in the kernel's own terms (`Flags`:
//! writable, user, no-execute...) and never see a CPU's bits, nor walk
//! a table themselves: everything else in the kernel goes through
//! `PageTables`' methods - map, unmap, translate, split - which is what
//! a CPU whose tables are not a tree (a hashed table) would implement
//! instead.
//!
//! The description below uses x86_64's names for the four levels it
//! has without LA57; AArch64 calls them level 0 (the root) to level 3.
//! In the code, level 1 is always the last (4 KiB pages), level 2 the
//! one with 2 MiB pages, and the root is level `levels`.
//!
//! A virtual address is split into four 9-bit indices and a 12-bit
//! offset. Each index selects one of 512 entries in a table one 4 KiB
//! page long; each entry points at the next table down:
//!
//!   bits 47-39  PML4 index  -> a PDPT
//!   bits 38-30  PDPT index  -> a PD      (or a 1 GiB page, if HUGE)
//!   bits 29-21  PD   index  -> a PT      (or a 2 MiB page, if HUGE)
//!   bits 20-12  PT   index  -> a 4 KiB page
//!   bits 11-0   offset within the page
//!
//! CR3 holds the physical address of the PML4. The tables hold physical
//! addresses too - the CPU walks them without translation - so the
//! kernel, which can only use virtual addresses, has to reach each table
//! through some mapping of physical memory. That is `offset`: table at
//! physical `p` is read at virtual `p + offset`. While the bootloader's
//! identity map is in use the offset is 0; afterwards it is the start of
//! the kernel's direct map.
//!
//! This module is pure logic over memory - it never loads CR3 or flushes
//! the TLB. That is the arch layer's job, and it is what lets the host
//! tests run this against a Vec standing in for physical RAM.

use core::fmt;
use core::ops::{BitOr, BitOrAssign};

use crate::memory::addr::{PhysAddr, VirtAddr, BIG_PAGE_SIZE, PAGE_SIZE};
use crate::memory::frame::FrameAllocator;

/// What a mapping allows, and how it is to be treated.
///
/// These are the kernel's own terms. The numbers happen to be the bits
/// of an x86_64 entry, which is where this code began, so on x86_64
/// writing an entry is a copy; `Format` turns them into AArch64's bits,
/// several of which have the opposite sense. The comments give the
/// x86_64 meaning.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Flags(u64);

impl Flags {
    pub const NONE: Flags = Flags(0);
    /// The entry is valid. Without it the CPU ignores every other bit.
    pub const PRESENT: Flags = Flags(1 << 0);
    /// Writes allowed. In ring 0 this is only enforced with CR0.WP set.
    pub const WRITABLE: Flags = Flags(1 << 1);
    /// Ring 3 may use it. Must be set at every level of the walk.
    pub const USER: Flags = Flags(1 << 2);
    /// PWT: writes go straight to memory instead of staying in the cache.
    /// Alone, on x86, write-combining (the kernel's PAT entry 1): for the
    /// framebuffer. With NO_CACHE: uncached, for device registers.
    pub const WRITE_THROUGH: Flags = Flags(1 << 3);
    /// PCD: no caching at all. With WRITE_THROUGH, the default PAT makes
    /// this "uncacheable" - what device registers need: every read must
    /// reach the device, and every write must leave the CPU, in order.
    pub const NO_CACHE: Flags = Flags(1 << 4);
    /// In a PDPT or PD entry: this is the page itself, not a table.
    pub const HUGE: Flags = Flags(1 << 7);
    /// Survives a CR3 reload in the TLB: for kernel mappings, which every
    /// address space shares. Needs CR4.PGE.
    pub const GLOBAL: Flags = Flags(1 << 8);
    /// Instruction fetches fault. Needs EFER.NXE - without it this bit is
    /// reserved and setting it faults on every access.
    pub const NO_EXECUTE: Flags = Flags(1 << 63);
    /// Ignored by the CPU (bits 9-11 are the OS's to use). Marks a leaf
    /// whose frame belongs to the address space: tearing the space down
    /// frees it. A mapping of someone else's memory - a device, shared
    /// memory - is left without it, and its frame survives.
    pub const OWNED: Flags = Flags(1 << 9);

    pub const fn bits(self) -> u64 {
        self.0
    }
    pub const fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn without(self, other: Flags) -> Flags {
        Flags(self.0 & !other.0)
    }
}

impl BitOr for Flags {
    type Output = Flags;
    fn bitor(self, other: Flags) -> Flags {
        Flags(self.0 | other.0)
    }
}

impl BitOrAssign for Flags {
    fn bitor_assign(&mut self, other: Flags) {
        self.0 |= other.0;
    }
}

impl fmt::Debug for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = [
            (Flags::PRESENT, "P"),
            (Flags::WRITABLE, "W"),
            (Flags::USER, "U"),
            (Flags::WRITE_THROUGH, "PWT"),
            (Flags::NO_CACHE, "PCD"),
            (Flags::HUGE, "H"),
            (Flags::GLOBAL, "G"),
            (Flags::OWNED, "OWN"),
            (Flags::NO_EXECUTE, "NX"),
        ];
        let mut first = true;
        for (flag, name) in names {
            if self.contains(flag) {
                if !first {
                    f.write_str("|")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        if first {
            f.write_str("-")?;
        }
        Ok(())
    }
}

/// The physical address in a table entry: bits 12-51.
const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;
/// Everything in an entry that is not the address.
const FLAG_MASK: u64 = !ADDRESS_MASK;

/// The bits of an AArch64 entry ("descriptor"). The manual's names are
/// in brackets.
mod a64 {
    /// The entry is in use.
    pub const VALID: u64 = 1 << 0;
    /// Set: a pointer to the next table - or, at the last level, a
    /// page. Clear, above the last level: a block, the page itself.
    /// (So "this is a big page" is a bit being *clear*, where x86 sets
    /// one.)
    pub const TABLE_OR_PAGE: u64 = 1 << 1;
    /// Which kind of memory, as an index into the MAIR register
    /// [AttrIndx]: 0 ordinary, 1 a device, 2 ordinary but not cached.
    pub const KIND_DEVICE: u64 = 1 << 2;
    pub const KIND_UNCACHED: u64 = 2 << 2;
    pub const KIND_MASK: u64 = 0b111 << 2;
    /// Programs may use it [AP[1]].
    pub const USER: u64 = 1 << 6;
    /// Nobody may write to it [AP[2]] - the opposite sense from x86's
    /// "writable".
    pub const READ_ONLY: u64 = 1 << 7;
    /// Other CPUs may have it in their caches [SH = inner shareable].
    pub const SHARED: u64 = 0b11 << 8;
    /// "Has been used" [AF]. Clear, the first use faults; set at once
    /// here, since nothing asks which pages are used.
    pub const ACCESSED: u64 = 1 << 10;
    /// Belongs to one address space only [nG] - again the opposite
    /// sense from x86's "global".
    pub const NOT_GLOBAL: u64 = 1 << 11;
    /// The kernel may not execute it [PXN]; programs may not [UXN].
    /// Two bits where x86 has one.
    pub const NO_KERNEL_EXECUTE: u64 = 1 << 53;
    pub const NO_USER_EXECUTE: u64 = 1 << 54;
    /// Ignored by the CPU (bits 55-58 are the OS's): see `Flags::OWNED`.
    pub const OWNED: u64 = 1 << 55;
    /// The physical address: bits 12-47.
    /// Bits 12 to 47, less those inside a page: with 16 or 64 KiB pages
    /// (K205) the low ones are not part of the address (with 64 KiB and
    /// 52-bit addresses, bits 12-15 hold bits 48-51 - not used here).
    pub const ADDRESS_MASK: u64 = 0x0000_FFFF_FFFF_F000 & !(super::PAGE_SIZE - 1);
}

/// Whether RISC-V entries may say what kind of memory a page is (the
/// Svpbmt extension, K169). On unless the kernel finds its CPU lacks it
/// (`set_riscv_memory_kinds`).
static RV_MEMORY_KINDS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Says whether this RISC-V CPU has Svpbmt. Once, before the kernel's
/// own tables are made.
pub fn set_riscv_memory_kinds(on: bool) {
    RV_MEMORY_KINDS.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Whether x86's entries can say "not executable" (EFER.NXE: the CPU
/// has NX). On unless the kernel finds its CPU lacks it - then every
/// page a program may read it may also run, and no entry can be held to
/// W^X (`Format::user_writable_and_executable`).
static X86_NO_EXECUTE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Says whether this PC's CPU has NX. Once, before any program's tables
/// are made.
pub fn set_x86_no_execute(on: bool) {
    X86_NO_EXECUTE.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// The bits of a RISC-V entry (the privileged manual's names, Sv39,
/// Sv48 and Sv57 alike).
mod rv {
    /// The entry is in use [V].
    pub const VALID: u64 = 1 << 0;
    /// Reads, writes, execution allowed [R, W, X]. All three clear: a
    /// pointer to the next table; any set: a page (at any level).
    pub const READ: u64 = 1 << 1;
    pub const WRITE: u64 = 1 << 2;
    pub const EXECUTE: u64 = 1 << 3;
    /// Programs may use it [U] - and then the kernel may not run it.
    pub const USER: u64 = 1 << 4;
    /// In every address space [G].
    pub const GLOBAL: u64 = 1 << 5;
    /// Used, and written [A, D]: set at once, since nothing asks; a CPU
    /// that faults on them clear then never does.
    pub const ACCESSED: u64 = 1 << 6;
    pub const DIRTY: u64 = 1 << 7;
    /// Ignored by the CPU (bits 8-9 are the OS's): see `Flags::OWNED`.
    pub const OWNED: u64 = 1 << 8;
    /// The physical page number: bits 10-53, the address shifted by 2.
    pub const PPN_SHIFT: u32 = 10;
    pub const PPN_MASK: u64 = (1 << 44) - 1;
    /// What kind of memory [PBMT, Svpbmt]: 1 not cached, 2 a device.
    pub const KIND_UNCACHED: u64 = 1 << 61;
    pub const KIND_DEVICE: u64 = 2 << 61;
    pub const KIND_MASK: u64 = 3 << 61;
}

/// The bits of a LoongArch64 entry (K170). A leaf is what the TLB
/// takes (TLBELO0/1, the manual's names in brackets), so the TLB refill
/// (arch/loongarch64/entry.rs) copies it with the kernel's own bits
/// (7 to 11, which the TLB does not use) cleared. The tree's other
/// entries are the kernel's own design, since its refill walks them, not
/// the CPU's `lddir`: a table entry is the next table's address with
/// VALID set; a 2 MiB page above the last level has BIG set.
mod la {
    /// The entry is in use [V].
    pub const VALID: u64 = 1 << 0;
    /// Writes allowed [D, "dirty"]: a write to a page without it raises
    /// "page modified", which the kernel treats as a write to a
    /// read-only page.
    pub const WRITABLE: u64 = 1 << 1;
    /// Who may use it [PLV]: 3, programs too (with RPLV clear, the kernel
    /// as well); 0, the kernel only.
    pub const USER: u64 = 3 << 2;
    /// What kind of memory [MAT]: 0 strongly-ordered uncached (a
    /// device), 1 coherent cached, 2 weakly-ordered uncached.
    pub const KIND_DEVICE: u64 = 0 << 4;
    pub const KIND_CACHED: u64 = 1 << 4;
    pub const KIND_UNCACHED: u64 = 2 << 4;
    pub const KIND_MASK: u64 = 3 << 4;
    /// In every address space [G] (the place of a 4 KiB entry's G).
    pub const GLOBAL: u64 = 1 << 6;
    /// The kernel's own: a 2 MiB page above the last level. (The CPU's
    /// `lddir` would call this bit HUGE; the refill here reads it.)
    pub const BIG: u64 = 1 << 7;
    /// Ignored by the TLB (cleared by the refill): see `Flags::OWNED`.
    pub const OWNED: u64 = 1 << 8;
    /// The physical address: bits 12-47 (QEMU's PALEN is 48).
    pub const ADDRESS_MASK: u64 = 0x0000_FFFF_FFFF_F000;
    /// Not executable [NX].
    pub const NO_EXECUTE: u64 = 1 << 62;
}

/// Whether this x86 CPU has 1 GiB pages (CPUID 0x80000001, EDX bit 26,
/// "Page1GB"): set by the arch code before the kernel's own tables are
/// made (`set_x86_giant_pages`). Off until then, and off on a CPU
/// without them, where such an entry's bit 7 at that level is reserved
/// and the walk faults.
static X86_GIANT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Says whether this x86 CPU has 1 GiB pages (K91). Once, before the
/// kernel's own tables are made.
pub fn set_x86_giant_pages(on: bool) {
    X86_GIANT.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Whether `Format::native()` is five levels (K205).
static FIVE_LEVELS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Which CPU's entries to write, and the shape of its tree (K162).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Four levels of 512.
    X86_64,
    /// x86_64 with five-level paging (LA57): one more level above,
    /// 57 bits of address; the same entries.
    X86_64La57,
    /// Four levels of 512, with TTBR1 for the kernel's half.
    AArch64,
    /// RISC-V with three, four and five levels of 512.
    Sv39,
    Sv48,
    Sv57,
    /// LoongArch64 (K170): four levels of 512, with a second root
    /// register (PGDH) for the kernel's half, as AArch64's TTBR1.
    LoongArch,
}

impl Format {
    /// The format of the CPU this is compiled for. (The host tests are
    /// compiled for a PC and ask for the others by name.)
    pub const NATIVE: Format = if cfg!(target_arch = "aarch64") {
        Format::AArch64
    } else if cfg!(target_arch = "riscv64") {
        // Sv48 (K169): the same 48-bit halves as x86's four levels.
        Format::Sv48
    } else if cfg!(target_arch = "loongarch64") {
        Format::LoongArch
    } else {
        Format::X86_64
    };

    /// The format every new tree is made in: `NATIVE`, or x86_64's five
    /// levels once `use_five_levels` was called (K205) - the loader
    /// switched LA57 on, and the CPU walks every root as five levels.
    pub fn native() -> Format {
        if FIVE_LEVELS.load(core::sync::atomic::Ordering::Relaxed) && Format::NATIVE == Format::X86_64 {
            Format::X86_64La57
        } else {
            Format::NATIVE
        }
    }

    /// From now on `native()` is five levels. Called once, at boot, when
    /// the CPU was found walking five, before any tree is made.
    pub fn use_five_levels() {
        FIVE_LEVELS.store(true, core::sync::atomic::Ordering::Relaxed);
    }

    /// How many levels the tree has: the root is level `levels()`, the
    /// last (pages) level 1. As many as the address's bits above the page
    /// need, `index_bits` each: on AArch64 with 48-bit addresses 4 with
    /// 4 KiB pages (12 + 4 x 9), 4 with 16 KiB (14 + 3 x 11, and a root of
    /// 2 entries) and 3 with 64 KiB (16 + 2 x 13, and a root of 64) - K205.
    pub const fn levels(self) -> u32 {
        let above = self.va_bits() - PAGE_SIZE.trailing_zeros();
        above.div_ceil(self.index_bits())
    }

    /// How many bits of virtual address the tree translates: 48 on
    /// x86_64 and AArch64, 57 with LA57, 39, 48 and 57 for RISC-V's Sv39,
    /// Sv48, Sv57.
    pub const fn va_bits(self) -> u32 {
        match self {
            Format::Sv39 => 39,
            Format::X86_64 | Format::AArch64 | Format::Sv48 | Format::LoongArch => 48,
            Format::X86_64La57 | Format::Sv57 => 57,
        }
    }

    /// How many bits of the address each level takes: a table is one
    /// page of 8-byte entries, so 9 with 4 KiB pages (512 entries) - every
    /// CPU here - and on AArch64 11 with 16 KiB, 13 with 64 KiB (K205).
    pub const fn index_bits(self) -> u32 {
        match self {
            Format::AArch64 => PAGE_SIZE.trailing_zeros() - 3,
            _ => 9,
        }
    }

    /// The entries in one table.
    pub const fn entries(self) -> usize {
        1 << self.index_bits()
    }

    /// The bytes one entry at `level` covers: a page at level 1, 2 MiB
    /// at level 2, 1 GiB at level 3 ...
    pub const fn covers(self, level: u32) -> u64 {
        PAGE_SIZE << (self.index_bits() * (level - 1))
    }

    /// The entry at `level` for `virt`. The root takes only the bits
    /// left below `va_bits` - fewer than a full table's when the levels
    /// do not divide the address evenly (AArch64's 16 and 64 KiB pages):
    /// the bits above are the sign, not an index.
    pub const fn index(self, virt: VirtAddr, level: u32) -> usize {
        let shift = PAGE_SIZE.trailing_zeros() + self.index_bits() * (level - 1);
        let left = self.va_bits() - shift;
        let bits = if left < self.index_bits() { left } else { self.index_bits() };
        ((virt.as_u64() >> shift) as usize) & ((1usize << bits) - 1)
    }

    /// Whether a page may be a level-3 entry itself (`PageSize::Size1G`,
    /// K91): a 1 GiB page with 4 KiB pages.
    ///   - x86_64: if the CPU says so (`set_x86_giant_pages`).
    ///   - AArch64: a level-1 block (the manual's numbering), with 4 KiB
    ///     pages only; with 16 or 64 KiB a block there needs 52-bit
    ///     addresses (FEAT_LPA/LPA2), and would be 64 GiB or 4 TiB.
    ///   - RISC-V: any level may be a leaf (a "gigapage"), Sv39 to Sv57.
    ///   - LoongArch: no. Its tree is walked by the kernel's own TLB
    ///     refill (arch/loongarch64/entry.rs), which knows a big page at
    ///     level 2 only.
    pub fn giant_pages(self) -> bool {
        match self {
            Format::X86_64 | Format::X86_64La57 => X86_GIANT.load(core::sync::atomic::Ordering::Relaxed),
            Format::AArch64 => PAGE_SIZE == 4096,
            Format::Sv39 | Format::Sv48 | Format::Sv57 => true,
            Format::LoongArch => false,
        }
    }

    /// The root's entries for the kernel's half: its upper half.
    fn kernel_slots(self) -> core::ops::Range<usize> {
        self.entries() / 2..self.entries()
    }

    /// Whether every address space has the kernel's half in its own
    /// root. Not on AArch64 nor LoongArch: a second root register holds
    /// the kernel's (TTBR1, PGDH).
    fn shares_kernel_root(self) -> bool {
        !matches!(self, Format::AArch64 | Format::LoongArch)
    }

    fn is_x86(self) -> bool {
        matches!(self, Format::X86_64 | Format::X86_64La57)
    }

    /// Whether the entry is in use. Bit 0 on all.
    fn is_present(self, entry: u64) -> bool {
        entry & 1 != 0
    }

    /// Whether a present entry above the last level points at a table
    /// (rather than being a big page itself).
    fn is_table(self, entry: u64) -> bool {
        match self {
            Format::X86_64 | Format::X86_64La57 => entry & Flags::HUGE.bits() == 0,
            Format::AArch64 => entry & a64::TABLE_OR_PAGE != 0,
            Format::Sv39 | Format::Sv48 | Format::Sv57 => entry & (rv::READ | rv::WRITE | rv::EXECUTE) == 0,
            Format::LoongArch => entry & la::BIG == 0,
        }
    }

    /// The physical address in an entry that points at a table or a
    /// 4 KiB page.
    fn address(self, entry: u64) -> u64 {
        match self {
            Format::X86_64 | Format::X86_64La57 => entry & ADDRESS_MASK,
            Format::AArch64 => entry & a64::ADDRESS_MASK,
            Format::Sv39 | Format::Sv48 | Format::Sv57 => ((entry >> rv::PPN_SHIFT) & rv::PPN_MASK) << 12,
            Format::LoongArch => entry & la::ADDRESS_MASK,
        }
    }

    /// An entry that points at the table in `frame`.
    ///
    /// Intermediate entries are permissive - writable, executable - and
    /// the leaf decides. The CPU takes the most restrictive combination
    /// along the walk, so this restricts nothing.
    fn table_entry(self, frame: PhysAddr, user: bool) -> u64 {
        match self {
            Format::X86_64 | Format::X86_64La57 => {
                let mut flags = Flags::PRESENT | Flags::WRITABLE;
                if user {
                    flags |= Flags::USER;
                }
                frame.as_u64() | flags.bits()
            }
            // An AArch64 table entry restricts nothing unless asked to.
            Format::AArch64 => frame.as_u64() | a64::VALID | a64::TABLE_OR_PAGE,
            // Nor a RISC-V one: R, W, X clear say "a table", and U must
            // be clear above the leaf.
            Format::Sv39 | Format::Sv48 | Format::Sv57 => (frame.as_u64() >> 12) << rv::PPN_SHIFT | rv::VALID,
            // The kernel's refill reads it: the address, and VALID.
            Format::LoongArch => frame.as_u64() | la::VALID,
        }
    }

    /// Whether the leaf `entry` lets a program both write and run its
    /// page (jit-1): W^X, which no map path may produce (`map`, `split`
    /// refuse it). Read from the CPU's own bits for each format, not from
    /// `Flags`. The kernel's own pages are not asked about: a program
    /// can reach none of them.
    pub fn user_writable_and_executable(self, entry: u64) -> bool {
        match self {
            Format::X86_64 | Format::X86_64La57 => {
                // Without NX no entry can say "not executable".
                let nx = X86_NO_EXECUTE.load(core::sync::atomic::Ordering::Relaxed);
                let user_writable = Flags::USER.bits() | Flags::WRITABLE.bits();
                nx && entry & user_writable == user_writable && entry & Flags::NO_EXECUTE.bits() == 0
            }
            Format::AArch64 => entry & a64::USER != 0 && entry & a64::READ_ONLY == 0 && entry & a64::NO_USER_EXECUTE == 0,
            Format::Sv39 | Format::Sv48 | Format::Sv57 => {
                let all = rv::USER | rv::WRITE | rv::EXECUTE;
                entry & all == all
            }
            Format::LoongArch => entry & la::USER == la::USER && entry & la::WRITABLE != 0 && entry & la::NO_EXECUTE == 0,
        }
    }

    /// An existing table entry, changed so that a user mapping below it
    /// works. x86 needs USER at every level, not just the leaf; AArch64
    /// and RISC-V look only at the leaf.
    fn table_entry_for_user(self, entry: u64) -> u64 {
        if self.is_x86() { entry | Flags::USER.bits() } else { entry }
    }

    /// The entry that maps a page of `size` at `phys` with `flags`.
    fn leaf_entry(self, phys: PhysAddr, size: PageSize, flags: Flags) -> u64 {
        match self {
            Format::X86_64 | Format::X86_64La57 => {
                let huge = match size {
                    PageSize::Size2M | PageSize::Size1G => Flags::HUGE,
                    PageSize::Size4K => Flags::NONE,
                };
                // HUGE means "PAT" in a 4 KiB entry; never let a caller set it there.
                let flags = (flags.without(Flags::HUGE) | Flags::PRESENT | huge).bits();
                phys.as_u64() | (flags & FLAG_MASK)
            }
            Format::AArch64 => {
                let user = flags.contains(Flags::USER);
                let mut entry = phys.as_u64() | a64::VALID | a64::ACCESSED;
                if size == PageSize::Size4K {
                    entry |= a64::TABLE_OR_PAGE;
                }
                if user {
                    entry |= a64::USER;
                }
                if !flags.contains(Flags::WRITABLE) {
                    entry |= a64::READ_ONLY;
                }
                if !flags.contains(Flags::GLOBAL) {
                    entry |= a64::NOT_GLOBAL;
                }
                // What x86 says with two cache bits: uncached is a
                // device; write-through alone is memory that must not
                // sit in the cache (a framebuffer).
                entry |= if flags.contains(Flags::NO_CACHE) {
                    a64::KIND_DEVICE
                } else if flags.contains(Flags::WRITE_THROUGH) {
                    a64::KIND_UNCACHED | a64::SHARED
                } else {
                    a64::SHARED
                };
                // Execution is allowed to at most one side: a page the
                // kernel may run is never runnable by programs, and the
                // kernel never runs a program's page.
                entry |= if flags.contains(Flags::NO_EXECUTE) {
                    a64::NO_KERNEL_EXECUTE | a64::NO_USER_EXECUTE
                } else if user {
                    a64::NO_KERNEL_EXECUTE
                } else {
                    a64::NO_USER_EXECUTE
                };
                if flags.contains(Flags::OWNED) {
                    entry |= a64::OWNED;
                }
                entry
            }
            Format::Sv39 | Format::Sv48 | Format::Sv57 => {
                // Every page may be read; R set also says "a page", at
                // any level, so a 2 MiB one needs nothing more.
                let mut entry = (phys.as_u64() >> 12) << rv::PPN_SHIFT | rv::VALID | rv::READ | rv::ACCESSED;
                if flags.contains(Flags::WRITABLE) {
                    entry |= rv::WRITE | rv::DIRTY;
                }
                if !flags.contains(Flags::NO_EXECUTE) {
                    entry |= rv::EXECUTE;
                }
                if flags.contains(Flags::USER) {
                    entry |= rv::USER;
                }
                if flags.contains(Flags::GLOBAL) {
                    entry |= rv::GLOBAL;
                }
                if flags.contains(Flags::OWNED) {
                    entry |= rv::OWNED;
                }
                entry |= if !RV_MEMORY_KINDS.load(core::sync::atomic::Ordering::Relaxed) {
                    // No Svpbmt: the bits are reserved, and a CPU faults
                    // on an entry with them set. The machine then says
                    // by address what is a device (its PMAs).
                    0
                } else if flags.contains(Flags::NO_CACHE) {
                    rv::KIND_DEVICE
                } else if flags.contains(Flags::WRITE_THROUGH) {
                    rv::KIND_UNCACHED
                } else {
                    0
                };
                entry
            }
            Format::LoongArch => {
                let mut entry = phys.as_u64() | la::VALID;
                // (Never a 1 GiB page: `giant_pages`.)
                if size != PageSize::Size4K {
                    entry |= la::BIG;
                }
                if flags.contains(Flags::WRITABLE) {
                    entry |= la::WRITABLE;
                }
                if flags.contains(Flags::USER) {
                    entry |= la::USER;
                }
                if flags.contains(Flags::GLOBAL) {
                    entry |= la::GLOBAL;
                }
                if flags.contains(Flags::NO_EXECUTE) {
                    entry |= la::NO_EXECUTE;
                }
                if flags.contains(Flags::OWNED) {
                    entry |= la::OWNED;
                }
                entry |= if flags.contains(Flags::NO_CACHE) {
                    la::KIND_DEVICE
                } else if flags.contains(Flags::WRITE_THROUGH) {
                    la::KIND_UNCACHED
                } else {
                    la::KIND_CACHED
                };
                entry
            }
        }
    }

    /// A leaf entry read back as `Flags`. `big` says it was found above
    /// the last level.
    fn flags(self, entry: u64, big: bool) -> Flags {
        match self {
            Format::X86_64 | Format::X86_64La57 => Flags(entry & FLAG_MASK),
            Format::AArch64 => {
                let user = entry & a64::USER != 0;
                let mut flags = Flags::PRESENT;
                if big {
                    flags |= Flags::HUGE;
                }
                if user {
                    flags |= Flags::USER;
                }
                if entry & a64::READ_ONLY == 0 {
                    flags |= Flags::WRITABLE;
                }
                if entry & a64::NOT_GLOBAL == 0 {
                    flags |= Flags::GLOBAL;
                }
                match entry & a64::KIND_MASK {
                    a64::KIND_DEVICE => flags |= Flags::NO_CACHE | Flags::WRITE_THROUGH,
                    a64::KIND_UNCACHED => flags |= Flags::WRITE_THROUGH,
                    _ => {}
                }
                // "No execute" for whoever the page is for.
                let no_execute = if user { a64::NO_USER_EXECUTE } else { a64::NO_KERNEL_EXECUTE };
                if entry & no_execute != 0 {
                    flags |= Flags::NO_EXECUTE;
                }
                if entry & a64::OWNED != 0 {
                    flags |= Flags::OWNED;
                }
                flags
            }
            Format::Sv39 | Format::Sv48 | Format::Sv57 => {
                let mut flags = Flags::PRESENT;
                for (bit, flag) in [(rv::USER, Flags::USER), (rv::WRITE, Flags::WRITABLE), (rv::GLOBAL, Flags::GLOBAL), (rv::OWNED, Flags::OWNED)] {
                    if entry & bit != 0 {
                        flags |= flag;
                    }
                }
                if big {
                    flags |= Flags::HUGE;
                }
                if entry & rv::EXECUTE == 0 {
                    flags |= Flags::NO_EXECUTE;
                }
                match entry & rv::KIND_MASK {
                    rv::KIND_DEVICE => flags |= Flags::NO_CACHE | Flags::WRITE_THROUGH,
                    rv::KIND_UNCACHED => flags |= Flags::WRITE_THROUGH,
                    _ => {}
                }
                flags
            }
            Format::LoongArch => {
                let mut flags = Flags::PRESENT;
                for (bit, flag) in [(la::WRITABLE, Flags::WRITABLE), (la::GLOBAL, Flags::GLOBAL), (la::NO_EXECUTE, Flags::NO_EXECUTE), (la::OWNED, Flags::OWNED)] {
                    if entry & bit != 0 {
                        flags |= flag;
                    }
                }
                if entry & la::USER == la::USER {
                    flags |= Flags::USER;
                }
                if big {
                    flags |= Flags::HUGE;
                }
                match entry & la::KIND_MASK {
                    la::KIND_DEVICE => flags |= Flags::NO_CACHE | Flags::WRITE_THROUGH,
                    la::KIND_UNCACHED => flags |= Flags::WRITE_THROUGH,
                    _ => {}
                }
                flags
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSize {
    Size4K,
    Size2M,
    /// A level-3 entry that is a page itself (K91): 1 GiB with 4 KiB
    /// pages. Only where `Format::giant_pages` says the CPU has them.
    Size1G,
}

impl PageSize {
    pub const fn bytes(self) -> u64 {
        match self {
            PageSize::Size4K => PAGE_SIZE,
            PageSize::Size2M => BIG,
            PageSize::Size1G => GIANT,
        }
    }

    /// The level the page's own entry is at: 1, 2 or 3.
    const fn level(self) -> u32 {
        match self {
            PageSize::Size4K => 1,
            PageSize::Size2M => 2,
            PageSize::Size1G => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// A new table was needed and there was no frame for it.
    OutOfFrames,
    /// Something is already mapped at this address.
    AlreadyMapped,
    /// A 4 KiB mapping was asked for inside an existing huge page.
    HugePageInTheWay,
    /// The virtual or physical address is not aligned to the page size.
    Misaligned,
    /// A page of a size this CPU, or this tree, cannot have: a 1 GiB one
    /// where `Format::giant_pages` says no, or one at the root's level.
    Unsupported,
    /// The page would be both writable and executable by a program
    /// (jit-1: W^X, refused for every format).
    WritableAndExecutable,
}

/// Where page-table frames come from. A trait rather than the frame
/// allocator itself so tests (and later, per-process quotas) can supply
/// their own.
pub trait FrameSource {
    fn allocate_frame(&mut self) -> Option<PhysAddr>;
    fn free_frame(&mut self, frame: PhysAddr);
}

impl FrameSource for FrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysAddr> {
        self.allocate()
    }
    fn free_frame(&mut self, frame: PhysAddr) {
        self.free(frame);
    }
}


/// What a virtual address maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    pub physical: PhysAddr,
    /// The leaf entry's flags.
    pub flags: Flags,
    /// The size of the page it lies in: 4 KiB, 2 MiB or 1 GiB.
    pub page_size: u64,
}

/// One table: `Format::entries` of them (a slice, so that the count
/// is the format's).
type Table = [u64];

/// A big page's size: 2 MiB with 4 KiB pages; 32 or 512 MiB with
/// AArch64's 16 or 64 KiB (K205). `PageSize::Size2M` is this size,
/// whatever it is: the name is the common case's.
const BIG: u64 = BIG_PAGE_SIZE;

/// What a level-3 entry covers: 1 GiB with 4 KiB pages (K91).
const GIANT: u64 = BIG * (BIG / PAGE_SIZE);

/// One address space: a PML4 and everything under it.
pub struct PageTables {
    root: PhysAddr,
    offset: u64,
    format: Format,
    /// A second root for user mode (K94, x86): the same lower half -
    /// each top-level entry made in `root` is copied here - and, of the
    /// kernel, only what entering and leaving it needs.
    shadow: Option<PhysAddr>,
}

impl PageTables {
    /// Creates an empty address space - a zeroed PML4.
    ///
    /// # Safety
    /// For every frame `frames` hands out, now and in later calls,
    /// `frame + offset` must be a writable virtual address of that frame.
    pub unsafe fn new(frames: &mut impl FrameSource, offset: u64) -> Option<PageTables> {
        // SAFETY: the caller's promise, passed on.
        unsafe { PageTables::new_in(frames, offset, Format::native()) }
    }

    /// `new`, for a named format.
    ///
    /// # Safety
    /// As for `new`.
    pub unsafe fn new_in(frames: &mut impl FrameSource, offset: u64, format: Format) -> Option<PageTables> {
        let root = frames.allocate_frame()?;
        let tables = PageTables { root, offset, format, shadow: None };
        tables.table(root).fill(0);
        Some(tables)
    }

    /// Takes over a tree that already exists - one the CPU may be
    /// using this very moment - to add to it.
    ///
    /// # Safety
    /// `root` must be the root of a well-formed tree in `format`, every
    /// table of which is at `its address + offset`; and as for `new`.
    /// Nothing else may change the tree while this value exists.
    pub unsafe fn adopt(root: PhysAddr, offset: u64, format: Format) -> PageTables {
        PageTables { root, offset, format, shadow: None }
    }

    /// A new address space for a process: an empty lower half, and the
    /// same upper half as `kernel` - the very same PDPTs, so the kernel is
    /// mapped identically everywhere and a change to the kernel's
    /// mappings below PML4 level shows up in every process at once.
    ///
    /// That only holds if `kernel` never adds a new PML4 slot later;
    /// `fill_kernel_slots` makes sure it never needs to.
    ///
    /// # Safety
    /// As for `new`.
    pub unsafe fn new_user(
        frames: &mut impl FrameSource,
        offset: u64,
        kernel: &PageTables,
    ) -> Option<PageTables> {
        // SAFETY: the caller's promise, passed on.
        let tables = unsafe { PageTables::new_in(frames, offset, kernel.format) }?;
        // On AArch64 there is nothing to share: the CPU has a second
        // root register for the upper half, and the kernel's tree
        // stays in it while this one comes and goes in the first.
        if kernel.format.shares_kernel_root() {
            let slots = kernel.format.kernel_slots();
            let source = kernel.table(kernel.root);
            let target = tables.table(tables.root);
            target[slots.clone()].copy_from_slice(&source[slots]);
        }
        Some(tables)
    }

    /// Gives these tables a root for user mode (K94): the lower half as
    /// `root` has it, kept so; the upper half `kernel_part`'s - the few
    /// pages of the kernel a program's tables must still map. False if
    /// there was no frame for it.
    pub fn add_shadow(&mut self, kernel_part: &PageTables, frames: &mut impl FrameSource) -> bool {
        let Some(frame) = frames.allocate_frame() else { return false };
        let slots = self.format.kernel_slots();
        let shadow = self.table(frame);
        let source = self.table(self.root);
        shadow[..slots.start].copy_from_slice(&source[..slots.start]);
        shadow[slots.clone()].copy_from_slice(&kernel_part.table(kernel_part.root)[slots]);
        self.shadow = Some(frame);
        true
    }

    /// The root for user mode (K94), if there is one.
    pub fn shadow(&self) -> Option<PhysAddr> {
        self.shadow
    }

    /// Gives every empty upper-half PML4 slot a (empty) PDPT, so the
    /// kernel's PML4 never changes again - which is what lets
    /// `new_user` copy it once. Costs one frame per empty slot.
    pub fn fill_kernel_slots(&mut self, frames: &mut impl FrameSource) -> Result<(), MapError> {
        if !self.format.shares_kernel_root() {
            return Ok(()); // never copied: see `new_user`
        }
        let root = self.table(self.root);
        for slot in self.format.kernel_slots() {
            self.next_table(root, slot, false, frames)?;
        }
        Ok(())
    }

    /// Frees the lower half: every page table, and every OWNED frame.
    /// The upper half belongs to the kernel and is left alone.
    pub fn destroy(self, frames: &mut impl FrameSource) {
        let root = self.table(self.root);
        for entry in &mut root[..self.format.kernel_slots().start] {
            if self.format.is_present(*entry) {
                self.free_table(PhysAddr::new(self.format.address(*entry)), self.format.levels() - 1, frames);
                *entry = 0;
            }
        }
        if let Some(shadow) = self.shadow {
            frames.free_frame(shadow);
        }
        frames.free_frame(self.root);
    }

    /// Frees the table at `frame` (at `level`: 1 = PT, 2 = PD ...), what
    /// it points to, and the owned frames below it.
    fn free_table(&self, frame: PhysAddr, level: u32, frames: &mut impl FrameSource) {
        let table = self.table(frame);
        for &entry in table.iter() {
            if !self.format.is_present(entry) {
                continue;
            }
            let leaf = level == 1 || !self.format.is_table(entry);
            if !leaf {
                self.free_table(PhysAddr::new(self.format.address(entry)), level - 1, frames);
            } else if self.format.flags(entry, level > 1).contains(Flags::OWNED) {
                // A 4 KiB frame, or a big page's 512 (K91), or a giant
                // one's (never owned so far: the direct map's).
                let size = self.format.covers(level);
                let (first, count) = (self.format.address(entry) & !(size - 1), size / PAGE_SIZE);
                for n in 0..count {
                    frames.free_frame(PhysAddr::new(first + n * PAGE_SIZE));
                }
            }
        }
        frames.free_frame(frame);
    }

    /// The physical address of the PML4 - what goes in CR3.
    pub fn root(&self) -> PhysAddr {
        self.root
    }

    /// Changes how tables are reached, after the mapping of physical
    /// memory moves (the switch from the identity map to the direct map).
    ///
    /// # Safety
    /// As for `new`, for the new offset.
    pub unsafe fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    /// The table at physical address `frame`.
    #[allow(clippy::mut_from_ref)] // the tables live outside `self`
    fn table(&self, frame: PhysAddr) -> &mut Table {
        // SAFETY: the contract of `new`/`set_offset` makes this a valid
        // address of a page table of the format's entries, aligned to a
        // page. The returned reference is only ever used within one
        // method call, with no other reference to the same table alive.
        unsafe { core::slice::from_raw_parts_mut(frame.as_u64().wrapping_add(self.offset) as *mut u64, self.format.entries()) }
    }

    /// The entry at `level` for `virt`.
    fn index(&self, virt: VirtAddr, level: u32) -> usize {
        self.format.index(virt, level)
    }

    /// The table that entry `table[i]` points to, creating it if absent.
    fn next_table(
        &self,
        table: &mut Table,
        i: usize,
        user: bool,
        frames: &mut impl FrameSource,
    ) -> Result<PhysAddr, MapError> {
        let entry = table[i];
        if self.format.is_present(entry) {
            if !self.format.is_table(entry) {
                return Err(MapError::HugePageInTheWay);
            }
            if user {
                table[i] = self.format.table_entry_for_user(entry);
            }
            return Ok(PhysAddr::new(self.format.address(entry)));
        }

        let frame = frames.allocate_frame().ok_or(MapError::OutOfFrames)?;
        self.table(frame).fill(0);
        table[i] = self.format.table_entry(frame, user);
        Ok(frame)
    }

    /// Maps the page at `virt` to the frame at `phys`.
    ///
    /// Does not flush the TLB. Mapping where nothing was mapped needs no
    /// flush on x86 (the CPU never caches "not present"), so this is only
    /// a concern for `unmap`.
    pub fn map(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        size: PageSize,
        flags: Flags,
        frames: &mut impl FrameSource,
    ) -> Result<(), MapError> {
        if !virt.is_aligned(size.bytes()) || !phys.is_aligned(size.bytes()) {
            return Err(MapError::Misaligned);
        }
        // W^X (jit-1): checked on the entry itself, before any table is
        // made for it.
        let entry = self.format.leaf_entry(phys, size, flags);
        if self.format.user_writable_and_executable(entry) {
            return Err(MapError::WritableAndExecutable);
        }
        let user = flags.contains(Flags::USER);
        // The level the page's entry is at.
        let target = size.level();

        let top = self.format.levels();
        if size == PageSize::Size1G && (!self.format.giant_pages() || target >= top) {
            return Err(MapError::Unsupported);
        }
        let root = self.table(self.root);
        let i = self.index(virt, top);
        let mut next = self.next_table(root, i, user, frames)?;
        // The root for user mode sees the same lower half (K94).
        if let Some(shadow) = self.shadow {
            if i < self.format.kernel_slots().start {
                self.table(shadow)[i] = root[i];
            }
        }
        // Down to the table that holds the page's entry.
        for level in (target + 1..top).rev() {
            let table = self.table(next);
            next = self.next_table(table, self.index(virt, level), user, frames)?;
        }
        let leaf = self.table(next);
        let i = self.index(virt, target);
        if self.format.is_present(leaf[i]) {
            return Err(MapError::AlreadyMapped);
        }
        leaf[i] = entry;
        Ok(())
    }

    /// Removes the 4 KiB mapping at `virt` and returns the frame it
    /// pointed to - or None if there was none. The tables themselves are
    /// kept (they are cheap and likely to be used again).
    ///
    /// The caller must flush the TLB entry for `virt`: until then the
    /// CPU may still use the old translation.
    pub fn unmap(&mut self, virt: VirtAddr) -> Option<PhysAddr> {
        let mut table = self.table(self.root);
        for level in (2..=self.format.levels()).rev() {
            let entry = table[self.index(virt, level)];
            if !self.format.is_present(entry) || !self.format.is_table(entry) {
                return None;
            }
            table = self.table(PhysAddr::new(self.format.address(entry)));
        }
        let i = self.index(virt, 1);
        let entry = table[i];
        if !self.format.is_present(entry) {
            return None;
        }
        table[i] = 0;
        Some(PhysAddr::new(self.format.address(entry)))
    }

    /// The page directory's entry for the 2 MiB window `virt` is in, and
    /// the table it is in - None if the tables above it are not there.
    fn window(&mut self, virt: VirtAddr) -> Option<(&mut Table, usize)> {
        let mut table = self.table(self.root);
        for level in (3..=self.format.levels()).rev() {
            let entry = table[self.index(virt, level)];
            if !self.format.is_present(entry) || !self.format.is_table(entry) {
                return None;
            }
            table = self.table(PhysAddr::new(self.format.address(entry)));
        }
        let i = self.index(virt, 2);
        Some((table, i))
    }

    /// Whether nothing at all is mapped in the 2 MiB window `virt` is in
    /// (K91): no 2 MiB page, and no table of 4 KiB ones.
    pub fn window_is_empty(&mut self, virt: VirtAddr) -> bool {
        let format = self.format;
        self.window(virt).is_none_or(|(table, i)| !format.is_present(table[i]))
    }

    /// Splits the 2 MiB page `virt` is in, if it is one, into 512 pages
    /// of 4 KiB: the same frames, the same flags (K91). True if it was.
    /// The caller need not flush: every address translates as before.
    pub fn split(&mut self, virt: VirtAddr, frames: &mut impl FrameSource) -> Result<bool, MapError> {
        let format = self.format;
        let Some((table, i)) = self.window(virt) else { return Ok(false) };
        let entry = table[i];
        if !format.is_present(entry) || format.is_table(entry) {
            return Ok(false);
        }
        let flags = format.flags(entry, true).without(Flags::HUGE);
        let first = format.address(entry) & !(BIG - 1);
        // W^X (jit-1): the small pages are what the big one was - and
        // never a page a program may write and run.
        if format.user_writable_and_executable(format.leaf_entry(PhysAddr::new(first), PageSize::Size4K, flags)) {
            return Err(MapError::WritableAndExecutable);
        }
        let frame = frames.allocate_frame().ok_or(MapError::OutOfFrames)?;
        let small = self.table(frame);
        for (n, slot) in small.iter_mut().enumerate() {
            *slot = format.leaf_entry(PhysAddr::new(first + n as u64 * PAGE_SIZE), PageSize::Size4K, flags);
        }
        let (table, i) = self.window(virt).expect("found above");
        table[i] = format.table_entry(frame, flags.contains(Flags::USER));
        Ok(true)
    }

    /// Removes the 2 MiB page that starts at `virt`, if there is one
    /// there, and returns its first frame (K91). As `unmap`, the caller
    /// flushes.
    pub fn unmap_big(&mut self, virt: VirtAddr) -> Option<PhysAddr> {
        if !virt.is_aligned(BIG) {
            return None;
        }
        let format = self.format;
        let (table, i) = self.window(virt)?;
        let entry = table[i];
        if !format.is_present(entry) || format.is_table(entry) {
            return None;
        }
        table[i] = 0;
        Some(PhysAddr::new(format.address(entry) & !(BIG - 1)))
    }

    /// The first page at or after `virt`, and before `end`, that may have
    /// something mapped: where a walk of `virt..end` needs to look next.
    /// Absent entries are skipped whole at every level - an empty 512 GiB
    /// in one step - so a walk costs what is mapped, not how wide the
    /// range is. Every page it skips is surely unmapped; the page it
    /// returns is in a present 4 KiB table, or in a big page.
    ///
    /// Why: walking a range page by page, `unmap` on each, cost one walk
    /// per 4 KiB even where nothing was ever mapped - 16M of them for a
    /// 64 GiB reservation made inaccessible (`mmap(PROT_NONE)`), seconds
    /// under emulation, inside locks that keep interrupts off.
    pub fn next_present(&self, virt: VirtAddr, end: VirtAddr) -> Option<VirtAddr> {
        let top = self.format.levels();
        let mut at = virt.as_u64() & !(PAGE_SIZE - 1);
        'look: while at < end.as_u64() {
            let mut table = self.table(self.root);
            for level in (1..=top).rev() {
                let entry = table[self.index(VirtAddr::new(at), level)];
                if !self.format.is_present(entry) {
                    // Nothing below this entry: on to the next one.
                    let span = self.format.covers(level);
                    match (at & !(span - 1)).checked_add(span) {
                        Some(next) => at = next,
                        None => return None,
                    }
                    continue 'look;
                }
                // A page (4 KiB, or a big one), or the table of the
                // level below.
                if level == 1 || !self.format.is_table(entry) {
                    return Some(VirtAddr::new(at));
                }
                table = self.table(PhysAddr::new(self.format.address(entry)));
            }
        }
        None
    }

    /// Walks the tables the way the CPU would.
    pub fn translate(&self, virt: VirtAddr) -> Option<Translation> {
        let top = self.format.levels();
        let mut table = self.table(self.root);
        for level in (1..=top).rev() {
            let entry = table[self.index(virt, level)];
            if !self.format.is_present(entry) {
                return None;
            }
            // The root cannot hold a page itself: not a tree the CPU
            // would walk.
            if level == top && !self.format.is_table(entry) {
                return None;
            }
            let leaf = level == 1 || !self.format.is_table(entry);
            if leaf {
                // In a big page's entry the low address bits are not
                // address (x86 keeps a flag there), so they are cut off.
                let page_size = self.format.covers(level);
                let within = virt.as_u64() & (page_size - 1);
                return Some(Translation {
                    physical: PhysAddr::new((self.format.address(entry) & !(page_size - 1)) + within),
                    flags: self.format.flags(entry, level > 1),
                    page_size,
                });
            }
            table = self.table(PhysAddr::new(self.format.address(entry)));
        }
        unreachable!("level 1 is always a leaf")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few pages of "physical memory" for tests. Physical address p is
    /// at `base + p`, so the PageTables offset is simply `base`. Frame 0
    /// is never handed out, so a zero entry can never look valid.
    struct FakeMemory {
        _pages: Vec<Page>,
        base: u64,
        next: u64,
        limit: u64,
        freed: Vec<PhysAddr>,
    }

    #[repr(C, align(4096))]
    struct Page([u8; 4096]);

    impl FakeMemory {
        fn new(pages: usize) -> FakeMemory {
            let storage: Vec<Page> = (0..pages).map(|_| Page([0xAA; 4096])).collect();
            let base = storage.as_ptr() as u64;
            FakeMemory { _pages: storage, base, next: PAGE_SIZE, limit: pages as u64 * PAGE_SIZE, freed: Vec::new() }
        }
        /// Frames handed out and not returned.
        fn used(&self) -> u64 {
            self.next / PAGE_SIZE - 1 - self.freed.len() as u64
        }
    }

    impl FrameSource for FakeMemory {
        fn allocate_frame(&mut self) -> Option<PhysAddr> {
            if let Some(frame) = self.freed.pop() {
                return Some(frame);
            }
            if self.next >= self.limit {
                return None;
            }
            let frame = PhysAddr::new(self.next);
            self.next += PAGE_SIZE;
            Some(frame)
        }
        fn free_frame(&mut self, frame: PhysAddr) {
            assert!(!self.freed.contains(&frame), "double free of {frame:?}");
            self.freed.push(frame);
        }
    }

    fn setup(pages: usize) -> (FakeMemory, PageTables) {
        let mut memory = FakeMemory::new(pages);
        let base = memory.base;
        // SAFETY: FakeMemory hands out frames inside its own storage,
        // which `base` maps.
        let tables = unsafe { PageTables::new(&mut memory, base) }.unwrap();
        (memory, tables)
    }

    /// The same, writing AArch64 entries.
    fn setup_a64(pages: usize) -> (FakeMemory, PageTables) {
        setup_in(pages, Format::AArch64)
    }

    /// The same, in any format.
    fn setup_in(pages: usize, format: Format) -> (FakeMemory, PageTables) {
        let mut memory = FakeMemory::new(pages);
        let base = memory.base;
        // SAFETY: as in setup.
        let tables = unsafe { PageTables::new_in(&mut memory, base, format) }.unwrap();
        (memory, tables)
    }

    /// The four-level index, as the older tests use it.
    fn index(virt: VirtAddr, level: u32) -> usize {
        Format::X86_64.index(virt, level)
    }

    /// The entry the CPU would end its walk at for `virt`, as written.
    fn leaf_bits(tables: &PageTables, virt: VirtAddr) -> u64 {
        let mut table = tables.table(tables.root);
        for level in (1..=tables.format.levels()).rev() {
            let entry = table[tables.index(virt, level)];
            if level == 1 || !tables.format.is_table(entry) {
                return entry;
            }
            table = tables.table(PhysAddr::new(tables.format.address(entry)));
        }
        unreachable!()
    }

    const RW: Flags = Flags(Flags::WRITABLE.0 | Flags::NO_EXECUTE.0);

    #[test]
    fn a_fresh_address_space_maps_nothing() {
        let (_memory, tables) = setup(4);
        assert_eq!(tables.translate(VirtAddr::new(0)), None);
        assert_eq!(tables.translate(VirtAddr::new(0xFFFF_FFFF_8000_0000)), None);
    }

    #[test]
    fn maps_and_translates_a_4k_page() {
        let (mut memory, mut tables) = setup(16);
        let virt = VirtAddr::new(0xFFFF_8000_1234_5000);
        tables.map(virt, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        // PDPT, PD and PT: three new tables below the root.
        assert_eq!(memory.used(), 4);

        let t = tables.translate(virt.add(0x123)).unwrap();
        assert_eq!(t.physical, PhysAddr::new(0x7123));
        assert_eq!(t.page_size, PAGE_SIZE);
        assert!(t.flags.contains(Flags::PRESENT | Flags::WRITABLE | Flags::NO_EXECUTE));
        assert!(!t.flags.contains(Flags::USER));
        // The neighbours stay unmapped.
        assert_eq!(tables.translate(virt.add(PAGE_SIZE)), None);
    }

    #[test]
    fn neighbouring_pages_share_tables() {
        let (mut memory, mut tables) = setup(16);
        for n in 0..512 {
            let virt = VirtAddr::new(0x4000_0000 + n * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(n * PAGE_SIZE), PageSize::Size4K, RW, &mut memory).unwrap();
        }
        assert_eq!(memory.used(), 4, "one 2 MiB stretch needs one PT");
    }

    #[test]
    fn maps_2m_pages_without_a_page_table() {
        let (mut memory, mut tables) = setup(16);
        let virt = VirtAddr::new(0xFFFF_8000_0020_0000);
        tables.map(virt, PhysAddr::new(0x4000_0000), PageSize::Size2M, RW, &mut memory).unwrap();
        assert_eq!(memory.used(), 3);

        let t = tables.translate(virt.add(0x1_2345)).unwrap();
        assert_eq!(t.physical, PhysAddr::new(0x4001_2345));
        assert_eq!(t.page_size, 2 * 1024 * 1024);
        assert!(t.flags.contains(Flags::HUGE));
    }

    #[test]
    fn refuses_to_map_twice_or_misaligned_or_inside_a_huge_page() {
        let (mut memory, mut tables) = setup(16);
        let virt = VirtAddr::new(0x20_0000);
        tables.map(virt, PhysAddr::new(0x20_0000), PageSize::Size2M, RW, &mut memory).unwrap();

        let again = tables.map(virt, PhysAddr::new(0), PageSize::Size2M, RW, &mut memory);
        assert_eq!(again, Err(MapError::AlreadyMapped));
        let inside = tables.map(virt.add(PAGE_SIZE), PhysAddr::new(0), PageSize::Size4K, RW, &mut memory);
        assert_eq!(inside, Err(MapError::HugePageInTheWay));
        let crooked = tables.map(VirtAddr::new(0x1000), PhysAddr::new(0x800), PageSize::Size4K, RW, &mut memory);
        assert_eq!(crooked, Err(MapError::Misaligned));
        let crooked = tables.map(VirtAddr::new(0x1000), PhysAddr::new(0), PageSize::Size2M, RW, &mut memory);
        assert_eq!(crooked, Err(MapError::Misaligned));

        let virt = VirtAddr::new(0x1000);
        tables.map(virt, PhysAddr::new(0x5000), PageSize::Size4K, RW, &mut memory).unwrap();
        let again = tables.map(virt, PhysAddr::new(0x6000), PageSize::Size4K, RW, &mut memory);
        assert_eq!(again, Err(MapError::AlreadyMapped));
    }

    #[test]
    fn reports_running_out_of_frames() {
        let (mut memory, mut tables) = setup(3); // root + 2: one short
        let result = tables.map(VirtAddr::new(0x1000), PhysAddr::new(0), PageSize::Size4K, RW, &mut memory);
        assert_eq!(result, Err(MapError::OutOfFrames));
    }

    #[test]
    fn unmap_returns_the_frame_and_leaves_it_unmapped() {
        let (mut memory, mut tables) = setup(16);
        let virt = VirtAddr::new(0xFFFF_D000_0000_0000);
        tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.unmap(virt), Some(PhysAddr::new(0x9000)));
        assert_eq!(tables.translate(virt), None);
        assert_eq!(tables.unmap(virt), None, "nothing left to unmap");

        // And the slot can be reused.
        tables.map(virt, PhysAddr::new(0xA000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.translate(virt).unwrap().physical, PhysAddr::new(0xA000));
    }

    #[test]
    fn user_mappings_set_user_at_every_level() {
        let (mut memory, mut tables) = setup(16);
        let kernel = VirtAddr::new(0x40_0000);
        let user = VirtAddr::new(0x40_1000); // same tables
        tables.map(kernel, PhysAddr::new(0x1000), PageSize::Size4K, RW, &mut memory).unwrap();
        tables.map(user, PhysAddr::new(0x2000), PageSize::Size4K, RW | Flags::USER, &mut memory).unwrap();

        // Walk by hand: every entry on the way to `user` carries USER.
        let mut table = tables.table(tables.root);
        for level in (1..=4).rev() {
            let entry = table[index(user, level)];
            assert_ne!(entry & Flags::USER.bits(), 0, "level {level} lacks USER");
            table = tables.table(PhysAddr::new(entry & ADDRESS_MASK));
        }
        // The kernel page's own leaf entry stays kernel-only.
        assert!(!tables.translate(kernel).unwrap().flags.contains(Flags::USER));
    }

    #[test]
    fn the_index_split_matches_the_hardware() {
        let virt = VirtAddr::new(0xFFFF_FFFF_8010_0000);
        assert_eq!(index(virt, 4), 511);
        assert_eq!(index(virt, 3), 510);
        assert_eq!(index(virt, 2), 0);
        assert_eq!(index(virt, 1), 256);
    }

    #[test]
    fn processes_share_the_kernel_half_and_give_everything_back() {
        let (mut memory, mut kernel) = setup(400);
        kernel.fill_kernel_slots(&mut memory).unwrap();
        let kernel_page = VirtAddr::new(0xFFFF_FFFF_8010_0000);
        kernel.map(kernel_page, PhysAddr::new(0x10_0000), PageSize::Size4K, RW, &mut memory).unwrap();
        let before = memory.used();

        let base = memory.base;
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        // The kernel is visible in the new space - including a mapping
        // made after it was created, through the shared PDPTs.
        assert!(user.translate(kernel_page).is_some());
        let later = VirtAddr::new(0xFFFF_C000_0000_0000);
        kernel.map(later, PhysAddr::new(0x2000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(user.translate(later).map(|t| t.physical), Some(PhysAddr::new(0x2000)));
        // That mapping took a PD and a PT - the kernel's, not the process's.
        let kernel_tables_added = 2;

        // A process maps its own pages, and one it does not own.
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        for n in 0..20 {
            let frame = memory.allocate_frame().unwrap();
            let virt = VirtAddr::new(0x40_0000 + n * PAGE_SIZE * 300); // spread over several PTs
            user.map(virt, frame, PageSize::Size4K, owned, &mut memory).unwrap();
        }
        let device = PhysAddr::new(0xFEE0_0000);
        user.map(VirtAddr::new(0x7000_0000), device, PageSize::Size4K, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE, &mut memory)
            .unwrap();
        assert!(memory.used() > before + 20);

        // Destroying it returns every frame it allocated - tables and
        // owned pages - but not the device's, and leaves the kernel alone.
        user.destroy(&mut memory);
        assert_eq!(memory.used(), before + kernel_tables_added, "only the kernel's new tables should remain");
        assert!(!memory.freed.contains(&device), "freed a frame the process did not own");
        assert!(kernel.translate(kernel_page).is_some());
    }

    #[test]
    fn the_root_for_user_mode_keeps_the_lower_half_and_little_of_the_kernel() {
        let (mut memory, mut kernel) = setup(400);
        kernel.fill_kernel_slots(&mut memory).unwrap();
        let kernel_page = VirtAddr::new(0xFFFF_FFFF_8010_0000);
        kernel.map(kernel_page, PhysAddr::new(0x10_0000), PageSize::Size4K, RW, &mut memory).unwrap();
        let base = memory.base;
        // The kernel's part for user mode: one page of its own, the entry.
        // SAFETY: as in setup.
        let mut part = unsafe { PageTables::new(&mut memory, base) }.unwrap();
        let entry = VirtAddr::new(0xFFFF_FFFF_8020_0000);
        part.map(entry, PhysAddr::new(0x20_0000), PageSize::Size4K, Flags::NONE, &mut memory).unwrap();
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let early = VirtAddr::new(0x40_0000);
        let frame = memory.allocate_frame().unwrap();
        user.map(early, frame, PageSize::Size4K, owned, &mut memory).unwrap();
        let before = memory.used();
        assert!(user.add_shadow(&part, &mut memory));
        // SAFETY: as in setup; only read.
        let shadow = unsafe { PageTables::adopt(user.shadow().unwrap(), base, user.format) };
        // A mapping from before, and one made after (a new top-level slot).
        let late = VirtAddr::new(0x0000_7F00_0000_0000);
        let frame = memory.allocate_frame().unwrap();
        user.map(late, frame, PageSize::Size4K, owned, &mut memory).unwrap();
        assert!(shadow.translate(early).is_some() && shadow.translate(late).is_some());
        // Of the kernel, the entry page only.
        assert!(shadow.translate(entry).is_some());
        assert!(shadow.translate(kernel_page).is_none());
        assert!(user.translate(kernel_page).is_some());
        // Destroyed, the shadow root goes back too.
        user.destroy(&mut memory);
        assert!(memory.used() < before);
    }

    #[test]
    fn filling_the_kernel_slots_is_idempotent() {
        let (mut memory, mut kernel) = setup(400);
        kernel.fill_kernel_slots(&mut memory).unwrap();
        let used = memory.used();
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), used);
        assert_eq!(used, 1 + 256, "the root and one PDPT per upper slot");
    }

    // ---- AArch64 entries ---------------------------------------------

    #[test]
    fn x86_entries_are_bit_for_bit_what_they_always_were() {
        let (mut memory, mut tables) = setup(16);
        let virt = VirtAddr::new(0xFFFF_8000_1234_5000);
        let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
        tables.map(virt, PhysAddr::new(0x7000), PageSize::Size4K, flags, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, virt), 0x8000_0000_0000_7103);
        let big = VirtAddr::new(0xFFFF_8000_4000_0000);
        tables.map(big, PhysAddr::new(0x4000_0000), PageSize::Size2M, flags, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, big), 0x8000_0000_4000_0183);
        // A table entry: present, writable.
        let root = tables.table(tables.root);
        assert_eq!(root[index(virt, 4)] & 0xFFF, 0x003);
    }

    #[test]
    fn aarch64_kernel_entries_have_the_manuals_bits() {
        let (mut memory, mut tables) = setup_a64(32);
        let at = |n: u64| VirtAddr::new(0xFFFF_8000_0000_0000 + n * PAGE_SIZE);
        let phys = PhysAddr::new(0x4008_5000);
        let mut bits = |n: u64, flags: Flags| {
            tables.map(at(n), phys, PageSize::Size4K, flags, &mut memory).unwrap();
            leaf_bits(&tables, at(n)) & !0x4008_5000
        };
        // valid + page + accessed + shared = 0x703, then:
        // code: read-only (bit 7), programs may not execute it (bit 54).
        assert_eq!(bits(0, Flags::GLOBAL), 0x0040_0000_0000_0783);
        // read-only data: nobody executes it (bits 53 and 54).
        assert_eq!(bits(1, Flags::GLOBAL | Flags::NO_EXECUTE), 0x0060_0000_0000_0783);
        // data: writable is bit 7 *clear*.
        assert_eq!(bits(2, Flags::GLOBAL | Flags::WRITABLE | Flags::NO_EXECUTE), 0x0060_0000_0000_0703);
        // not global: bit 11.
        assert_eq!(bits(3, Flags::WRITABLE | Flags::NO_EXECUTE), 0x0060_0000_0000_0F03);
        // a device: kind 1, and not marked shared.
        let device = Flags::GLOBAL | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH;
        assert_eq!(bits(4, device), 0x0060_0000_0000_0407);
        // a framebuffer: kind 2.
        let screen = Flags::GLOBAL | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH;
        assert_eq!(bits(5, screen), 0x0060_0000_0000_070B);
    }

    #[test]
    fn aarch64_user_entries_have_the_manuals_bits() {
        let (mut memory, mut tables) = setup_a64(32);
        let at = |n: u64| VirtAddr::new(0x40_0000 + n * PAGE_SIZE);
        let mut bits = |n: u64, flags: Flags| {
            tables.map(at(n), PhysAddr::new(0), PageSize::Size4K, flags, &mut memory).unwrap();
            leaf_bits(&tables, at(n))
        };
        // A program's code: user (bit 6), read-only, not global, and
        // the *kernel* may not execute it (bit 53).
        assert_eq!(bits(0, Flags::USER), 0x0020_0000_0000_0FC3);
        // Its data, owned by the address space (bit 55).
        let data = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        assert_eq!(bits(1, data), 0x00E0_0000_0000_0F43);
        // The tables above it are plain pointers: valid + table, and
        // nothing that restricts.
        let root = tables.table(tables.root);
        assert_eq!(root[index(at(0), 4)] & 0xFFF0_0000_0000_0FFF, 0x003);
    }

    #[test]
    fn aarch64_a_block_is_an_entry_with_bit_one_clear() {
        let (mut memory, mut tables) = setup_a64(16);
        let virt = VirtAddr::new(0xFFFF_8000_0020_0000);
        let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
        tables.map(virt, PhysAddr::new(0x4000_0000), PageSize::Size2M, flags, &mut memory).unwrap();
        assert_eq!(memory.used(), 3, "no last-level table");
        assert_eq!(leaf_bits(&tables, virt), 0x0060_0000_4000_0701);

        let t = tables.translate(virt.add(0x1_2345)).unwrap();
        assert_eq!(t.physical, PhysAddr::new(0x4001_2345));
        assert_eq!(t.page_size, 2 * 1024 * 1024);
        assert!(t.flags.contains(Flags::HUGE | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::GLOBAL));

        let inside = tables.map(virt.add(PAGE_SIZE), PhysAddr::new(0), PageSize::Size4K, RW, &mut memory);
        assert_eq!(inside, Err(MapError::HugePageInTheWay));
        assert_eq!(tables.unmap(virt), None, "unmap is for 4 KiB pages");
    }

    #[test]
    fn aarch64_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_a64(64);
        let sets = [
            Flags::NONE,
            Flags::WRITABLE,
            Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::USER | Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH | Flags::GLOBAL,
        ];
        for (n, &asked) in sets.iter().enumerate() {
            let virt = VirtAddr::new(0x1000_0000 + n as u64 * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, asked, &mut memory).unwrap();
            let read = tables.translate(virt).unwrap();
            assert_eq!(read.flags, asked | Flags::PRESENT, "asked for {asked:?}");
            assert_eq!(read.physical, PhysAddr::new(0x9000));
        }
    }

    #[test]
    fn aarch64_maps_unmaps_and_runs_out_like_x86() {
        let (mut memory, mut tables) = setup_a64(16);
        assert_eq!(tables.translate(VirtAddr::new(0)), None);
        let virt = VirtAddr::new(0xFFFF_D000_0000_0000);
        tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(memory.used(), 4);
        assert_eq!(tables.translate(virt.add(0x123)).unwrap().physical, PhysAddr::new(0x9123));
        assert_eq!(tables.translate(virt.add(PAGE_SIZE)), None);
        assert_eq!(tables.map(virt, PhysAddr::new(0), PageSize::Size4K, RW, &mut memory), Err(MapError::AlreadyMapped));
        assert_eq!(tables.unmap(virt), Some(PhysAddr::new(0x9000)));
        assert_eq!(tables.translate(virt), None);
        assert_eq!(tables.unmap(virt), None);

        let (mut memory, mut tables) = setup_a64(3);
        let result = tables.map(VirtAddr::new(0x1000), PhysAddr::new(0), PageSize::Size4K, RW, &mut memory);
        assert_eq!(result, Err(MapError::OutOfFrames));
    }

    #[test]
    fn aarch64_a_process_has_a_tree_of_its_own_and_gives_it_all_back() {
        let (mut memory, mut kernel) = setup_a64(400);
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), 1, "nothing to fill: the kernel's root is never copied");
        let kernel_page = VirtAddr::new(0xFFFF_FFFF_8010_0000);
        kernel.map(kernel_page, PhysAddr::new(0x10_0000), PageSize::Size4K, RW, &mut memory).unwrap();
        let before = memory.used();

        let base = memory.base;
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        assert_eq!(user.translate(kernel_page), None, "the kernel is in the other root register");

        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        for n in 0..20 {
            let frame = memory.allocate_frame().unwrap();
            let virt = VirtAddr::new(0x40_0000 + n * PAGE_SIZE * 300);
            user.map(virt, frame, PageSize::Size4K, owned, &mut memory).unwrap();
        }
        let device = PhysAddr::new(0x0900_0000);
        user.map(VirtAddr::new(0x7000_0000), device, PageSize::Size4K, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE, &mut memory)
            .unwrap();

        user.destroy(&mut memory);
        assert_eq!(memory.used(), before);
        assert!(!memory.freed.contains(&device), "freed a frame the process did not own");
        assert!(kernel.translate(kernel_page).is_some());
    }

    #[test]
    fn an_adopted_tree_is_the_same_tree() {
        let (mut memory, mut tables) = setup_a64(16);
        let virt = VirtAddr::new(0xFFFF_FFFF_C000_0000);
        tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, RW, &mut memory).unwrap();
        // SAFETY: the tree `tables` made, reached the same way.
        let mut adopted = unsafe { PageTables::adopt(tables.root(), memory.base, Format::AArch64) };
        assert_eq!(adopted.translate(virt).unwrap().physical, PhysAddr::new(0x9000));
        let used = memory.used();
        adopted.map(virt.add(PAGE_SIZE), PhysAddr::new(0xA000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(memory.used(), used, "the tables were already there");
        assert_eq!(tables.translate(virt.add(PAGE_SIZE)).unwrap().physical, PhysAddr::new(0xA000));
    }

    #[test]
    fn flags_print_readably() {
        assert_eq!(format!("{:?}", Flags::PRESENT | Flags::NO_EXECUTE), "P|NX");
        assert_eq!(format!("{:?}", Flags::NONE), "-");
    }

    /// K91: a program's 2 MiB page, split where a part of it changes,
    /// taken out whole, and its 512 frames given back with the tables.
    fn big_pages_split_and_go(mut memory: FakeMemory, mut tables: PageTables) {
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let big = PhysAddr::new(0x4000_0000);
        let virt = VirtAddr::new(0x60_0000);
        assert!(tables.window_is_empty(virt));
        tables.map(virt, big, PageSize::Size2M, owned, &mut memory).unwrap();
        assert!(!tables.window_is_empty(virt));
        assert_eq!(tables.translate(virt.add(5 * PAGE_SIZE)).map(|t| t.page_size), Some(BIG));

        assert_eq!(tables.split(virt.add(PAGE_SIZE), &mut memory), Ok(true));
        assert_eq!(tables.split(virt, &mut memory), Ok(false), "split once only");
        for n in [0, 1, 300, 511] {
            let t = tables.translate(virt.add(n * PAGE_SIZE)).unwrap();
            assert_eq!((t.physical, t.page_size), (PhysAddr::new(big.as_u64() + n * PAGE_SIZE), PAGE_SIZE), "page {n}");
            assert!(t.flags.contains(Flags::USER | Flags::WRITABLE | Flags::OWNED));
        }
        assert_eq!(tables.unmap(virt.add(3 * PAGE_SIZE)), Some(PhysAddr::new(big.as_u64() + 3 * PAGE_SIZE)));
        assert_eq!(tables.unmap_big(virt), None, "split: no 2 MiB page there any more");

        let other = VirtAddr::new(0xA0_0000);
        tables.map(other, PhysAddr::new(0x8000_0000), PageSize::Size2M, owned, &mut memory).unwrap();
        assert_eq!(tables.unmap_big(other), Some(PhysAddr::new(0x8000_0000)));
        assert!(tables.window_is_empty(other));

        let third = VirtAddr::new(0xE0_0000);
        tables.map(third, PhysAddr::new(0xC000_0000), PageSize::Size2M, owned, &mut memory).unwrap();
        tables.destroy(&mut memory);
        for n in 0..512 {
            assert!(memory.freed.contains(&PhysAddr::new(0xC000_0000 + n * PAGE_SIZE)), "frame {n} of the big page kept");
        }
        assert_eq!(memory.freed.iter().filter(|f| f.as_u64() >= 0x4000_0000 && f.as_u64() < 0x4020_0000).count(), 511, "the split page's frames, less the one unmapped");
    }

    #[test]
    fn big_pages_split_and_go_x86() {
        let (memory, tables) = setup(64);
        big_pages_split_and_go(memory, tables);
    }

    #[test]
    fn big_pages_split_and_go_aarch64() {
        let (memory, tables) = setup_a64(64);
        big_pages_split_and_go(memory, tables);
    }

    // ---- K162: trees of other shapes ---------------------------------

    const SHAPES: [Format; 7] = [Format::X86_64, Format::X86_64La57, Format::AArch64, Format::Sv39, Format::Sv48, Format::Sv57, Format::LoongArch];

    /// An address every shape can hold: under 2^38, so below Sv39's top.
    const LOW: u64 = 0x12_3456_7000;

    #[test]
    fn each_shape_takes_a_table_a_level() {
        for format in SHAPES {
            let (mut memory, mut tables) = setup_in(16, format);
            let virt = VirtAddr::new(LOW);
            tables.map(virt, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
            assert_eq!(memory.used(), u64::from(format.levels()), "{format:?}: the root and a table a level below it");
            let t = tables.translate(virt.add(0x45)).unwrap();
            assert_eq!((t.physical, t.page_size), (PhysAddr::new(0x7045), PAGE_SIZE), "{format:?}");
            assert_eq!(tables.translate(virt.add(PAGE_SIZE)), None);
            let big = VirtAddr::new(0x40_0000);
            tables.map(big, PhysAddr::new(0x4000_0000), PageSize::Size2M, RW, &mut memory).unwrap();
            assert_eq!(tables.translate(big.add(0x1_2345)).map(|t| (t.physical, t.page_size)), Some((PhysAddr::new(0x4001_2345), BIG)), "{format:?}");
            assert_eq!(tables.unmap(virt), Some(PhysAddr::new(0x7000)));
            assert_eq!(tables.translate(virt), None);
        }
    }

    #[test]
    fn five_levels_split_57_bits() {
        let virt = VirtAddr::new(0xFF5A_C000_0000_0000);
        assert_eq!(Format::X86_64La57.index(virt, 5), 0x15A); // bits 56-48
        assert_eq!(Format::X86_64La57.index(virt, 4), 0x180);
        assert_eq!(Format::Sv57.index(virt, 5), 0x15A);
        assert_eq!(Format::Sv39.index(VirtAddr::new(0x40_0000_0000), 3), 256); // bit 38: the upper half
        assert_eq!(Format::X86_64La57.covers(5), 1 << 48);
        assert_eq!(Format::Sv39.covers(3), 1 << 30);
    }

    #[test]
    fn five_level_kernels_are_shared_with_processes() {
        for format in [Format::X86_64La57, Format::Sv39, Format::Sv57] {
            let (mut memory, mut kernel) = setup_in(400, format);
            kernel.fill_kernel_slots(&mut memory).unwrap();
            assert_eq!(memory.used(), 1 + 256, "{format:?}: a table per upper slot");
            // The top of the address space, as each sign-extends it.
            let kernel_page = VirtAddr::new(0xFFFF_FFFF_8010_0000);
            kernel.map(kernel_page, PhysAddr::new(0x10_0000), PageSize::Size4K, RW, &mut memory).unwrap();
            let before = memory.used();
            let base = memory.base;
            // SAFETY: as in setup.
            let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
            assert!(user.translate(kernel_page).is_some(), "{format:?}: the kernel's half");
            let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
            for n in 0..10 {
                let frame = memory.allocate_frame().unwrap();
                user.map(VirtAddr::new(0x40_0000 + n * PAGE_SIZE * 600), frame, PageSize::Size4K, owned, &mut memory).unwrap();
            }
            user.destroy(&mut memory);
            assert_eq!(memory.used(), before, "{format:?}: all given back");
            assert!(kernel.translate(kernel_page).is_some());
        }
    }

    #[test]
    fn riscv_entries_have_the_manuals_bits() {
        let (mut memory, mut tables) = setup_in(32, Format::Sv48);
        let at = |n: u64| VirtAddr::new(0x40_0000 + n * PAGE_SIZE);
        let mut bits = |n: u64, flags: Flags| {
            tables.map(at(n), PhysAddr::new(0x8020_3000), PageSize::Size4K, flags, &mut memory).unwrap();
            leaf_bits(&tables, at(n))
        };
        // The address 0x80203000 shifted to bit 10: 0x2008_0C00.
        // Kernel code: valid, read, execute, accessed, global.
        assert_eq!(bits(0, Flags::GLOBAL), 0x2008_0C00 | 0x6B);
        // A program's data: valid, read, write, user, accessed, dirty, owned.
        assert_eq!(bits(1, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED), 0x2008_0C00 | 0x1D7);
        // A device: PBMT 2.
        assert_eq!(bits(2, Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH), 0x4000_0000_2008_0CC7);
        // A table entry: valid only, the next table's number at bit 10.
        let root = tables.table(tables.root);
        assert_eq!(root[0] & 0x3FF, rv::VALID);
        // A 2 MiB page is a leaf at level 2: R set says so.
        tables.map(VirtAddr::new(0x80_0000), PhysAddr::new(0x4000_0000), PageSize::Size2M, RW, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, VirtAddr::new(0x80_0000)), 0x1000_0000 | 0xC7);
    }

    #[test]
    fn riscv_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_in(64, Format::Sv39);
        let sets = [
            Flags::NONE,
            Flags::WRITABLE,
            Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH,
        ];
        for (n, &asked) in sets.iter().enumerate() {
            let virt = VirtAddr::new(0x1000_0000 + n as u64 * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, asked, &mut memory).unwrap();
            let read = tables.translate(virt).unwrap();
            assert_eq!(read.flags, asked | Flags::PRESENT, "asked for {asked:?}");
            assert_eq!(read.physical, PhysAddr::new(0x9000));
        }
    }

    #[test]
    fn big_pages_split_and_go_in_every_shape() {
        for format in [Format::X86_64La57, Format::Sv39, Format::Sv48, Format::Sv57, Format::LoongArch] {
            let (memory, tables) = setup_in(64, format);
            big_pages_split_and_go(memory, tables);
        }
    }

    #[test]
    fn loongarch_entries_are_what_its_tlb_takes() {
        let (mut memory, mut tables) = setup_in(32, Format::LoongArch);
        let at = |n: u64| VirtAddr::new(0x40_0000 + n * PAGE_SIZE);
        let mut bits = |n: u64, flags: Flags| {
            tables.map(at(n), PhysAddr::new(0x8020_3000), PageSize::Size4K, flags, &mut memory).unwrap();
            leaf_bits(&tables, at(n))
        };
        // Kernel code: V, MAT 1 (cached), G; PLV 0; D clear (read-only).
        assert_eq!(bits(0, Flags::GLOBAL), 0x8020_3000 | 0x51);
        // A program's data: V, D, PLV 3, MAT 1, owned (bit 8), NX.
        assert_eq!(bits(1, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED), 1 << 62 | 0x8020_3000 | 0x11F);
        // A device: MAT 0, strongly-ordered uncached.
        assert_eq!(bits(2, Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH), 1 << 62 | 0x8020_3000 | 0x03);
        // Write-through alone: MAT 2.
        assert_eq!(bits(3, Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH), 1 << 62 | 0x8020_3000 | 0x23);
        // A table entry: the next table's address, and V.
        let root = tables.table(tables.root);
        assert_eq!(root[0] & 0xFFF, la::VALID);
        // A 2 MiB page: BIG, the refill's mark.
        tables.map(VirtAddr::new(0x80_0000), PhysAddr::new(0x4000_0000), PageSize::Size2M, RW, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, VirtAddr::new(0x80_0000)), 1 << 62 | 0x4000_0000 | 0x93);
    }

    #[test]
    fn loongarch_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_in(64, Format::LoongArch);
        let sets = [
            Flags::NONE,
            Flags::WRITABLE,
            Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH,
        ];
        for (n, &asked) in sets.iter().enumerate() {
            let virt = VirtAddr::new(0x1000_0000 + n as u64 * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, asked, &mut memory).unwrap();
            let read = tables.translate(virt).unwrap();
            assert_eq!(read.flags, asked | Flags::PRESENT, "asked for {asked:?}");
            assert_eq!(read.physical, PhysAddr::new(0x9000));
        }
    }

    #[test]
    fn the_root_never_holds_a_page() {
        let (_memory, tables) = setup_in(4, Format::Sv39);
        // An entry with R set in the root: not a walk the CPU would make.
        tables.table(tables.root)[1] = rv::VALID | rv::READ;
        assert_eq!(tables.translate(VirtAddr::new(1 << 30)), None);
    }
    /// Every mapped page of `range`, found page by page: the old walk.
    fn mapped_page_by_page(tables: &PageTables, range: core::ops::Range<u64>) -> Vec<u64> {
        range.step_by(PAGE_SIZE as usize).filter(|&page| tables.translate(VirtAddr::new(page)).is_some()).collect()
    }

    /// The same, found with `next_present`; and how many times it was asked.
    fn mapped_skipping(tables: &PageTables, range: core::ops::Range<u64>) -> (Vec<u64>, u64) {
        let (mut found, mut asked) = (Vec::new(), 0);
        let mut page = range.start;
        while let Some(at) = tables.next_present(VirtAddr::new(page), VirtAddr::new(range.end)) {
            asked += 1;
            if tables.translate(at).is_some() {
                found.push(at.as_u64());
            }
            page = at.as_u64() + PAGE_SIZE;
        }
        (found, asked + 1)
    }

    /// Pages here and there - one alone, a stretch of 600 across a 2 MiB
    /// line, a big page, one each side of a 512 GiB line, the range's
    /// first and last - in a range that crosses that line.
    fn sparse_and_dense(memory: &mut FakeMemory, tables: &mut PageTables) -> core::ops::Range<u64> {
        let line = 512u64 << 30; // a root entry's span with 4 KiB pages
        let range = line - (512 << 20)..line + (512 << 20);
        let mut pages = vec![range.start, range.end - PAGE_SIZE, line - PAGE_SIZE, line, line - (300 << 20) + 0x5000];
        pages.extend((0..600).map(|n| line + (64 << 20) - 300 * PAGE_SIZE + n * PAGE_SIZE));
        for (n, &page) in pages.iter().enumerate() {
            tables.map(VirtAddr::new(page), PhysAddr::new((n as u64 + 1) * PAGE_SIZE), PageSize::Size4K, RW, memory).unwrap();
        }
        tables.map(VirtAddr::new(line + (256 << 20)), PhysAddr::new(1 << 30), PageSize::Size2M, RW, memory).unwrap();
        range
    }

    fn skipping_finds_what_page_by_page_finds(mut memory: FakeMemory, mut tables: PageTables) {
        let range = sparse_and_dense(&mut memory, &mut tables);
        let old = mapped_page_by_page(&tables, range.clone());
        let (new, asked) = mapped_skipping(&tables, range.clone());
        assert_eq!(old.len(), 605 + BIG as usize / PAGE_SIZE as usize);
        assert_eq!(new, old);
        // Page by page asks once a page: 262144 here. Skipping asks once
        // per page in a present table - at most 512 per table - and once
        // per absent stretch.
        assert!(asked < 8 * 512 + 100, "asked {asked} times");
        // An empty range: one look, whatever its width.
        let empty = 64u64 << 30..128u64 << 30;
        assert_eq!(mapped_skipping(&tables, empty), (Vec::new(), 1));
    }

    #[test]
    fn skipping_finds_what_page_by_page_finds_x86() {
        let (memory, tables) = setup(64);
        skipping_finds_what_page_by_page_finds(memory, tables);
    }

    #[test]
    fn skipping_finds_what_page_by_page_finds_in_every_shape() {
        for format in [Format::AArch64, Format::X86_64La57, Format::Sv48, Format::Sv57] {
            let (memory, tables) = setup_in(64, format);
            skipping_finds_what_page_by_page_finds(memory, tables);
        }
    }

    #[test]
    fn skipping_stops_at_the_top_of_the_address_space() {
        let (mut memory, mut tables) = setup(16);
        let last = u64::MAX & !(PAGE_SIZE - 1);
        tables.map(VirtAddr::new(last), PhysAddr::new(PAGE_SIZE), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.next_present(VirtAddr::new(0xFFFF_8000_0000_0000), VirtAddr::new(last)), None);
        assert_eq!(tables.next_present(VirtAddr::new(last - (1 << 40)), VirtAddr::new(u64::MAX)), Some(VirtAddr::new(last)));
    }

    /// K?-oom-stall's measurement, on the host: the old walk over an
    /// empty 64 GiB reservation (`mmap(PROT_NONE)` of RESERVE_MAX) against
    /// the new one. `cargo test --release -- --ignored --nocapture
    /// walk_cost`.
    #[test]
    #[ignore]
    fn walk_cost_of_an_empty_64_gib() {
        let (mut memory, mut tables) = setup(16);
        // One page mapped below, as a program has: the tables exist.
        tables.map(VirtAddr::new(0x40_0000), PhysAddr::new(PAGE_SIZE), PageSize::Size4K, RW, &mut memory).unwrap();
        let range = 64u64 << 30..128u64 << 30;
        let started = std::time::Instant::now();
        let mut walks = 0u64;
        for page in range.clone().step_by(PAGE_SIZE as usize) {
            assert_eq!(tables.unmap(VirtAddr::new(page)), None);
            walks += 1;
        }
        let old = started.elapsed();
        let started = std::time::Instant::now();
        let (found, asked) = mapped_skipping(&tables, range);
        let new = started.elapsed();
        assert!(found.is_empty());
        std::println!("page by page: {walks} walks in {old:?}; skipping: {asked} in {new:?}");
    }
    /// K91: the direct map's 1 GiB pages. Where the format has them, one
    /// level-3 entry and no table below it, translated with its size, in
    /// the way of anything smaller inside it, found by `next_present`;
    /// refused where it has not (LoongArch, x86 without Page1GB, Sv39's
    /// root). One test: x86's answer is a static the arch code sets.
    #[test]
    fn maps_1g_pages_where_the_format_has_them() {
        let giant = 1u64 << 30;
        let virt = VirtAddr::new(0xFFFF_8000_4000_0000);
        let physical = PhysAddr::new(0x1_4000_0000);
        set_x86_giant_pages(true);
        for format in [Format::X86_64, Format::X86_64La57, Format::AArch64, Format::Sv48, Format::Sv57] {
            assert!(format.giant_pages(), "{format:?}");
            let (mut memory, mut tables) = setup_in(16, format);
            assert_eq!(PageSize::Size1G.bytes(), giant);
            let crooked = tables.map(virt, PhysAddr::new(0x20_0000), PageSize::Size1G, RW, &mut memory);
            assert_eq!(crooked, Err(MapError::Misaligned), "{format:?}");
            let half = tables.map(virt.add(giant / 2), PhysAddr::new(giant / 2), PageSize::Size1G, RW, &mut memory);
            assert_eq!(half, Err(MapError::Misaligned), "{format:?}: half a GiB is not a GiB");
            tables.map(virt, physical, PageSize::Size1G, RW | Flags::GLOBAL, &mut memory).unwrap();
            // The root and the tables down to the giant entry.
            assert_eq!(memory.used(), u64::from(format.levels()) - 2, "{format:?}");
            let t = tables.translate(virt.add(0x1234_5678)).unwrap();
            assert_eq!(t.physical, PhysAddr::new(0x1_4000_0000 + 0x1234_5678), "{format:?}");
            assert_eq!(t.page_size, giant, "{format:?}");
            assert!(t.flags.contains(Flags::HUGE | Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE), "{format:?}");
            assert_eq!(tables.translate(virt.add(giant)), None, "{format:?}: the next GiB");
            assert_eq!(tables.translate(VirtAddr::new(virt.as_u64() - 1)), None, "{format:?}: the GiB below");
            let small = tables.map(virt.add(5 * PAGE_SIZE), PhysAddr::new(0), PageSize::Size4K, RW, &mut memory);
            assert_eq!(small, Err(MapError::HugePageInTheWay), "{format:?}");
            let big = tables.map(virt.add(BIG), PhysAddr::new(0), PageSize::Size2M, RW, &mut memory);
            assert_eq!(big, Err(MapError::HugePageInTheWay), "{format:?}");
            let again = tables.map(virt, physical, PageSize::Size1G, RW, &mut memory);
            assert_eq!(again, Err(MapError::AlreadyMapped), "{format:?}");
            assert_eq!(tables.next_present(VirtAddr::new(0xFFFF_8000_0000_0000), virt.add(giant)), Some(virt), "{format:?}");
            assert_eq!(tables.next_present(virt.add(giant), virt.add(4 * giant)), None, "{format:?}");
            // Neither a 4 KiB page nor a 2 MiB one to take away or split.
            assert_eq!(tables.unmap(virt), None, "{format:?}");
            assert_eq!(tables.unmap_big(virt), None, "{format:?}");
            assert_eq!(tables.split(virt, &mut memory), Ok(false), "{format:?}");
            assert_eq!(tables.translate(virt).map(|t| t.page_size), Some(giant), "{format:?}: still there");
        }
        // As the CPU reads them: x86 bit 7 at the PDPT; AArch64 a block
        // (bit 1 clear) at its level 1; RISC-V a leaf (R set) at level 3.
        let entry_of = |format: Format| {
            let (mut memory, mut tables) = setup_in(16, format);
            tables.map(virt, physical, PageSize::Size1G, RW, &mut memory).unwrap();
            leaf_bits(&tables, virt)
        };
        assert_eq!(entry_of(Format::X86_64) & (Flags::HUGE.bits() | ADDRESS_MASK), Flags::HUGE.bits() | 0x1_4000_0000);
        assert_eq!(entry_of(Format::AArch64) & (a64::TABLE_OR_PAGE | a64::VALID), a64::VALID);
        assert_eq!(entry_of(Format::Sv48) & (rv::READ | rv::VALID), rv::READ | rv::VALID);
        assert_eq!((entry_of(Format::Sv48) >> rv::PPN_SHIFT) << 12, 0x1_4000_0000);
        set_x86_giant_pages(false);
        for format in [Format::X86_64, Format::X86_64La57, Format::LoongArch, Format::Sv39] {
            let (mut memory, mut tables) = setup_in(16, format);
            let refused = tables.map(VirtAddr::new(0x4000_0000), physical, PageSize::Size1G, RW, &mut memory);
            assert_eq!(refused, Err(MapError::Unsupported), "{format:?}");
            assert_eq!(memory.used(), 1, "{format:?}: the root alone, no table made for it");
        }
    }

    /// A giant page's frames go back whole with the tables (K91), as a
    /// big page's do: owned, every frame in it is freed once.
    #[test]
    fn destroy_frees_an_owned_giant_page_frame_by_frame() {
        /// Tables from `FakeMemory`; the giant page's frames counted, in
        /// order (FakeMemory's own check for a double free is a search
        /// of everything freed: too slow for 262,144).
        struct Counted {
            memory: FakeMemory,
            next: u64,
        }
        impl FrameSource for Counted {
            fn allocate_frame(&mut self) -> Option<PhysAddr> {
                self.memory.allocate_frame()
            }
            fn free_frame(&mut self, frame: PhysAddr) {
                if frame.as_u64() >= 0x1_4000_0000 {
                    assert_eq!(frame.as_u64(), self.next, "each frame once, in order");
                    self.next += PAGE_SIZE;
                } else {
                    self.memory.free_frame(frame);
                }
            }
        }
        let (memory, mut tables) = setup_in(16, Format::Sv48);
        let mut counted = Counted { memory, next: 0x1_4000_0000 };
        let virt = VirtAddr::new(0x40_0000_0000);
        tables.map(virt, PhysAddr::new(0x1_4000_0000), PageSize::Size1G, RW | Flags::OWNED, &mut counted).unwrap();
        tables.destroy(&mut counted);
        assert_eq!(counted.next, 0x1_4000_0000 + (1 << 30));
        assert_eq!(counted.memory.used(), 0, "the tables freed too");
    }

    // ---- jit-1: W^X in every format ------------------------------------

    /// No format maps a page a program may both write and run: refused
    /// before any table is made for it, for 4 KiB and 2 MiB pages alike.
    /// Writable data, code, and the kernel's own pages still map.
    #[test]
    fn no_format_maps_a_page_writable_and_executable() {
        let data = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let code = Flags::USER | Flags::OWNED;
        let both = Flags::USER | Flags::WRITABLE | Flags::OWNED;
        for format in SHAPES {
            let (mut memory, mut tables) = setup_in(64, format);
            let used = memory.used();
            for (n, size) in [PageSize::Size4K, PageSize::Size2M].into_iter().enumerate() {
                let virt = VirtAddr::new(0x4000_0000 + n as u64 * BIG);
                assert_eq!(tables.map(virt, PhysAddr::new(0x20_0000), size, both, &mut memory), Err(MapError::WritableAndExecutable), "{format:?} {size:?}");
                assert_eq!(tables.translate(virt), None, "{format:?} {size:?}: nothing mapped");
            }
            assert_eq!(memory.used(), used, "{format:?}: no table made for a refused page");
            let at = |n: u64| VirtAddr::new(0x4000_0000 + n * PAGE_SIZE);
            tables.map(at(0), PhysAddr::new(0x7000), PageSize::Size4K, data, &mut memory).unwrap();
            tables.map(at(1), PhysAddr::new(0x8000), PageSize::Size4K, code, &mut memory).unwrap();
            // The kernel's own page, writable and runnable by it: not a
            // program's, never asked about here.
            tables.map(at(2), PhysAddr::new(0x9000), PageSize::Size4K, Flags::WRITABLE, &mut memory).unwrap();
            let read = |n: u64| tables.translate(at(n)).unwrap().flags;
            assert!(read(0).contains(Flags::WRITABLE | Flags::NO_EXECUTE), "{format:?}: data");
            assert!(!read(1).contains(Flags::WRITABLE) && !read(1).contains(Flags::NO_EXECUTE), "{format:?}: code");
        }
    }

    /// The check reads each CPU's own bits: hand-made entries, W and X
    /// for a program in each format's words, are found; take any one of
    /// the three away and they are not.
    #[test]
    fn the_check_reads_each_formats_bits() {
        let x86 = Flags::PRESENT.bits() | Flags::USER.bits() | Flags::WRITABLE.bits();
        assert!(Format::X86_64.user_writable_and_executable(x86));
        assert!(Format::X86_64La57.user_writable_and_executable(x86));
        assert!(!Format::X86_64.user_writable_and_executable(x86 | Flags::NO_EXECUTE.bits()));
        assert!(!Format::X86_64.user_writable_and_executable(x86 & !Flags::WRITABLE.bits()));
        assert!(!Format::X86_64.user_writable_and_executable(x86 & !Flags::USER.bits()));
        let a64 = a64::VALID | a64::TABLE_OR_PAGE | a64::USER | a64::NO_KERNEL_EXECUTE;
        assert!(Format::AArch64.user_writable_and_executable(a64));
        assert!(!Format::AArch64.user_writable_and_executable(a64 | a64::NO_USER_EXECUTE));
        assert!(!Format::AArch64.user_writable_and_executable(a64 | a64::READ_ONLY));
        assert!(!Format::AArch64.user_writable_and_executable(a64 & !a64::USER));
        let rv = rv::VALID | rv::READ | rv::WRITE | rv::EXECUTE | rv::USER;
        for format in [Format::Sv39, Format::Sv48, Format::Sv57] {
            assert!(format.user_writable_and_executable(rv), "{format:?}");
            for bit in [rv::WRITE, rv::EXECUTE, rv::USER] {
                assert!(!format.user_writable_and_executable(rv & !bit), "{format:?} without {bit:#x}");
            }
        }
        let la = la::VALID | la::USER | la::WRITABLE;
        assert!(Format::LoongArch.user_writable_and_executable(la));
        assert!(!Format::LoongArch.user_writable_and_executable(la | la::NO_EXECUTE));
        assert!(!Format::LoongArch.user_writable_and_executable(la & !la::WRITABLE));
        assert!(!Format::LoongArch.user_writable_and_executable(la & !la::USER), "the kernel's (PLV 0)");
        assert!(!Format::LoongArch.user_writable_and_executable(la::VALID | (1 << 2) | la::WRITABLE), "PLV 1: not a program's");
    }

    /// A 2 MiB page is split into what it was (K91) - and a split never
    /// makes a page a program may write and run.
    #[test]
    fn a_split_keeps_w_xor_x() {
        for format in SHAPES {
            let (mut memory, mut tables) = setup_in(64, format);
            let virt = VirtAddr::new(0x4000_0000);
            let code = Flags::USER | Flags::OWNED;
            tables.map(virt, PhysAddr::new(0x20_0000), PageSize::Size2M, code, &mut memory).unwrap();
            assert_eq!(tables.split(virt, &mut memory), Ok(true), "{format:?}");
            let t = tables.translate(virt.add(5 * PAGE_SIZE)).unwrap();
            assert!(!t.flags.contains(Flags::WRITABLE) && !t.flags.contains(Flags::NO_EXECUTE), "{format:?}: still code, still not writable");
            // A big entry a program could write and run, put there by
            // hand (no map path makes one): its split is refused, and
            // it is left as it was.
            let other = VirtAddr::new(0x8000_0000);
            tables.map(other, PhysAddr::new(0x40_0000), PageSize::Size2M, code, &mut memory).unwrap();
            let planted = format.leaf_entry(PhysAddr::new(0x40_0000), PageSize::Size2M, code | Flags::WRITABLE);
            assert!(format.user_writable_and_executable(planted), "{format:?}");
            let (table, i) = tables.window(other).unwrap();
            table[i] = planted;
            assert_eq!(tables.split(other, &mut memory), Err(MapError::WritableAndExecutable), "{format:?}: split");
            assert_eq!(tables.window(other).map(|(table, i)| table[i]), Some(planted), "{format:?}: left as it was");
        }
    }
}

