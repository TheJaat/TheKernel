//! Where mappings go: the free and used parts of a process's mapping
//! area.
//!
//! When a process maps a memory object, the kernel picks the address.
//! Letting the process choose would work too, but every check it would
//! need - aligned? inside user space? clear of the program, the stack,
//! other mappings? - disappears if the kernel simply hands out addresses
//! from an area reserved for it.
//!
//! First fit over a sorted list: the lowest gap that is big enough. Each
//! mapping is followed by one unmapped guard page, so running off the
//! end of a buffer faults instead of landing in the next one.
//!
//! Every region has an unmapped page after it (its guard), and so one
//! before it too: the previous region's guard, or - for the first - the
//! page below the area, which the kernel keeps clear (process.rs). A
//! stack that grows down, in a region, overflows into a fault.
//!
//! Generic over what each region records (the kernel stores the memory
//! object, or that the region is reserved memory filled in as it is
//! touched), so it is tested on the host.

use alloc::vec::Vec;
use core::ops::Range;

/// The unit of every placement and guard: the kernel's page (4 KiB, or
/// AArch64's 16 or 64 KiB: K205), which mappings must be aligned to.
pub const PAGE: u64 = crate::memory::addr::PAGE_SIZE;

pub struct Regions<T> {
    area: Range<u64>,
    /// Where searching for room begins (K25): a random place in the
    /// area, so that a program's memory is not where it was last time.
    /// The area's start until `set_base`.
    base: u64,
    /// Sorted by start; ranges exclude their guard page.
    used: Vec<(Range<u64>, T)>,
}

impl<T> Regions<T> {
    pub fn new(area: Range<u64>) -> Regions<T> {
        assert!(area.start.is_multiple_of(PAGE) && area.end.is_multiple_of(PAGE));
        Regions { base: area.start, area, used: Vec::new() }
    }

    /// Where searching begins (K25).
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Searches for room from `base` on (K25), rounded down to a page
    /// and kept in the area; past its end it goes on from the start.
    pub fn set_base(&mut self, base: u64) {
        self.base = (base & !(PAGE - 1)).clamp(self.area.start, self.area.end);
    }

    /// Finds room for `bytes` (rounded up to pages) and records `value`
    /// there: the first room at or after the base, else the first from
    /// the area's start. Returns the start, or None if the area is full.
    pub fn allocate(&mut self, bytes: u64, value: T) -> Option<u64> {
        self.allocate_aligned(bytes, PAGE, value)
    }

    /// The same, the region starting on a multiple of `align` (a power
    /// of two, at least a page): for memory mapped in 2 MiB pages (K93).
    pub fn allocate_aligned(&mut self, bytes: u64, align: u64, value: T) -> Option<u64> {
        let size = bytes.checked_add(PAGE - 1)? & !(PAGE - 1);
        if size == 0 || !align.is_power_of_two() || align < PAGE {
            return None;
        }
        let start = self.fit(size, align, self.base).or_else(|| self.fit(size, align, self.area.start))?;
        // Room for the record asked of the heap, not assumed (map-limit-1):
        // `insert` growing the list into a full heap would panic.
        self.used.try_reserve(1).ok()?;
        let position = self.used.partition_point(|(range, _)| range.start < start);
        self.used.insert(position, (start..start + size, value));
        Some(start)
    }

    /// The bytes the list would ask the heap for to hold one more
    /// region, if it must grow for it (map-limit-1): the kernel asks
    /// whether the heap can spare them (`grow`) before it does. At most
    /// twice what it holds now, the way a `Vec` grows, and a new block
    /// beside the old while it is copied.
    pub fn growth(&self) -> Option<u64> {
        (self.used.len() == self.used.capacity()).then(|| (self.used.capacity().max(4) * 2 * core::mem::size_of::<(Range<u64>, T)>()) as u64)
    }

    /// Room for one more region, taken now; false if the heap had none.
    pub fn grow(&mut self) -> bool {
        self.used.try_reserve(1).is_ok()
    }

    /// The first place at or after `from` with room for `size` bytes and
    /// a guard page after them, none of it in a region or its guard.
    fn fit(&self, size: u64, align: u64, from: u64) -> Option<u64> {
        // Starts on a multiple of `align` (K93's 2 MiB pages; a page else).
        let up = |at: u64| at.checked_add(align - 1).map(|a| a & !(align - 1));
        let mut start = up(from)?;
        for (range, _) in &self.used {
            if range.end + PAGE <= start {
                continue; // wholly before, its guard too
            }
            if start.checked_add(size + PAGE)? <= range.start {
                return Some(start);
            }
            start = up(start.max(range.end + PAGE))?; // past it and its guard
        }
        (start.checked_add(size + PAGE)? <= self.area.end).then_some(start)
    }

    /// Removes the region starting at `start`.
    pub fn remove(&mut self, start: u64) -> Option<(Range<u64>, T)> {
        let n = self.used.iter().position(|(range, _)| range.start == start)?;
        Some(self.used.remove(n))
    }

    /// The region `address` falls in (not counting guard pages), and
    /// what it records.
    pub fn find(&self, address: u64) -> Option<(&Range<u64>, &T)> {
        // The last region starting at or below `address`: the only one
        // that can hold it, the list being sorted and the regions apart.
        let n = self.used.partition_point(|(range, _)| range.start <= address).checked_sub(1)?;
        let (range, value) = &self.used[n];
        range.contains(&address).then_some((range, value))
    }

    /// As `find`, with what the region records open to change.
    pub fn find_mut(&mut self, address: u64) -> Option<(&Range<u64>, &mut T)> {
        let n = self.used.partition_point(|(range, _)| range.start <= address).checked_sub(1)?;
        let (range, value) = &mut self.used[n];
        if range.contains(&address) { Some((&*range, value)) } else { None }
    }

    /// Every region and its value, lowest first - for a program's crash
    /// report (K138), which lists its memory.
    pub fn iter(&self) -> impl Iterator<Item = (&Range<u64>, &T)> {
        self.used.iter().map(|(range, value)| (range, value))
    }

    pub fn len(&self) -> usize {
        self.used.len()
    }

    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }
}

#[cfg(test)]
mod tests {

    /// K25: with a base in the middle, room is found from there on; what
    /// is past the end comes from the start; regions keep their guards.
    #[test]
    fn a_base_moves_where_room_is_found_first() {
        let mut r: Regions<u8> = Regions::new(0x10000..0x20000);
        r.set_base(0x18123);
        let a = r.allocate(0x1000, 1).unwrap();
        assert_eq!(a, 0x18000, "at the base, rounded down to a page");
        let b = r.allocate(0x1000, 2).unwrap();
        assert_eq!(b, 0x1A000, "after a and its guard");
        // 0x5000 and a guard do not fit after b's guard (0x1C000) before
        // the end: from the start.
        let c = r.allocate(0x5000, 3).unwrap();
        assert_eq!(c, 0x10000, "past the end: from the start");
        let d = r.allocate(0x2000, 4).unwrap();
        assert_eq!(d, 0x1C000, "but a smaller one still fits after b");
        assert_eq!(r.find(0x18000).map(|(_, v)| *v), Some(1));
        assert_eq!(r.find(0x10000).map(|(_, v)| *v), Some(3));
        assert!(r.allocate(0x8000, 5).is_none(), "no room anywhere");
        r.set_base(0x5000);
        assert_eq!(r.allocate(0x1000, 6), Some(0x16000), "a base below the area is its start; after c and its guard");
    }

    use super::*;

    const AREA: Range<u64> = 0x10_0000..0x20_0000; // 256 pages

    #[test]
    fn what_a_region_records_can_be_changed_in_place() {
        let mut r = Regions::new(AREA);
        let a = r.allocate(3 * PAGE, 1).unwrap();
        *r.find_mut(a + PAGE).unwrap().1 = 7;
        assert_eq!(r.find(a).map(|(_, v)| *v), Some(7));
        assert!(r.find_mut(a + 3 * PAGE).is_none(), "the guard page is no region's");
    }

    #[test]
    fn regions_are_page_sized_and_guarded() {
        let mut r = Regions::new(AREA);
        let a = r.allocate(1, "a").unwrap();
        let b = r.allocate(PAGE + 1, "b").unwrap();
        let c = r.allocate(PAGE, "c").unwrap();
        assert_eq!(a, AREA.start);
        assert_eq!(b, a + 2 * PAGE, "one page, then a guard");
        assert_eq!(c, b + 3 * PAGE, "two pages, then a guard");
    }

    #[test]
    fn freed_gaps_are_reused_lowest_first() {
        let mut r = Regions::new(AREA);
        let a = r.allocate(PAGE, 1).unwrap();
        let b = r.allocate(4 * PAGE, 2).unwrap();
        let _c = r.allocate(PAGE, 3).unwrap();
        assert_eq!(r.remove(b), Some((b..b + 4 * PAGE, 2)));
        assert_eq!(r.allocate(8 * PAGE, 4).map(|x| x > b), Some(true), "too big for the gap");
        assert_eq!(r.allocate(2 * PAGE, 5), Some(b), "fits the gap");
        assert_eq!(r.remove(a + PAGE), None, "not a region start");
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn an_address_finds_its_region_and_no_other() {
        let mut r = Regions::new(AREA);
        assert_eq!(r.find(AREA.start), None, "nothing yet");
        let a = r.allocate(2 * PAGE, 'a').unwrap();
        let b = r.allocate(PAGE, 'b').unwrap();
        assert_eq!(r.find(a), Some((&(a..a + 2 * PAGE), &'a')));
        assert_eq!(r.find(a + 2 * PAGE - 1).map(|x| *x.1), Some('a'), "its last byte");
        assert_eq!(r.find(a + 2 * PAGE), None, "its guard page");
        assert_eq!(r.find(b + 100).map(|x| *x.1), Some('b'));
        assert_eq!(r.find(b + PAGE), None, "past the last");
        assert_eq!(r.find(AREA.start - 1), None, "below the area");
        r.remove(a);
        assert_eq!(r.find(a), None, "removed");
        assert_eq!(r.find(b).map(|x| *x.1), Some('b'));
    }

    /// map-limit-1: the list says when it must grow, and by at most
    /// twice what it holds; grown, it has room and says nothing.
    #[test]
    fn the_list_says_when_it_must_grow() {
        let mut r: Regions<u64> = Regions::new(AREA);
        let entry = core::mem::size_of::<(Range<u64>, u64)>() as u64;
        assert_eq!(r.growth(), Some(8 * entry), "empty: room for four asked, at most eight");
        assert!(r.grow());
        assert_eq!(r.growth(), None, "room for one now");
        for n in 0..20 {
            if let Some(bytes) = r.growth() {
                assert!(bytes <= 2 * 2 * core::cmp::max(r.len() as u64, 4) * entry, "at most twice what it holds");
                assert!(r.grow());
            }
            assert!(r.allocate(PAGE, n).is_some());
        }
        assert_eq!(r.len(), 20);
    }

    #[test]
    fn a_full_area_and_silly_sizes_are_refused() {
        let mut r = Regions::new(AREA);
        assert_eq!(r.allocate(0, ()), None);
        assert_eq!(r.allocate(u64::MAX, ()), None, "no overflow");
        assert_eq!(r.allocate(256 * PAGE, ()), None, "no room for its guard");
        assert!(r.allocate(255 * PAGE, ()).is_some());
        assert_eq!(r.allocate(1, ()), None);
    }

    #[test]
    fn a_region_can_start_on_a_bigger_boundary() {
        let mut r = Regions::new(0x10_1000..0x100_0000);
        let small = r.allocate(PAGE, 1).unwrap();
        assert_eq!(small, 0x10_1000);
        let big = r.allocate_aligned(0x20_0000, 0x20_0000, 2).unwrap();
        assert_eq!(big, 0x20_0000, "the first 2 MiB boundary past the small one and its guard");
        let next = r.allocate(PAGE, 3).unwrap();
        assert_eq!(next, small + 2 * PAGE, "the gap below is still used");
        assert_eq!(r.allocate_aligned(PAGE, 3 * PAGE, 4), None, "not a power of two");
    }
    /// K?-long-unmap: a region being unmapped keeps its place - its value
    /// changed to "leaving" in place, not removed - so while its pages
    /// are still being taken out (the locks given up between chunks), no
    /// new region is given any of its addresses; once removed, they are.
    #[test]
    fn a_leaving_region_is_not_given_out_until_removed() {
        #[derive(Debug, PartialEq)]
        enum M { Used, Leaving }
        let mut r = Regions::new(AREA);
        // Two regions filling the area but for guards: no room left.
        let half = (AREA.end - AREA.start) / 2 - PAGE;
        let a = r.allocate(half, M::Used).unwrap();
        let b = r.allocate(half, M::Used).unwrap();
        assert!(r.allocate(PAGE, M::Used).is_none());
        // `a` starts leaving: still recorded, so still not free.
        *r.find_mut(a).unwrap().1 = M::Leaving;
        assert_eq!(r.find(a + PAGE).map(|(_, v)| v), Some(&M::Leaving));
        for size in [PAGE, 4 * PAGE, half] {
            assert!(r.allocate(size, M::Used).is_none(), "{size:#x} given out of a leaving region");
        }
        // Its walk done, it is removed: its addresses are free again.
        assert_eq!(r.remove(a).map(|(range, v)| (range.start, v)), Some((a, M::Leaving)));
        let c = r.allocate(4 * PAGE, M::Used).unwrap();
        assert!((a..a + half).contains(&c), "reused once gone");
        assert_eq!(r.find(b).map(|(_, v)| v), Some(&M::Used));
    }
}
