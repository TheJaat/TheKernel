//! RV32 (K175, k175-rv32-1): the numbers the 32-bit RISC-V kernel is
//! built on - where QEMU's `virt` puts the RAM and the image, the
//! boot-time page tables, `satp` with Sv32, what a trap's cause looks
//! like in 32 bits, and the rules of a program's entry and system call -
//! as plain values, tested on the host like the rest of the library
//! (arch/riscv64, shared with RV64, is the code that uses them).
//!
//! The layout is `memory::windows::WRV32`: the 2/2 split, the kernel's
//! half from 0x8000_0000, and the direct map starting at the RAM's own
//! address - `virt`'s RAM is at 2 GiB, so the RAM is at the same virtual
//! address as its physical one, and the image, which OpenSBI loads at
//! 0x8040_0000, is linked there and runs where it was put. The page
//! tables are `paging::Format::Sv32`: two levels of 1024 four-byte
//! entries, 4 MiB megapages in the root.
//!
//! Everything of the trap and the switch that is not about the register
//! width is RV64's (riscv64.rs: the causes, the SBI's numbers, sstatus).

use crate::memory::windows::{RAM_BASE_RV32, WRV32};

/// Where `virt`'s RAM starts.
pub const RAM_START: u64 = RAM_BASE_RV32;

/// Where OpenSBI (fw_dynamic, RV32) puts the next stage: 4 MiB into the
/// RAM, past the firmware's own memory and on a megapage's boundary.
pub const LOAD_ADDRESS: u64 = RAM_START + (4 << 20);

/// Where the image is linked: where it is loaded (the direct map is the
/// RAM where it is).
pub const KERNEL_LINK: u64 = LOAD_ADDRESS.wrapping_add(WRV32.physical_offset());

/// A megapage: what one root entry maps.
pub const MEGAPAGE: u64 = 4 << 20;

/// `satp` with Sv32 (the privileged manual, "Supervisor Address
/// Translation and Protection Register"): MODE in bit 31, a 9-bit ASID
/// at 22, the root's page number in bits 0-21 - a root anywhere in the
/// 34-bit physical space.
pub mod satp {
    pub const MODE_SV32: u32 = 1 << 31;
    pub const ASID_SHIFT: u32 = 22;
    pub const ASID_MASK: u32 = 0x1FF;
    pub const PPN_MASK: u32 = (1 << 22) - 1;

    pub const fn sv32(root: u64, asid: u16) -> u32 {
        assert!(root.is_multiple_of(4096) && root < 1 << 34, "a root Sv32 cannot name");
        MODE_SV32 | (asid as u32 & ASID_MASK) << ASID_SHIFT | (root >> 12) as u32
    }

    /// The root's physical address in a `satp` value.
    pub const fn root(value: u32) -> u64 {
        ((value & PPN_MASK) as u64) << 12
    }

    /// The ASID field.
    pub const fn asid(value: u32) -> u16 {
        ((value >> ASID_SHIFT) & ASID_MASK) as u16
    }
}

/// An Sv32 entry's bits: RV64's below bit 10 (riscv64.rs's `pte`), then
/// a 22-bit page number - an entry of four bytes.
pub mod pte {
    pub use crate::riscv64::pte::{ACCESSED, DIRTY, EXECUTE, GLOBAL, READ, VALID, WRITE};
    pub const USER: u64 = 1 << 4;
    /// The kernel's boot mappings: everything allowed, global, used and
    /// written (the kernel's own tables restrict each part).
    pub const KERNEL_LEAF: u32 = (VALID | READ | WRITE | EXECUTE | GLOBAL | ACCESSED | DIRTY) as u32;
    /// A device's: no X. (Sv32 has no memory kinds: the machine's map
    /// makes `virt`'s devices uncached.)
    pub const DEVICE_LEAF: u32 = (VALID | READ | WRITE | GLOBAL | ACCESSED | DIRTY) as u32;

    pub const fn entry(physical: u64, flags: u32) -> u32 {
        ((physical >> 12) << 10) as u32 | flags
    }

    pub const fn address(entry: u32) -> u64 {
        ((entry >> 10) as u64) << 12
    }
}

/// The boot-time page table the first instructions write
/// (arch/riscv64/entry32.rs) with the MMU off: one root, its entries for
/// low memory megapages over themselves - 0x8000_0000..0xD000_0000, the
/// direct map's place too, so nothing moves when the kernel's own
/// tables take over - and three slots at 0xFF00_0000, in the temporary
/// window (k175-8's, unused until then), for the devices needed before
/// the memory manager (the console). Nothing in the programs' half: the
/// code turning the MMU on runs where it is linked, which is mapped.
pub mod early {
    use super::*;

    pub const ROOT_ENTRIES: usize = 1024;
    /// The root's entries for RAM: low memory's 320 megapages.
    pub const RAM_SLOTS: core::ops::Range<usize> = (RAM_START / MEGAPAGE) as usize..((RAM_START + crate::memory::windows::LOW_MEMORY_32) / MEGAPAGE) as usize;
    /// The early device window: `DEVICE_SLOTS` megapages from here.
    pub const DEVICE_WINDOW: u64 = 0xFF00_0000;
    pub const DEVICE_SLOTS: usize = 3;
    pub const DEVICE_FIRST: usize = (DEVICE_WINDOW / MEGAPAGE) as usize;

    /// The root's entry for slot `slot` of the RAM's.
    pub const fn ram_entry(slot: usize) -> u32 {
        pte::entry(slot as u64 * MEGAPAGE, pte::KERNEL_LEAF)
    }

    /// A device window entry: the megapage holding `physical`.
    pub const fn device_entry(physical: u64) -> u32 {
        pte::entry(physical & !(MEGAPAGE - 1), pte::DEVICE_LEAF)
    }

    /// The root the first instructions write; the device slots empty.
    pub fn tables() -> [u32; ROOT_ENTRIES] {
        let mut root = [0; ROOT_ENTRIES];
        for slot in RAM_SLOTS {
            root[slot] = ram_entry(slot);
        }
        root
    }

    // The RAM's slots are the kernel's half; the image is inside them;
    // the device slots are past them, in the temporary window, below the
    // guard.
    const _: () = assert!(RAM_SLOTS.start >= ROOT_ENTRIES / 2 && RAM_SLOTS.end <= DEVICE_FIRST);
    const _: () = assert!(LOAD_ADDRESS >= RAM_START && LOAD_ADDRESS < RAM_START + crate::memory::windows::LOW_MEMORY_32);
    const _: () = assert!(DEVICE_WINDOW >= WRV32.temporary && DEVICE_WINDOW + DEVICE_SLOTS as u64 * MEGAPAGE <= WRV32.end);
}

/// A trap's cause in 32 bits (`scause`: the interrupt bit is bit 31) as
/// the 64-bit value riscv64.rs's `cause` reads (bit 63).
pub const fn cause64(scause: u32) -> u64 {
    let code = (scause & 0x7FFF_FFFF) as u64;
    if scause & 0x8000_0000 != 0 { crate::riscv64::cause::INTERRUPT | code } else { code }
}

/// The 64-bit counter from RV32's two reads of `timeh` around one of
/// `time` (timer.rs): the value, or None if the high half changed in
/// between (the low one wrapped), when the three are read again.
pub const fn counter(high: u32, low: u32, high_again: u32) -> Option<u64> {
    if high == high_again { Some((high as u64) << 32 | low as u64) } else { None }
}

/// The three words that set a 64-bit compare register (`stimecmp` and
/// `stimecmph`) without a moment where it is earlier than both the old
/// and the new value: all ones in the low half, the high half, then the
/// low half - the manual's order.
pub const fn compare_writes(at: u64) -> [u32; 3] {
    [u32::MAX, (at >> 32) as u32, at as u32]
}

/// Programs on RV32: the system call's convention (k175-1's: `ecall`,
/// the number in a7, the six u64 arguments as a block at a0, the answer
/// in a1:a0), a program's first registers - the rules arch/riscv64
/// follows on RV32, as values.
pub mod user {
    /// The six arguments from the block's bytes (abi::Arguments,
    /// little-endian).
    pub fn arguments(bytes: &[u8]) -> abi::Arguments {
        let mut args = [0u64; abi::ARGUMENTS];
        for (arg, word) in args.iter_mut().zip(bytes.chunks_exact(8)) {
            *arg = u64::from_le_bytes(word.try_into().expect("eight bytes"));
        }
        args
    }

    /// The answer's registers: a0 the low half, a1 the high.
    pub fn answer(value: u64) -> (u32, u32) {
        (value as u32, (value >> 32) as u32)
    }

    /// a0 to a3 at a program's (or thread's) first instruction: `_start`
    /// is a function of two u64s, and the ILP32 convention passes each
    /// in a pair of registers, low half first - the first in a0:a1, the
    /// second in a2:a3.
    pub fn entry_registers(first: u64, second: u64) -> [u32; 4] {
        [first as u32, (first >> 32) as u32, second as u32, (second >> 32) as u32]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::addr::{PhysAddr, VirtAddr};
    use crate::paging::{Flags, Format, PageTables};

    #[test]
    fn the_image_runs_where_opensbi_puts_it() {
        assert_eq!((RAM_START, LOAD_ADDRESS, KERNEL_LINK), (0x8000_0000, 0x8040_0000, 0x8040_0000));
        assert!(KERNEL_LINK >= WRV32.kernel_window, "in the kernel's half");
        assert_eq!(WRV32.low_part(LOAD_ADDRESS..LOAD_ADDRESS + 4096), Some(LOAD_ADDRESS..LOAD_ADDRESS + 4096), "low memory");
    }

    #[test]
    fn satp_says_sv32_the_asid_and_the_root() {
        assert_eq!(satp::sv32(0x8040_5000, 0), 0x8008_0405);
        assert_eq!(satp::sv32(0x3_FFFF_F000, 0x1FF), 0x8000_0000 | 0x1FF << 22 | 0x3F_FFFF);
        assert_eq!(satp::sv32(0x1000, 0x2FF) >> 22 & 0x1FF, 0xFF, "nine bits of ASID");
        let value = satp::sv32(0x2_1234_5000, 77);
        assert_eq!((satp::root(value), satp::asid(value)), (0x2_1234_5000, 77));
    }

    #[test]
    #[should_panic(expected = "a root Sv32 cannot name")]
    fn satp_refuses_a_root_past_34_bits() {
        satp::sv32(0x4_0000_0000, 0);
    }

    /// The boot root in a page of a buffer, adopted as an Sv32 tree.
    struct Page([u32; 1024]);

    fn adopted(root: &mut Box<Page>) -> PageTables {
        let at = root.0.as_mut_ptr() as u64;
        // SAFETY: the root at `at`; nothing below it is a table (every
        // entry a megapage or empty), so the offset is never used past
        // the root's own page, which is at physical 0 here.
        unsafe { PageTables::adopt(PhysAddr::new(0), at, Format::Sv32) }
    }

    #[test]
    fn the_boot_table_maps_low_memory_over_itself() {
        let mut root = Box::new(Page(early::tables()));
        let tables = adopted(&mut root);
        for virt in [0x8000_0000u64, LOAD_ADDRESS + 0x1234, 0xBFFF_FFF0, 0xCFFF_FFFF] {
            let t = tables.translate(VirtAddr::new(virt)).unwrap_or_else(|| panic!("{virt:#x}"));
            assert_eq!((t.physical.as_u64(), t.page_size), (virt, MEGAPAGE), "{virt:#x}");
            assert!(t.flags.contains(Flags::WRITABLE | Flags::GLOBAL) && !t.flags.contains(Flags::NO_EXECUTE) && !t.flags.contains(Flags::USER));
        }
        for virt in [0u64, 0x7FFF_F000, 0xD000_0000, early::DEVICE_WINDOW, 0xFFFF_F000] {
            assert_eq!(tables.translate(VirtAddr::new(virt)), None, "{virt:#x}");
        }
        assert_eq!(root.0.iter().filter(|&&e| e != 0).count(), 320);
    }

    #[test]
    fn the_boot_table_is_what_the_page_tables_code_writes() {
        // paging.rs's own entries for the same megapages, kernel flags.
        let boot = early::tables();
        for slot in early::RAM_SLOTS {
            let mut root = Box::new(Page([0; 1024]));
            let mut tables = adopted(&mut root);
            let at = slot as u64 * MEGAPAGE;
            let mut no_frames = NoFrames;
            tables.map(VirtAddr::new(at), PhysAddr::new(at), crate::paging::PageSize::Size2M, Flags::WRITABLE | Flags::GLOBAL, &mut no_frames).unwrap();
            assert_eq!(root.0[slot], boot[slot], "slot {slot}");
        }
        // The device window's entries: paging.rs's for a device.
        let mut root = Box::new(Page([0; 1024]));
        let mut tables = adopted(&mut root);
        let device = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE | Flags::NO_CACHE | Flags::WRITE_THROUGH;
        tables.map(VirtAddr::new(early::DEVICE_WINDOW), PhysAddr::new(0x1000_0000), crate::paging::PageSize::Size2M, device, &mut NoFrames).unwrap();
        assert_eq!(root.0[early::DEVICE_FIRST], early::device_entry(0x1000_0042));
    }

    struct NoFrames;
    impl crate::paging::FrameSource for NoFrames {
        fn allocate_frame(&mut self) -> Option<PhysAddr> {
            None
        }
        fn free_frame(&mut self, _frame: PhysAddr) {}
    }

    #[test]
    fn the_counter_is_one_moment_of_both_halves() {
        assert_eq!(counter(0, 5, 0), Some(5));
        assert_eq!(counter(1, 0xFFFF_FFF0, 1), Some(0x1_FFFF_FFF0), "the high half counts");
        assert_eq!(counter(0x1234, 0, 0x1234), Some(0x1234_0000_0000));
        assert_eq!(counter(1, 0x10, 2), None, "the low half wrapped between: read again");
        assert_eq!(compare_writes(0x0000_0002_8000_0001), [u32::MAX, 2, 0x8000_0001]);
    }

    #[test]
    fn a_32_bit_cause_reads_as_the_64_bit_one() {
        use crate::riscv64::cause;
        assert_eq!(cause64(0x8000_0005), cause::INTERRUPT | cause::TIMER);
        assert_eq!(cause64(0x8000_0009), cause::INTERRUPT | cause::EXTERNAL);
        assert_eq!(cause64(8), cause::USER_CALL);
        assert_eq!(cause64(15), cause::STORE_PAGE_FAULT);
        assert_eq!(cause::name(cause64(13)), "load page fault");
    }

    #[test]
    fn the_argument_block_and_the_answer() {
        let mut bytes = [0u8; 48];
        for (n, b) in bytes.iter_mut().enumerate() {
            *b = n as u8;
        }
        let args = user::arguments(&bytes);
        assert_eq!(args[0], 0x0706_0504_0302_0100);
        assert_eq!(args[5], 0x2F2E_2D2C_2B2A_2928);
        assert_eq!(user::answer(0xFFFF_FFFF_FFFF_FFFE), (0xFFFF_FFFE, 0xFFFF_FFFF), "an error's negative half");
        assert_eq!(user::answer(42), (42, 0));
    }

    #[test]
    fn a_program_starts_as_if_called_with_two_u64s() {
        assert_eq!(user::entry_registers(0x1_0000_0002, 0x3_0000_0004), [2, 1, 4, 3]);
    }
}
