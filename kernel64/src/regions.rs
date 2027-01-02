//! Where mappings go: the free and used parts of a process's mapping
//! area.
//!
//! When a process maps a memory object, the kernel picks the address.
//! Letting the process choose would work too, but every check it would
//! need - aligned? inside user space? clear of the program, the stack,
//! other mappings? - disappears if the kernel simply hands out addresses
//! from an area reserved for it.
//!
//! First fit: the lowest gap that is big enough. Each mapping is
//! followed by one unmapped guard page, so running off the end of a
//! buffer faults instead of landing in the next one.
//!
//! The regions are a balanced tree by start, each node knowing the room
//! below its region and the most room below any region in its subtree
//! (mem-fast-2) - the idea of Linux's maple tree, whose nodes keep the
//! biggest gap below them: finding room, recording a region and taking
//! it away cost the tree's height, not the number of regions. A sorted
//! list, searched from its start for room and shifted for each region
//! put in or taken out, made an mmap and munmap among 2000 mappings six
//! times Linux's.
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

/// No node: an empty subtree.
const NIL: u32 = u32::MAX;

/// One region, a node of the tree.
struct Node<T> {
    /// Excludes its guard page.
    range: Range<u64>,
    value: T,
    left: u32,
    right: u32,
    /// Of this subtree: 1 for a leaf.
    height: u8,
    /// The room just below this region: from the end of the previous
    /// region's guard page - the area's start, for the first - to this
    /// one's start. A region of `size` fits there, with its own guard,
    /// only if `gap >= size + PAGE`.
    gap: u64,
    /// The biggest `gap` in this subtree: a subtree with less than a
    /// region needs is passed over whole (mem-fast-2).
    most: u64,
}

pub struct Regions<T> {
    area: Range<u64>,
    /// Where searching for room begins (K25): a random place in the
    /// area, so that a program's memory is not where it was last time.
    /// The area's start until `set_base`.
    base: u64,
    /// The regions, in no order: a balanced tree (AVL) by start, whose
    /// links are places in this list - one allocation for them all, not
    /// one a region (mem-fast-2). A region taken out leaves no hole: the
    /// last moves into its place.
    nodes: Vec<Node<T>>,
    root: u32,
    /// Nodes `fit_in` looked at, for the tests: the search costs the
    /// tree's height, not the count.
    #[cfg(test)]
    visits: core::cell::Cell<u64>,
}

impl<T> Regions<T> {
    pub fn new(area: Range<u64>) -> Regions<T> {
        assert!(area.start.is_multiple_of(PAGE) && area.end.is_multiple_of(PAGE));
        Regions {
            base: area.start,
            area,
            nodes: Vec::new(),
            root: NIL,
            #[cfg(test)]
            visits: core::cell::Cell::new(0),
        }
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
        // The tree's links are u32s, NIL the last.
        if self.nodes.len() >= NIL as usize {
            return None;
        }
        let start = self.fit(size, align, self.base).or_else(|| self.fit(size, align, self.area.start))?;
        // Room for the node asked of the heap, not assumed (map-limit-1,
        // on mem-fast-2's tree since mak-hand-1): `push` growing the list
        // into a full heap would panic. Asked before anything changes.
        self.nodes.try_reserve(1).ok()?;
        let end = start + size;
        // The room below it is from its neighbour's guard; the room below
        // its neighbour above is now from its own guard.
        let (_, below, above) = self.around(start);
        let below = below.map_or(self.area.start, |n| self.nodes[n as usize].range.end + PAGE);
        let above = above.map(|n| self.nodes[n as usize].range.start);
        let gap = start - below;
        let n = self.nodes.len() as u32;
        self.nodes.push(Node { range: start..end, value, left: NIL, right: NIL, height: 1, gap, most: gap });
        self.root = self.insert(self.root, n);
        if let Some(above) = above {
            self.set_gap(self.root, above, above - (end + PAGE));
        }
        Some(start)
    }

    /// The bytes the list would ask the heap for to hold one more
    /// region, if it must grow for it (map-limit-1): the kernel asks
    /// whether the heap can spare them (`grow`) before it does. At most
    /// twice what it holds now, the way a `Vec` grows, and a new block
    /// beside the old while it is copied.
    pub fn growth(&self) -> Option<u64> {
        (self.nodes.len() == self.nodes.capacity()).then(|| (self.nodes.capacity().max(4) * 2 * core::mem::size_of::<Node<T>>()) as u64)
    }

    /// Room for one more region, taken now; false if the heap had none.
    pub fn grow(&mut self) -> bool {
        self.nodes.try_reserve(1).is_ok()
    }

    /// The first place at or after `from` with room for `size` bytes and
    /// a guard page after them, none of it in a region or its guard.
    fn fit(&self, size: u64, align: u64, from: u64) -> Option<u64> {
        // Starts on a multiple of `align` (K93's 2 MiB pages; a page else).
        let up = |at: u64| at.checked_add(align - 1).map(|a| a & !(align - 1));
        let from = up(from)?;
        let need = size.checked_add(PAGE)?;
        if let Some(found) = self.fit_in(self.root, from, need, &up) {
            return found;
        }
        // Past the last region and its guard, to the area's end.
        let last = self.last().map_or(from, |n| self.nodes[n as usize].range.end + PAGE);
        let start = up(from.max(last))?;
        (start.checked_add(need)? <= self.area.end).then_some(start)
    }

    /// The lowest room in subtree `i` below a region, at or after `from`,
    /// for `need` bytes (a region and its guard): Some(Some(start)) if
    /// found; Some(None) if a start would pass the top of the address
    /// space - so would every later one, and there is no room; None if
    /// there is none in this subtree.
    fn fit_in(&self, i: u32, from: u64, need: u64, up: &impl Fn(u64) -> Option<u64>) -> Option<Option<u64>> {
        if i == NIL {
            return None;
        }
        #[cfg(test)]
        self.visits.set(self.visits.get() + 1);
        let node = &self.nodes[i as usize];
        if node.most < need {
            return None; // no room anywhere in it
        }
        if node.range.end + PAGE <= from {
            // It and its guard are wholly before `from`, and so is every
            // region below it on the left.
            return self.fit_in(node.right, from, need, up);
        }
        if let Some(found) = self.fit_in(node.left, from, need, up) {
            return Some(found);
        }
        if node.gap >= need {
            // From its neighbour's guard, or from `from` if that is later.
            let Some(start) = up(from.max(node.range.start - node.gap)) else { return Some(None) };
            let Some(end) = start.checked_add(need) else { return Some(None) };
            if end <= node.range.start {
                return Some(Some(start));
            }
        }
        self.fit_in(node.right, from, need, up)
    }

    /// Removes the region starting at `start`.
    pub fn remove(&mut self, start: u64) -> Option<(Range<u64>, T)> {
        let (found, below, above) = self.around(start);
        found?;
        let below = below.map_or(self.area.start, |n| self.nodes[n as usize].range.end + PAGE);
        let above = above.map(|n| self.nodes[n as usize].range.start);
        let (root, gone) = self.take(self.root, start);
        self.root = root;
        let gone = gone?;
        // The room below the region above now reaches down to `below`.
        if let Some(above) = above {
            self.set_gap(self.root, above, above - below);
        }
        // The last node moves into the place it leaves: what pointed at
        // the last points there now.
        let last = self.nodes.len() as u32 - 1;
        if gone != last {
            let key = self.nodes[last as usize].range.start;
            self.repoint(key, last, gone);
        }
        let node = self.nodes.swap_remove(gone as usize);
        Some((node.range, node.value))
    }

    /// The region `address` falls in (not counting guard pages), and
    /// what it records.
    pub fn find(&self, address: u64) -> Option<(&Range<u64>, &T)> {
        let node = &self.nodes[self.at_or_before(address)? as usize];
        node.range.contains(&address).then_some((&node.range, &node.value))
    }

    /// As `find`, with what the region records open to change.
    pub fn find_mut(&mut self, address: u64) -> Option<(&Range<u64>, &mut T)> {
        let i = self.at_or_before(address)?;
        let node = &mut self.nodes[i as usize];
        if node.range.contains(&address) { Some((&node.range, &mut node.value)) } else { None }
    }

    /// Every region and its value, lowest first - for a program's crash
    /// report (K138), which lists its memory.
    pub fn iter(&self) -> impl Iterator<Item = (&Range<u64>, &T)> {
        let mut walk = InOrder { nodes: &self.nodes, stack: Vec::new() };
        walk.down(self.root);
        walk
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    // The tree.

    fn height(&self, i: u32) -> u8 {
        if i == NIL { 0 } else { self.nodes[i as usize].height }
    }

    fn most(&self, i: u32) -> u64 {
        if i == NIL { 0 } else { self.nodes[i as usize].most }
    }

    /// Node `i`'s height and `most` again, from its children's.
    fn update(&mut self, i: u32) {
        let (left, right) = (self.nodes[i as usize].left, self.nodes[i as usize].right);
        let height = 1 + self.height(left).max(self.height(right));
        let most = self.nodes[i as usize].gap.max(self.most(left)).max(self.most(right));
        let node = &mut self.nodes[i as usize];
        node.height = height;
        node.most = most;
    }

    fn rotate_right(&mut self, i: u32) -> u32 {
        let l = self.nodes[i as usize].left;
        self.nodes[i as usize].left = self.nodes[l as usize].right;
        self.nodes[l as usize].right = i;
        self.update(i);
        self.update(l);
        l
    }

    fn rotate_left(&mut self, i: u32) -> u32 {
        let r = self.nodes[i as usize].right;
        self.nodes[i as usize].right = self.nodes[r as usize].left;
        self.nodes[r as usize].left = i;
        self.update(i);
        self.update(r);
        r
    }

    /// Subtree `i` with its children's heights at most one apart again,
    /// and its fields up to date; its new root.
    fn balance(&mut self, i: u32) -> u32 {
        self.update(i);
        let (left, right) = (self.nodes[i as usize].left, self.nodes[i as usize].right);
        let (hl, hr) = (self.height(left), self.height(right));
        if hl > hr + 1 {
            if self.height(self.nodes[left as usize].left) < self.height(self.nodes[left as usize].right) {
                self.nodes[i as usize].left = self.rotate_left(left);
            }
            return self.rotate_right(i);
        }
        if hr > hl + 1 {
            if self.height(self.nodes[right as usize].right) < self.height(self.nodes[right as usize].left) {
                self.nodes[i as usize].right = self.rotate_right(right);
            }
            return self.rotate_left(i);
        }
        i
    }

    /// Node `n` put into subtree `i`; the subtree's new root.
    fn insert(&mut self, i: u32, n: u32) -> u32 {
        if i == NIL {
            return n;
        }
        if self.nodes[n as usize].range.start < self.nodes[i as usize].range.start {
            let left = self.insert(self.nodes[i as usize].left, n);
            self.nodes[i as usize].left = left;
        } else {
            let right = self.insert(self.nodes[i as usize].right, n);
            self.nodes[i as usize].right = right;
        }
        self.balance(i)
    }

    /// The node starting at `start` taken out of subtree `i` (it stays
    /// in the list); the subtree's new root, and the node.
    fn take(&mut self, i: u32, start: u64) -> (u32, Option<u32>) {
        if i == NIL {
            return (NIL, None);
        }
        let here = self.nodes[i as usize].range.start;
        let gone;
        if start < here {
            let (left, found) = self.take(self.nodes[i as usize].left, start);
            self.nodes[i as usize].left = left;
            gone = found;
        } else if start > here {
            let (right, found) = self.take(self.nodes[i as usize].right, start);
            self.nodes[i as usize].right = right;
            gone = found;
        } else {
            let (left, right) = (self.nodes[i as usize].left, self.nodes[i as usize].right);
            if left == NIL {
                return (right, Some(i));
            }
            if right == NIL {
                return (left, Some(i));
            }
            // Two children: the lowest on the right takes its place.
            let (right, lowest) = self.take_lowest(right);
            self.nodes[lowest as usize].left = left;
            self.nodes[lowest as usize].right = right;
            return (self.balance(lowest), Some(i));
        }
        (self.balance(i), gone)
    }

    /// The lowest node taken out of subtree `i` (not empty); the
    /// subtree's new root, and the node.
    fn take_lowest(&mut self, i: u32) -> (u32, u32) {
        let left = self.nodes[i as usize].left;
        if left == NIL {
            return (self.nodes[i as usize].right, i);
        }
        let (left, lowest) = self.take_lowest(left);
        self.nodes[i as usize].left = left;
        (self.balance(i), lowest)
    }

    /// The region starting at `start` given the room `gap` below it; the
    /// `most` of every subtree it is in, again.
    fn set_gap(&mut self, i: u32, start: u64, gap: u64) {
        let here = self.nodes[i as usize].range.start;
        if start < here {
            self.set_gap(self.nodes[i as usize].left, start, gap);
        } else if start > here {
            self.set_gap(self.nodes[i as usize].right, start, gap);
        } else {
            self.nodes[i as usize].gap = gap;
        }
        self.update(i);
    }

    /// The link to node `from` (the one starting at `key`) made a link
    /// to `to`, where it is moving.
    fn repoint(&mut self, key: u64, from: u32, to: u32) {
        if self.root == from {
            self.root = to;
            return;
        }
        let mut i = self.root;
        loop {
            let node = &mut self.nodes[i as usize];
            let link = if key < node.range.start { &mut node.left } else { &mut node.right };
            if *link == from {
                *link = to;
                return;
            }
            i = *link;
        }
    }

    /// The node starting at `start`, if any, and the nodes just below
    /// and just above it: one walk down.
    fn around(&self, start: u64) -> (Option<u32>, Option<u32>, Option<u32>) {
        let (mut i, mut below, mut above) = (self.root, None, None);
        while i != NIL {
            let node = &self.nodes[i as usize];
            if node.range.start < start {
                below = Some(i);
                i = node.right;
            } else if node.range.start > start {
                above = Some(i);
                i = node.left;
            } else {
                // Its neighbours are the last on its left and the first on
                // its right, if it has them; else those passed on the way.
                let mut j = node.left;
                while j != NIL {
                    below = Some(j);
                    j = self.nodes[j as usize].right;
                }
                let mut j = node.right;
                while j != NIL {
                    above = Some(j);
                    j = self.nodes[j as usize].left;
                }
                return (Some(i), below, above);
            }
        }
        (None, below, above)
    }

    /// The last node starting at or below `address`: the only region that
    /// can hold it, the regions being apart.
    fn at_or_before(&self, address: u64) -> Option<u32> {
        let (mut i, mut found) = (self.root, None);
        while i != NIL {
            let node = &self.nodes[i as usize];
            if node.range.start <= address {
                found = Some(i);
                i = node.right;
            } else {
                i = node.left;
            }
        }
        found
    }

    /// The highest node.
    fn last(&self) -> Option<u32> {
        let mut i = self.root;
        if i == NIL {
            return None;
        }
        while self.nodes[i as usize].right != NIL {
            i = self.nodes[i as usize].right;
        }
        Some(i)
    }
}

/// `iter`'s walk: lowest first.
struct InOrder<'a, T> {
    nodes: &'a [Node<T>],
    /// The nodes still to give, each before its right subtree.
    stack: Vec<u32>,
}

impl<T> InOrder<'_, T> {
    fn down(&mut self, mut i: u32) {
        while i != NIL {
            self.stack.push(i);
            i = self.nodes[i as usize].left;
        }
    }
}

impl<'a, T> Iterator for InOrder<'a, T> {
    type Item = (&'a Range<u64>, &'a T);

    fn next(&mut self) -> Option<Self::Item> {
        let i = self.stack.pop()?;
        let nodes = self.nodes;
        let node = &nodes[i as usize];
        self.down(node.right);
        Some((&node.range, &node.value))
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

    /// The sorted list Regions was before mem-fast-2, kept to check the
    /// tree against: every answer the same.
    struct Old<T> {
        area: Range<u64>,
        base: u64,
        used: Vec<(Range<u64>, T)>,
    }

    impl<T> Old<T> {
        fn new(area: Range<u64>) -> Old<T> {
            Old { base: area.start, area, used: Vec::new() }
        }

        fn set_base(&mut self, base: u64) {
            self.base = (base & !(PAGE - 1)).clamp(self.area.start, self.area.end);
        }

        fn allocate_aligned(&mut self, bytes: u64, align: u64, value: T) -> Option<u64> {
            let size = bytes.checked_add(PAGE - 1)? & !(PAGE - 1);
            if size == 0 || !align.is_power_of_two() || align < PAGE {
                return None;
            }
            let start = self.fit(size, align, self.base).or_else(|| self.fit(size, align, self.area.start))?;
            let position = self.used.partition_point(|(range, _)| range.start < start);
            self.used.insert(position, (start..start + size, value));
            Some(start)
        }

        fn fit(&self, size: u64, align: u64, from: u64) -> Option<u64> {
            let up = |at: u64| at.checked_add(align - 1).map(|a| a & !(align - 1));
            let mut start = up(from)?;
            for (range, _) in &self.used {
                if range.end + PAGE <= start {
                    continue;
                }
                if start.checked_add(size + PAGE)? <= range.start {
                    return Some(start);
                }
                start = up(start.max(range.end + PAGE))?;
            }
            (start.checked_add(size + PAGE)? <= self.area.end).then_some(start)
        }

        fn remove(&mut self, start: u64) -> Option<(Range<u64>, T)> {
            let n = self.used.iter().position(|(range, _)| range.start == start)?;
            Some(self.used.remove(n))
        }

        fn find(&self, address: u64) -> Option<(&Range<u64>, &T)> {
            let n = self.used.partition_point(|(range, _)| range.start <= address).checked_sub(1)?;
            let (range, value) = &self.used[n];
            range.contains(&address).then_some((range, value))
        }
    }

    /// The tree's own rules, all of them: sorted, apart with guards,
    /// inside the area, balanced, every `gap`, `most` and height right,
    /// every node reachable once.
    fn check<T>(r: &Regions<T>) {
        fn walk<T>(r: &Regions<T>, i: u32, seen: &mut Vec<u32>) -> (u8, u64) {
            if i == NIL {
                return (0, 0);
            }
            let node = &r.nodes[i as usize];
            let (hl, ml) = walk(r, node.left, seen);
            seen.push(i);
            let (hr, mr) = walk(r, node.right, seen);
            assert!(hl.abs_diff(hr) <= 1, "unbalanced at {:#x}", node.range.start);
            assert_eq!(node.height, 1 + hl.max(hr), "height at {:#x}", node.range.start);
            assert_eq!(node.most, node.gap.max(ml).max(mr), "most at {:#x}", node.range.start);
            (node.height, node.most)
        }
        let mut seen = Vec::new();
        walk(r, r.root, &mut seen);
        assert_eq!(seen.len(), r.nodes.len(), "every node in the tree, once");
        let mut below = r.area.start;
        for &i in &seen {
            let node = &r.nodes[i as usize];
            assert!(node.range.start >= below, "apart, with a guard");
            assert!(node.range.start < node.range.end && node.range.end + PAGE <= r.area.end);
            assert_eq!(node.gap, node.range.start - below, "gap at {:#x}", node.range.start);
            below = node.range.end + PAGE;
        }
        let listed: Vec<u64> = r.iter().map(|(range, _)| range.start).collect();
        let sorted: Vec<u64> = seen.iter().map(|&i| r.nodes[i as usize].range.start).collect();
        assert_eq!(listed, sorted, "iter: lowest first");
        assert_eq!(r.len(), seen.len());
    }

    /// mem-fast-2: random allocations - pages, odd sizes, 2 MiB-aligned
    /// ones, some too big - random removals, random bases, random finds:
    /// the tree answers as the list did, its rules kept at every step.
    #[test]
    fn the_tree_answers_as_the_sorted_list_did() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        for round in 0..40u64 {
            // Areas small enough to fill, and one not.
            let pages = [64, 256, 1024, 1 << 16][(round % 4) as usize];
            // Low in memory, or ending a page below the top of the
            // address space (where a start rounded up could overflow).
            let low = if round % 5 == 4 { u64::MAX - PAGE + 1 - pages * PAGE - PAGE } else { 0x40_0000 };
            let area = low..low + pages * PAGE;
            let mut new: Regions<u64> = Regions::new(area.clone());
            let mut old: Old<u64> = Old::new(area.clone());
            let mut starts: Vec<u64> = Vec::new();
            for step in 0..3000u64 {
                match next(16) {
                    0..=7 => {
                        let bytes = match next(8) {
                            0 => 1 + next(PAGE * 4),
                            1 => (1 + next(64)) * PAGE,
                            2 => pages * PAGE / (1 + next(8)),
                            _ => (1 + next(4)) * PAGE,
                        };
                        let align = match next(12) {
                            0 => 0x20_0000,
                            1 => PAGE << next(12), // up to 8 MiB
                            2 if next(4) == 0 => 3 * PAGE,
                            _ => PAGE,
                        };
                        let got = new.allocate_aligned(bytes, align, step);
                        assert_eq!(got, old.allocate_aligned(bytes, align, step), "round {round} step {step}: {bytes:#x} at {align:#x}");
                        if let Some(start) = got {
                            starts.push(start);
                        }
                    }
                    8..=12 if !starts.is_empty() => {
                        let start = starts.swap_remove(next(starts.len() as u64) as usize);
                        assert_eq!(new.remove(start), old.remove(start), "round {round} step {step}");
                    }
                    13 => {
                        let base = area.start.saturating_sub(PAGE) + next(pages * PAGE + 2 * PAGE);
                        new.set_base(base);
                        old.set_base(base);
                        assert_eq!(new.base(), old.base);
                    }
                    14 => {
                        // Not a region's start: nothing removed.
                        let at = area.start + next(pages * PAGE);
                        if !starts.contains(&at) {
                            assert_eq!(new.remove(at), None);
                            assert_eq!(old.remove(at), None);
                        }
                    }
                    _ => {
                        for _ in 0..8 {
                            let at = area.start.saturating_sub(PAGE) + next(pages * PAGE + 2 * PAGE);
                            assert_eq!(new.find(at), old.find(at), "round {round} step {step}: find {at:#x}");
                        }
                    }
                }
                if step % 97 == 0 || pages <= 256 {
                    check(&new);
                }
            }
            check(&new);
            let all: Vec<_> = new.iter().map(|(range, value)| (range.clone(), *value)).collect();
            assert_eq!(all, old.used, "round {round}: the same regions");
            // Emptied, in a random order: the rules hold to the last.
            while !starts.is_empty() {
                let start = starts.swap_remove(next(starts.len() as u64) as usize);
                assert_eq!(new.remove(start), old.remove(start));
                check(&new);
            }
            assert!(new.is_empty() && new.root == NIL);
        }
    }

    /// Room is found without looking at every region: a subtree with too
    /// little room below any of its regions is passed over whole, and so
    /// is one wholly before where the search starts.
    #[test]
    fn finding_room_looks_at_few_regions() {
        let mut r: Regions<u32> = Regions::new(0..(1 << 40));
        for n in 0..4096 {
            r.allocate(PAGE, n).unwrap();
        }
        // A hole of three pages and a guard, low down.
        let starts: Vec<u64> = r.iter().map(|(range, _)| range.start).collect();
        r.remove(starts[10]).unwrap();
        r.remove(starts[11]).unwrap();
        // Too big for any hole: past the last region, at once.
        r.visits.set(0);
        assert_eq!(r.allocate(4 * PAGE, 0), Some(starts[4095] + 2 * PAGE));
        assert!(r.visits.get() <= 2, "{} looked at", r.visits.get());
        // The hole, found down one path.
        r.visits.set(0);
        assert_eq!(r.allocate(3 * PAGE, 0), Some(starts[10]));
        assert!(r.visits.get() <= 40, "{} looked at", r.visits.get());
        // From a base past most of them: those below are passed over.
        r.remove(starts[4000]).unwrap();
        r.set_base(starts[3000]);
        r.visits.set(0);
        assert_eq!(r.allocate(PAGE, 0), Some(starts[4000]));
        assert!(r.visits.get() <= 40, "{} looked at", r.visits.get());
        check(&r);
    }

    /// The order they are put in and taken out - rising, falling - keeps
    /// the tree balanced: its height stays near log2 of the count.
    #[test]
    fn the_tree_stays_shallow() {
        let mut r: Regions<u32> = Regions::new(0..(1 << 40));
        for n in 0..4096 {
            r.allocate(PAGE, n).unwrap();
        }
        check(&r);
        assert!(r.height(r.root) <= 14, "height {} for 4096", r.height(r.root));
        // Every other one out, from the top down.
        let starts: Vec<u64> = r.iter().map(|(range, _)| range.start).collect();
        for &start in starts.iter().rev().step_by(2) {
            r.remove(start).unwrap();
        }
        check(&r);
        assert_eq!(r.len(), 2048);
        assert!(r.height(r.root) <= 13);
        // The holes, one page and a guard each, are found lowest first.
        assert_eq!(r.allocate(PAGE, 0), Some(starts[1]));
        check(&r);
    }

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
        let entry = core::mem::size_of::<Node<u64>>() as u64;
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
