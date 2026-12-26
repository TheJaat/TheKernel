//! The page tables an IOMMU walks (K27, K221): one shape, four
//! encodings. Intel's VT-d (second-level tables), AMD-Vi, ARM's
//! SMMUv3 (stage 1, the CPU's own VMSAv8-64 format) and RISC-V's IOMMU
//! (second stage, the CPU's own Sv39/Sv48: rv-iommu-1) all translate a
//! device's address through four levels of 512 eight-byte entries, 4 KiB
//! pages, the same nine bits of address to each level. Only what an
//! entry holds differs - the bits that say "present", "writable", "a
//! table below" - and that is `Format`.
//!
//! So the walk is written once, here, and tested on the host against a
//! memory of its own (`Memory`); the kernel's `iommu` module gives it
//! the real one, frames through the direct map. Every unit kind maps,
//! unmaps and checks a mapping the same way, which is the point: a
//! fix to the walk is a fix for all three.
//!
//! Levels are counted as VT-d does: 1 is the last (a page), 4 the top
//! (bits 47:39). ARM counts the other way (its level 0 is the top);
//! only `Format::Arm`'s entries need to know, and they don't: a page and
//! a table differ there only by the level they are found at.

/// The bits of an entry that are the next table's or the page's address
/// (bits 51:12), in VT-d's, AMD-Vi's and ARM's encodings (RISC-V's holds a page
/// number instead: `Format::address`).
pub const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// The unit's page: 4 KiB in all four, whatever the CPU's own is.
pub const PAGE: u64 = 1 << 12;

/// How a kind of unit encodes its entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Intel VT-d's second-level tables: bit 0 read, bit 1 write, the
    /// same for a table and a page.
    Vtd,
    /// AMD-Vi: bit 0 present, bits 11:9 the level of what the entry
    /// points to (0: a page), bit 61 read, bit 62 write.
    Amd,
    /// ARM's stage 1 (SMMUv3 context descriptors point to these): bits
    /// 1:0 = 0b11 for a table above the last level and for a page at
    /// it; a page's access flag, shareability, "not global" (its
    /// translations tagged by the device's ASID), unprivileged access,
    /// and bit 7 for read-only.
    Arm,
    /// RISC-V's IOMMU, second stage (Sv39x4, Sv48x4: `iohgatp`), the
    /// CPU's own Sv39/Sv48 entries: bit 0 valid, the next table or
    /// page as its page number from bit 10 (not its address, as the
    /// other three), a table with read, write and execute all clear; a
    /// page readable, writable if asked, U set (every access of the
    /// second stage counts as a user's), and its accessed and dirty
    /// bits already set - nothing for the IOMMU to update, or to fault
    /// on (GADE off).
    Riscv,
}

/// AMD-Vi's read and write permission bits (IR, IW), in entries and in
/// the device table entry.
pub const AMD_READ: u64 = 1 << 61;
pub const AMD_WRITE: u64 = 1 << 62;

/// RISC-V's entry bits (the privileged spec's Sv39/Sv48 PTE).
const RISCV_VALID: u64 = 1 << 0;
const RISCV_READ: u64 = 1 << 1;
const RISCV_WRITE: u64 = 1 << 2;
const RISCV_USER: u64 = 1 << 4;
const RISCV_ACCESSED: u64 = 1 << 6;
const RISCV_DIRTY: u64 = 1 << 7;
/// Its page number: 44 bits, from bit 10.
const RISCV_NUMBER: u64 = (1 << 44) - 1;

/// Physical `address`'s page number where a RISC-V entry holds it.
const fn riscv_number(address: u64) -> u64 {
    ((address >> 12) & RISCV_NUMBER) << 10
}

impl Format {
    /// An entry at `level` (2 to 4) pointing to the table `next`, one
    /// level down. Tables are always readable and writable: the page's
    /// own entry decides.
    pub const fn table(self, next: u64, level: u32) -> u64 {
        match self {
            Format::Vtd => next | 3,
            Format::Amd => next | 1 | ((level as u64 - 1) << 9) | AMD_READ | AMD_WRITE,
            Format::Arm => next | 3,
            Format::Riscv => riscv_number(next) | RISCV_VALID,
        }
    }

    /// The last level's entry for page `physical`.
    pub const fn page(self, physical: u64, write: bool) -> u64 {
        match self {
            Format::Vtd => physical | 1 | if write { 2 } else { 0 },
            // Next level 0: this is the page.
            Format::Amd => physical | 1 | AMD_READ | if write { AMD_WRITE } else { 0 },
            Format::Arm => {
                // Attribute index 0 (MAIR's normal, write-back memory),
                // AP[1] "unprivileged too" (a device's access is not a
                // privileged one), AP[2] read-only, inner shareable, the
                // access flag set (no fault on first use), not global.
                physical | 3 | 1 << 6 | if write { 0 } else { 1 << 7 } | 3 << 8 | 1 << 10 | 1 << 11
            }
            Format::Riscv => {
                riscv_number(physical) | RISCV_VALID | RISCV_READ | RISCV_USER | RISCV_ACCESSED | if write { RISCV_WRITE | RISCV_DIRTY } else { 0 }
            }
        }
    }

    /// The next table's or the page's address in `entry`.
    pub const fn address(self, entry: u64) -> u64 {
        match self {
            Format::Vtd | Format::Amd | Format::Arm => entry & ADDRESS,
            Format::Riscv => ((entry >> 10) & RISCV_NUMBER) << 12,
        }
    }

    pub const fn present(self, entry: u64) -> bool {
        match self {
            Format::Vtd => entry & 3 != 0,
            Format::Amd | Format::Arm | Format::Riscv => entry & 1 != 0,
        }
    }

    /// Whether a page's entry lets the device write.
    pub const fn writable(self, entry: u64) -> bool {
        match self {
            Format::Vtd => entry & 2 != 0,
            Format::Amd => entry & AMD_WRITE != 0,
            Format::Arm => entry & (1 << 7) == 0,
            Format::Riscv => entry & RISCV_WRITE != 0,
        }
    }
}

/// The index into a level's table (level 1 = the last, 4 KiB pages).
pub const fn index(address: u64, level: u32) -> usize {
    ((address >> (12 + 9 * (level - 1))) & 0x1FF) as usize
}

/// The memory the tables are in, as the walk needs it: an entry read
/// and written by the table's physical address and its index, and a
/// new table, zeroed.
pub trait Memory {
    fn read(&self, table: u64, index: usize) -> u64;
    fn write(&mut self, table: u64, index: usize, value: u64);
    /// A zeroed page for a table, or None if memory ran out.
    fn page(&mut self) -> Option<u64>;
}

/// One device's tables: `top` is the top table, `levels` deep (3: 39
/// bits of address, 4: 48).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tables {
    pub format: Format,
    pub top: u64,
    pub levels: u32,
}

impl Tables {
    /// The first address beyond what the tables can hold.
    pub const fn reach(&self) -> u64 {
        1 << (12 + 9 * self.levels)
    }

    /// Maps `pages` pages at `at` to `physical` on. False if a table
    /// could not be made - the pages before it stay mapped, for the
    /// caller to `unmap`.
    pub fn map(&self, memory: &mut impl Memory, at: u64, physical: u64, pages: u64, write: bool) -> bool {
        for n in 0..pages {
            let (address, frame) = (at + n * PAGE, physical + n * PAGE);
            let Some(table) = self.last_table(memory, address, true) else { return false };
            memory.write(table, index(address, 1), self.format.page(frame, write));
        }
        true
    }

    /// `map`, all of it or none (k225-rest-2's second review): when a
    /// table cannot be made part way, the pages already mapped are taken
    /// out again, so a device is never left reaching some of a range
    /// its caller believes it was not given.
    pub fn map_all(&self, memory: &mut impl Memory, at: u64, physical: u64, pages: u64, write: bool) -> bool {
        if self.map(memory, at, physical, pages, write) {
            return true;
        }
        self.unmap(memory, at, pages);
        false
    }

    /// A program's `frames`, in order, at `at` on (`iommu::map`, DMA_MAP).
    /// True if every one is mapped; else none of them is left, and
    /// `flush` was called once they were taken out (k221-rest-2: the
    /// ones mapped before a table could not be made were in the tables a
    /// while, and a unit may have cached them - a refused DMA_MAP's
    /// addresses then still reached the frames until the next flush).
    pub fn map_frames(&self, memory: &mut impl Memory, at: u64, frames: impl Iterator<Item = u64>, write: bool, flush: impl FnOnce()) -> bool {
        let mut pages = 0;
        let mut mapped = true;
        for frame in frames {
            mapped &= self.map(memory, at + pages * PAGE, frame, 1, write);
            pages += 1;
        }
        if !mapped {
            self.unmap(memory, at, pages);
            flush();
        }
        mapped
    }

    /// Takes `pages` pages at `at` out. (The tables left empty stay,
    /// for the next mapping there.)
    pub fn unmap(&self, memory: &mut impl Memory, at: u64, pages: u64) {
        for n in 0..pages {
            let address = at + n * PAGE;
            if let Some(table) = self.last_table(memory, address, false) {
                memory.write(table, index(address, 1), 0);
            }
        }
    }

    /// Whether any of `pages` pages from `at` is mapped (k221-rest-1:
    /// memory mapped one to one is never put over a page already given
    /// out - `iommu::map_own`).
    pub fn any_mapped(&self, memory: &impl Memory, at: u64, pages: u64) -> bool {
        (0..pages).any(|n| self.translate(memory, at + n * PAGE).is_some())
    }

    /// Where `address` goes, and whether the device may write there:
    /// None if nothing is mapped. (What the unit itself does, for the
    /// tests, and for a fault's report.)
    pub fn translate(&self, memory: &impl Memory, address: u64) -> Option<(u64, bool)> {
        let mut table = self.top;
        for level in (2..=self.levels).rev() {
            let entry = memory.read(table, index(address, level));
            if !self.format.present(entry) {
                return None;
            }
            table = self.format.address(entry);
        }
        let entry = memory.read(table, index(address, 1));
        self.format.present(entry).then(|| (self.format.address(entry) | (address & 0xFFF), self.format.writable(entry)))
    }

    /// The last-level table `address` is in; made on the way if `make`.
    fn last_table(&self, memory: &mut impl Memory, address: u64, make: bool) -> Option<u64> {
        let mut table = self.top;
        for level in (2..=self.levels).rev() {
            let at = index(address, level);
            let entry = memory.read(table, at);
            table = if self.format.present(entry) {
                self.format.address(entry)
            } else if make {
                let next = memory.page()?;
                memory.write(table, at, self.format.table(next, level));
                next
            } else {
                return None;
            };
        }
        Some(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;

    /// Pages by address, from 0x10_0000 up; at most `left` more.
    struct Pages {
        pages: BTreeMap<u64, Vec<u64>>,
        next: u64,
        left: usize,
    }

    impl Pages {
        fn new(left: usize) -> Pages {
            let mut pages = Pages { pages: BTreeMap::new(), next: 0x10_0000, left: left + 1 };
            pages.page(); // the top table
            pages
        }
    }

    impl Memory for Pages {
        fn read(&self, table: u64, index: usize) -> u64 {
            self.pages[&table][index]
        }
        fn write(&mut self, table: u64, index: usize, value: u64) {
            self.pages.get_mut(&table).expect("a table of ours")[index] = value;
        }
        fn page(&mut self) -> Option<u64> {
            self.left = self.left.checked_sub(1)?;
            let at = self.next;
            self.next += PAGE;
            self.pages.insert(at, alloc::vec![0; 512]);
            Some(at)
        }
    }

    const ALL: [Format; 4] = [Format::Vtd, Format::Amd, Format::Arm, Format::Riscv];

    #[test]
    fn a_mapping_translates_in_every_format_and_goes_when_unmapped() {
        for format in ALL {
            let mut memory = Pages::new(16);
            let tables = Tables { format, top: 0x10_0000, levels: 4 };
            assert!(tables.map(&mut memory, 0x100_0000, 0x7654_3000, 3, true));
            assert!(tables.map(&mut memory, 0x200_0000, 0x1234_5000, 1, false));
            assert_eq!(tables.translate(&memory, 0x100_0123), Some((0x7654_3123, true)), "{format:?}");
            assert_eq!(tables.translate(&memory, 0x100_2FFF), Some((0x7654_5FFF, true)), "{format:?}");
            assert_eq!(tables.translate(&memory, 0x200_0008), Some((0x1234_5008, false)), "{format:?}");
            assert_eq!(tables.translate(&memory, 0x100_3000), None, "{format:?}");
            tables.unmap(&mut memory, 0x100_1000, 1);
            assert_eq!(tables.translate(&memory, 0x100_1000), None, "{format:?}");
            assert_eq!(tables.translate(&memory, 0x100_0000), Some((0x7654_3000, true)), "{format:?}");
            // Unmapping where nothing ever was is nothing.
            tables.unmap(&mut memory, 0x7F00_0000_0000, 2);
        }
    }

    #[test]
    fn a_refused_program_mapping_is_taken_out_and_flushed() {
        for format in ALL {
            // Room for one more table: the first frames fit under it, the
            // ones past the 2 MiB line need another, and that fails.
            let mut memory = Pages::new(3);
            let tables = Tables { format, top: 0x10_0000, levels: 4 };
            let at = 0x100_0000 + 0x20_0000 - 2 * PAGE;
            let frames = [0x7000_0000, 0x7000_5000, 0x7000_9000, 0x7001_0000];
            let mut flushes = 0;
            assert!(!tables.map_frames(&mut memory, at, frames.iter().copied(), true, || flushes += 1), "{format:?}: refused");
            assert_eq!(flushes, 1, "{format:?}: what was mapped a while is flushed");
            assert!(!tables.any_mapped(&memory, at, 4), "{format:?}: none of it left");
            // Mapped whole: nothing to flush here (new pages are `added`).
            let mut memory = Pages::new(16);
            let mut flushes = 0;
            assert!(tables.map_frames(&mut memory, at, frames.iter().copied(), false, || flushes += 1), "{format:?}");
            assert_eq!(flushes, 0, "{format:?}");
            for (n, frame) in frames.iter().enumerate() {
                assert_eq!(tables.translate(&memory, at + n as u64 * PAGE), Some((*frame, false)), "{format:?}: in order");
            }
        }
    }

    #[test]
    fn a_range_with_any_page_mapped_is_known() {
        for format in ALL {
            let mut memory = Pages::new(16);
            let tables = Tables { format, top: 0x10_0000, levels: 4 };
            assert!(!tables.any_mapped(&memory, 0x100_0000, 512), "{format:?}: nothing yet");
            assert!(tables.map(&mut memory, 0x100_3000, 0x7654_3000, 1, false));
            assert!(tables.any_mapped(&memory, 0x100_0000, 4), "{format:?}: its last page");
            assert!(tables.any_mapped(&memory, 0x100_3000, 1), "{format:?}: its only page");
            assert!(!tables.any_mapped(&memory, 0x100_0000, 3), "{format:?}: just before");
            assert!(!tables.any_mapped(&memory, 0x100_4000, 0x100), "{format:?}: just after");
            assert!(!tables.any_mapped(&memory, 0x100_3000, 0), "{format:?}: no pages");
        }
    }

    #[test]
    fn tables_are_made_once_and_shared() {
        let mut memory = Pages::new(16);
        let tables = Tables { format: Format::Vtd, top: 0x10_0000, levels: 4 };
        assert!(tables.map(&mut memory, 0x100_0000, 0x5000, 512, true));
        // Top, one each of levels 3 and 2, one last table: 512 pages
        // from 16 MiB fill exactly one.
        assert_eq!(memory.pages.len(), 4);
        assert!(tables.map(&mut memory, 0x120_0000, 0x5000, 1, true));
        assert_eq!(memory.pages.len(), 5);
    }

    #[test]
    fn out_of_memory_is_said() {
        let mut memory = Pages::new(2);
        let tables = Tables { format: Format::Amd, top: 0x10_0000, levels: 4 };
        assert!(!tables.map(&mut memory, 0x100_0000, 0x5000, 1, true));
    }

    #[test]
    fn a_mapping_that_runs_out_of_tables_part_way_leaves_nothing_mapped() {
        for format in ALL {
            // Room for the tables of the first 2 MiB only: levels 3 and 2
            // and one last table; the second last table cannot be made.
            let mut memory = Pages::new(3);
            let tables = Tables { format, top: 0x10_0000, levels: 4 };
            let at = 0x100_0000 + 510 * PAGE;
            assert!(!tables.map_all(&mut memory, at, 0x5000_0000, 4, true), "{format:?}");
            for n in 0..4 {
                assert_eq!(tables.translate(&memory, at + n * PAGE), None, "{format:?}: page {n} left mapped");
            }
            // Plain `map` would have left the first two.
            let mut memory = Pages::new(3);
            assert!(!tables.map(&mut memory, at, 0x5000_0000, 4, true));
            assert!(tables.translate(&memory, at).is_some());
        }
    }

    #[test]
    fn three_levels_reach_39_bits() {
        let mut memory = Pages::new(8);
        let tables = Tables { format: Format::Vtd, top: 0x10_0000, levels: 3 };
        assert_eq!(tables.reach(), 1 << 39);
        assert!(tables.map(&mut memory, 0x7F_FFFF_F000, 0x9000, 1, true));
        assert_eq!(tables.translate(&memory, 0x7F_FFFF_F010), Some((0x9010, true)));
    }

    #[test]
    fn entries_are_each_hardwares() {
        // VT-d: as `vtd::table_entry` always made them.
        assert_eq!(Format::Vtd.table(0x7000, 3), 0x7003);
        assert_eq!(Format::Vtd.page(0x7000, true), 0x7003);
        assert_eq!(Format::Vtd.page(0x7000, false), 0x7001);
        // AMD-Vi: a level-4 entry points to a level-3 table; a page's
        // next level is 0.
        assert_eq!(Format::Amd.table(0x7000, 4), 0x7000 | 1 | 3 << 9 | AMD_READ | AMD_WRITE);
        assert_eq!(Format::Amd.table(0x7000, 2), 0x7000 | 1 | 1 << 9 | AMD_READ | AMD_WRITE);
        assert_eq!(Format::Amd.page(0x7000, false), 0x7000 | 1 | AMD_READ);
        // ARM: a table descriptor is 0b11 and nothing else; a page has
        // AF, SH = inner, nG, AP = unprivileged read/write (01) or
        // read-only (11).
        assert_eq!(Format::Arm.table(0x7000, 4), 0x7003);
        assert_eq!(Format::Arm.page(0x7000, true), 0x7000 | 0xF43);
        assert_eq!(Format::Arm.page(0x7000, false), 0x7000 | 0xFC3);
        assert!(!Format::Arm.writable(Format::Arm.page(0x7000, false)));
        assert!(Format::Amd.writable(Format::Amd.page(0x7000, true)));
        // RISC-V: the page number from bit 10; a table only valid (R, W,
        // X clear say "a table"); a page V, R, U, A - and W, D if
        // writable.
        assert_eq!(Format::Riscv.table(0x8765_4000, 4), 0x8765_4 << 10 | 1);
        assert_eq!(Format::Riscv.page(0x8765_4000, true), 0x8765_4 << 10 | 0xD7);
        assert_eq!(Format::Riscv.page(0x8765_4000, false), 0x8765_4 << 10 | 0x53);
        assert_eq!(Format::Riscv.address(Format::Riscv.page(0x8765_4000, false)), 0x8765_4000);
        assert!(!Format::Riscv.writable(Format::Riscv.page(0x7000, false)));
        // The top of 44 bits of page number, and nothing of the flags.
        assert_eq!(Format::Riscv.address(u64::MAX), 0xFF_FFFF_FFFF_F000);
    }
}
