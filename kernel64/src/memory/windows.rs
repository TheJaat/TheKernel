//! The kernel's half of the address space, per address width (K175,
//! k175-4): where the direct map of physical memory, the heap, the
//! kernel threads' stacks, device registers (MMIO) and - on 32 bits -
//! the temporary mappings go. mm.rs takes its constants from `NATIVE`;
//! both widths' are here whatever the CPU built for, so the host tests
//! check the 32-bit one too.
//!
//! ```text
//!   64 bits (as before k175-4)
//!     0xFFFF_8000_0000_0000  the direct map: all physical memory
//!     0xFFFF_C000_0000_0000  the heap, 256 MiB at most
//!     0xFFFF_D800_0000_0000  kernel stacks, 1 GiB
//!     0xFFFF_E000_0000_0000  MMIO, 1 GiB
//!     0xFFFF_FFFF_8000_0000  the kernel image (its own window)
//!
//!   32 bits (the 2 GiB / 2 GiB split; k175-design-1's table)
//!     0x8000_0000  the direct map of the first 1.25 GiB of memory
//!                  ("low memory"); the kernel image inside it, at its
//!                  physical address + 0x8000_0000
//!     0xD000_0000  the heap, 256 MiB
//!     0xE000_0000  kernel stacks, 128 MiB: 2048 slots of 64 KiB
//!     0xE800_0000  MMIO, 256 MiB
//!     0xF800_0000  temporary mappings (`kmap`, k175-8), 124 MiB
//!     0xFFC0_0000  a guard, 4 MiB, to the end of the address space
//! ```
//!
//! **Low memory only, on 32 bits.** The direct map there covers
//! physical 0..`low_memory` and nothing above: a frame above it has no
//! address the kernel can reach it at until temporary mappings exist
//! (k175-8, "high memory"). So mm.rs hands the frame allocator only the
//! memory below `low_memory` - `low_part` cuts every range to it - and
//! the rest of the RAM is left out, with a line in the log. That also
//! keeps every frame (the page tables' root included, which PAE's CR3
//! takes in 32 bits) below 4 GiB and below any CPU's MAXPHYADDR. On
//! 64 bits `low_memory` is None and `low_part` changes nothing.

use core::ops::Range;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The big page the direct map is made of (2 MiB with 4 KiB pages):
/// every window starts and ends on one.
pub const BIG: u64 = 2 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows {
    /// Where the kernel's image is linked (linker.ld and the others).
    pub kernel_window: u64,
    /// The direct map: physical address p at `direct_map + p`.
    pub direct_map: u64,
    /// The address space the direct map has, from `direct_map`.
    pub direct_map_size: u64,
    /// Physical memory the frame allocator may be given: below this, or
    /// all of it (None). Some only where the direct map cannot hold all
    /// the memory a machine can have (32 bits).
    pub low_memory: Option<u64>,
    pub heap: u64,
    /// The most the heap grows to (mm.rs's HEAP_MAX).
    pub heap_size: u64,
    pub stacks: u64,
    pub stacks_size: u64,
    pub mmio: u64,
    pub mmio_size: u64,
    /// Temporary mappings of frames above low memory (k175-8); none on
    /// 64 bits.
    pub temporary: u64,
    pub temporary_size: u64,
    /// The end of what the kernel uses (exclusive) - 0 for the end of
    /// the address space; above it, on 32 bits, a guard.
    pub end: u64,
}

pub const W64: Windows = Windows {
    kernel_window: 0xFFFF_FFFF_8000_0000,
    direct_map: 0xFFFF_8000_0000_0000,
    // Up to the heap: 64 TiB.
    direct_map_size: 0xFFFF_C000_0000_0000 - 0xFFFF_8000_0000_0000,
    low_memory: None,
    heap: 0xFFFF_C000_0000_0000,
    heap_size: 256 * MIB,
    stacks: 0xFFFF_D800_0000_0000,
    stacks_size: GIB,
    mmio: 0xFFFF_E000_0000_0000,
    mmio_size: GIB,
    temporary: 0,
    temporary_size: 0,
    end: 0,
};

/// Low memory on 32 bits: 1.25 GiB, the most the direct map can have
/// with the other windows above it. QEMU's `-m 1G` fits whole.
pub const LOW_MEMORY_32: u64 = 0x5000_0000;

pub const W32: Windows = Windows {
    // The image is in the direct map, as Linux's PAGE_OFFSET.
    kernel_window: 0x8000_0000,
    direct_map: 0x8000_0000,
    direct_map_size: LOW_MEMORY_32,
    low_memory: Some(LOW_MEMORY_32),
    heap: 0xD000_0000,
    heap_size: 256 * MIB,
    stacks: 0xE000_0000,
    stacks_size: 128 * MIB,
    mmio: 0xE800_0000,
    mmio_size: 256 * MIB,
    temporary: 0xF800_0000,
    temporary_size: 0xFFC0_0000 - 0xF800_0000,
    end: 0xFFC0_0000,
};

#[cfg(target_pointer_width = "64")]
pub const NATIVE: Windows = W64;
#[cfg(target_pointer_width = "32")]
pub const NATIVE: Windows = W32;

impl Windows {
    /// The windows by name, low to high (the image's own window last
    /// where it has one apart from the direct map).
    pub const fn all(&self) -> [(&'static str, Range<u64>); 5] {
        [
            ("direct map", self.direct_map..self.direct_map + self.direct_map_size),
            ("heap", self.heap..self.heap + self.heap_size),
            ("stacks", self.stacks..self.stacks + self.stacks_size),
            ("mmio", self.mmio..self.mmio + self.mmio_size),
            ("temporary", self.temporary..self.temporary + self.temporary_size),
        ]
    }

    /// The part of physical `range` the frame allocator may have and the
    /// direct map holds: all of it where there is no low-memory limit
    /// (64 bits: the range given back as it is, empty or not), else the
    /// part below `low_memory`, None if nothing is.
    pub fn low_part(&self, range: Range<u64>) -> Option<Range<u64>> {
        match self.low_memory {
            None => Some(range),
            Some(limit) => {
                let end = range.end.min(limit);
                (range.start < end).then_some(range.start..end)
            }
        }
    }

    /// How many bytes of `ranges` are above low memory: what mm.rs
    /// leaves out, and says so.
    pub fn above_low_memory(&self, ranges: impl Iterator<Item = Range<u64>>) -> u64 {
        let Some(limit) = self.low_memory else { return 0 };
        ranges.map(|r| r.end.saturating_sub(r.start.max(limit))).sum()
    }

    /// Whether the windows are sound on a CPU whose kernel half is
    /// `half` (`end` 0 for the top of the address space): each inside
    /// it, on big-page boundaries, in order and apart; the image's
    /// window in the half; low memory no more than the direct map. A
    /// window of size 0 (64 bits' temporary) is not one.
    pub const fn sound(&self, half: u64) -> bool {
        let all = self.all();
        let mut last_end = half;
        let mut i = 0;
        while i < all.len() {
            let (start, end) = (all[i].1.start, all[i].1.end);
            if end != start {
                if start < last_end || end <= start || start % BIG != 0 || end % BIG != 0 {
                    return false;
                }
                if self.end != 0 && end > self.end {
                    return false;
                }
                last_end = end;
            }
            i += 1;
        }
        let low_fits = match self.low_memory {
            None => true,
            Some(low) => low <= self.direct_map_size && low % BIG == 0,
        };
        low_fits && self.kernel_window >= half && self.heap_size > 0 && self.stacks_size > 0 && self.mmio_size > 0
    }
}

const _: () = assert!(W64.sound(0xFFFF_8000_0000_0000));
const _: () = assert!(W32.sound(0x8000_0000));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_64_bit_windows_are_as_they_were() {
        // mm.rs's constants before k175-4, written out again.
        assert_eq!(W64.kernel_window, 0xFFFF_FFFF_8000_0000);
        assert_eq!(W64.direct_map, 0xFFFF_8000_0000_0000);
        assert_eq!(W64.heap, 0xFFFF_C000_0000_0000);
        assert_eq!(W64.stacks, 0xFFFF_D800_0000_0000);
        assert_eq!(W64.mmio, 0xFFFF_E000_0000_0000);
        assert_eq!((W64.heap_size, W64.stacks_size, W64.mmio_size), (256 * MIB, GIB, GIB));
        assert_eq!(W64.low_memory, None);
        assert_eq!(NATIVE, W64, "the host is 64-bit");
    }

    #[test]
    fn the_32_bit_windows_fit_the_kernels_2_gib() {
        let all = W32.all();
        for (name, r) in &all {
            assert!(r.start >= 0x8000_0000 && r.end <= 0xFFC0_0000, "{name} {r:#x?}");
            assert!(r.start % BIG == 0 && r.end % BIG == 0, "{name} {r:#x?} not on 2 MiB");
        }
        for (i, (a, ra)) in all.iter().enumerate() {
            for (b, rb) in &all[i + 1..] {
                assert!(ra.end <= rb.start || rb.end <= ra.start, "{a} {ra:#x?} and {b} {rb:#x?} overlap");
            }
        }
        // The design's table, exactly.
        assert_eq!(all[0].1, 0x8000_0000..0xD000_0000);
        assert_eq!(all[1].1, 0xD000_0000..0xE000_0000);
        assert_eq!(all[2].1, 0xE000_0000..0xE800_0000);
        assert_eq!(all[3].1, 0xE800_0000..0xF800_0000);
        assert_eq!(all[4].1, 0xF800_0000..0xFFC0_0000);
        assert_eq!(W32.kernel_window, W32.direct_map, "the image is in the direct map");
        assert_eq!(W32.stacks_size / (64 << 10), 2048, "2048 kernel stacks of 64 KiB");
        // Temporary mappings: plenty of slots for each of 32 CPUs.
        assert!(W32.temporary_size / 4096 / 32 >= 512);
        assert_eq!(W32.low_memory, Some(5 * GIB / 4));
    }

    #[test]
    fn the_64_bit_windows_are_apart_too() {
        let all = W64.all();
        for (i, (a, ra)) in all.iter().enumerate().filter(|(_, (_, r))| !r.is_empty()) {
            for (b, rb) in all[i + 1..].iter().filter(|(_, r)| !r.is_empty()) {
                assert!(ra.end <= rb.start, "{a} {ra:#x?} and {b} {rb:#x?}");
            }
        }
        // The image's window is above every other.
        assert!(all.iter().all(|(_, r)| r.end <= W64.kernel_window));
    }

    #[test]
    fn soundness_catches_what_does_not_fit() {
        let bad = |w: Windows| !w.sound(0x8000_0000);
        assert!(bad(Windows { heap: 0xCFE0_0000, ..W32 }), "the heap over the direct map");
        assert!(bad(Windows { heap: 0xD010_0000, ..W32 }), "the heap off 2 MiB");
        assert!(bad(Windows { heap_size: 256 * MIB - 4096, ..W32 }), "the heap's end off 2 MiB");
        assert!(bad(Windows { mmio_size: 0x1000_0000 + BIG, ..W32 }), "MMIO into the temporary window");
        assert!(bad(Windows { temporary_size: 0xFFE0_0000 - 0xF800_0000, ..W32 }), "into the guard");
        assert!(bad(Windows { direct_map: 0x7FE0_0000, ..W32 }), "below the kernel's half");
        assert!(bad(Windows { low_memory: Some(LOW_MEMORY_32 + BIG), ..W32 }), "low memory past the direct map");
        assert!(bad(Windows { low_memory: Some(LOW_MEMORY_32 - 4096), ..W32 }), "low memory off 2 MiB");
        assert!(bad(Windows { stacks_size: 0, ..W32 }), "no stacks");
        assert!(bad(Windows { kernel_window: 0x4000_0000, ..W32 }), "the image in programs' half");
        assert!(!W64.sound(0xFFFF_8000_0000_0001), "the direct map below the half");
    }

    #[test]
    fn low_memory_is_what_the_direct_map_reaches() {
        // 64 bits: nothing cut, not even an empty range.
        assert_eq!(W64.low_part(0x1000..0x5_0000_0000), Some(0x1000..0x5_0000_0000));
        assert_eq!(W64.low_part(7..7), Some(7..7));
        assert_eq!(W64.above_low_memory([0..u64::MAX].into_iter()), 0);
        // 32 bits: cut at 1.25 GiB.
        assert_eq!(W32.low_part(0x10_0000..0x3FFE_0000), Some(0x10_0000..0x3FFE_0000), "-m 1G whole");
        assert_eq!(W32.low_part(0x10_0000..0x8000_0000), Some(0x10_0000..LOW_MEMORY_32));
        assert_eq!(W32.low_part(LOW_MEMORY_32 - 4096..LOW_MEMORY_32), Some(LOW_MEMORY_32 - 4096..LOW_MEMORY_32), "the last page");
        assert_eq!(W32.low_part(LOW_MEMORY_32..0x1_4000_0000), None, "all above");
        assert_eq!(W32.low_part(0x1_0000_0000..0x2_0000_0000), None, "above 4 GiB");
        assert_eq!(W32.low_part(0x2000..0x2000), None, "empty");
        let regions = [0x0..0x9_F000, 0x10_0000..0x7FFE_0000, 0x1_0000_0000..0x1_8000_0000];
        assert_eq!(W32.above_low_memory(regions.iter().cloned()), (0x7FFE_0000 - LOW_MEMORY_32) + 0x8000_0000);
        assert_eq!(W32.above_low_memory([0x1000..0x2000].into_iter()), 0);
        // Every cut range ends where the direct map still holds it, and
        // the direct map's 2 MiB rounding (mm.rs's map_direct) stays
        // inside its window.
        for r in regions {
            if let Some(low) = W32.low_part(r) {
                assert!(low.end.next_multiple_of(BIG) <= W32.direct_map_size);
            }
        }
    }
}
