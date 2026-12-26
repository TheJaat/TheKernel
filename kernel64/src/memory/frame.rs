//! The physical frame allocator: which 4 KiB pages of RAM are free.
//!
//! A buddy allocator (K90, TheTaaJ memory-3). Free memory is kept as
//! blocks of 1, 2, 4 ... 1024 frames (orders 0 to MAX_ORDER), each on a
//! boundary of its own size. Asked for a block of some order, it takes
//! the lowest block of the smallest order that has one, and splits it,
//! the halves it does not need going back as smaller blocks. A freed
//! block joins its buddy - the other half of the block twice its size -
//! when that is free too, and so on up. So a frame, or a run of frames
//! for DMA or a 2 MiB page, is found at once, and memory freed
//! piecemeal comes back together.
//!
//! No list is kept in the free frames themselves: at boot most of them
//! cannot be reached yet (mm.rs). Each order has a bitmap instead, a bit
//! per block of its size, set when that block is free and whole (a
//! "head": not part of a bigger free block), with a count and the lowest
//! word that may hold a set bit. Beside them a bit per frame says which
//! are in use: every question about one frame is still one bit test,
//! and a frame freed twice is caught at once.
//!
//! Everything starts out "in use". The kernel then frees the ranges the
//! memory map says are usable, and re-reserves what it knows is taken
//! (itself, the ramdisk, the loader's low memory). Starting from "used"
//! means a mistake in the map can only waste memory, never hand out RAM
//! that is not really there.
//!
//! The last `reserve` free frames are the kernel's (K85): programs'
//! pages - `allocate_for_program`, `allocate_contiguous_for_program` -
//! are refused before they would take them, so that the kernel's own
//! heap and page tables always find frames, and a program that runs the
//! machine out of memory is told so instead of the kernel panicking.
//!
//! **Low and high memory (K175, k175-8).** On a 32-bit kernel the direct
//! map holds only the first part of the RAM ("low memory",
//! `memory::windows`); a frame above it is reached through a temporary
//! mapping only. `set_low_limit` says where low memory ends, and the
//! allocator keeps the two apart:
//! - everything the kernel itself asks for - `allocate`, `allocate_block`,
//!   `allocate_contiguous` and their `_for_program` forms (a memory
//!   object's frames, DMA) - is low memory, as before;
//! - `allocate_anywhere_for_program` and `allocate_high_block`, for a
//!   program's own pages, take high memory first, low memory (outside
//!   the reserve) only when no high frame is left.
//! - The reserve and `program_can_take` count low memory: high memory is
//!   no use to the kernel's heap and tables.
//! The limit is on a boundary of the biggest block, so no block is ever
//! partly low and partly high. Without a limit (64 bits) all memory is
//! low, and every answer is what it was before.
//!
//! NUMA nodes (K256): once told which ranges of memory are on which node
//! (`set_zones`, from ACPI's SRAT or the device tree's `numa-node-id`),
//! no free block crosses a zone's edge - a block is wholly on one node,
//! or wholly outside every zone - and each node keeps its own count of
//! free blocks of each order, and its own hint, over the same bitmaps:
//! a node's free list is its zones' part of them. `allocate_near` takes
//! from the nodes it is given in turn (the asking CPU's node, then the
//! others nearest first, by the SLIT's distances), and from anywhere
//! after that. Without zones nothing changes.

use super::addr::{PhysAddr, BIG_PAGE_ORDER, PAGE_SIZE};

/// The biggest block: 2^10 frames, 4 MiB - or, with AArch64's 16 or
/// 64 KiB pages (K205), one order above a big page (2^12 or 2^14
/// frames), so that a big page's block can be had at all.
pub const MAX_ORDER: usize = if (BIG_PAGE_ORDER as usize) < 10 { 10 } else { BIG_PAGE_ORDER as usize + 1 };
const ORDERS: usize = MAX_ORDER + 1;

/// NUMA nodes the allocator keeps apart (K256): nodes 0 to NODES - 1.
/// A range told a higher node counts as on no node. The scheduler's
/// table is as big (`sched::MAX_NODES`).
pub const NODES: usize = 16;

/// Ranges of memory that can be told a node: more are left on no node.
pub const ZONES: usize = 16;

/// Frames `first..end` on NUMA node `node` (K256).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Zone {
    pub first: usize,
    pub end: usize,
    pub node: u8,
}

/// How a node's CPUs' asks were met (K256): from their own node, or
/// from another (a nearer one first, then anywhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NearCounts {
    pub local: u64,
    pub other: u64,
}

/// u64 words for `bits` bits, at least one.
const fn words(bits: usize) -> usize {
    let n = bits.div_ceil(64);
    if n == 0 {
        1
    } else {
        n
    }
}

pub struct FrameAllocator {
    /// The frames' bits (1 = in use), then each order's heads.
    bits: &'static mut [u64],
    /// Where each order's bitmap starts in `bits`.
    starts: [usize; ORDERS],
    frames: usize,
    free: usize,
    /// Free blocks of each order.
    counts: [usize; ORDERS],
    /// For each order, no word below this one has a set bit.
    hints: [usize; ORDERS],
    /// Frames only the kernel may take (K85).
    reserve: usize,
    /// Frames below this one are low memory (k175-8): `frames` when
    /// there is no high memory.
    low_frames: usize,
    /// Free frames below `low_frames`.
    free_low: usize,
    /// Free blocks of each order at or above `low_frames`, and the
    /// lowest word of each order's bitmap there that may hold one.
    high_counts: [usize; ORDERS],
    high_hints: [usize; ORDERS],
    /// The NUMA zones (K256), sorted, none overlapping.
    zones: [Zone; ZONES],
    zone_count: usize,
    /// Each node's free blocks of each order (K256).
    node_counts: [[u32; ORDERS]; NODES],
    /// For each node and order, no word below this one holds a free
    /// block of that node.
    node_hints: [[u32; ORDERS]; NODES],
    /// Each node's asks, by the node asked first (K256).
    near: [NearCounts; NODES],
}

impl FrameAllocator {
    /// How many u64 words of storage `frames` frames need: a bit per
    /// frame, and a bit per block of each order.
    pub const fn words_for(frames: usize) -> usize {
        let mut total = words(frames);
        let mut order = 0;
        while order < ORDERS {
            total += words(frames >> order);
            order += 1;
        }
        total
    }

    /// Takes over `bits` as the allocator's storage, with every frame
    /// marked in use.
    pub fn new(bits: &'static mut [u64], frames: usize) -> FrameAllocator {
        assert!(bits.len() >= Self::words_for(frames), "bitmap too small");
        let used = words(frames);
        bits[..used].fill(u64::MAX);
        bits[used..].fill(0);
        let mut starts = [0; ORDERS];
        let mut at = used;
        for (order, start) in starts.iter_mut().enumerate() {
            *start = at;
            at += words(frames >> order);
        }
        FrameAllocator {
            bits,
            starts,
            frames,
            free: 0,
            counts: [0; ORDERS],
            hints: [0; ORDERS],
            reserve: 0,
            zones: [Zone::default(); ZONES],
            zone_count: 0,
            node_counts: [[0; ORDERS]; NODES],
            node_hints: [[0; ORDERS]; NODES],
            near: [NearCounts::default(); NODES],
            low_frames: frames,
            free_low: 0,
            high_counts: [0; ORDERS],
            high_hints: [0; ORDERS],
        }
    }

    /// Says that frames from `limit` on are high memory (k175-8): never
    /// handed to the kernel, a program's first choice. Before any frame
    /// is freed, and on a boundary of the biggest block (or at the end).
    pub fn set_low_limit(&mut self, limit: usize) {
        assert!(self.free == 0, "the low limit is set before memory is freed");
        let limit = limit.min(self.frames);
        assert!(limit == self.frames || limit.is_multiple_of(1 << MAX_ORDER), "low memory must end on a whole block");
        self.low_frames = limit;
        for order in 0..ORDERS {
            self.high_hints[order] = (limit >> order) / 64;
        }
    }

    /// The first block of `order` that is high memory.
    fn high_from(&self, order: usize) -> usize {
        self.low_frames >> order
    }

    /// Counts `n` frames from `index` as freed (`true`) or taken.
    fn count(&mut self, index: usize, n: usize, freed: bool) {
        let low = index < self.low_frames;
        if freed {
            self.free += n;
            if low {
                self.free_low += n;
            }
        } else {
            self.free -= n;
            if low {
                self.free_low -= n;
            }
        }
    }

    fn is_used(&self, index: usize) -> bool {
        self.bits[index / 64] & (1 << (index % 64)) != 0
    }

    fn set_used(&mut self, index: usize) {
        self.bits[index / 64] |= 1 << (index % 64);
    }

    fn set_free(&mut self, index: usize) {
        self.bits[index / 64] &= !(1 << (index % 64));
    }

    /// Blocks of `order` that lie wholly inside memory.
    fn blocks(&self, order: usize) -> usize {
        self.frames >> order
    }

    fn is_head(&self, order: usize, block: usize) -> bool {
        block < self.blocks(order) && self.bits[self.starts[order] + block / 64] & (1 << (block % 64)) != 0
    }

    fn add_head(&mut self, order: usize, block: usize) {
        self.bits[self.starts[order] + block / 64] |= 1 << (block % 64);
        self.counts[order] += 1;
        self.hints[order] = self.hints[order].min(block / 64);
        if block >= self.high_from(order) {
            self.high_counts[order] += 1;
            self.high_hints[order] = self.high_hints[order].min(block / 64);
        }
        if let Some(node) = self.node_of_block(order, block) {
            self.node_counts[node][order] += 1;
            let hint = &mut self.node_hints[node][order];
            *hint = (*hint).min((block / 64) as u32);
        }
    }

    fn remove_head(&mut self, order: usize, block: usize) {
        self.bits[self.starts[order] + block / 64] &= !(1 << (block % 64));
        self.counts[order] -= 1;
        if block >= self.high_from(order) {
            self.high_counts[order] -= 1;
        }
        if let Some(node) = self.node_of_block(order, block) {
            self.node_counts[node][order] -= 1;
        }
    }

    /// The node of a block that crosses no zone's edge (K256): that of
    /// the zone it lies in, None outside every zone.
    fn node_of_block(&self, order: usize, block: usize) -> Option<usize> {
        let first = block << order;
        self.zones[..self.zone_count].iter().find(|zone| zone.first <= first && first < zone.end).map(|zone| usize::from(zone.node))
    }

    /// Whether a block of `order` would cross a zone's edge: an edge
    /// strictly inside it.
    fn crosses(&self, order: usize, block: usize) -> bool {
        let first = block << order;
        let end = first + (1 << order);
        self.zones[..self.zone_count]
            .iter()
            .any(|zone| (first < zone.first && zone.first < end) || (first < zone.end && zone.end < end))
    }

    /// The lowest free block of `order` in high memory, if there is one.
    fn lowest_high_head(&mut self, order: usize) -> Option<usize> {
        if self.high_counts[order] == 0 {
            return None;
        }
        let start = self.starts[order];
        let from = self.high_from(order);
        for word in self.high_hints[order].max(from / 64)..words(self.blocks(order)) {
            let mut bits = self.bits[start + word];
            // The word the limit is in: only the blocks at or above it.
            if word == from / 64 {
                bits &= u64::MAX << (from % 64);
            }
            if bits != 0 {
                self.high_hints[order] = word;
                return Some(word * 64 + bits.trailing_zeros() as usize);
            }
        }
        unreachable!("order {order} counts {} high blocks and has none", self.high_counts[order]);
    }

    /// The lowest free block of `order`, if there is one.
    fn lowest_head(&mut self, order: usize) -> Option<usize> {
        if self.counts[order] == 0 {
            return None;
        }
        let start = self.starts[order];
        for word in self.hints[order]..words(self.blocks(order)) {
            let bits = self.bits[start + word];
            if bits != 0 {
                self.hints[order] = word;
                return Some(word * 64 + bits.trailing_zeros() as usize);
            }
        }
        unreachable!("order {order} counts {} blocks and has none", self.counts[order]);
    }

    /// Gives frame `index`, just marked free, to the blocks: it joins its
    /// buddy, and that pair its buddy, while they are free.
    fn join(&mut self, index: usize) {
        let (mut order, mut block) = (0, index);
        // Not across a NUMA zone's edge (K256): a block is on one node.
        while order < MAX_ORDER && self.is_head(order, block ^ 1) && !self.crosses(order + 1, block >> 1) {
            self.remove_head(order, block ^ 1);
            block >>= 1;
            order += 1;
        }
        self.add_head(order, block);
    }

    /// Takes the free frame `index` out of the blocks, the rest of the
    /// block it was in staying free as smaller ones; marks it used.
    fn take(&mut self, index: usize) {
        let (mut order, mut block) = (0..ORDERS)
            .map(|order| (order, index >> order))
            .find(|&(order, block)| self.is_head(order, block))
            .expect("a free frame is in a free block");
        self.remove_head(order, block);
        while order > 0 {
            order -= 1;
            let half = index >> order;
            // The half without the frame stays free.
            self.add_head(order, half ^ 1);
            block = half;
        }
        debug_assert_eq!(block, index);
        self.set_used(index);
        self.count(index, 1, false);
    }

    /// Marks every frame lying WHOLLY inside `start..end` free. Rounding
    /// inward: a frame only partly in a usable region is not usable.
    pub fn free_range(&mut self, start: PhysAddr, end: PhysAddr) {
        let first = (start.align_up(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize;
        let last = ((end.align_down(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize).min(self.frames);
        for index in first..last {
            if self.is_used(index) {
                self.set_free(index);
                self.count(index, 1, true);
                self.join(index);
            }
        }
    }

    /// Marks every frame touching `start..end` in use. Rounding outward:
    /// a frame partly used by something is not free.
    pub fn reserve_range(&mut self, start: PhysAddr, end: PhysAddr) {
        let first = (start.align_down(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize;
        let last = ((end.align_up(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize).min(self.frames);
        for index in first..last {
            if !self.is_used(index) {
                self.take(index);
            }
        }
    }

    /// A block of 2^`order` frames on a boundary of its size, now in use:
    /// the lowest of the smallest free blocks big enough, split if it is
    /// bigger. None if there is none. Low memory only (k175-8): the
    /// lowest head of an order is low memory if that order has any.
    pub fn allocate_block(&mut self, order: usize) -> Option<PhysAddr> {
        if order > MAX_ORDER {
            return None;
        }
        let (from, block) = (order..ORDERS).find_map(|from| {
            let block = self.lowest_head(from)?;
            (block < self.high_from(from)).then_some((from, block))
        })?;
        Some(self.take_block(from, block, order))
    }

    /// A block of 2^`order` frames in high memory (k175-8), now in use -
    /// None if high memory has none (or there is no high memory). For a
    /// program's pages only: the kernel cannot reach it but through a
    /// temporary mapping.
    pub fn allocate_high_block(&mut self, order: usize) -> Option<PhysAddr> {
        if order > MAX_ORDER {
            return None;
        }
        let (from, block) = (order..ORDERS).find_map(|from| Some((from, self.lowest_high_head(from)?)))?;
        Some(self.take_block(from, block, order))
    }

    /// Free block `block` of order `from`, split down to `order`: its
    /// first part, now in use; the halves not needed stay free.
    fn take_block(&mut self, mut from: usize, mut block: usize, order: usize) -> PhysAddr {
        self.remove_head(from, block);
        while from > order {
            from -= 1;
            block <<= 1;
            self.add_head(from, block + 1);
        }
        let first = block << order;
        for index in first..first + (1 << order) {
            self.set_used(index);
        }
        self.count(first, 1 << order, false);
        PhysAddr::new(first as u64 * PAGE_SIZE)
    }

    // ---- NUMA nodes (K256) ---------------------------------------------

    /// Tells the allocator which memory is on which NUMA node:
    /// (start, end, node) byte ranges, rounded inward to whole frames.
    /// Ranges past the end of memory are cut; a node from NODES up, a
    /// range that overlaps one kept before it (in address order), and
    /// any past the first ZONES are left on no node. Free blocks that
    /// cross a kept range's edge are split there. Returns how many
    /// ranges were kept. A second call replaces the first.
    pub fn set_zones(&mut self, ranges: &[(u64, u64, u32)]) -> usize {
        let mut zones = [Zone::default(); ZONES];
        let mut count = 0;
        let mut sorted: [(u64, u64, u32); ZONES * 4] = [(0, 0, 0); ZONES * 4];
        let given = ranges.len().min(sorted.len());
        sorted[..given].copy_from_slice(&ranges[..given]);
        let sorted = &mut sorted[..given];
        sorted.sort_unstable_by_key(|&(start, _, _)| start);
        for &(start, end, node) in sorted.iter() {
            if node as usize >= NODES || count == ZONES {
                continue;
            }
            let first = (PhysAddr::new(start).align_up(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize;
            let last = ((PhysAddr::new(end.max(start)).align_down(PAGE_SIZE).as_u64() / PAGE_SIZE) as usize).min(self.frames);
            if first >= last || (count > 0 && first < zones[count - 1].end) {
                continue;
            }
            zones[count] = Zone { first, end: last, node: node as u8 };
            count += 1;
        }
        self.zones = zones;
        self.zone_count = count;
        // Split what crosses an edge, biggest first, so that the halves
        // are looked at again one order down. The node counts are made
        // after, from the heads that are left.
        for order in (1..ORDERS).rev() {
            let start = self.starts[order];
            for word in 0..words(self.blocks(order)) {
                let mut bits = self.bits[start + word];
                while bits != 0 {
                    let block = word * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if self.crosses(order, block) {
                        self.bits[start + word] &= !(1 << (block % 64));
                        self.counts[order] -= 1;
                        // High memory's counts too (k175-8, stack-night-1):
                        // the low limit is on a whole biggest block, so a
                        // block and its halves are on one side of it.
                        let high = block >= self.high_from(order);
                        if high {
                            self.high_counts[order] -= 1;
                        }
                        let below = self.starts[order - 1];
                        for half in [block << 1, (block << 1) + 1] {
                            self.bits[below + half / 64] |= 1 << (half % 64);
                            self.counts[order - 1] += 1;
                            self.hints[order - 1] = self.hints[order - 1].min(half / 64);
                            if high {
                                self.high_counts[order - 1] += 1;
                                self.high_hints[order - 1] = self.high_hints[order - 1].min(half / 64);
                            }
                        }
                    }
                }
            }
        }
        self.node_counts = [[0; ORDERS]; NODES];
        self.node_hints = [[u32::MAX; ORDERS]; NODES];
        for order in 0..ORDERS {
            let start = self.starts[order];
            for word in 0..words(self.blocks(order)) {
                let mut bits = self.bits[start + word];
                while bits != 0 {
                    let block = word * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if let Some(node) = self.node_of_block(order, block) {
                        self.node_counts[node][order] += 1;
                        let hint = &mut self.node_hints[node][order];
                        *hint = (*hint).min(word as u32);
                    }
                }
            }
        }
        count
    }

    /// The zones kept by `set_zones`, in address order.
    pub fn zones(&self) -> &[Zone] {
        &self.zones[..self.zone_count]
    }

    /// Free frames on `node` (0 for a node past NODES).
    pub fn node_free_frames(&self, node: usize) -> usize {
        self.node_counts.get(node).map_or(0, |counts| counts.iter().enumerate().map(|(order, &n)| (n as usize) << order).sum())
    }

    /// How the asks that named `node` first were met.
    pub fn near_counts(&self, node: usize) -> NearCounts {
        self.near.get(node).copied().unwrap_or_default()
    }

    /// The lowest free block of `order` on `node`, if it has one.
    fn lowest_head_on(&mut self, node: usize, order: usize) -> Option<usize> {
        if self.node_counts[node][order] == 0 {
            return None;
        }
        let start = self.starts[order];
        let hint = self.node_hints[node][order] as usize;
        for zone in self.zones[..self.zone_count].iter().filter(|zone| usize::from(zone.node) == node) {
            // The blocks wholly inside the zone.
            let low = zone.first.div_ceil(1 << order);
            let high = zone.end >> order;
            if low >= high || high <= hint * 64 {
                continue;
            }
            for word in (low / 64).max(hint)..high.div_ceil(64) {
                let mut bits = self.bits[start + word];
                if word == low / 64 {
                    bits &= u64::MAX << (low % 64);
                }
                if word == (high - 1) / 64 && high % 64 != 0 {
                    bits &= u64::MAX >> (64 - high % 64);
                }
                if bits != 0 {
                    self.node_hints[node][order] = word as u32;
                    return Some(word * 64 + bits.trailing_zeros() as usize);
                }
            }
        }
        debug_assert!(false, "node {node} counts {} blocks of order {order} and has none", self.node_counts[node][order]);
        None
    }

    /// A block of 2^`order` frames on NUMA node `node`: the lowest of
    /// the node's smallest free blocks big enough. None if the node has
    /// none (or is not one).
    pub fn allocate_block_on(&mut self, order: usize, node: usize) -> Option<PhysAddr> {
        if order > MAX_ORDER || node >= NODES {
            return None;
        }
        // Low memory only, as `allocate_block` (k175-8, stack-night-1):
        // the lowest head of a node's order is low if it has any low.
        let (from, block) = (order..ORDERS).find_map(|from| {
            let block = self.lowest_head_on(node, from)?;
            (block < self.high_from(from)).then_some((from, block))
        })?;
        Some(self.take_block(from, block, order))
    }

    /// A block of 2^`order` frames from the first of `nodes` that has
    /// one - the asking CPU's node, then the others nearest first - and
    /// from anywhere if none of them has (`allocate_block`). Counted for
    /// the first node of the list: met there, or elsewhere.
    pub fn allocate_near(&mut self, order: usize, nodes: &[u8]) -> Option<PhysAddr> {
        for (rank, &node) in nodes.iter().enumerate() {
            if let Some(block) = self.allocate_block_on(order, usize::from(node)) {
                self.count_near(nodes, rank == 0);
                return Some(block);
            }
        }
        let block = self.allocate_block(order)?;
        self.count_near(nodes, false);
        Some(block)
    }

    fn count_near(&mut self, nodes: &[u8], local: bool) {
        if let Some(counts) = nodes.first().and_then(|&node| self.near.get_mut(usize::from(node))) {
            if local {
                counts.local += 1;
            } else {
                counts.other += 1;
            }
        }
    }

    /// A frame for a program's page from the nearest node that has one
    /// (`allocate_near`), outside the kernel's reserve.
    pub fn allocate_near_for_program(&mut self, nodes: &[u8]) -> Option<PhysAddr> {
        if !self.program_can_take(1) {
            return None;
        }
        self.allocate_near(0, nodes)
    }

    /// A free frame, now marked in use - or None if none is left.
    pub fn allocate(&mut self) -> Option<PhysAddr> {
        self.allocate_block(0)
    }

    /// The highest free frame, now marked in use - or None if none is
    /// left. Nothing needs the top of memory in particular; this is for
    /// checking that the top of memory is really there and reachable,
    /// which the lowest blocks first would never show. High memory too,
    /// where there is some (k175-8): the self-test reaches it through a
    /// temporary mapping.
    pub fn allocate_highest(&mut self) -> Option<PhysAddr> {
        for word in (0..words(self.frames)).rev() {
            // The bits past the last frame are always 1, so a 0 bit is
            // a free frame; the highest 0 is the highest 1 of the inverse.
            let free = !self.bits[word];
            if free == 0 {
                continue;
            }
            let index = word * 64 + 63 - free.leading_zeros() as usize;
            self.take(index);
            return Some(PhysAddr::new(index as u64 * PAGE_SIZE));
        }
        None
    }

    /// `count` frames side by side - for a device that reads memory
    /// itself (DMA) and needs one unbroken physical range. Returns the
    /// first; None if there is no run that long. A block of the next
    /// power of two, its tail given back; past the biggest block, the
    /// lowest run found frame by frame.
    pub fn allocate_contiguous(&mut self, count: usize) -> Option<PhysAddr> {
        if count == 0 {
            return None;
        }
        let order = count.next_power_of_two().trailing_zeros() as usize;
        if order <= MAX_ORDER {
            let start = self.allocate_block(order)?;
            let first = (start.as_u64() / PAGE_SIZE) as usize;
            for index in first + count..first + (1 << order) {
                self.set_free(index);
                self.count(index, 1, true);
                self.join(index);
            }
            return Some(start);
        }
        // Low memory only, as every block (k175-8).
        let mut start = 0;
        for index in 0..self.low_frames {
            if self.is_used(index) {
                start = index + 1;
            } else if index + 1 - start == count {
                for frame in start..=index {
                    self.take(frame);
                }
                return Some(PhysAddr::new(start as u64 * PAGE_SIZE));
            }
        }
        None
    }

    /// Returns a frame.
    ///
    /// Freeing a frame twice means two owners each think it is theirs -
    /// the classic way memory gets corrupted. That is a bug in the
    /// caller, so it panics here, at the moment of the mistake, rather
    /// than letting the frame be handed out twice later.
    pub fn free(&mut self, frame: PhysAddr) {
        assert!(frame.is_aligned(PAGE_SIZE), "freeing unaligned frame {frame:?}");
        let index = (frame.as_u64() / PAGE_SIZE) as usize;
        assert!(index < self.frames, "freeing frame {frame:?} past the end of memory");
        assert!(self.is_used(index), "double free of frame {frame:?}");
        self.set_free(index);
        self.count(index, 1, true);
        self.join(index);
    }

    /// Returns a block from `allocate_block`, frame by frame.
    pub fn free_block(&mut self, start: PhysAddr, order: usize) {
        for n in 0..1u64 << order {
            self.free(PhysAddr::new(start.as_u64() + n * PAGE_SIZE));
        }
    }

    /// Points the allocator at the same storage through a new address -
    /// for when the mapping of physical memory moves.
    ///
    /// # Safety
    /// `bits` must be the memory the current storage occupies, as seen
    /// through the new mapping.
    pub unsafe fn relocate(&mut self, bits: &'static mut [u64]) {
        assert_eq!(bits.len(), self.bits.len());
        self.bits = bits;
    }

    /// Whether the frame holding `address` is free. Memory past the
    /// end is not.
    pub fn is_free(&self, address: PhysAddr) -> bool {
        let index = (address.as_u64() / PAGE_SIZE) as usize;
        index < self.frames && !self.is_used(index)
    }

    pub fn free_frames(&self) -> usize {
        self.free
    }

    /// Free frames of low memory (k175-8): what the kernel can still
    /// have. All of them where there is no high memory.
    pub fn free_low_frames(&self) -> usize {
        self.free_low
    }

    /// Where high memory starts, as a frame number: the end of memory
    /// where there is none.
    pub fn low_limit(&self) -> usize {
        self.low_frames
    }

    /// Free blocks of each order, smallest first (for the boot's report
    /// and the tests).
    pub fn free_blocks(&self) -> [usize; ORDERS] {
        self.counts
    }

    /// Keeps the last `frames` free frames for the kernel (K85).
    pub fn set_reserve(&mut self, frames: usize) {
        self.reserve = frames;
    }

    pub fn reserve(&self) -> usize {
        self.reserve
    }

    /// Whether `count` more frames of low memory can be taken for a
    /// program without going into the kernel's reserve.
    pub fn program_can_take(&self, count: usize) -> bool {
        self.free_low >= self.reserve.saturating_add(count)
    }

    /// Whether `count` more frames, high or low, can be taken for a
    /// program's pages without going into the kernel's reserve (k175-8).
    pub fn program_can_take_anywhere(&self, count: usize) -> bool {
        (self.free - self.free_low) + self.free_low.saturating_sub(self.reserve) >= count
    }

    /// A frame for a program's own page (k175-8): high memory first,
    /// else low memory outside the reserve, else None. The kernel reaches
    /// the frame's contents through `memory::windows` only.
    pub fn allocate_anywhere_for_program(&mut self) -> Option<PhysAddr> {
        self.allocate_high_block(0).or_else(|| self.allocate_for_program())
    }

    /// A frame for a program's page: as `allocate`, but None rather than
    /// a frame of the kernel's reserve.
    pub fn allocate_for_program(&mut self) -> Option<PhysAddr> {
        if !self.program_can_take(1) {
            return None;
        }
        self.allocate()
    }

    /// `count` frames side by side for a program's memory (DMA, a
    /// contiguous object): as `allocate_contiguous`, outside the reserve.
    pub fn allocate_contiguous_for_program(&mut self, count: usize) -> Option<PhysAddr> {
        if !self.program_can_take(count) {
            return None;
        }
        self.allocate_contiguous(count)
    }

    pub fn total_frames(&self) -> usize {
        self.frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bitmap's memory, given back when the test ends. The allocator
    /// takes `&'static mut`, as the kernel's bitmap lives for ever; a test's
    /// was leaked for it, which Miri reports as an error (K187). Bound
    /// before the allocator (`let (_storage, mut a) = ...`), so that it is
    /// dropped after it: variables are dropped in reverse order.
    struct Storage(*mut [u64]);

    impl Drop for Storage {
        fn drop(&mut self) {
            // SAFETY: made by Box::into_raw in `allocator`, given back once,
            // after the allocator that borrowed it is gone.
            drop(unsafe { Box::from_raw(self.0) });
        }
    }

    fn allocator(frames: usize) -> (Storage, FrameAllocator) {
        let storage = Box::into_raw(vec![0u64; FrameAllocator::words_for(frames)].into_boxed_slice());
        // SAFETY: just allocated; it outlives the allocator (see Storage).
        (Storage(storage), FrameAllocator::new(unsafe { &mut *storage }, frames))
    }

    fn frame(n: u64) -> PhysAddr {
        PhysAddr::new(n * PAGE_SIZE)
    }

    #[test]
    fn programs_stop_at_the_kernels_reserve() {
        let (_storage, mut a) = allocator(100);
        a.free_range(frame(0), frame(10));
        a.set_reserve(4);
        assert!(a.program_can_take(6) && !a.program_can_take(7));
        for _ in 0..6 {
            assert!(a.allocate_for_program().is_some());
        }
        assert_eq!(a.allocate_for_program(), None, "the last 4 are the kernel's");
        assert_eq!(a.allocate_contiguous_for_program(1), None);
        assert_eq!(a.free_frames(), 4);
        // The kernel itself takes them.
        assert!(a.allocate().is_some());
        assert_eq!(a.free_frames(), 3);
        // A run of 3 for a program, refused while it would go under.
        a.free_range(frame(0), frame(3));
        assert_eq!(a.free_frames(), 6);
        assert!(a.allocate_contiguous_for_program(3).is_none(), "6 - 3 is under the reserve");
        assert_eq!(a.allocate_contiguous_for_program(2), Some(frame(0)));
    }

    #[test]
    fn everything_starts_in_use() {
        let (_storage, mut a) = allocator(100);
        assert_eq!(a.free_frames(), 0);
        assert_eq!(a.allocate(), None);
    }

    #[test]
    fn hands_out_the_lowest_free_frame_first() {
        let (_storage, mut a) = allocator(100);
        a.free_range(frame(10), frame(20));
        assert_eq!(a.free_frames(), 10);
        assert_eq!(a.allocate(), Some(frame(10)));
        assert_eq!(a.allocate(), Some(frame(11)));

        a.free(frame(10));
        assert_eq!(a.allocate(), Some(frame(10)), "a freed low frame is reused first");
    }

    #[test]
    fn free_range_rounds_inward_reserve_rounds_outward() {
        let (_storage, mut a) = allocator(100);
        // 0x1800..0x5800 wholly contains frames 2, 3 and 4 only.
        a.free_range(PhysAddr::new(0x1800), PhysAddr::new(0x5800));
        assert_eq!(a.free_frames(), 3);

        // One byte inside frame 3 reserves all of it.
        a.reserve_range(PhysAddr::new(0x3800), PhysAddr::new(0x3801));
        assert_eq!(a.free_frames(), 2);
        assert_eq!(a.allocate(), Some(frame(2)));
        assert_eq!(a.allocate(), Some(frame(4)));
        assert_eq!(a.allocate(), None);
    }

    #[test]
    fn never_returns_a_frame_past_the_end() {
        // 70 frames: the second bitmap word has 58 bits past the end.
        let (_storage, mut a) = allocator(70);
        a.free_range(frame(0), frame(1000));
        assert_eq!(a.free_frames(), 70);
        // 64 + 4 + 2: no block reaches past frame 69.
        assert_eq!(a.free_blocks()[..7], [0, 1, 1, 0, 0, 0, 1]);
        let mut got: Vec<u64> = (0..70).map(|_| a.allocate().unwrap().as_u64() / PAGE_SIZE).collect();
        assert_eq!(a.allocate(), None);
        got.sort();
        assert_eq!(got, (0..70).collect::<Vec<u64>>(), "each frame once, none past the end");
    }

    #[test]
    fn the_highest_free_frame_can_be_asked_for() {
        // 100 frames: the bitmap's second word has 28 bits past the end.
        let (_storage, mut frames) = allocator(100);
        assert_eq!(frames.allocate_highest(), None);
        frames.free_range(frame(3), frame(100));
        frames.reserve_range(frame(90), frame(100));
        assert_eq!(frames.allocate_highest(), Some(frame(89)));
        assert_eq!(frames.allocate_highest(), Some(frame(88)));
        assert_eq!(frames.free_frames(), 85);
        // The lowest is still handed out first, and a frame taken from
        // the top comes back like any other.
        assert_eq!(frames.allocate(), Some(frame(3)));
        frames.free(frame(89));
        assert_eq!(frames.allocate_highest(), Some(frame(89)));
        // Down across a word boundary, until nothing is left.
        frames.reserve_range(frame(4), frame(63));
        frames.reserve_range(frame(65), frame(88));
        assert_eq!(frames.allocate_highest(), Some(frame(64)));
        assert_eq!(frames.allocate_highest(), Some(frame(63)));
        assert_eq!(frames.allocate_highest(), None);
        assert_eq!(frames.free_frames(), 0);
    }

    #[test]
    fn a_frame_can_be_asked_about() {
        let (_storage, mut frames) = allocator(100);
        frames.free_range(frame(10), frame(20));
        assert!(!frames.is_free(frame(9)));
        assert!(frames.is_free(frame(10)));
        // Any address inside the frame is an answer about the frame.
        assert!(frames.is_free(PhysAddr::new(19 * PAGE_SIZE + 0xFFF)));
        assert!(!frames.is_free(frame(20)));
        assert_eq!(frames.allocate(), Some(frame(10)));
        assert!(!frames.is_free(frame(10)));
        // Past the end, and in the bitmap's unused last bits.
        assert!(!frames.is_free(frame(100)));
        assert!(!frames.is_free(frame(1 << 30)));
    }

    #[test]
    fn freeing_everything_restores_the_count() {
        let (_storage, mut a) = allocator(256);
        a.free_range(frame(0), frame(256));
        let taken: Vec<_> = (0..200).map(|_| a.allocate().unwrap()).collect();
        assert_eq!(a.free_frames(), 56);
        for f in taken.into_iter().rev() {
            a.free(f);
        }
        assert_eq!(a.free_frames(), 256);
    }

    #[test]
    fn contiguous_runs() {
        let (_storage, mut a) = allocator(100);
        a.free_range(frame(0), frame(100));
        a.reserve_range(frame(3), frame(4)); // a hole at 3
        a.reserve_range(frame(10), frame(11)); // and at 10
        // A block of the next power of two, on its own boundary: 4 at
        // 4-7, 3 in the block at 12-15 (its tail given back), 5 in 16-23.
        assert_eq!(a.allocate_contiguous(4), Some(frame(4)));
        assert_eq!(a.allocate_contiguous(3), Some(frame(12)), "0-3 has the hole at 3");
        assert_eq!(a.allocate_contiguous(5), Some(frame(16)));
        assert!(a.is_free(frame(15)) && a.is_free(frame(21)), "the tails are given back");
        assert_eq!(a.allocate(), Some(frame(2)), "single frames from the smallest blocks first: 2, beside the hole");
        assert_eq!(a.allocate_contiguous(90), None);
        assert_eq!(a.allocate_contiguous(0), None);
        assert_eq!(a.free_frames(), 100 - 2 - 4 - 3 - 5 - 1);
        for n in 4..8 {
            a.free(frame(n));
        }
        assert_eq!(a.allocate_contiguous(4), Some(frame(4)), "freed and found again");
    }

    #[test]
    fn freed_blocks_join_their_buddies() {
        let (_storage, mut a) = allocator(4096);
        a.free_range(frame(0), frame(4096));
        assert_eq!(a.free_blocks()[MAX_ORDER], 4, "four blocks of 1024");
        let taken: Vec<PhysAddr> = (0..1000).map(|_| a.allocate().unwrap()).collect();
        assert_eq!(a.free_blocks()[MAX_ORDER], 3, "split one big block, not four");
        // Freed in an odd order - every other one backwards, then the
        // rest - they come back together.
        for f in taken.iter().rev().step_by(2) {
            a.free(*f);
        }
        for f in taken.iter().rev().skip(1).step_by(2) {
            a.free(*f);
        }
        assert_eq!(a.free_frames(), 4096);
        assert_eq!(a.free_blocks(), [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4], "whole again");
    }

    #[test]
    fn blocks_are_aligned_to_their_size() {
        let (_storage, mut a) = allocator(2048);
        a.free_range(frame(1), frame(2048)); // frame 0 never free
        assert_eq!(a.allocate_block(9), Some(frame(512)), "the first 2 MiB block, past the gap");
        assert_eq!(a.allocate_block(9), Some(frame(1024)));
        let small = a.allocate_block(3).unwrap();
        assert_eq!(small.as_u64() / PAGE_SIZE % 8, 0);
        a.free_block(small, 3);
        a.free_block(frame(512), 9);
        assert_eq!(a.allocate_block(MAX_ORDER + 1), None, "no block bigger than the biggest");
        assert_eq!(a.free_frames(), 2047 - 512);
    }

    #[test]
    fn reserving_inside_a_block_keeps_the_rest_free() {
        let (_storage, mut a) = allocator(1024);
        a.free_range(frame(0), frame(1024));
        a.reserve_range(frame(500), frame(501));
        assert_eq!(a.free_frames(), 1023);
        assert!(!a.is_free(frame(500)) && a.is_free(frame(499)) && a.is_free(frame(501)));
        let all: Vec<PhysAddr> = (0..1023).map(|_| a.allocate().unwrap()).collect();
        assert!(!all.contains(&frame(500)), "the reserved frame is never handed out");
        assert_eq!(a.allocate(), None);
    }

    /// Four nodes of 1024 frames each, 0..4096, with frame 0 never free.
    fn four_nodes() -> (Storage, FrameAllocator) {
        let (storage, mut a) = allocator(4096);
        a.free_range(frame(1), frame(4096));
        let kept = a.set_zones(&[(3072 * PAGE_SIZE, 4096 * PAGE_SIZE, 3), (0, 1024 * PAGE_SIZE, 0), (1024 * PAGE_SIZE, 2048 * PAGE_SIZE, 1), (2048 * PAGE_SIZE, 3072 * PAGE_SIZE, 2)]);
        assert_eq!(kept, 4);
        (storage, a)
    }

    /// Every free head's node agrees with the node counts, and no head
    /// crosses a zone's edge.
    fn check_nodes(a: &FrameAllocator) {
        let mut counted = [[0u32; ORDERS]; NODES];
        for order in 0..ORDERS {
            for block in 0..a.blocks(order) {
                if a.is_head(order, block) {
                    assert!(!a.crosses(order, block), "order {order} block {block} crosses an edge");
                    if let Some(node) = a.node_of_block(order, block) {
                        counted[node][order] += 1;
                        assert!(a.node_hints[node][order] as usize <= block / 64, "a hint above a free block");
                    }
                }
            }
        }
        assert_eq!(counted, a.node_counts);
    }

    #[test]
    fn zones_are_kept_sorted_and_checked() {
        let (_storage, mut a) = allocator(4096);
        a.free_range(frame(0), frame(4096));
        // Overlapping, past the end, a node too high, empty after rounding.
        let kept = a.set_zones(&[
            (2048 * PAGE_SIZE, 9000 * PAGE_SIZE, 1),
            (0, 1024 * PAGE_SIZE, 0),
            (512 * PAGE_SIZE, 1536 * PAGE_SIZE, 2),
            (1024 * PAGE_SIZE, 2048 * PAGE_SIZE, NODES as u32),
            (100, 200, 3),
        ]);
        assert_eq!(kept, 2);
        assert_eq!(a.zones(), &[Zone { first: 0, end: 1024, node: 0 }, Zone { first: 2048, end: 4096, node: 1 }]);
        assert_eq!(a.node_free_frames(0), 1024);
        assert_eq!(a.node_free_frames(1), 2048);
        assert_eq!(a.node_free_frames(2), 0);
        assert_eq!(a.node_free_frames(NODES + 5), 0);
        check_nodes(&a);
    }

    #[test]
    fn a_block_never_crosses_a_nodes_edge() {
        // Edges not on a big block's boundary: 0..1000 node 0, 1000..3000
        // node 1, 3000..4096 node 2. Made before and after the frees.
        let ranges = [(0, 1000 * PAGE_SIZE, 0), (1000 * PAGE_SIZE, 3000 * PAGE_SIZE, 1), (3000 * PAGE_SIZE, 4096 * PAGE_SIZE, 2)];
        let (_storage, mut a) = allocator(4096);
        a.free_range(frame(0), frame(4096));
        a.set_zones(&ranges);
        check_nodes(&a);
        assert_eq!(a.node_free_frames(0) + a.node_free_frames(1) + a.node_free_frames(2), 4096);
        assert_eq!((a.node_free_frames(0), a.node_free_frames(1), a.node_free_frames(2)), (1000, 2000, 1096));
        // Everything taken and given back joins up to the edges only.
        let all: Vec<PhysAddr> = (0..4096).map(|_| a.allocate().unwrap()).collect();
        check_nodes(&a);
        for f in all.iter().rev() {
            a.free(*f);
        }
        check_nodes(&a);
        assert_eq!((a.node_free_frames(0), a.node_free_frames(1), a.node_free_frames(2)), (1000, 2000, 1096));
        // Each node's frames from its own range only, edges not on a
        // word of the bitmaps either (1000 = 15 words and 40 bits).
        // Node 0 first, node 1's frames beside its last ones still free.
        let zeros: Vec<PhysAddr> = (0..1000).map(|_| a.allocate_block_on(0, 0).unwrap()).collect();
        assert!(zeros.iter().all(|f| f.as_u64() / PAGE_SIZE < 1000));
        assert_eq!(a.allocate_block_on(0, 0), None, "node 0 used up, node 1's frames in the same word not taken");
        let ones: Vec<PhysAddr> = (0..2000).map(|_| a.allocate_block_on(0, 1).unwrap()).collect();
        assert_eq!(ones[0], frame(1000), "node 1's lowest");
        assert!(ones.iter().all(|f| (1000..3000).contains(&(f.as_u64() / PAGE_SIZE))));
        assert_eq!(a.allocate_block_on(0, 1), None, "node 1 used up");
        assert_eq!(a.allocate_block_on(3, 2), Some(frame(3000)), "node 2's first 8-frame block");
        a.free_block(frame(3000), 3);
        for f in ones.iter().chain(&zeros) {
            a.free(*f);
        }
        check_nodes(&a);
        // The zones told first, then the memory freed: the same.
        let (_storage2, mut b) = allocator(4096);
        b.set_zones(&ranges);
        b.free_range(frame(0), frame(4096));
        check_nodes(&b);
        assert_eq!(a.free_blocks(), b.free_blocks());
    }

    #[test]
    fn a_node_gives_its_own_frames_first() {
        let (_storage, mut a) = four_nodes();
        let on = |f: PhysAddr| (f.as_u64() / PAGE_SIZE / 1024) as usize;
        for node in [2u8, 0, 3, 1] {
            let f = a.allocate_near(0, &[node, (node + 1) % 4]).unwrap();
            assert_eq!(on(f), usize::from(node));
        }
        assert_eq!(a.allocate_near(0, &[2]), Some(frame(2049)), "the node's lowest, past the frame just taken");
        // A big page's block on node 3.
        let big = a.allocate_block_on(9, 3).unwrap();
        assert_eq!(on(big), 3);
        assert_eq!(big.as_u64() / PAGE_SIZE % 512, 0);
        assert_eq!(a.near_counts(2), NearCounts { local: 2, other: 0 });
        check_nodes(&a);
    }

    #[test]
    fn a_full_node_falls_back_by_distance_then_anywhere() {
        let (_storage, mut a) = four_nodes();
        let on = |f: PhysAddr| (f.as_u64() / PAGE_SIZE / 1024) as usize;
        // Node 1 used up; its nearest is 2, then 0.
        let mut ones = Vec::new();
        while let Some(f) = a.allocate_block_on(0, 1) {
            ones.push(f);
        }
        assert_eq!(ones.len(), 1024);
        assert_eq!(a.node_free_frames(1), 0);
        let f = a.allocate_near(0, &[1, 2, 0]).unwrap();
        assert_eq!(on(f), 2, "the nearest other node");
        assert_eq!(a.near_counts(1), NearCounts { local: 0, other: 1 });
        // Nodes 1 and 2 used up: then 0.
        while a.allocate_block_on(0, 2).is_some() {}
        assert_eq!(on(a.allocate_near(0, &[1, 2, 0]).unwrap()), 0);
        // Only 1 and 2 named, both full: anywhere - the lowest free frame.
        assert_eq!(a.allocate_near(0, &[1, 2]), Some(frame(2)));
        // A node past the table is passed over; an empty list is `allocate`.
        assert_eq!(a.allocate_near(0, &[NODES as u8 + 1]), Some(frame(3)));
        assert_eq!(a.allocate_near(0, &[]), Some(frame(4)));
        // Frames given back to node 1 are its own again: two, apart, in
        // one word of the bitmap, both found.
        a.free(ones[500]);
        a.free(ones[502]);
        assert_eq!(a.allocate_near(0, &[1, 2, 0]), Some(ones[500]));
        assert_eq!(a.allocate_near(0, &[1, 2, 0]), Some(ones[502]));
        assert_eq!(a.near_counts(1), NearCounts { local: 2, other: 3 });
        check_nodes(&a);
    }

    #[test]
    fn a_node_of_two_ranges_takes_from_both_and_from_no_other() {
        // Node 0 below and above node 1, its first edge inside a word.
        let (_storage, mut a) = allocator(4096);
        a.free_range(frame(0), frame(4096));
        a.set_zones(&[(0, 1000 * PAGE_SIZE, 0), (1000 * PAGE_SIZE, 3000 * PAGE_SIZE, 1), (3000 * PAGE_SIZE, 4096 * PAGE_SIZE, 0)]);
        check_nodes(&a);
        assert_eq!(a.node_free_frames(0), 2096);
        let all: Vec<u64> = (0..2096).map(|_| a.allocate_block_on(0, 0).unwrap().as_u64() / PAGE_SIZE).collect();
        assert!(all.iter().all(|&f| f < 1000 || f >= 3000), "node 1's frames beside node 0's first range taken for node 0");
        assert_eq!(a.allocate_block_on(0, 0), None);
        assert_eq!(a.node_free_frames(1), 2000);
        check_nodes(&a);
    }

    #[test]
    fn memory_outside_every_zone_is_only_had_anywhere() {
        let (_storage, mut a) = allocator(2048);
        a.free_range(frame(0), frame(2048));
        // Only 1024..1536 is on a node.
        a.set_zones(&[(1024 * PAGE_SIZE, 1536 * PAGE_SIZE, 5)]);
        check_nodes(&a);
        assert_eq!(a.node_free_frames(5), 512);
        assert_eq!(a.allocate_block_on(0, 4), None, "a node with no memory");
        assert_eq!(a.allocate_block_on(0, 5), Some(frame(1024)));
        assert_eq!(a.allocate_block_on(MAX_ORDER, 5), None, "no 4 MiB block on 2 MiB");
        assert_eq!(a.allocate_block_on(8, 5), Some(frame(1280)));
        // A zone starting inside a big block that ends where it does:
        // the block is split at the zone's start.
        let (_storage2, mut b) = allocator(2048);
        b.free_range(frame(0), frame(2048));
        b.set_zones(&[(1500 * PAGE_SIZE, 2048 * PAGE_SIZE, 1)]);
        check_nodes(&b);
        assert_eq!(b.node_free_frames(1), 548);
        // Anywhere is `allocate`: the lowest of the smallest free blocks,
        // here the frame left over beside the one node 5 gave.
        assert_eq!(a.allocate_near(0, &[4]), Some(frame(1025)));
        check_nodes(&a);
    }

    #[test]
    fn programs_near_stop_at_the_reserve() {
        let (_storage, mut a) = four_nodes();
        a.set_reserve(4095 - 2);
        assert!(a.allocate_near_for_program(&[3]).is_some());
        assert!(a.allocate_near_for_program(&[3]).is_some());
        assert_eq!(a.allocate_near_for_program(&[3]), None, "the reserve is the kernel's");
        assert!(a.allocate_near(0, &[3]).is_some(), "the kernel itself still takes it");
    }

    #[test]
    #[should_panic(expected = "double free")]
    fn double_free_is_caught() {
        let (_storage, mut a) = allocator(10);
        a.free_range(frame(0), frame(10));
        let f = a.allocate().unwrap();
        a.free(f);
        a.free(f);
    }

    #[test]
    #[should_panic(expected = "unaligned")]
    fn unaligned_free_is_caught() {
        let (_storage, mut a) = allocator(10);
        a.free(PhysAddr::new(0x1234));
    }

    // ---- low and high memory (k175-8) ----------------------------------

    /// One block of the biggest order: where low memory may end.
    const BLOCK: usize = 1 << MAX_ORDER;

    /// 3 blocks of low memory and 2 of high, all free.
    fn split_allocator() -> (Storage, FrameAllocator) {
        let (storage, mut a) = allocator(5 * BLOCK);
        a.set_low_limit(3 * BLOCK);
        a.free_range(frame(0), frame(5 * BLOCK as u64));
        (storage, a)
    }

    fn is_high(a: &FrameAllocator, f: PhysAddr) -> bool {
        (f.as_u64() / PAGE_SIZE) as usize >= a.low_limit()
    }

    /// The high-memory counts, and free_low, agree with the free heads.
    fn check_high(a: &FrameAllocator) {
        let mut high = [0usize; ORDERS];
        let mut low_free = 0;
        for order in 0..ORDERS {
            for block in 0..a.blocks(order) {
                if a.is_head(order, block) {
                    if block >= a.high_from(order) {
                        high[order] += 1;
                        assert!(a.high_hints[order] <= block / 64, "a high hint above a free block");
                    } else {
                        low_free += 1 << order;
                    }
                }
            }
        }
        assert_eq!(high, a.high_counts);
        assert_eq!(low_free, a.free_low_frames());
    }

    /// NUMA zones (K256) on a machine with high memory (k175-8), as no
    /// boot has them yet - the two were joined in stack-night-1: a zone's
    /// edge inside a block splits it on either side of the low limit
    /// with both sets of counts kept, and a node's blocks for the kernel
    /// are low memory only, while a program's frame may be high.
    #[test]
    fn numa_zones_and_high_memory_keep_their_counts_apart() {
        let (_storage, mut a) = split_allocator();
        // Node 0: low memory and half of the first high block; node 1 the
        // rest. Both edges cut a biggest block in two.
        let edge = 3 * BLOCK + BLOCK / 2;
        let kept = a.set_zones(&[(0, edge as u64 * PAGE_SIZE, 0), (edge as u64 * PAGE_SIZE, 5 * BLOCK as u64 * PAGE_SIZE, 1)]);
        assert_eq!(kept, 2);
        check_nodes(&a);
        check_high(&a);
        assert_eq!((a.free_frames(), a.free_low_frames()), (5 * BLOCK, 3 * BLOCK));
        // Node 1 is all high: nothing for the kernel there.
        assert_eq!(a.allocate_block_on(0, 1), None);
        // Node 0's blocks for the kernel are its low part.
        let mut taken = alloc::vec::Vec::new();
        while let Some(f) = a.allocate_block_on(MAX_ORDER - 1, 0) {
            assert!(!is_high(&a, f), "the kernel got a high block from node 0");
            taken.push(f);
        }
        assert_eq!(taken.len(), 6, "node 0's low memory is three biggest blocks");
        check_nodes(&a);
        check_high(&a);
        // A program's frame: high memory first, on either node.
        let f = a.allocate_high_block(0).unwrap();
        assert!(is_high(&a, f));
        check_nodes(&a);
        check_high(&a);
        a.free(f);
        for f in taken {
            a.free_block(f, MAX_ORDER - 1);
        }
        check_nodes(&a);
        check_high(&a);
        assert_eq!((a.free_frames(), a.free_low_frames()), (5 * BLOCK, 3 * BLOCK));
    }

    #[test]
    fn the_kernel_never_gets_a_high_frame() {
        let (_storage, mut a) = split_allocator();
        assert_eq!((a.free_frames(), a.free_low_frames()), (5 * BLOCK, 3 * BLOCK));
        // Every way the kernel asks, until low memory is gone.
        let block = a.allocate_block(MAX_ORDER).unwrap();
        assert!(!is_high(&a, block));
        let run = a.allocate_contiguous(BLOCK / 2 + 1).unwrap();
        assert!(!is_high(&a, run));
        let mut taken = 0;
        while let Some(f) = a.allocate() {
            assert!(!is_high(&a, f), "the kernel got {f:?}, high memory");
            taken += 1;
        }
        assert_eq!(taken, BLOCK + BLOCK / 2 - 1, "all of low memory, no more");
        assert_eq!(a.free_low_frames(), 0);
        assert_eq!(a.free_frames(), 2 * BLOCK, "high memory still free");
        assert_eq!(a.allocate_block(0), None);
        assert_eq!(a.allocate_contiguous(1), None);
        assert_eq!(a.allocate_contiguous(BLOCK * 2), None, "a run past the biggest block, frame by frame, stays low too");
        assert_eq!(a.allocate_for_program(), None);
        assert!(!a.program_can_take(1), "low memory is gone: no object, no DMA run, no low page");
        // A program still has high memory.
        assert!(a.program_can_take_anywhere(2 * BLOCK) && !a.program_can_take_anywhere(2 * BLOCK + 1));
        let f = a.allocate_anywhere_for_program().unwrap();
        assert!(is_high(&a, f));
    }

    /// k175-9: the kernel's own frames (objects, tables, the heap) run
    /// low memory under the pressure level while high memory is free:
    /// the allocator's counts, as mm.rs gives them to `pressure::note`,
    /// say memory is short; all free memory alone would not. Programs'
    /// pages from high memory do not turn it on.
    #[test]
    fn the_kernel_filling_low_memory_is_pressure() {
        use crate::memory::reclaim_level::{memory_short, short, swap_level};
        let (_storage, mut a) = split_allocator();
        a.set_reserve(BLOCK / 8);
        let level = swap_level(a.reserve());
        assert!(level < 3 * BLOCK);
        let pressure = |a: &FrameAllocator| memory_short(a.free_frames(), a.free_low_frames(), a.reserve());
        // Programs' pages: all of high memory but one frame, no pressure.
        let mut programs = Vec::new();
        for _ in 0..2 * BLOCK - 1 {
            programs.push(a.allocate_anywhere_for_program().unwrap());
            assert!(!pressure(&a));
        }
        programs.into_iter().for_each(|f| a.free(f));
        // The kernel's frames, down to the level: then pressure.
        let mut kernel = Vec::new();
        while a.free_low_frames() >= level {
            assert!(!pressure(&a), "pressure with {} low frames free", a.free_low_frames());
            kernel.push(a.allocate().unwrap());
        }
        assert!(pressure(&a), "low memory under the level, and no pressure");
        assert!(!short(a.free_frames(), a.reserve()), "all free memory is above the level");
        assert_eq!(a.free_frames() - a.free_low_frames(), 2 * BLOCK, "high memory all free");
        a.free(kernel.pop().unwrap());
        assert!(!pressure(&a), "back at the level");
    }

    #[test]
    fn a_programs_pages_come_from_high_memory_first() {
        let (_storage, mut a) = split_allocator();
        a.set_reserve(BLOCK);
        let mut high = Vec::new();
        for _ in 0..2 * BLOCK {
            let f = a.allocate_anywhere_for_program().unwrap();
            assert!(is_high(&a, f), "{f:?} is low memory while high memory was free");
            high.push(f);
        }
        assert_eq!(a.free_low_frames(), 3 * BLOCK, "no low frame taken");
        // Then low memory, but not the kernel's reserve.
        for _ in 0..2 * BLOCK {
            let f = a.allocate_anywhere_for_program().unwrap();
            assert!(!is_high(&a, f));
        }
        assert_eq!(a.allocate_anywhere_for_program(), None, "the last block is the kernel's");
        assert!(a.allocate().is_some(), "and the kernel has it");
        // A high frame given back goes to the next program's page, and
        // high memory joins whole again.
        a.free(high[7]);
        assert_eq!(a.allocate_anywhere_for_program(), Some(high[7]));
        for f in high {
            a.free(f);
        }
        assert_eq!(a.free_frames() - a.free_low_frames(), 2 * BLOCK);
        let big = a.allocate_high_block(MAX_ORDER).unwrap();
        assert!(is_high(&a, big) && big.is_aligned(BLOCK as u64 * PAGE_SIZE));
        assert!(a.allocate_high_block(MAX_ORDER).is_some());
        assert_eq!(a.allocate_high_block(0), None, "two blocks of high memory, both taken");
    }

    #[test]
    fn low_and_high_blocks_never_join() {
        // Low memory ends on a block boundary: the block below the limit
        // and the one above are not buddies of a bigger block.
        let (_storage, mut a) = allocator(4 * BLOCK);
        a.set_low_limit(BLOCK);
        a.free_range(frame(0), frame(4 * BLOCK as u64));
        let low = a.allocate_block(MAX_ORDER).unwrap();
        assert_eq!(low, frame(0));
        assert_eq!(a.allocate_block(MAX_ORDER), None, "one block of low memory");
        a.free_block(low, MAX_ORDER);
        assert_eq!(a.free_blocks()[MAX_ORDER], 4, "each block whole, none bigger");
        // The high search starts past the limit even inside the word of
        // the bitmap the limit is in: of order 5 the limit is block 32,
        // bit 32 of word 0, below which a low frame taken leaves a free
        // block of that order (frames 32..64).
        assert_eq!(a.allocate_block(0), Some(frame(0)));
        assert!(!a.is_free(frame(0)) && a.is_free(frame(32)));
        assert_eq!(a.allocate_high_block(5), Some(frame(BLOCK as u64)), "the lowest high block of order 5");
        assert_eq!(a.allocate_high_block(0), Some(frame(BLOCK as u64 + 32)), "the lowest high frame left");
        assert_eq!(a.allocate_block(5), Some(frame(32)), "low memory's block of order 5 is still there");
        // Without a limit nothing is high (64 bits).
        let (_s2, mut b) = allocator(2 * BLOCK);
        b.free_range(frame(0), frame(2 * BLOCK as u64));
        assert_eq!(b.allocate_high_block(0), None);
        assert_eq!(b.free_low_frames(), 2 * BLOCK);
        assert_eq!(b.allocate_anywhere_for_program(), Some(frame(0)));
    }

    #[test]
    fn the_highest_frame_may_be_high() {
        let (_storage, mut a) = split_allocator();
        assert_eq!(a.allocate_highest(), Some(frame(5 * BLOCK as u64 - 1)));
        assert_eq!(a.free_low_frames(), 3 * BLOCK, "counted as high");
        a.free(frame(5 * BLOCK as u64 - 1));
        assert_eq!(a.free_frames(), 5 * BLOCK);
    }

    #[test]
    #[should_panic(expected = "whole block")]
    fn low_memory_must_end_on_a_block() {
        let (_storage, mut a) = allocator(4 * BLOCK);
        a.set_low_limit(BLOCK + 1);
    }
}
