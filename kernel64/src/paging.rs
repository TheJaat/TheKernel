//! Page tables: the map from virtual to physical addresses.
//!
//! x86_64 and AArch64 walk the same kind of tree - four levels, 512
//! entries each, nine bits of the address per level - and differ only
//! in what the bits of one entry mean. So there is one implementation,
//! and a `Format` that says how to write an entry and how to read one
//! back, and the tree's shape (K162): how many levels (`levels`) and
//! how many bits of the address each takes (`index_bits`). x86_64 with
//! LA57 has five; RISC-V's Sv39, Sv48 and Sv57 three, four and five;
//! LoongArch64's four (K170), walked by the kernel's own TLB refill;
//! i686 with PAE three (K175), the root only four entries.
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
    /// ARMv7's long descriptors (LPAE): a 40-bit output address, bits
    /// 12-39, with 4 KiB pages only.
    pub const LPAE_ADDRESS_MASK: u64 = 0x0000_00FF_FFFF_F000;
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

/// Whether a page may be mapped uncached (`Flags::WRITE_THROUGH` taken
/// as "not cached"): everywhere but a RISC-V CPU without Svpbmt, where
/// the entry cannot say it and the machine's address map decides
/// (k206-1: `device.rs` then says what that means for a device that
/// does not see the caches).
pub fn uncached_possible() -> bool {
    RV_MEMORY_KINDS.load(core::sync::atomic::Ordering::Relaxed)
}

/// What the kernel could do for DMA memory of a device that does not
/// see the caches (k206-1), as the log says it: map it uncached (not on
/// a RISC-V CPU without Svpbmt) and write the caches back (not on one
/// without Zicbom). Only with both is every driver served; with Zicbom
/// alone, the drivers that sync around each transfer (virtio's queues,
/// K164) still are.
pub fn noncoherent_how(uncached: bool, written_back: bool) -> &'static str {
    match (uncached, written_back) {
        (true, true) => "mapped uncached",
        (true, false) => "mapped uncached, but what the CPU holds of it could not be written back first (no Zicbom): a dirty line may land on the device's data",
        (false, true) => "NOT mapped uncached (this CPU has no Svpbmt): only drivers that sync around each transfer (virtio's) are served",
        (false, false) => "neither mapped uncached (no Svpbmt) nor synced (no Zicbom): its driver may read stale data",
    }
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
    /// Sv32's page number (K175): bits 10-31, 22 bits - 34 bits of
    /// address. The entry is 32 bits: nothing above it.
    pub const SV32_PPN_MASK: u64 = (1 << 22) - 1;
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
    /// i686 with PAE (K175): 32-bit virtual addresses, three levels of
    /// 8-byte entries. The root, the PDPT, has 4 entries (bits 31-30 of
    /// the address), each a page directory of 512 (bits 29-21) - a PD
    /// entry with HUGE is a 2 MiB page - over page tables of 512 (bits
    /// 20-12). The entries below the root are x86_64's bit for bit,
    /// NO_EXECUTE at bit 63 included; that bit is only valid with
    /// EFER.NXE set (else it is reserved and every access through the
    /// entry faults), so the i686 kernel turns NXE on before loading a
    /// tree that uses it. The root's entries are not: they take P, PWT
    /// and PCD only, and RW, US, the accessed bit and NX are reserved
    /// there - a #GP at `mov cr3` on real CPUs - so `table_entry` writes
    /// P alone at the root.
    ///
    /// The address field is x86_64's (bits 12-51), but a PAE CPU gives at
    /// most MAXPHYADDR bits of it (36 on most, 52 at most): the frame
    /// allocator, not this code, keeps frames below that. CR3 holds 32
    /// bits, so the root must be a frame below 4 GiB (it is a whole page
    /// here, more than the 32-byte alignment the PDPT needs). The CPU
    /// reads the four PDPT entries into registers at `mov cr3`: a root
    /// entry made later is not seen until CR3 is loaded again - which is
    /// why the kernel's two are made at once (`fill_kernel_slots`). A
    /// program's two (entries 0 and 1) are made by the first `map` below
    /// each: the i686 kernel reloads CR3 after that, or makes both when
    /// the address space is made.
    ///
    /// With the 2/2 split (K175's decision) the kernel's half is root
    /// entries 2 and 3, from 0x8000_0000.
    X86Pae,
    /// ARMv7-A with LPAE, the long-descriptor format (K175, k175-armv7-1):
    /// 32-bit virtual addresses over three levels of 8-byte entries, the
    /// tree PAE's shape - a first level of 4 (bits 31-30), then 512 and
    /// 512, a level-2 block of 2 MiB. The entries are AArch64's
    /// VMSAv8-64 descriptors (the long-descriptor format is their
    /// origin): VALID and TABLE_OR_PAGE, AttrIndx into MAIR0, AP[2:1],
    /// SH, AF, nG, PXN at 53, the OS's bits from 55; the output address is
    /// 40 bits (12-39). One difference: bit 54 is XN, execute-never for
    /// everyone, where AArch64's (with two privilege levels) is UXN, for
    /// programs only - so the kernel's code has neither bit, not UXN.
    ///
    /// Two roots, as AArch64's (`shares_kernel_root` false): with the
    /// 2/2 split TTBCR's T0SZ and T1SZ are both 1, so TTBR0 translates
    /// 0..0x8000_0000 and TTBR1 0x8000_0000 up, each from a first level of
    /// 2 entries indexed by bit 30. The tree here indexes its root by bits
    /// 31-30, so a program's tree uses its root's entries 0 and 1 (TTBR0
    /// at the root) and the kernel's tree entries 2 and 3
    /// (`kernel_slots`): TTBR1 holds the kernel root's address plus 16,
    /// where entry 2 is - the 16-byte alignment T1SZ 1 asks for.
    ArmLpae,
    /// RV32's Sv32 (K175, k175-rv32-1): 32-bit virtual addresses over
    /// two levels of 1024 four-byte entries - the root indexed by bits
    /// 31-22, where a leaf is a 4 MiB megapage, then a table indexed by
    /// bits 21-12. An entry is RISC-V's (V R W X U G A D, the OS's bits
    /// 8-9) with a 22-bit page number at bits 10-31: 34 bits of physical
    /// address. No Svpbmt (it is RV64's): the memory kinds come from the
    /// machine's address map, as on a 64-bit hart without it.
    ///
    /// One root register for both halves (`satp`), as the other RISC-V
    /// formats: the kernel's half is the root's entries 512-1023, from
    /// 0x8000_0000 (the 2/2 split), copied into every process's root.
    Sv32,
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
    } else if cfg!(target_arch = "x86") {
        Format::X86Pae
    } else if cfg!(target_arch = "arm") {
        Format::ArmLpae
    } else if cfg!(target_arch = "riscv32") {
        Format::Sv32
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
    /// Sv48, Sv57; 32 with PAE.
    pub const fn va_bits(self) -> u32 {
        match self {
            Format::X86Pae | Format::ArmLpae | Format::Sv32 => 32,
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
            // A page of 4-byte entries.
            Format::Sv32 => 10,
            _ => 9,
        }
    }

    /// The bytes one entry takes: 8, but Sv32's 4 (K175).
    pub const fn entry_bytes(self) -> usize {
        match self {
            Format::Sv32 => 4,
            _ => 8,
        }
    }

    /// The entries in one table.
    pub const fn entries(self) -> usize {
        1 << self.index_bits()
    }

    /// The entries the root has: a table's, or fewer when the levels do
    /// not divide the address evenly - PAE's 4, AArch64's 2 and 64 with
    /// 16 and 64 KiB pages. (The root is still a whole page.)
    pub const fn root_entries(self) -> usize {
        let shift = PAGE_SIZE.trailing_zeros() + self.index_bits() * (self.levels() - 1);
        let left = self.va_bits() - shift;
        if left < self.index_bits() { 1 << left } else { self.entries() }
    }

    /// Where the address space ends, for a format whose addresses are
    /// not sign-extended (K175): 4 GiB with PAE, whose addresses are all
    /// 32 bits. None for the 64-bit formats, whose bits above `va_bits`
    /// are the sign - the upper half - and not out of range.
    pub const fn limit(self) -> Option<u64> {
        match self {
            Format::X86Pae | Format::ArmLpae | Format::Sv32 => Some(1 << self.va_bits()),
            _ => None,
        }
    }

    /// Whether `virt` is an address the tree can hold: below `limit`.
    pub const fn holds(self, virt: VirtAddr) -> bool {
        match self.limit() {
            Some(limit) => virt.as_u64() < limit,
            None => true,
        }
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

    /// The root's entries for the kernel's half: its upper half - with
    /// PAE's root of 4, entries 2 and 3, from 0x8000_0000 (the 2/2
    /// split). A format with a second root register for the kernel
    /// (`shares_kernel_root` false) has a lower root that is all
    /// programs'; there the bound stays a full table's half, as it was -
    /// but for a 32-bit one (LPAE), whose root is PAE's four entries.
    fn kernel_slots(self) -> core::ops::Range<usize> {
        let n = if self.shares_kernel_root() || self.limit().is_some() { self.root_entries() } else { self.entries() };
        n / 2..n
    }

    /// Whether every address space has the kernel's half in its own
    /// root. Not on AArch64, LoongArch nor ARMv7 with LPAE: a second root
    /// register holds the kernel's (TTBR1, PGDH, TTBR1).
    fn shares_kernel_root(self) -> bool {
        !matches!(self, Format::AArch64 | Format::LoongArch | Format::ArmLpae)
    }

    fn is_x86(self) -> bool {
        matches!(self, Format::X86_64 | Format::X86_64La57 | Format::X86Pae)
    }

    /// Whether the entry is in use. Bit 0 on all.
    fn is_present(self, entry: u64) -> bool {
        entry & 1 != 0
    }

    /// Whether a present entry above the last level points at a table
    /// (rather than being a big page itself).
    fn is_table(self, entry: u64) -> bool {
        match self {
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => entry & Flags::HUGE.bits() == 0,
            Format::AArch64 | Format::ArmLpae => entry & a64::TABLE_OR_PAGE != 0,
            Format::Sv39 | Format::Sv48 | Format::Sv57 | Format::Sv32 => entry & (rv::READ | rv::WRITE | rv::EXECUTE) == 0,
            Format::LoongArch => entry & la::BIG == 0,
        }
    }

    /// The physical address in an entry that points at a table or a
    /// 4 KiB page.
    fn address(self, entry: u64) -> u64 {
        match self {
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => entry & ADDRESS_MASK,
            Format::AArch64 => entry & a64::ADDRESS_MASK,
            Format::ArmLpae => entry & a64::LPAE_ADDRESS_MASK,
            Format::Sv39 | Format::Sv48 | Format::Sv57 => ((entry >> rv::PPN_SHIFT) & rv::PPN_MASK) << 12,
            Format::Sv32 => ((entry >> rv::PPN_SHIFT) & rv::SV32_PPN_MASK) << 12,
            Format::LoongArch => entry & la::ADDRESS_MASK,
        }
    }

    /// An entry at `level` that points at the table in `frame`.
    ///
    /// Intermediate entries are permissive - writable, executable - and
    /// the leaf decides. The CPU takes the most restrictive combination
    /// along the walk, so this restricts nothing.
    fn table_entry(self, frame: PhysAddr, user: bool, level: u32) -> u64 {
        match self {
            // PAE's root: P and the address only (see `Format::X86Pae`).
            Format::X86Pae if level == self.levels() => frame.as_u64() | Flags::PRESENT.bits(),
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => {
                let mut flags = Flags::PRESENT | Flags::WRITABLE;
                if user {
                    flags |= Flags::USER;
                }
                frame.as_u64() | flags.bits()
            }
            // An AArch64 table entry restricts nothing unless asked to;
            // nor an LPAE one (its APTable, XNTable and PXNTable left 0).
            Format::AArch64 | Format::ArmLpae => frame.as_u64() | a64::VALID | a64::TABLE_OR_PAGE,
            // Nor a RISC-V one: R, W, X clear say "a table", and U must
            // be clear above the leaf.
            Format::Sv39 | Format::Sv48 | Format::Sv57 | Format::Sv32 => (frame.as_u64() >> 12) << rv::PPN_SHIFT | rv::VALID,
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
            // PAE's entries are x86_64's bit for bit, NX at bit 63 (only
            // with EFER.NXE, which the i686 kernel turns on when its CPU
            // has NX - X86_NO_EXECUTE says it).
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => {
                // Without NX no entry can say "not executable".
                let nx = X86_NO_EXECUTE.load(core::sync::atomic::Ordering::Relaxed);
                let user_writable = Flags::USER.bits() | Flags::WRITABLE.bits();
                nx && entry & user_writable == user_writable && entry & Flags::NO_EXECUTE.bits() == 0
            }
            // LPAE's long descriptors are AArch64's: AP[2:1] at bits 7:6
            // (01, writable at PL1 and PL0: USER without READ_ONLY), and
            // bit 54 - ARMv7's XN, for every level; UXN on AArch64 - the
            // one that keeps a program from running the page. PXN (53)
            // is the kernel's, not asked about.
            Format::AArch64 | Format::ArmLpae => entry & a64::USER != 0 && entry & a64::READ_ONLY == 0 && entry & a64::NO_USER_EXECUTE == 0,
            // Sv32's low bits are Sv39's: R W X at 1-3, U at 4.
            Format::Sv39 | Format::Sv48 | Format::Sv57 | Format::Sv32 => {
                let all = rv::USER | rv::WRITE | rv::EXECUTE;
                entry & all == all
            }
            Format::LoongArch => entry & la::USER == la::USER && entry & la::WRITABLE != 0 && entry & la::NO_EXECUTE == 0,
        }
    }

    /// An existing table entry at `level`, changed so that a user
    /// mapping below it works. x86 needs USER at every level, not just
    /// the leaf - but for PAE's root, where it is reserved (a PDPT entry
    /// carries no permissions); AArch64 and RISC-V look only at the leaf.
    fn table_entry_for_user(self, entry: u64, level: u32) -> u64 {
        let pae_root = self == Format::X86Pae && level == self.levels();
        if self.is_x86() && !pae_root { entry | Flags::USER.bits() } else { entry }
    }

    /// The entry that maps a page of `size` at `phys` with `flags`.
    fn leaf_entry(self, phys: PhysAddr, size: PageSize, flags: Flags) -> u64 {
        match self {
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => {
                let huge = match size {
                    PageSize::Size2M => Flags::HUGE,
                    PageSize::Size4K => Flags::NONE,
                };
                // HUGE means "PAT" in a 4 KiB entry; never let a caller set it there.
                let flags = (flags.without(Flags::HUGE) | Flags::PRESENT | huge).bits();
                phys.as_u64() | (flags & FLAG_MASK)
            }
            Format::AArch64 | Format::ArmLpae => {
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
                // (ARMv7's bit 54 is XN, for the kernel too: its code
                // goes without it - programs cannot reach a kernel page.)
                entry |= if flags.contains(Flags::NO_EXECUTE) {
                    a64::NO_KERNEL_EXECUTE | a64::NO_USER_EXECUTE
                } else if user {
                    a64::NO_KERNEL_EXECUTE
                } else if self == Format::ArmLpae {
                    0
                } else {
                    a64::NO_USER_EXECUTE
                };
                if flags.contains(Flags::OWNED) {
                    entry |= a64::OWNED;
                }
                entry
            }
            Format::Sv39 | Format::Sv48 | Format::Sv57 | Format::Sv32 => {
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
                entry |= if self == Format::Sv32 || !RV_MEMORY_KINDS.load(core::sync::atomic::Ordering::Relaxed) {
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
                if size == PageSize::Size2M {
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
            Format::X86_64 | Format::X86_64La57 | Format::X86Pae => Flags(entry & FLAG_MASK),
            Format::AArch64 | Format::ArmLpae => {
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
            Format::Sv39 | Format::Sv48 | Format::Sv57 | Format::Sv32 => {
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
}

impl PageSize {
    pub const fn bytes(self) -> u64 {
        match self {
            PageSize::Size4K => PAGE_SIZE,
            PageSize::Size2M => BIG,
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
    /// The virtual address is past the format's `limit` (K175: 4 GiB
    /// with PAE).
    OutOfRange,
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

/// One table: `Format::entries` of them, 8 bytes each - or 4 with
/// Sv32 (K175). Read and written by `get` and `set` with the entry
/// widened to a u64, so the rest of this file is the same for both.
enum Table<'a> {
    Wide(&'a mut [u64]),
    Narrow(&'a mut [u32]),
}

impl Table<'_> {
    fn get(&self, i: usize) -> u64 {
        match self {
            Table::Wide(entries) => entries[i],
            Table::Narrow(entries) => u64::from(entries[i]),
        }
    }

    fn set(&mut self, i: usize, entry: u64) {
        match self {
            Table::Wide(entries) => entries[i] = entry,
            // An Sv32 entry is 32 bits: nothing above them is ever made.
            Table::Narrow(entries) => entries[i] = entry as u32,
        }
    }

    fn len(&self) -> usize {
        match self {
            Table::Wide(entries) => entries.len(),
            Table::Narrow(entries) => entries.len(),
        }
    }

    fn fill_zero(&mut self) {
        match self {
            Table::Wide(entries) => entries.fill(0),
            Table::Narrow(entries) => entries.fill(0),
        }
    }

    /// Entries `range` copied from `source`, a table of the same width.
    fn copy_from(&mut self, range: core::ops::Range<usize>, source: &Table<'_>) {
        for i in range {
            self.set(i, source.get(i));
        }
    }
}

/// A big page's size: 2 MiB with 4 KiB pages; 32 or 512 MiB with
/// AArch64's 16 or 64 KiB (K205); 4 MiB with Sv32 (K175).
/// `PageSize::Size2M` is this size, whatever it is: the name is the
/// common case's. The tree's own is `format.covers(2)`, which this is
/// for the CPU built for (a check below); the host tests' trees of
/// other formats use theirs.
const BIG: u64 = BIG_PAGE_SIZE;
const _: () = assert!(Format::NATIVE.covers(2) == BIG);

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
        tables.table(root).fill_zero();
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
            let mut target = tables.table(tables.root);
            target.copy_from(slots, &source);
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
        let mut shadow = self.table(frame);
        let source = self.table(self.root);
        shadow.copy_from(0..slots.start, &source);
        shadow.copy_from(slots, &kernel_part.table(kernel_part.root));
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
        let mut root = self.table(self.root);
        for slot in self.format.kernel_slots() {
            // A big page in the root itself (Sv32's 4 MiB megapages of
            // the direct map, K175) is there for good as it is.
            let entry = root.get(slot);
            if self.format.is_present(entry) && !self.format.is_table(entry) {
                continue;
            }
            self.next_table(&mut root, slot, self.format.levels(), false, frames)?;
        }
        Ok(())
    }

    /// Frees the lower half: every page table, and every OWNED frame.
    /// The upper half belongs to the kernel and is left alone.
    pub fn destroy(self, frames: &mut impl FrameSource) {
        let mut root = self.table(self.root);
        for slot in 0..self.format.kernel_slots().start {
            let entry = root.get(slot);
            if !self.format.is_present(entry) {
                continue;
            }
            if self.format.is_table(entry) {
                self.free_table(PhysAddr::new(self.format.address(entry)), self.format.levels() - 1, frames);
            } else {
                // A big page in the root (Sv32, K175): its frames, as
                // `free_table` frees a level-2 page's.
                self.free_big(entry, frames);
            }
            root.set(slot, 0);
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
        for i in 0..table.len() {
            let entry = table.get(i);
            if !self.format.is_present(entry) {
                continue;
            }
            let leaf = level == 1 || !self.format.is_table(entry);
            if !leaf {
                self.free_table(PhysAddr::new(self.format.address(entry)), level - 1, frames);
            } else if level == 2 {
                self.free_big(entry, frames);
            } else if self.format.flags(entry, false).contains(Flags::OWNED) {
                frames.free_frame(PhysAddr::new(self.format.address(entry)));
            }
        }
        frames.free_frame(frame);
    }

    /// A big page's frames given back, if they are the space's own: a
    /// 2 MiB page's 512 (K91), the format's big page's in general.
    fn free_big(&self, entry: u64, frames: &mut impl FrameSource) {
        if !self.format.flags(entry, true).contains(Flags::OWNED) {
            return;
        }
        let big = self.format.covers(2);
        let first = self.format.address(entry) & !(big - 1);
        for n in 0..big / PAGE_SIZE {
            frames.free_frame(PhysAddr::new(first + n * PAGE_SIZE));
        }
    }

    /// The format the tree is written in.
    pub fn format(&self) -> Format {
        self.format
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
    fn table(&self, frame: PhysAddr) -> Table<'_> {
        let at = frame.as_u64().wrapping_add(self.offset) as usize;
        // SAFETY: the contract of `new`/`set_offset` makes this a valid
        // address of a page table of the format's entries, aligned to a
        // page. The returned reference is only ever used within one
        // method call, with no other reference to the same table alive.
        unsafe {
            match self.format.entry_bytes() {
                4 => Table::Narrow(core::slice::from_raw_parts_mut(at as *mut u32, self.format.entries())),
                _ => Table::Wide(core::slice::from_raw_parts_mut(at as *mut u64, self.format.entries())),
            }
        }
    }

    /// The table at `frame` as 8-byte entries, for the tests' own looks.
    #[cfg(test)]
    #[allow(clippy::mut_from_ref)]
    fn wide(&self, frame: PhysAddr) -> &mut [u64] {
        assert_eq!(self.format.entry_bytes(), 8, "wide() on a table of 4-byte entries");
        // SAFETY: as `table`.
        unsafe { core::slice::from_raw_parts_mut(frame.as_u64().wrapping_add(self.offset) as *mut u64, self.format.entries()) }
    }

    /// The entry at `level` for `virt`.
    fn index(&self, virt: VirtAddr, level: u32) -> usize {
        self.format.index(virt, level)
    }

    /// The table that entry `table[i]` points to, creating it if absent.
    /// `level` is `table`'s own.
    fn next_table(
        &self,
        table: &mut Table<'_>,
        i: usize,
        level: u32,
        user: bool,
        frames: &mut impl FrameSource,
    ) -> Result<PhysAddr, MapError> {
        let entry = table.get(i);
        if self.format.is_present(entry) {
            if !self.format.is_table(entry) {
                return Err(MapError::HugePageInTheWay);
            }
            if user {
                table.set(i, self.format.table_entry_for_user(entry, level));
            }
            return Ok(PhysAddr::new(self.format.address(entry)));
        }

        let frame = frames.allocate_frame().ok_or(MapError::OutOfFrames)?;
        self.table(frame).fill_zero();
        table.set(i, self.format.table_entry(frame, user, level));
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
        // The tree's own big page (Sv32's is 4 MiB, K175).
        let bytes = match size {
            PageSize::Size4K => PAGE_SIZE,
            PageSize::Size2M => self.format.covers(2),
        };
        if !virt.is_aligned(bytes) || !phys.is_aligned(bytes) {
            return Err(MapError::Misaligned);
        }
        if !self.format.holds(virt) {
            return Err(MapError::OutOfRange);
        }
        // W^X (jit-1): checked on the entry itself, before any table is
        // made for it.
        let entry = self.format.leaf_entry(phys, size, flags);
        if self.format.user_writable_and_executable(entry) {
            return Err(MapError::WritableAndExecutable);
        }
        let user = flags.contains(Flags::USER);
        // The level the page's entry is at.
        let target = match size {
            PageSize::Size2M => 2,
            PageSize::Size4K => 1,
        };

        let top = self.format.levels();
        let mut root = self.table(self.root);
        let i = self.index(virt, top);
        // A big page in the root itself: a two-level tree's (Sv32's
        // 4 MiB megapages, K175).
        let mut next = if target == top {
            self.root
        } else {
            let next = self.next_table(&mut root, i, top, user, frames)?;
            // The root for user mode sees the same lower half (K94).
            if let Some(shadow) = self.shadow {
                if i < self.format.kernel_slots().start {
                    self.table(shadow).set(i, root.get(i));
                }
            }
            next
        };
        // Down to the table that holds the page's entry.
        for level in (target + 1..top).rev() {
            let mut table = self.table(next);
            next = self.next_table(&mut table, self.index(virt, level), level, user, frames)?;
        }
        let mut leaf = self.table(next);
        let i = self.index(virt, target);
        if self.format.is_present(leaf.get(i)) {
            return Err(MapError::AlreadyMapped);
        }
        leaf.set(i, entry);
        Ok(())
    }

    /// The physical address of the table of 4 KiB entries that holds
    /// `virt`'s entry, made - with the tables above it - if it is not
    /// there (k175-8): for a window whose entries the kernel writes
    /// itself, page by page, without a walk (memory::windows's temporary
    /// mappings). Kernel addresses only; a big page there is in the way.
    pub fn leaf_table(&mut self, virt: VirtAddr, frames: &mut impl FrameSource) -> Result<PhysAddr, MapError> {
        if !self.format.holds(virt) {
            return Err(MapError::OutOfRange);
        }
        let top = self.format.levels();
        // (k175-rv32-2's merge: tables are `Table`s since k175-rv32-1.)
        let mut root = self.table(self.root);
        let mut next = self.next_table(&mut root, self.index(virt, top), top, false, frames)?;
        for level in (2..top).rev() {
            let mut table = self.table(next);
            next = self.next_table(&mut table, self.index(virt, level), level, false, frames)?;
        }
        Ok(next)
    }

    /// The entry `map` writes for a 4 KiB page of `phys` with `flags`
    /// (k175-8: what a temporary mapping's slot is given).
    pub fn page_entry(&self, phys: PhysAddr, flags: Flags) -> u64 {
        self.format.leaf_entry(phys, PageSize::Size4K, flags)
    }

    /// Removes the 4 KiB mapping at `virt` and returns the frame it
    /// pointed to - or None if there was none. The tables themselves are
    /// kept (they are cheap and likely to be used again).
    ///
    /// The caller must flush the TLB entry for `virt`: until then the
    /// CPU may still use the old translation.
    pub fn unmap(&mut self, virt: VirtAddr) -> Option<PhysAddr> {
        if !self.format.holds(virt) {
            return None;
        }
        let mut table = self.table(self.root);
        for level in (2..=self.format.levels()).rev() {
            let entry = table.get(self.index(virt, level));
            if !self.format.is_present(entry) || !self.format.is_table(entry) {
                return None;
            }
            table = self.table(PhysAddr::new(self.format.address(entry)));
        }
        let i = self.index(virt, 1);
        let entry = table.get(i);
        if !self.format.is_present(entry) {
            return None;
        }
        table.set(i, 0);
        Some(PhysAddr::new(self.format.address(entry)))
    }

    /// The page directory's entry for the 2 MiB window `virt` is in, and
    /// the table it is in - None if the tables above it are not there.
    fn window(&mut self, virt: VirtAddr) -> Option<(Table<'_>, usize)> {
        if !self.format.holds(virt) {
            return None;
        }
        let mut table = self.table(self.root);
        for level in (3..=self.format.levels()).rev() {
            let entry = table.get(self.index(virt, level));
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
        self.window(virt).is_none_or(|(table, i)| !format.is_present(table.get(i)))
    }

    /// Splits the 2 MiB page `virt` is in, if it is one, into 512 pages
    /// of 4 KiB: the same frames, the same flags (K91). True if it was.
    /// The caller need not flush: every address translates as before.
    pub fn split(&mut self, virt: VirtAddr, frames: &mut impl FrameSource) -> Result<bool, MapError> {
        let format = self.format;
        let Some((table, i)) = self.window(virt) else { return Ok(false) };
        let entry = table.get(i);
        if !format.is_present(entry) || format.is_table(entry) {
            return Ok(false);
        }
        let flags = format.flags(entry, true).without(Flags::HUGE);
        let first = format.address(entry) & !(format.covers(2) - 1);
        // W^X (jit-1): the small pages are what the big one was - and
        // never a page a program may write and run.
        if format.user_writable_and_executable(format.leaf_entry(PhysAddr::new(first), PageSize::Size4K, flags)) {
            return Err(MapError::WritableAndExecutable);
        }
        let frame = frames.allocate_frame().ok_or(MapError::OutOfFrames)?;
        let mut small = self.table(frame);
        for n in 0..small.len() {
            small.set(n, format.leaf_entry(PhysAddr::new(first + n as u64 * PAGE_SIZE), PageSize::Size4K, flags));
        }
        let (mut table, i) = self.window(virt).expect("found above");
        table.set(i, format.table_entry(frame, flags.contains(Flags::USER), 2));
        Ok(true)
    }

    /// Removes the 2 MiB page that starts at `virt`, if there is one
    /// there, and returns its first frame (K91). As `unmap`, the caller
    /// flushes.
    pub fn unmap_big(&mut self, virt: VirtAddr) -> Option<PhysAddr> {
        let format = self.format;
        let big = format.covers(2);
        if !virt.is_aligned(big) {
            return None;
        }
        let (mut table, i) = self.window(virt)?;
        let entry = table.get(i);
        if !format.is_present(entry) || format.is_table(entry) {
            return None;
        }
        table.set(i, 0);
        Some(PhysAddr::new(format.address(entry) & !(big - 1)))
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
        // Past a 32-bit tree's top the indices would wrap round to 0.
        let end = match self.format.limit() {
            Some(limit) if end.as_u64() > limit => VirtAddr::new(limit),
            _ => end,
        };
        let top = self.format.levels();
        let mut at = virt.as_u64() & !(PAGE_SIZE - 1);
        'look: while at < end.as_u64() {
            let mut table = self.table(self.root);
            for level in (1..=top).rev() {
                let entry = table.get(self.index(VirtAddr::new(at), level));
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
        if !self.format.holds(virt) {
            return None;
        }
        let top = self.format.levels();
        let mut table = self.table(self.root);
        for level in (1..=top).rev() {
            let entry = table.get(self.index(virt, level));
            if !self.format.is_present(entry) {
                return None;
            }
            // The root cannot hold a page itself: not a tree the CPU
            // would walk - but for a two-level tree's (Sv32's 4 MiB
            // megapages, K175), whose root is the level with big pages.
            if level == top && top > 2 && !self.format.is_table(entry) {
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

    /// k206-1: AArch64's line (both answers yes) is what its tests look
    /// for; the three RISC-V cases each say what is missing.
    #[test]
    fn a_non_coherent_device_is_told_what_the_cpu_could_do() {
        assert_eq!(noncoherent_how(true, true), "mapped uncached");
        assert!(noncoherent_how(true, false).contains("no Zicbom") && !noncoherent_how(true, false).contains("Svpbmt"));
        assert!(noncoherent_how(false, true).contains("no Svpbmt") && !noncoherent_how(false, true).contains("Zicbom"));
        assert!(noncoherent_how(false, false).contains("no Svpbmt") && noncoherent_how(false, false).contains("no Zicbom"));
    }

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

    /// k175-8: an entry written by hand into `leaf_table`'s table is the
    /// mapping `map` would have made - PAE's (i686) and x86_64's - and the
    /// table is made once, the next page of the same 2 MiB finding it.
    #[test]
    fn a_leaf_tables_entries_written_by_hand_are_mappings() {
        for format in [Format::X86Pae, Format::X86_64] {
            let (mut memory, mut tables) = setup_in(16, format);
            let virt = if format == Format::X86Pae { 0xF800_0000u64 } else { 0xFFFF_9000_0000_0000 };
            let table = tables.leaf_table(VirtAddr::new(virt), &mut memory).unwrap();
            let used = memory.used();
            assert_eq!(tables.leaf_table(VirtAddr::new(virt + 511 * PAGE_SIZE), &mut memory), Ok(table), "{format:?}: the same table");
            assert_eq!(memory.used(), used, "{format:?}: a second table made");
            assert_ne!(tables.leaf_table(VirtAddr::new(virt + BIG), &mut memory), Ok(table), "{format:?}: the next 2 MiB's table");
            let flags = Flags::WRITABLE | Flags::NO_EXECUTE;
            let entries = (memory.base + table.as_u64()) as *mut u64;
            // SAFETY: the table is a page of the fake memory, 512 entries.
            unsafe { entries.add(3).write(tables.page_entry(PhysAddr::new(0x1_2345_6000), flags)) };
            let found = tables.translate(VirtAddr::new(virt + 3 * PAGE_SIZE + 0x10)).unwrap();
            assert_eq!((found.physical, found.page_size), (PhysAddr::new(0x1_2345_6010), PAGE_SIZE), "{format:?}");
            assert!(found.flags.contains(flags) && !found.flags.contains(Flags::USER), "{format:?}");
            // SAFETY: as above.
            unsafe { entries.add(3).write(0) };
            assert_eq!(tables.translate(VirtAddr::new(virt + 3 * PAGE_SIZE)), None);
            // A big page in the way, and an address the format cannot hold.
            let big = virt + 4 * BIG;
            tables.map(VirtAddr::new(big), PhysAddr::new(0x40_0000), PageSize::Size2M, flags, &mut memory).unwrap();
            assert_eq!(tables.leaf_table(VirtAddr::new(big), &mut memory), Err(MapError::HugePageInTheWay));
        }
        let (mut memory, mut tables) = setup_in(4, Format::X86Pae);
        assert_eq!(tables.leaf_table(VirtAddr::new(1 << 32), &mut memory), Err(MapError::OutOfRange));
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
        let mut table = tables.wide(tables.root);
        for level in (1..=tables.format.levels()).rev() {
            let entry = table[tables.index(virt, level)];
            if level == 1 || !tables.format.is_table(entry) {
                return entry;
            }
            table = tables.wide(PhysAddr::new(tables.format.address(entry)));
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
        let mut table = tables.wide(tables.root);
        for level in (1..=4).rev() {
            let entry = table[index(user, level)];
            assert_ne!(entry & Flags::USER.bits(), 0, "level {level} lacks USER");
            table = tables.wide(PhysAddr::new(entry & ADDRESS_MASK));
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
        let root = tables.wide(tables.root);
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
        let root = tables.wide(tables.root);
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

    const SHAPES: [Format; 9] = [Format::X86_64, Format::X86_64La57, Format::AArch64, Format::Sv39, Format::Sv48, Format::Sv57, Format::LoongArch, Format::X86Pae, Format::ArmLpae];

    /// An address every 64-bit shape can hold: under 2^38, so below
    /// Sv39's top.
    const LOW: u64 = 0x12_3456_7000;

    /// `LOW`, or for a 32-bit shape an address under 4 GiB with nonzero
    /// indices at every level.
    fn low(format: Format) -> u64 {
        if format.limit().is_some() { 0x5234_5000 } else { LOW }
    }

    #[test]
    fn each_shape_takes_a_table_a_level() {
        for format in SHAPES {
            let (mut memory, mut tables) = setup_in(16, format);
            let virt = VirtAddr::new(low(format));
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
        let root = tables.wide(tables.root);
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
        for format in [Format::X86_64La57, Format::Sv39, Format::Sv48, Format::Sv57, Format::LoongArch, Format::X86Pae] {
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
        let root = tables.wide(tables.root);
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
        tables.wide(tables.root)[1] = rv::VALID | rv::READ;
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
    /// line, a big page, one each side of a root entry's line, the
    /// range's first and last - in a range that crosses that line.
    fn sparse_and_dense(memory: &mut FakeMemory, tables: &mut PageTables) -> core::ops::Range<u64> {
        // A root entry's span with 4 KiB pages: 512 GiB; with PAE 1 GiB,
        // and the line at 2 GiB that of the 2/2 split.
        let line = if tables.format.limit().is_some() { 2u64 << 30 } else { 512u64 << 30 };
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
        let empty = if tables.format.limit().is_some() { 3u64 << 30..4u64 << 30 } else { 64u64 << 30..128u64 << 30 };
        assert_eq!(mapped_skipping(&tables, empty), (Vec::new(), 1));
    }

    #[test]
    fn skipping_finds_what_page_by_page_finds_x86() {
        let (memory, tables) = setup(64);
        skipping_finds_what_page_by_page_finds(memory, tables);
    }

    #[test]
    fn skipping_finds_what_page_by_page_finds_in_every_shape() {
        for format in [Format::AArch64, Format::X86_64La57, Format::Sv48, Format::Sv57, Format::X86Pae] {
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

    // ---- K175: i686 with PAE -----------------------------------------

    const PAE: Format = Format::X86Pae;

    #[test]
    fn pae_is_three_levels_under_a_root_of_four() {
        assert_eq!((PAE.va_bits(), PAE.levels(), PAE.index_bits()), (32, 3, 9));
        assert_eq!((PAE.root_entries(), PAE.entries()), (4, 512));
        assert_eq!((PAE.covers(1), PAE.covers(2), PAE.covers(3)), (PAGE_SIZE, 2 << 20, 1 << 30));
        assert_eq!(PAE.limit(), Some(1 << 32));
        // 0xC060_3000: bits 31-30 = 3, 29-21 = 3, 20-12 = 3.
        let virt = VirtAddr::new(0xC060_3000);
        assert_eq!((PAE.index(virt, 3), PAE.index(virt, 2), PAE.index(virt, 1)), (3, 3, 3));
        let virt = VirtAddr::new(0x7FFF_F000);
        assert_eq!((PAE.index(virt, 3), PAE.index(virt, 2), PAE.index(virt, 1)), (1, 511, 511));
        // The top level takes two bits: nothing past entry 3 exists.
        for top in [0u64, 1, 2, 3] {
            assert_eq!(PAE.index(VirtAddr::new(top << 30 | 0x3FFF_F000), 3), top as usize);
        }
        assert!(PAE.holds(VirtAddr::new(0xFFFF_FFFF)) && !PAE.holds(VirtAddr::new(1 << 32)));
        // The 2/2 split: the kernel's half is entries 2 and 3.
        assert_eq!(PAE.kernel_slots(), 2..4);
        // The 64-bit shapes: a root of 512 (with 4 KiB pages), no limit,
        // the kernel's slots the upper 256, as before.
        for format in SHAPES.into_iter().filter(|&f| f.limit().is_none()) {
            assert_eq!((format.root_entries(), format.limit()), (512, None), "{format:?}");
            assert!(format.holds(VirtAddr::new(u64::MAX)));
            assert_eq!(format.kernel_slots(), 256..512, "{format:?}");
        }
    }

    #[test]
    fn pae_root_entries_are_present_and_an_address_only() {
        let (mut memory, mut tables) = setup_in(32, PAE);
        let user = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE;
        // A kernel page first, then a program's under the same root entry:
        // the second walk passes a root entry that exists.
        tables.map(VirtAddr::new(0x0010_0000), PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        tables.map(VirtAddr::new(0x0040_0000), PhysAddr::new(0x8000), PageSize::Size4K, user, &mut memory).unwrap();
        // And one under a new root entry, made for a program.
        tables.map(VirtAddr::new(0x4000_0000), PhysAddr::new(0x9000), PageSize::Size4K, user, &mut memory).unwrap();
        tables.fill_kernel_slots(&mut memory).unwrap();
        let root = tables.wide(tables.root);
        for (n, &entry) in root[..4].iter().enumerate() {
            assert_eq!(entry & FLAG_MASK, Flags::PRESENT.bits(), "root entry {n}: {entry:#x}");
            assert_ne!(entry & ADDRESS_MASK, 0);
        }
        assert!(root[4..].iter().all(|&e| e == 0), "only four root entries");
        // Below the root, x86's table entries: present, writable, and
        // USER where a program's page is below.
        let pd = tables.wide(PhysAddr::new(root[0] & ADDRESS_MASK));
        assert_eq!(pd[2] & 0xFFF, 0x007);
        let pd = tables.wide(PhysAddr::new(root[2] & ADDRESS_MASK));
        assert!(pd.iter().all(|&e| e == 0), "a kernel slot's table, empty");
    }

    #[test]
    fn pae_leaves_are_x86_64s_bit_for_bit() {
        let flag_sets = [
            Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE,
            Flags::NONE,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::USER | Flags::OWNED,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
        ];
        for flags in flag_sets {
            let mut bits = Vec::new();
            for format in [Format::X86_64, PAE] {
                let (mut memory, mut tables) = setup_in(16, format);
                let small = VirtAddr::new(0x1234_5000);
                let big = VirtAddr::new(0x4000_0000);
                tables.map(small, PhysAddr::new(0x7000), PageSize::Size4K, flags, &mut memory).unwrap();
                tables.map(big, PhysAddr::new(0x4000_0000), PageSize::Size2M, flags, &mut memory).unwrap();
                bits.push((leaf_bits(&tables, small), leaf_bits(&tables, big)));
            }
            assert_eq!(bits[0], bits[1], "{flags:?}");
        }
        // NX is bit 63, and only where asked for.
        let (mut memory, mut tables) = setup_in(16, PAE);
        let at = |n: u64| VirtAddr::new(0x40_0000 + n * PAGE_SIZE);
        tables.map(at(0), PhysAddr::new(0x7000), PageSize::Size4K, Flags::WRITABLE | Flags::NO_EXECUTE, &mut memory).unwrap();
        tables.map(at(1), PhysAddr::new(0x7000), PageSize::Size4K, Flags::WRITABLE, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, at(0)), 1 << 63 | 0x7003);
        assert_eq!(leaf_bits(&tables, at(1)), 0x7003);
        assert!(tables.translate(at(0)).unwrap().flags.contains(Flags::NO_EXECUTE));
        assert!(!tables.translate(at(1)).unwrap().flags.contains(Flags::NO_EXECUTE));
        // A frame above 4 GiB (PAE's reason to be): its address kept whole.
        tables.map(at(2), PhysAddr::new(0x9_8765_4000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, at(2)), 1 << 63 | 0x9_8765_4003);
        assert_eq!(tables.translate(at(2).add(0x12)).unwrap().physical, PhysAddr::new(0x9_8765_4012));
    }

    #[test]
    fn pae_maps_a_2_mib_page_in_a_page_directory() {
        let (mut memory, mut tables) = setup_in(16, PAE);
        let virt = VirtAddr::new(0x8040_0000);
        tables.map(virt, PhysAddr::new(0x1_4000_0000), PageSize::Size2M, RW | Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(memory.used(), 2, "the root and one page directory: no page table");
        let t = tables.translate(virt.add(0x1_2345)).unwrap();
        assert_eq!((t.physical, t.page_size), (PhysAddr::new(0x1_4001_2345), 2 << 20));
        assert!(t.flags.contains(Flags::HUGE | Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE));
        assert_eq!(leaf_bits(&tables, virt), 1 << 63 | 0x1_4000_0000 | 0x183);
        // In root entry 2, PD entry 2.
        let root = tables.wide(tables.root);
        let pd = tables.wide(PhysAddr::new(root[2] & ADDRESS_MASK));
        assert_eq!(pd[2] & 0xFFF, 0x183);
        assert_eq!(tables.map(virt.add(PAGE_SIZE), PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory), Err(MapError::HugePageInTheWay));
        assert_eq!(tables.unmap_big(virt), Some(PhysAddr::new(0x1_4000_0000)));
        assert_eq!(tables.translate(virt), None);
    }

    #[test]
    fn pae_addresses_end_at_4_gib() {
        let (mut memory, mut tables) = setup_in(16, PAE);
        let last = VirtAddr::new(0xFFFF_F000);
        tables.map(last, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.translate(last.add(0xFFF)).map(|t| t.physical), Some(PhysAddr::new(0x7FFF)));
        // Past 4 GiB nothing is mapped, nor can be: no alias of the last
        // page through indices taken from the low 32 bits.
        for alias in [1u64 << 32, 0x1_FFFF_F000, 0xFFFF_FFFF_FFFF_F000] {
            let alias = VirtAddr::new(alias);
            assert_eq!(tables.translate(alias), None, "{alias:?}");
            assert_eq!(tables.map(alias, PhysAddr::new(0x8000), PageSize::Size4K, RW, &mut memory), Err(MapError::OutOfRange));
            assert_eq!(tables.unmap(alias), None);
            assert!(tables.window_is_empty(alias));
            assert_eq!(tables.split(alias, &mut memory), Ok(false));
        }
        let big = VirtAddr::new(0x1_0020_0000);
        assert_eq!(tables.map(big, PhysAddr::new(0x20_0000), PageSize::Size2M, RW, &mut memory), Err(MapError::OutOfRange));
        assert_eq!(tables.unmap_big(big), None);
        // A walk stops at the top rather than wrapping round.
        assert_eq!(tables.next_present(VirtAddr::new(0), VirtAddr::new(u64::MAX)), Some(last));
        assert_eq!(tables.next_present(last.add(PAGE_SIZE), VirtAddr::new(u64::MAX)), None);
        assert_eq!(tables.next_present(VirtAddr::new(0x1_0000_0000), VirtAddr::new(0x2_0000_0000)), None);
        assert_eq!(tables.unmap(last), Some(PhysAddr::new(0x7000)));
    }

    #[test]
    fn pae_processes_share_the_kernel_half_from_2_gib() {
        let (mut memory, mut kernel) = setup_in(64, PAE);
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), 1 + 2, "the root and a page directory for each of entries 2 and 3");
        let low_kernel = VirtAddr::new(0x8000_0000);
        let kernel_page = VirtAddr::new(0xC010_0000);
        kernel.map(low_kernel, PhysAddr::new(0x10_0000), PageSize::Size4K, RW, &mut memory).unwrap();
        let base = memory.base;
        let kernel_only = memory.used();
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        // A mapping the kernel makes later shows through the shared PDs.
        // It takes one page table: the kernel's.
        kernel.map(kernel_page, PhysAddr::new(0x20_0000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert!(user.translate(low_kernel).is_some() && user.translate(kernel_page).is_some());
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        // A program's pages up to the last below 2 GiB.
        for virt in [0x40_0000u64, 0x4000_0000, 0x7FFF_F000] {
            let frame = memory.allocate_frame().unwrap();
            user.map(VirtAddr::new(virt), frame, PageSize::Size4K, owned, &mut memory).unwrap();
        }
        // The kernel's root entries are the kernel's own, unchanged: no
        // USER added at the root, whatever a program maps.
        let root = user.wide(user.root);
        assert_eq!(root[2..4], kernel.wide(kernel.root)[2..4]);
        assert!(root[..4].iter().all(|&e| e & FLAG_MASK == Flags::PRESENT.bits()));
        // A shadow root for user mode: the lower half, and the part's.
        let before_part = memory.used();
        // SAFETY: as in setup.
        let mut part = unsafe { PageTables::new_in(&mut memory, base, PAE) }.unwrap();
        let entry = VirtAddr::new(0xFFE0_0000);
        part.map(entry, PhysAddr::new(0x30_0000), PageSize::Size4K, Flags::NONE, &mut memory).unwrap();
        let part_tables = memory.used() - before_part;
        assert!(user.add_shadow(&part, &mut memory));
        // SAFETY: as in setup; only read.
        let shadow = unsafe { PageTables::adopt(user.shadow().unwrap(), base, PAE) };
        assert!(shadow.translate(VirtAddr::new(0x7FFF_F000)).is_some() && shadow.translate(entry).is_some());
        assert!(shadow.translate(kernel_page).is_none());
        user.destroy(&mut memory);
        assert_eq!(memory.used(), kernel_only + 1 + part_tables, "all the program's back; the kernel's and the part's kept");
        assert!(kernel.translate(kernel_page).is_some() && kernel.translate(low_kernel).is_some());
    }

    #[test]
    fn pae_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_in(64, PAE);
        let sets = [
            Flags::NONE,
            Flags::WRITABLE,
            Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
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
    fn pae_user_mappings_set_user_below_the_root_only() {
        let (mut memory, mut tables) = setup_in(16, PAE);
        // A kernel page first: its tables made without USER.
        let kernel = VirtAddr::new(0x0010_0000);
        tables.map(kernel, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        let root = tables.wide(tables.root);
        let pd = tables.wide(PhysAddr::new(root[0] & ADDRESS_MASK));
        assert_eq!(pd[0] & 0xFFF, 0x003);
        // A program's page in the same 2 MiB: the existing PD entry gains
        // USER, the root entry does not (reserved there).
        let user = VirtAddr::new(0x0010_1000);
        tables.map(user, PhysAddr::new(0x8000), PageSize::Size4K, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE, &mut memory).unwrap();
        let root = tables.wide(tables.root);
        let pd = tables.wide(PhysAddr::new(root[0] & ADDRESS_MASK));
        assert_eq!(pd[0] & 0xFFF, 0x007);
        assert_eq!(root[0] & FLAG_MASK, Flags::PRESENT.bits());
        assert!(!tables.translate(kernel).unwrap().flags.contains(Flags::USER));
        assert!(tables.translate(user).unwrap().flags.contains(Flags::USER));
    }

    #[test]
    fn pae_a_split_big_page_gets_a_page_directorys_table_entry() {
        let (mut memory, mut tables) = setup_in(16, PAE);
        let virt = VirtAddr::new(0x0060_0000);
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        tables.map(virt, PhysAddr::new(0x4000_0000), PageSize::Size2M, owned, &mut memory).unwrap();
        assert_eq!(tables.split(virt, &mut memory), Ok(true));
        let root = tables.wide(tables.root);
        let pd = tables.wide(PhysAddr::new(root[0] & ADDRESS_MASK));
        // Present, writable, user: an x86 table entry, not a root's.
        assert_eq!(pd[3] & 0xFFF, 0x007);
        assert_eq!(root[0] & FLAG_MASK, Flags::PRESENT.bits());
    }

    #[test]
    fn pae_the_root_never_holds_a_page() {
        let (_memory, tables) = setup_in(4, PAE);
        // HUGE in a PDPT entry is reserved: not a walk the CPU would make.
        tables.wide(tables.root)[1] = 0x4000_0000 | (Flags::PRESENT | Flags::HUGE).bits();
        assert_eq!(tables.translate(VirtAddr::new(1 << 30)), None);
    }

    // ---- K175: ARMv7-A with LPAE (k175-armv7-1) ----------------------

    const LPAE: Format = Format::ArmLpae;

    #[test]
    fn lpae_is_paes_shape_with_a_root_register_for_each_half() {
        assert_eq!((LPAE.va_bits(), LPAE.levels(), LPAE.index_bits()), (32, 3, 9));
        assert_eq!((LPAE.root_entries(), LPAE.entries()), (4, 512));
        assert_eq!((LPAE.covers(1), LPAE.covers(2), LPAE.covers(3)), (PAGE_SIZE, 2 << 20, 1 << 30));
        assert_eq!(LPAE.limit(), Some(1 << 32));
        let virt = VirtAddr::new(0xC060_3000);
        assert_eq!((LPAE.index(virt, 3), LPAE.index(virt, 2), LPAE.index(virt, 1)), (3, 3, 3));
        let virt = VirtAddr::new(0x7FFF_F000);
        assert_eq!((LPAE.index(virt, 3), LPAE.index(virt, 2), LPAE.index(virt, 1)), (1, 511, 511));
        assert!(LPAE.holds(VirtAddr::new(0xFFFF_FFFF)) && !LPAE.holds(VirtAddr::new(1 << 32)));
        // The kernel's half is the root's entries 2 and 3 - a second root
        // register's (TTBR1), not copied into programs' roots.
        assert_eq!(LPAE.kernel_slots(), 2..4);
        assert!(!LPAE.shares_kernel_root());
        // TTBR1 points at entry 2: 16 bytes into the kernel's root.
        assert_eq!(LPAE.kernel_slots().start as u64 * 8, crate::armv7::TTBR1_OFFSET);
    }

    #[test]
    fn lpae_entries_are_aarch64s_descriptors() {
        // The same bits as AArch64's for everything but the kernel's code
        // (below): every page programs may run or nobody may.
        let flag_sets = [
            Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::USER | Flags::OWNED,
            Flags::USER | Flags::NO_EXECUTE,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH,
        ];
        for flags in flag_sets {
            let mut bits = Vec::new();
            for format in [Format::AArch64, LPAE] {
                let (mut memory, mut tables) = setup_in(16, format);
                let small = VirtAddr::new(0x1234_5000);
                let big = VirtAddr::new(0x4000_0000);
                tables.map(small, PhysAddr::new(0x7000), PageSize::Size4K, flags, &mut memory).unwrap();
                tables.map(big, PhysAddr::new(0x4000_0000), PageSize::Size2M, flags, &mut memory).unwrap();
                bits.push((leaf_bits(&tables, small), leaf_bits(&tables, big)));
            }
            assert_eq!(bits[0], bits[1], "{flags:?}");
        }
        // By the manual's bits (ARM DDI 0406C, B3.6.1-2): a kernel data
        // page - page, AF, inner shareable, PXN and XN, global, AP 00.
        let (mut memory, mut tables) = setup_in(16, LPAE);
        let at = |n: u64| VirtAddr::new(0x8000_0000 + n * PAGE_SIZE);
        tables.map(at(0), PhysAddr::new(0x7000), PageSize::Size4K, RW | Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, at(0)), 3 << 53 | 0x7000 | 0x703);
        // Kernel code: neither XN nor PXN - ARMv7's XN (bit 54) is
        // everyone's, not AArch64's UXN - and read-only (AP[2]).
        tables.map(at(1), PhysAddr::new(0x8000), PageSize::Size4K, Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, at(1)), 0x8000 | 0x783);
        let (mut memory64, mut tables64) = setup_in(16, Format::AArch64);
        tables64.map(at(1), PhysAddr::new(0x8000), PageSize::Size4K, Flags::GLOBAL, &mut memory64).unwrap();
        assert_eq!(leaf_bits(&tables64, at(1)), 1 << 54 | 0x8000 | 0x783, "AArch64's kernel code has UXN");
        assert!(!tables.translate(at(1)).unwrap().flags.contains(Flags::NO_EXECUTE), "kernel code reads back executable");
        // A program's code: AP[1] (user), not global, PXN only.
        tables.map(VirtAddr::new(0x40_0000), PhysAddr::new(0x9000), PageSize::Size4K, Flags::USER, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, VirtAddr::new(0x40_0000)), 1 << 53 | 0x9000 | 0xFC3);
        // A device: AttrIndx 1 (MAIR0's second byte).
        tables.map(at(2), PhysAddr::new(0x0900_0000), PageSize::Size4K, RW | Flags::NO_CACHE | Flags::WRITE_THROUGH, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, at(2)) & 0b111 << 2, 1 << 2);
        // A 2 MiB block at level 2: bit 1 clear.
        tables.map(VirtAddr::new(0xC000_0000), PhysAddr::new(0x4000_0000), PageSize::Size2M, RW | Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(leaf_bits(&tables, VirtAddr::new(0xC000_0000)), 3 << 53 | 0x4000_0000 | 0x701);
    }

    #[test]
    fn lpae_table_entries_restrict_nothing() {
        let (mut memory, mut tables) = setup_in(16, LPAE);
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        tables.map(VirtAddr::new(0x40_0000), PhysAddr::new(0x7000), PageSize::Size4K, owned, &mut memory).unwrap();
        let root = tables.wide(tables.root);
        // Valid and a table, the address; APTable, XNTable, PXNTable and
        // NSTable (bits 59-63) clear, at both levels above the page.
        assert_eq!(root[0] & !LPAE_ADDRESS, 0b11);
        let directory = tables.wide(PhysAddr::new(root[0] & LPAE_ADDRESS));
        assert_eq!(directory[2] & !LPAE_ADDRESS, 0b11);
        assert!(root[1..].iter().all(|&e| e == 0));
    }

    /// The long descriptors' output address: bits 12-39.
    const LPAE_ADDRESS: u64 = 0x0000_00FF_FFFF_F000;

    #[test]
    fn lpae_addresses_are_40_bits() {
        let (mut memory, mut tables) = setup_in(16, LPAE);
        let virt = VirtAddr::new(0x1000_0000);
        // The highest frame LPAE can name: kept whole.
        tables.map(virt, PhysAddr::new(0xFF_FFFF_F000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.translate(virt.add(0x12)).unwrap().physical, PhysAddr::new(0xFF_FFFF_F012));
        // Bits 40-47 of a descriptor are not address on ARMv7 (AArch64's
        // are): an entry with them set reads as the 40-bit address.
        let (_memory, tables) = setup_in(4, LPAE);
        let entry = 1 << 44 | 0x5000 | 0b11;
        assert_eq!(LPAE.address(entry), 0x5000);
        assert_eq!(Format::AArch64.address(entry), 1 << 44 | 0x5000);
        drop(tables);
    }

    #[test]
    fn lpae_programs_and_the_kernel_have_roots_of_their_own() {
        let (mut memory, mut kernel) = setup_in(64, LPAE);
        // Nothing to fill: the kernel's root is never copied.
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), 1);
        let base = memory.base;
        kernel.map(VirtAddr::new(0x8000_0000), PhysAddr::new(0x4000_0000), PageSize::Size2M, RW, &mut memory).unwrap();
        kernel.map(VirtAddr::new(0xE000_1000), PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        let root = kernel.wide(kernel.root);
        // 0x8000_0000 is TTBR1's first entry (the root's 2), 0xE000_0000
        // its second (the root's 3).
        assert!(root[2] & 1 == 1 && root[3] & 1 == 1 && root[0] == 0 && root[1] == 0);
        let kernel_used = memory.used();
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        assert_eq!(memory.used(), kernel_used + 1, "a program's root, empty");
        assert!(user.translate(VirtAddr::new(0x8000_0000)).is_none(), "the kernel's half is TTBR1's, not in the program's root");
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        for virt in [0x40_0000u64, 0x4000_0000, 0x7FFF_F000] {
            let frame = memory.allocate_frame().unwrap();
            user.map(VirtAddr::new(virt), frame, PageSize::Size4K, owned, &mut memory).unwrap();
        }
        let root = user.wide(user.root);
        assert!(root[0] & 1 == 1 && root[1] & 1 == 1 && root[2] == 0 && root[3] == 0);
        user.destroy(&mut memory);
        assert_eq!(memory.used(), kernel_used, "all the program's back, the kernel's kept");
        assert!(kernel.translate(VirtAddr::new(0xE000_1000)).is_some());
    }

    #[test]
    fn lpae_addresses_end_at_4_gib() {
        let (mut memory, mut tables) = setup_in(16, LPAE);
        let last = VirtAddr::new(0xFFFF_F000);
        tables.map(last, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        for alias in [1u64 << 32, 0x1_FFFF_F000, 0xFFFF_FFFF_FFFF_F000] {
            let alias = VirtAddr::new(alias);
            assert_eq!(tables.translate(alias), None, "{alias:?}");
            assert_eq!(tables.map(alias, PhysAddr::new(0x8000), PageSize::Size4K, RW, &mut memory), Err(MapError::OutOfRange));
        }
        assert_eq!(tables.next_present(VirtAddr::new(0), VirtAddr::new(u64::MAX)), Some(last));
        assert_eq!(tables.next_present(last.add(PAGE_SIZE), VirtAddr::new(u64::MAX)), None);
    }

    #[test]
    fn lpae_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_in(64, LPAE);
        let sets = [
            Flags::GLOBAL,
            Flags::WRITABLE | Flags::GLOBAL,
            Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL,
            Flags::WRITABLE | Flags::NO_EXECUTE | Flags::WRITE_THROUGH | Flags::GLOBAL,
        ];
        for (n, &asked) in sets.iter().enumerate() {
            let virt = VirtAddr::new(0x1000_0000 + n as u64 * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, asked, &mut memory).unwrap();
            let read = tables.translate(virt).unwrap();
            assert_eq!(read.flags, asked | Flags::PRESENT, "asked for {asked:?}");
        }
        let big = VirtAddr::new(0x2000_0000);
        tables.map(big, PhysAddr::new(0x4000_0000), PageSize::Size2M, RW | Flags::GLOBAL, &mut memory).unwrap();
        let t = tables.translate(big.add(0x1_2345)).unwrap();
        assert_eq!((t.physical, t.page_size), (PhysAddr::new(0x4001_2345), 2 << 20));
        assert_eq!(t.flags, RW | Flags::GLOBAL | Flags::PRESENT | Flags::HUGE);
    }

    // ---- K175, k175-rv32-1: Sv32 ------------------------------------

    const SV32: Format = Format::Sv32;
    const MEGA: u64 = 4 << 20;

    /// k175-rv32-2: RV32's temporary mappings. `leaf_table` gives Sv32's
    /// table of 1024 four-byte entries under the root (one table holds
    /// every slot: the slots' 2 MiB is half of its 4 MiB); an entry written
    /// by hand there - `riscv32::pte::entry` over the template `page_entry`
    /// gives for frame 0, as mm.rs's slots write it - is the mapping `map`
    /// would have made, for frames above 4 GiB too (Sv32's 34 bits).
    #[test]
    fn sv32_slot_entries_written_by_hand_are_mappings() {
        use crate::riscv32::pte;
        let (mut memory, mut tables) = setup_in(16, SV32);
        let virt = 0xF800_0000u64;
        let table = tables.leaf_table(VirtAddr::new(virt), &mut memory).unwrap();
        let used = memory.used();
        assert_eq!(tables.leaf_table(VirtAddr::new(virt + 1023 * PAGE_SIZE), &mut memory), Ok(table), "one table for 4 MiB");
        assert_eq!(memory.used(), used, "a second table made");
        assert_ne!(tables.leaf_table(VirtAddr::new(virt + MEGA), &mut memory), Ok(table), "the next 4 MiB's table");
        let flags = Flags::WRITABLE | Flags::NO_EXECUTE;
        let template = tables.page_entry(PhysAddr::new(0), flags) as u32;
        let entries = (memory.base + table.as_u64()) as *mut u32;
        for (slot, frame) in [(0usize, 0x8000_0000u64), (3, 0xD000_0000), (511, 0x1_3FFF_F000), (100, 0x3_FFFF_F000)] {
            let entry = pte::entry(frame, template);
            assert_eq!(u64::from(entry), tables.page_entry(PhysAddr::new(frame), flags), "frame {frame:#x}: the template with its address in");
            // SAFETY: the table is a page of the fake memory, 1024 entries.
            unsafe { entries.add(slot).write(entry) };
            let page = virt + slot as u64 * PAGE_SIZE;
            let found = tables.translate(VirtAddr::new(page + 0x10)).unwrap();
            assert_eq!((found.physical, found.page_size), (PhysAddr::new(frame + 0x10), PAGE_SIZE), "slot {slot}");
            assert!(found.flags.contains(Flags::WRITABLE) && !found.flags.contains(Flags::USER), "slot {slot}");
            assert_eq!(sv32_walk(&memory, tables.root, page, false, true).map(|w| w.0), Some(frame), "the hart's walk, writing, slot {slot}");
            // SAFETY: as above.
            unsafe { entries.add(slot).write(0) };
            assert_eq!(tables.translate(VirtAddr::new(page)), None);
        }
    }

    /// The privileged manual's Sv32 walk (section "Virtual Address
    /// Translation Process"), written apart from paging.rs's code: the
    /// model the tree is checked against. Reads the four-byte entries
    /// as the hart does - `satp`'s root, VPN[1] = bits 31-22, VPN[0] =
    /// bits 21-12, a leaf at either level, a misaligned megapage a fault
    /// - and gives the physical address and the leaf's raw bits, for a
    /// supervisor access (`user` false) or a program's.
    fn sv32_walk(memory: &FakeMemory, root: PhysAddr, virt: u64, user: bool, write: bool) -> Option<(u64, u32)> {
        let read = |table: u64, index: u64| -> u32 {
            let at = memory.base + table + 4 * index;
            // SAFETY: inside the fake memory: tables are its frames.
            unsafe { (at as *const u32).read() }
        };
        let vpn = [(virt >> 12) & 0x3FF, (virt >> 22) & 0x3FF];
        let mut table = root.as_u64();
        for level in [1usize, 0] {
            let pte = read(table, vpn[level]);
            if pte & 1 == 0 || (pte & 2 == 0 && pte & 4 != 0) {
                return None; // V clear, or W without R: reserved
            }
            let ppn = u64::from(pte >> 10);
            if pte & 0b1010 == 0 {
                if level == 0 {
                    return None;
                }
                table = ppn << 12;
                continue;
            }
            if (pte & 0x10 != 0) != user || (write && pte & 4 == 0) || pte & 0x40 == 0 || (write && pte & 0x80 == 0) {
                return None;
            }
            if level == 1 {
                if ppn & 0x3FF != 0 {
                    return None; // a misaligned megapage
                }
                return Some(((ppn >> 10) << 22 | virt & (MEGA - 1), pte));
            }
            return Some((ppn << 12 | virt & 0xFFF, pte));
        }
        None
    }

    #[test]
    fn sv32_is_two_levels_of_1024_four_byte_entries() {
        assert_eq!((SV32.levels(), SV32.entries(), SV32.entry_bytes(), SV32.root_entries()), (2, 1024, 4, 1024));
        assert_eq!((SV32.va_bits(), SV32.limit(), SV32.covers(1), SV32.covers(2)), (32, Some(1 << 32), PAGE_SIZE, MEGA));
        let virt = VirtAddr::new(0xDEAD_B000);
        assert_eq!((SV32.index(virt, 2), SV32.index(virt, 1)), (0xDEAD_B000 >> 22, (0xDEAD_B000 >> 12) & 0x3FF));
        // The 2/2 split: the root's upper half, from 0x8000_0000.
        assert_eq!(SV32.kernel_slots(), 512..1024);
        assert_eq!(SV32.index(VirtAddr::new(0x8000_0000), 2), 512);
        assert!(SV32.shares_kernel_root());
        // The other formats keep 8-byte entries.
        for format in SHAPES {
            assert_eq!(format.entry_bytes(), 8, "{format:?}");
        }
    }

    #[test]
    fn sv32_entries_have_the_manuals_bits() {
        let (mut memory, mut tables) = setup_in(16, SV32);
        let virt = VirtAddr::new(0x1234_5000);
        tables.map(virt, PhysAddr::new(0x8765_4000), PageSize::Size4K, Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED, &mut memory).unwrap();
        // The root's entry: V and the table's page number, nothing else.
        let root = tables.table(tables.root);
        let pointer = root.get(0x48);
        assert_eq!(pointer & 0x3FF, 1, "a pointer: V alone");
        let table = PhysAddr::new((pointer >> 10) << 12);
        let leaf = tables.table(table).get(0x345);
        // V R W U A D and the OS's bit 8; page number 0x87654 at bit 10.
        assert_eq!(leaf, 0x87654 << 10 | 1 << 8 | 0x80 | 0x40 | 0x10 | 0x4 | 0x2 | 0x1);
        // Memory kinds have no bits in Sv32 (no Svpbmt): a device's page
        // is an ordinary entry, and nothing is ever above bit 31.
        set_riscv_memory_kinds(true);
        let device = VirtAddr::new(0xE800_0000);
        tables.map(device, PhysAddr::new(0x1000_0000), PageSize::Size4K, Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE, &mut memory).unwrap();
        let entry = leaf_entry_sv32(&tables, device);
        assert_eq!(entry, 0x10000 << 10 | 0x20 | 0x80 | 0x40 | 0x4 | 0x2 | 0x1, "G A D W R V, no kind bits");
        // The kernel's code: R X G A, not W, not U.
        let code = VirtAddr::new(0x8040_0000);
        tables.map(code, PhysAddr::new(0x8040_0000), PageSize::Size4K, Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(leaf_entry_sv32(&tables, code), 0x80400 << 10 | 0x20 | 0x40 | 0x8 | 0x2 | 0x1);
    }

    /// The leaf's bits for `virt`, read as four-byte entries.
    fn leaf_entry_sv32(tables: &PageTables, virt: VirtAddr) -> u64 {
        let root = tables.table(tables.root);
        let entry = root.get(SV32.index(virt, 2));
        if entry & 0xE != 0 {
            return entry;
        }
        tables.table(PhysAddr::new((entry >> 10) << 12)).get(SV32.index(virt, 1))
    }

    #[test]
    fn sv32_megapages_are_root_entries() {
        let (mut memory, mut tables) = setup_in(16, SV32);
        let big = VirtAddr::new(0x8000_0000);
        let before = memory.used();
        tables.map(big, PhysAddr::new(0x8000_0000), PageSize::Size2M, RW | Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(memory.used(), before, "no table for a megapage");
        let entry = tables.table(tables.root).get(512);
        assert_eq!(entry >> 10, 0x80000, "PPN[1] 0x200, PPN[0] 0");
        let t = tables.translate(big.add(0x32_1234)).unwrap();
        assert_eq!((t.physical, t.page_size), (PhysAddr::new(0x8032_1234), MEGA));
        assert!(t.flags.contains(Flags::HUGE | Flags::WRITABLE | Flags::GLOBAL));
        // 4 MiB is the alignment, not 2 MiB.
        assert_eq!(tables.map(VirtAddr::new(0x8060_0000), PhysAddr::new(0x8060_0000), PageSize::Size2M, RW, &mut memory), Err(MapError::Misaligned));
        // A page inside the megapage cannot be mapped; another megapage
        // over a table of pages is "already mapped".
        assert_eq!(tables.map(big.add(PAGE_SIZE), PhysAddr::new(0x9000), PageSize::Size4K, RW, &mut memory), Err(MapError::HugePageInTheWay));
        tables.map(VirtAddr::new(0x8040_1000), PhysAddr::new(0x9000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.map(VirtAddr::new(0x8040_0000), PhysAddr::new(0x8040_0000), PageSize::Size2M, RW, &mut memory), Err(MapError::AlreadyMapped));
        assert_eq!(tables.unmap_big(big), Some(PhysAddr::new(0x8000_0000)));
        assert_eq!(tables.translate(big), None);
    }

    #[test]
    fn sv32_addresses_are_34_bits() {
        let (mut memory, mut tables) = setup_in(16, SV32);
        let virt = VirtAddr::new(0x4000_0000);
        tables.map(virt, PhysAddr::new(0x3_FFFF_F000), PageSize::Size4K, RW, &mut memory).unwrap();
        assert_eq!(tables.translate(virt.add(0x7FF)).unwrap().physical, PhysAddr::new(0x3_FFFF_F7FF));
        assert_eq!(sv32_walk(&memory, tables.root, 0x4000_07FF, false, true).map(|w| w.0), Some(0x3_FFFF_F7FF));
        let mega = VirtAddr::new(0x4040_0000);
        tables.map(mega, PhysAddr::new(0x3_FFC0_0000), PageSize::Size2M, RW, &mut memory).unwrap();
        assert_eq!(tables.translate(mega.add(0x3F_FFFF)).unwrap().physical, PhysAddr::new(0x3_FFFF_FFFF));
        // The top of the address space, and nothing past it.
        let last = VirtAddr::new(0xFFFF_F000);
        tables.map(last, PhysAddr::new(0x7000), PageSize::Size4K, RW, &mut memory).unwrap();
        for alias in [1u64 << 32, 0x1_FFFF_F000] {
            assert_eq!(tables.translate(VirtAddr::new(alias)), None);
            assert_eq!(tables.map(VirtAddr::new(alias), PhysAddr::new(0x8000), PageSize::Size4K, RW, &mut memory), Err(MapError::OutOfRange));
        }
        assert_eq!(tables.next_present(last.add(PAGE_SIZE), VirtAddr::new(u64::MAX)), None);
    }

    /// A small generator, so the model test needs no crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    #[test]
    fn sv32_agrees_with_the_manuals_walk() {
        let (mut memory, mut tables) = setup_in(600, SV32);
        let mut model = std::collections::BTreeMap::new();
        let mut megapages = std::collections::BTreeSet::new();
        let mut rng = Lcg(175);
        let choices = [
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
            Flags::USER,
            Flags::USER | Flags::NO_EXECUTE,
            Flags::GLOBAL,
            Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE,
        ];
        // Pages in 128 of the 1024 megapage windows, spread over all of
        // the 4 GiB: tables are shared, some windows dense.
        let window = |rng: &mut Lcg| (rng.next() % 128) * (MEGA * 8) + (rng.next() % 1024) * PAGE_SIZE;
        for _ in 0..4000 {
            let virt = window(&mut rng);
            let phys = (rng.next() << 14) & 0x3_FFFF_F000;
            let flags = choices[rng.next() as usize % choices.len()];
            // Every so often a megapage, or an unmap.
            match rng.next() % 32 {
                0 => {
                    let (v, p) = (virt & !(MEGA - 1), phys & !(MEGA - 1));
                    if tables.map(VirtAddr::new(v), PhysAddr::new(p), PageSize::Size2M, flags, &mut memory).is_ok() {
                        megapages.insert(v);
                        for n in 0..1024 {
                            model.insert(v + n * PAGE_SIZE, (p + n * PAGE_SIZE, flags));
                        }
                    }
                }
                1 | 2 => {
                    let found = tables.unmap(VirtAddr::new(virt)).map(|f| f.as_u64());
                    let in_megapage = megapages.contains(&(virt & !(MEGA - 1)));
                    let want = if in_megapage { None } else { model.get(&virt).map(|m| m.0) };
                    assert_eq!(found, want, "unmap at {virt:#x}");
                    if found.is_some() {
                        model.remove(&virt);
                    }
                }
                _ => match tables.map(VirtAddr::new(virt), PhysAddr::new(phys), PageSize::Size4K, flags, &mut memory) {
                    Ok(()) => assert!(model.insert(virt, (phys, flags)).is_none(), "mapped twice at {virt:#x}"),
                    Err(MapError::AlreadyMapped | MapError::HugePageInTheWay) => assert!(model.contains_key(&virt), "refused at {virt:#x}"),
                    Err(error) => panic!("{error:?} at {virt:#x}"),
                },
            }
        }
        assert!(model.len() > 2000);
        // Every page the model has, and as many it has not, read three
        // ways: the model, paging.rs, the manual's walk.
        let probes: Vec<u64> = model.keys().copied().chain((0..3000).map(|_| (rng.next() << 12) & 0xFFFF_F000)).collect();
        for virt in probes {
            let offset = rng.next() & 0xFFF;
            let ours = tables.translate(VirtAddr::new(virt + offset));
            let want = model.get(&virt);
            assert_eq!(ours.map(|t| t.physical.as_u64()), want.map(|w| w.0 + offset), "paging.rs at {virt:#x}");
            if let Some(&(phys, flags)) = want {
                let user = flags.contains(Flags::USER);
                let walk = sv32_walk(&memory, tables.root, virt + offset, user, false);
                assert_eq!(walk.map(|w| w.0), Some(phys + offset), "the manual's walk at {virt:#x}");
                let writable = sv32_walk(&memory, tables.root, virt, user, true).is_some();
                assert_eq!(writable, flags.contains(Flags::WRITABLE), "writes at {virt:#x}");
                let raw = walk.unwrap().1;
                assert_eq!(raw & 0x8 != 0, !flags.contains(Flags::NO_EXECUTE), "X at {virt:#x}");
                assert_eq!(raw & 0x20 != 0, flags.contains(Flags::GLOBAL), "G at {virt:#x}");
                assert_eq!(sv32_walk(&memory, tables.root, virt, !user, false), None, "the other mode at {virt:#x}");
                let read = ours.unwrap().flags.without(Flags::HUGE);
                assert_eq!(read, flags | Flags::PRESENT, "flags at {virt:#x}");
            } else {
                assert_eq!(sv32_walk(&memory, tables.root, virt, false, false), None);
                assert_eq!(sv32_walk(&memory, tables.root, virt, true, false), None);
            }
        }
        // The skipping walk finds exactly the model's pages.
        let (found, _) = mapped_skipping(&tables, 0..1 << 32);
        assert_eq!(found, model.keys().copied().collect::<Vec<_>>());
    }

    #[test]
    fn sv32_kernel_half_is_shared_and_programs_give_everything_back() {
        let (mut memory, mut kernel) = setup_in(800, SV32);
        let base = memory.base;
        // The direct map's megapages in the root, then the slots filled:
        // the megapages stay as they are, every other kernel slot gets a
        // table, the lower half none.
        for n in 0..64 {
            let at = 0x8000_0000 + n * MEGA;
            kernel.map(VirtAddr::new(at), PhysAddr::new(at), PageSize::Size2M, RW | Flags::GLOBAL, &mut memory).unwrap();
        }
        let before = memory.used();
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), before + 512 - 64, "a table for each kernel slot that is not a megapage");
        kernel.fill_kernel_slots(&mut memory).unwrap();
        assert_eq!(memory.used(), before + 512 - 64, "filled once");
        kernel.map(VirtAddr::new(0xE800_1000), PhysAddr::new(0x1000_0000), PageSize::Size4K, RW | Flags::GLOBAL, &mut memory).unwrap();
        let kernel_used = memory.used();
        // SAFETY: as in setup.
        let mut user = unsafe { PageTables::new_user(&mut memory, base, &kernel) }.unwrap();
        assert_eq!(memory.used(), kernel_used + 1, "a program's root, its kernel half copied");
        for virt in [0x8000_0000u64, 0x80F0_0123, 0xE800_1004] {
            assert_eq!(user.translate(VirtAddr::new(virt)), kernel.translate(VirtAddr::new(virt)), "{virt:#x}");
        }
        // Mapped by the kernel later, below the root: seen by the program.
        kernel.map(VirtAddr::new(0xE800_2000), PhysAddr::new(0x1000_1000), PageSize::Size4K, RW | Flags::GLOBAL, &mut memory).unwrap();
        assert_eq!(user.translate(VirtAddr::new(0xE800_2000)).map(|t| t.physical), Some(PhysAddr::new(0x1000_1000)));
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let mut frames = Vec::new();
        for virt in [0x1_0000u64, 0x40_0000, 0x7FFF_F000] {
            let frame = memory.allocate_frame().unwrap();
            frames.push(frame);
            user.map(VirtAddr::new(virt), frame, PageSize::Size4K, owned, &mut memory).unwrap();
        }
        // A program's megapage, its own frames: all 1024 freed with it.
        user.map(VirtAddr::new(0x4000_0000), PhysAddr::new(0x1000_0000), PageSize::Size2M, owned, &mut memory).unwrap();
        assert!(kernel.translate(VirtAddr::new(0x1_0000)).is_none(), "the program's half is its own");
        user.destroy(&mut memory);
        for frame in frames {
            assert!(memory.freed.contains(&frame), "{frame:?} kept");
        }
        for n in 0..1024 {
            assert!(memory.freed.contains(&PhysAddr::new(0x1000_0000 + n * PAGE_SIZE)), "frame {n} of the megapage kept");
        }
        // The kernel's tables all still there, its half untouched.
        assert!(kernel.translate(VirtAddr::new(0xE800_2000)).is_some());
        assert!(!memory.freed.iter().any(|f| f.as_u64() == (kernel.table(kernel.root).get(0x3A0) >> 10) << 12), "a kernel table freed");
    }

    #[test]
    fn sv32_megapages_split_into_1024_pages() {
        let (mut memory, mut tables) = setup_in(16, SV32);
        let owned = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let virt = VirtAddr::new(0x40_0000);
        assert!(tables.window_is_empty(virt));
        tables.map(virt, PhysAddr::new(0x4000_0000), PageSize::Size2M, owned, &mut memory).unwrap();
        assert!(!tables.window_is_empty(virt));
        assert_eq!(tables.split(virt.add(PAGE_SIZE), &mut memory), Ok(true));
        assert_eq!(tables.split(virt, &mut memory), Ok(false), "split once only");
        for n in [0, 1, 511, 512, 1023] {
            let t = tables.translate(virt.add(n * PAGE_SIZE)).unwrap();
            assert_eq!((t.physical, t.page_size), (PhysAddr::new(0x4000_0000 + n * PAGE_SIZE), PAGE_SIZE), "page {n}");
            assert!(t.flags.contains(owned));
            assert_eq!(sv32_walk(&memory, tables.root, virt.as_u64() + n * PAGE_SIZE, true, true).map(|w| w.0), Some(0x4000_0000 + n * PAGE_SIZE));
        }
        assert_eq!(tables.translate(virt.add(MEGA)), None, "nothing past the megapage");
        assert_eq!(tables.unmap_big(virt), None, "split: no megapage there any more");
    }

    #[test]
    fn sv32_flags_read_back_as_they_were_asked_for() {
        let (mut memory, mut tables) = setup_in(64, SV32);
        let sets = [
            Flags::GLOBAL,
            Flags::WRITABLE | Flags::GLOBAL,
            Flags::NO_EXECUTE | Flags::GLOBAL,
            Flags::USER,
            Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED,
        ];
        for (n, &asked) in sets.iter().enumerate() {
            let virt = VirtAddr::new(0x1000_0000 + n as u64 * PAGE_SIZE);
            tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, asked, &mut memory).unwrap();
            assert_eq!(tables.translate(virt).unwrap().flags, asked | Flags::PRESENT, "asked for {asked:?}");
        }
        // Asking for uncached memory says nothing in Sv32: read back as
        // ordinary memory (the machine's address map decides).
        let virt = VirtAddr::new(0x2000_0000);
        tables.map(virt, PhysAddr::new(0x9000), PageSize::Size4K, Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH, &mut memory).unwrap();
        assert_eq!(tables.translate(virt).unwrap().flags, Flags::WRITABLE | Flags::PRESENT);
    }

    // ---- jit-1: W^X in every format ------------------------------------

    /// Every format W^X is held in: SHAPES and Sv32 (ports-32-jit-1; not
    /// in SHAPES, whose tests take a big page to be 2 MiB).
    const W_XOR_X_SHAPES: [Format; 10] = [
        Format::X86_64,
        Format::X86_64La57,
        Format::AArch64,
        Format::Sv39,
        Format::Sv48,
        Format::Sv57,
        Format::LoongArch,
        Format::X86Pae,
        Format::ArmLpae,
        Format::Sv32,
    ];

    /// No format maps a page a program may both write and run: refused
    /// before any table is made for it, for 4 KiB and 2 MiB pages alike.
    /// Writable data, code, and the kernel's own pages still map.
    #[test]
    fn no_format_maps_a_page_writable_and_executable() {
        let data = Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE | Flags::OWNED;
        let code = Flags::USER | Flags::OWNED;
        let both = Flags::USER | Flags::WRITABLE | Flags::OWNED;
        for format in W_XOR_X_SHAPES {
            let (mut memory, mut tables) = setup_in(64, format);
            let used = memory.used();
            for (n, size) in [PageSize::Size4K, PageSize::Size2M].into_iter().enumerate() {
                // The tree's own big page: Sv32's is 4 MiB.
                let virt = VirtAddr::new(0x4000_0000 + n as u64 * format.covers(2));
                assert_eq!(tables.map(virt, PhysAddr::new(0x40_0000), size, both, &mut memory), Err(MapError::WritableAndExecutable), "{format:?} {size:?}");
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
        // The 32-bit ports (ports-32-jit-1). PAE: x86_64's bits, NX at 63.
        assert!(Format::X86Pae.user_writable_and_executable(x86));
        assert!(!Format::X86Pae.user_writable_and_executable(x86 | 1 << 63));
        assert!(!Format::X86Pae.user_writable_and_executable(x86 & !2), "R/W (bit 1) clear");
        assert!(!Format::X86Pae.user_writable_and_executable(x86 & !4), "U/S (bit 2) clear: the kernel's");
        // LPAE: AP[2:1] at bits 7:6 (01: writable at PL0), XN at 54; PXN
        // (53) is the kernel's and changes nothing for a program.
        let lpae = a64::VALID | a64::TABLE_OR_PAGE | 1 << 6;
        assert!(Format::ArmLpae.user_writable_and_executable(lpae));
        assert!(Format::ArmLpae.user_writable_and_executable(lpae | 1 << 53), "PXN alone: a program still runs it");
        assert!(!Format::ArmLpae.user_writable_and_executable(lpae | 1 << 54), "XN");
        assert!(!Format::ArmLpae.user_writable_and_executable(lpae | 1 << 7), "AP 11: read-only");
        assert!(!Format::ArmLpae.user_writable_and_executable(lpae & !(1 << 6)), "AP 00: the kernel's");
        // Sv32: R W X at bits 1-3, U at 4, in a 32-bit entry.
        let sv32: u64 = 0x1234_5 << 10 | 0b1_1111;
        assert!(Format::Sv32.user_writable_and_executable(sv32));
        for bit in [1 << 2, 1 << 3, 1 << 4] {
            assert!(!Format::Sv32.user_writable_and_executable(sv32 & !bit), "Sv32 without {bit:#x}");
        }
        // What leaf_entry writes for a program's data and code, read
        // back by each port's own bits.
        for format in [Format::X86Pae, Format::ArmLpae, Format::Sv32] {
            let leaf = |flags| format.leaf_entry(PhysAddr::new(0x7000), PageSize::Size4K, flags);
            assert!(!format.user_writable_and_executable(leaf(Flags::USER | Flags::WRITABLE | Flags::NO_EXECUTE)), "{format:?}: data");
            assert!(!format.user_writable_and_executable(leaf(Flags::USER)), "{format:?}: code");
            assert!(format.user_writable_and_executable(leaf(Flags::USER | Flags::WRITABLE)), "{format:?}: both");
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
        for format in W_XOR_X_SHAPES {
            let (mut memory, mut tables) = setup_in(64, format);
            let virt = VirtAddr::new(0x4000_0000);
            let code = Flags::USER | Flags::OWNED;
            tables.map(virt, PhysAddr::new(0x80_0000), PageSize::Size2M, code, &mut memory).unwrap();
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
            let (mut table, i) = tables.window(other).unwrap();
            table.set(i, planted);
            assert_eq!(tables.split(other, &mut memory), Err(MapError::WritableAndExecutable), "{format:?}: split");
            assert_eq!(tables.window(other).map(|(table, i)| table.get(i)), Some(planted), "{format:?}: left as it was");
        }
    }
}
