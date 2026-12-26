//! The machine's memory, as ranges of physical addresses (k225-rest-2):
//! what the memory map calls memory - usable, the firmware's tables -
//! and what the kernel itself and the loader's hand-over sit in. Not
//! the rest of what the direct map covers: on a PC it maps all of the
//! first 4 GiB, devices' registers among them, and a big page may reach
//! past a region's end.
//!
//! For code that reaches an address through the direct map and must
//! never touch a device by it: the gdb stub's reads and writes. Reading
//! a device's register can change it (a status register cleared, a
//! FIFO popped), and on AArch64 a cached access to one may stop the
//! machine.
//!
//! Made once at boot (`mm::init`); read without a lock after.

/// The most ranges kept. Neighbours are merged, so a memory map of
/// hundreds of entries still takes few; a range there is no room for is
/// left out, and so is refused later - never wrongly allowed.
pub const RANGES_MAX: usize = 128;

/// Ranges of memory, sorted, none touching another.
#[derive(Clone, Copy, Debug)]
pub struct Ram {
    ranges: [(u64, u64); RANGES_MAX],
    count: usize,
}

impl Ram {
    pub const fn new() -> Ram {
        Ram { ranges: [(0, 0); RANGES_MAX], count: 0 }
    }

    /// `start..end` is memory: merged with the ranges it touches. False
    /// if there was no room for it (it is then left out).
    pub fn add(&mut self, start: u64, end: u64) -> bool {
        if start >= end {
            return true;
        }
        let (mut start, mut end) = (start, end);
        // The ranges it touches or overlaps, taken out and joined to it.
        let mut n = 0;
        while n < self.count {
            let (s, e) = self.ranges[n];
            if s <= end && start <= e {
                start = start.min(s);
                end = end.max(e);
                self.ranges.copy_within(n + 1..self.count, n);
                self.count -= 1;
            } else {
                n += 1;
            }
        }
        if self.count == RANGES_MAX {
            return false;
        }
        let at = self.ranges[..self.count].iter().position(|&(s, _)| s > start).unwrap_or(self.count);
        self.ranges.copy_within(at..self.count, at + 1);
        self.ranges[at] = (start, end);
        self.count += 1;
        true
    }

    /// Whether every byte of `address..address + length` is memory.
    pub fn contains(&self, address: u64, length: u64) -> bool {
        let Some(end) = address.checked_add(length) else { return false };
        self.ranges[..self.count].iter().any(|&(s, e)| s <= address && end <= e)
    }
}

impl Default for Ram {
    fn default() -> Ram {
        Ram::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_what_was_added_and_nothing_between() {
        let mut ram = Ram::new();
        assert!(!ram.contains(0x1000, 1), "nothing yet");
        assert!(ram.add(0x10_0000, 0x20_0000));
        assert!(ram.add(0x4000_0000, 0x8000_0000));
        assert!(ram.contains(0x10_0000, 0x10_0000), "all of the first");
        assert!(!ram.contains(0x1f_ffff, 2), "one byte past its end");
        assert!(!ram.contains(0x0f_ffff, 1), "one byte before it");
        assert!(!ram.contains(0xfee0_0000, 4), "a device's registers between them");
        assert!(!ram.contains(0x1f_0000, 0x4000_0000), "across the hole");
        assert!(!ram.contains(u64::MAX, 2), "wrapping");
        // Touching and overlapping ranges become one.
        assert!(ram.add(0x20_0000, 0x30_0000));
        assert!(ram.add(0x28_0000, 0x40_0000));
        assert!(ram.contains(0x10_0000, 0x30_0000), "merged across the joins");
        assert_eq!(ram.count, 2);
        // Added out of order: still sorted and merged.
        assert!(ram.add(0x8000, 0x9000));
        assert!(ram.add(0x9000, 0x10_0000));
        assert_eq!(ram.count, 2);
        assert!(ram.contains(0x8000, 0x38_0000 - 0x8000));
        assert!(ram.add(5, 5), "an empty range adds nothing");
        assert_eq!(ram.count, 2);
    }

    #[test]
    fn a_range_with_no_room_is_left_out_not_allowed() {
        let mut ram = Ram::new();
        for n in 0..RANGES_MAX as u64 {
            assert!(ram.add(n * 0x10_0000, n * 0x10_0000 + 0x1000));
        }
        assert!(!ram.add(0x7000_0000, 0x7000_1000), "no room");
        assert!(!ram.contains(0x7000_0000, 1), "and so not memory");
        // One that merges into a kept range still fits.
        assert!(ram.add(0x1000, 0x2000));
        assert!(ram.contains(0, 0x2000));
    }
}
