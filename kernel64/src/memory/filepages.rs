//! A program's pages that are its file's, read in only when first
//! touched (J29 part 2, J79's pages filled on touch).
//!
//! A program started from a clean paged object (`abi::pager::CLEAN`: a
//! file's bytes as they were when the file service made it) is not read
//! whole at its start. Each page of a read-only segment that is all the
//! file's - code, constants - is left unmapped, and noted here: where it
//! is in the program, which page of the file it is, and whether it may
//! be run. Its first touch (`process::file_fault`) maps the object's page
//! there, asking the pager for it first if it is not in memory. Pages
//! the loader writes - relocations (K25), RELRO's, a writable segment's -
//! are copies made at the start, as before.
//!
//! The pages are kept as ranges: one per run of pages that follow each
//! other in the program and in the file with the same access - a
//! segment, most often. Fixed once the program is loaded, and looked up
//! at every fault in one (`find`), so they are sorted by address.
//!
//! An eviction (K89) takes a page out of every mapping of its object,
//! found by (process, start) pairs: a mapping of an object at `start`
//! has page `n` at `start + n pages`. A range has its file's page `n` at
//! `range.start - range.offset + n pages` - its `base` - so the program
//! is noted once for each base (`bases`: one, for every segment of a
//! program the linker laid out as its file is), and `holds` tells the
//! eviction which pages are the program's.
//!
//! A linked program's image (j29-paged-2) is composed of pieces of
//! several clean objects - its own file's, and each big library's - so
//! each range also says which of the program's objects it is a part of
//! (`object`, an index into the process's list). Ranges join only within
//! one object, and a base is an object's: (object, base).

use alloc::vec::Vec;

use super::addr::PAGE_SIZE;

/// A run of a program's pages that are its file's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRange {
    /// Where in the program: page aligned, `start < end`.
    pub start: u64,
    pub end: u64,
    /// Where in the file `start` is: page aligned.
    pub offset: u64,
    /// Whether the pages may be run (a code segment's).
    pub executable: bool,
    /// Which of the program's file objects the pages are of: 0 for a
    /// program started from one clean object (j29-paged-2).
    pub object: usize,
}

impl FileRange {
    /// Where the file's page 0 would be: `start - offset`, wrapping (an
    /// address at all only for a program laid out as its file).
    pub fn base(&self) -> u64 {
        self.start.wrapping_sub(self.offset)
    }
}

/// A page of the file, as a touch finds it (`FileRanges::find`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilePage {
    /// The page's number in the file (and its object).
    pub n: u64,
    pub executable: bool,
    /// Which of the program's file objects (`FileRange::object`).
    pub object: usize,
}

/// A program's file pages, sorted by address, none overlapping.
#[derive(Default, Debug)]
pub struct FileRanges {
    list: Vec<FileRange>,
}

impl FileRanges {
    pub const fn new() -> FileRanges {
        FileRanges { list: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The ranges, in order.
    pub fn ranges(&self) -> &[FileRange] {
        &self.list
    }

    /// How many pages they hold.
    pub fn pages(&self) -> u64 {
        self.list.iter().map(|range| (range.end - range.start) / PAGE_SIZE).sum()
    }

    /// Notes the page at `page` (page aligned) as the file's page at
    /// `offset` (page aligned): joined to the last range if it follows it
    /// in both and has the same access. Pages come in the order of the
    /// program's segments, which do not overlap (elf.rs): a page at or
    /// below the last range's end, or not page aligned, is refused
    /// (false), as is one the list finds no room for.
    pub fn add(&mut self, page: u64, offset: u64, executable: bool) -> bool {
        self.add_of(0, page, offset, executable)
    }

    /// `add`, the page of the program's file object `object`
    /// (j29-paged-2): joined to the last range only if that is of the
    /// same object.
    pub fn add_of(&mut self, object: usize, page: u64, offset: u64, executable: bool) -> bool {
        if !page.is_multiple_of(PAGE_SIZE) || !offset.is_multiple_of(PAGE_SIZE) {
            return false;
        }
        let Some(end) = page.checked_add(PAGE_SIZE) else { return false };
        if let Some(last) = self.list.last_mut() {
            if page < last.end {
                return false;
            }
            if page == last.end && last.object == object && last.executable == executable && last.offset.checked_add(last.end - last.start) == Some(offset) {
                last.end = end;
                return true;
            }
        }
        if self.list.try_reserve(1).is_err() {
            return false;
        }
        self.list.push(FileRange { start: page, end, offset, executable, object });
        true
    }

    /// The range `address` is in, if any.
    fn range_of(&self, address: u64) -> Option<&FileRange> {
        // The first range ending after it: the one it is in, if any.
        let at = self.list.partition_point(|range| range.end <= address);
        self.list.get(at).filter(|range| range.start <= address)
    }

    /// The file's page at `address`, if it is one of these.
    pub fn find(&self, address: u64) -> Option<FilePage> {
        let range = self.range_of(address)?;
        let page = address & !(PAGE_SIZE - 1);
        Some(FilePage { n: (range.offset + (page - range.start)) / PAGE_SIZE, executable: range.executable, object: range.object })
    }

    /// Every range's base (`FileRange::base`) with its object, each pair
    /// once, in order of first appearance: where the program is noted as
    /// mapping that file object, for an eviction to find it.
    pub fn bases(&self) -> Vec<(usize, u64)> {
        let mut bases: Vec<(usize, u64)> = Vec::new();
        for range in &self.list {
            let pair = (range.object, range.base());
            if !bases.contains(&pair) && bases.try_reserve(1).is_ok() {
                bases.push(pair);
            }
        }
        bases
    }

    /// Whether `page`, an eviction's page `n` of file object `object`
    /// noted at `base` (`base + n pages`), is one of these: in a range of
    /// that object and base. A range of another base or object holding
    /// the same address is not - it holds another page there.
    pub fn holds(&self, object: usize, base: u64, page: u64) -> bool {
        self.range_of(page).is_some_and(|range| range.base() == base && range.object == object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = PAGE_SIZE;

    #[test]
    fn pages_that_follow_in_both_are_one_range() {
        let mut ranges = FileRanges::new();
        // A code segment of three pages at 0x400000, from the file's
        // page 1; constants after it, not executable; then a gap.
        for (page, offset, executable) in [(0x40_0000, P, true), (0x40_0000 + P, 2 * P, true), (0x40_0000 + 2 * P, 3 * P, true), (0x40_0000 + 3 * P, 4 * P, false)] {
            assert!(ranges.add(page, offset, executable));
        }
        assert!(ranges.add(0x40_0000 + 6 * P, 6 * P, false), "a page further on: a range of its own");
        assert!(ranges.add(0x40_0000 + 7 * P, 9 * P, false), "next in the program, not in the file: its own");
        assert_eq!(
            ranges.ranges(),
            [
                FileRange { start: 0x40_0000, end: 0x40_0000 + 3 * P, offset: P, executable: true, object: 0 },
                FileRange { start: 0x40_0000 + 3 * P, end: 0x40_0000 + 4 * P, offset: 4 * P, executable: false, object: 0 },
                FileRange { start: 0x40_0000 + 6 * P, end: 0x40_0000 + 7 * P, offset: 6 * P, executable: false, object: 0 },
                FileRange { start: 0x40_0000 + 7 * P, end: 0x40_0000 + 8 * P, offset: 9 * P, executable: false, object: 0 },
            ]
        );
        assert_eq!(ranges.pages(), 6);
    }

    #[test]
    fn a_page_out_of_order_or_unaligned_is_refused() {
        let mut ranges = FileRanges::new();
        assert!(ranges.add(10 * P, 0, true));
        assert!(!ranges.add(10 * P, P, true), "the same page twice");
        assert!(!ranges.add(9 * P, P, true), "below the last");
        assert!(!ranges.add(11 * P + 1, P, true), "not a page");
        assert!(!ranges.add(11 * P, 1, true), "not a page of the file");
        assert!(!ranges.add(u64::MAX & !(P - 1), 0, true), "its end past the address space");
        assert_eq!(ranges.pages(), 1);
    }

    #[test]
    fn a_touch_finds_its_file_page_and_nothing_else() {
        let mut ranges = FileRanges::new();
        assert_eq!(ranges.find(0x40_0000), None, "none at all");
        for n in 0..4 {
            assert!(ranges.add(0x40_0000 + n * P, n * P, true));
        }
        for n in 0..2 {
            assert!(ranges.add(0x60_0000 + n * P, (16 + n) * P, false));
        }
        assert_eq!(ranges.find(0x40_0000), Some(FilePage { n: 0, executable: true, object: 0 }));
        assert_eq!(ranges.find(0x40_0000 + 3 * P + 17), Some(FilePage { n: 3, executable: true, object: 0 }), "inside a page");
        assert_eq!(ranges.find(0x40_0000 + 4 * P), None, "just past the first range");
        assert_eq!(ranges.find(0x40_0000 - 1), None, "just before it");
        assert_eq!(ranges.find(0x60_0000 + P + P - 1), Some(FilePage { n: 17, executable: false, object: 0 }));
        assert_eq!(ranges.find(0x60_0000 + 2 * P), None);
        assert_eq!(ranges.find(u64::MAX), None);
        assert_eq!(ranges.find(0), None);
    }

    #[test]
    fn an_eviction_finds_the_programs_pages_by_base() {
        let mut ranges = FileRanges::new();
        // Laid out as its file: code and constants share a base.
        let base = 0x7f00_0000_0000;
        assert!(ranges.add(base + P, P, true));
        assert!(ranges.add(base + 2 * P, 2 * P, false));
        // A segment placed elsewhere (another base) over the file's
        // page 5.
        let other = 0x10_0000;
        assert!(ranges.add(base + 64 * P, 5 * P, false));
        let elsewhere = base + 64 * P - 5 * P;
        assert!(ranges.add(base + 70 * P, 0, false));
        assert_eq!(ranges.bases(), [(0, base), (0, elsewhere), (0, base + 70 * P)]);
        assert!(ranges.holds(0, base, base + P), "page 1, at base + 1");
        assert!(ranges.holds(0, base, base + 2 * P), "page 2");
        assert!(!ranges.holds(0, base, base + 3 * P), "page 3 is nobody's here");
        assert!(ranges.holds(0, elsewhere, elsewhere + 5 * P), "page 5, of the other base");
        assert!(!ranges.holds(0, base, elsewhere + 5 * P), "that address, but not page 5 of `base`'s");
        assert!(!ranges.holds(0, other, other + P));
        // A base below the file's offset wraps, and still finds it.
        let mut low = FileRanges::new();
        assert!(low.add(P, 8 * P, false));
        let wrapped = low.bases()[0].1;
        assert_eq!(wrapped, P.wrapping_sub(8 * P));
        assert!(low.holds(0, wrapped, wrapped.wrapping_add(8 * P)));
    }

    #[test]
    fn pieces_of_two_objects_stay_apart() {
        // A linked image (j29-paged-2): the program's file's pages, then a
        // library's - laid out so that both have the same base - and the
        // library's next to the program's in both address and offset.
        let mut ranges = FileRanges::new();
        assert!(ranges.add_of(0, 0x40_0000, 0, true));
        assert!(ranges.add_of(1, 0x40_0000 + P, P, true), "next in both, but another object");
        assert!(ranges.add_of(1, 0x40_0000 + 2 * P, 2 * P, true));
        assert_eq!(ranges.ranges().len(), 2, "never joined across objects");
        assert_eq!(ranges.find(0x40_0000), Some(FilePage { n: 0, executable: true, object: 0 }));
        assert_eq!(ranges.find(0x40_0000 + 2 * P), Some(FilePage { n: 2, executable: true, object: 1 }));
        assert_eq!(ranges.bases(), [(0, 0x40_0000), (1, 0x40_0000)], "one base, but each object's");
        assert!(ranges.holds(1, 0x40_0000, 0x40_0000 + P));
        assert!(!ranges.holds(0, 0x40_0000, 0x40_0000 + P), "the library's page is not the program file's page 1");
        assert!(ranges.holds(0, 0x40_0000, 0x40_0000));
        assert!(!ranges.holds(1, 0x40_0000, 0x40_0000));
    }
}
