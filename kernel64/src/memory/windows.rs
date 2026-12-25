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

use crate::memory::addr::{align_down, align_up, PhysAddr, VirtAddr, PAGE_SIZE};
use crate::paging::{Flags, FrameSource, MapError, PageSize, PageTables};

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
    /// The physical address the direct map starts with: physical p at
    /// `direct_map + (p - ram_base)`. 0 but on ARMv7-A (k175-armv7-2),
    /// whose RAM on QEMU's `virt` starts at 1 GiB: from 0 the direct
    /// map's low memory would hold only the RAM's first 256 MiB.
    pub ram_base: u64,
    /// Physical memory the frame allocator may be given: from `ram_base`
    /// to below this, or all of it (None). Some only where the direct
    /// map cannot hold all the memory a machine can have (32 bits).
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
    ram_base: 0,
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
    ram_base: 0,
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

/// Where ARMv7-A's RAM starts on QEMU's `virt` (k175-armv7-2): 1 GiB.
pub const ARM_RAM_BASE: u64 = 0x4000_0000;

/// ARMv7-A's (k175-armv7-2): W32 with the direct map starting at the
/// RAM's base, so that low memory is the RAM's first 1.25 GiB - all of
/// `-m 1G`. What lies above (`virt` takes up to 3 GiB below 4 GiB with
/// `highmem=off`) is left out, as on i686, until high memory (k175-8)
/// gives the frame allocator the rest.
pub const W32_ARM: Windows = Windows { ram_base: ARM_RAM_BASE, low_memory: Some(ARM_RAM_BASE + LOW_MEMORY_32), ..W32 };

#[cfg(target_pointer_width = "64")]
pub const NATIVE: Windows = W64;
#[cfg(all(target_pointer_width = "32", not(target_arch = "arm")))]
pub const NATIVE: Windows = W32;
#[cfg(all(target_pointer_width = "32", target_arch = "arm"))]
pub const NATIVE: Windows = W32_ARM;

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

    /// What is added to a physical address for its place in the direct
    /// map (`memory::addr::set_physical_offset`, the tables' offset):
    /// `direct_map - ram_base`.
    pub const fn physical_offset(&self) -> u64 {
        self.direct_map.wrapping_sub(self.ram_base)
    }

    /// The part of physical `range` the frame allocator may have and the
    /// direct map holds: all of it where there is no low-memory limit
    /// (64 bits: the range given back as it is, empty or not), else the
    /// part from `ram_base` to below `low_memory`, None if nothing is.
    pub fn low_part(&self, range: Range<u64>) -> Option<Range<u64>> {
        match self.low_memory {
            None => Some(range),
            Some(limit) => {
                let (start, end) = (range.start.max(self.ram_base), range.end.min(limit));
                (start < end).then_some(start..end)
            }
        }
    }

    /// How many bytes of `ranges` are outside low memory - above it, or
    /// below the RAM's base: what mm.rs leaves out, and says so. The
    /// hook for high memory (k175-8): these are the frames it is to add.
    pub fn above_low_memory(&self, ranges: impl Iterator<Item = Range<u64>>) -> u64 {
        let Some(limit) = self.low_memory else { return 0 };
        ranges.map(|r| r.end.saturating_sub(r.start.max(limit)) + r.end.min(self.ram_base).saturating_sub(r.start)).sum()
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
            Some(low) => low >= self.ram_base && low - self.ram_base <= self.direct_map_size && low % BIG == 0 && self.ram_base % BIG == 0,
        };
        low_fits && self.kernel_window >= half && self.heap_size > 0 && self.stacks_size > 0 && self.mmio_size > 0
    }
}

impl Windows {
    /// Whether the image is inside the direct map (32 bits: its pages
    /// are the direct map's pages of the same frames). Then mm.rs maps
    /// the image's parts first, each with its own permissions, and the
    /// direct map around them after (`map_direct` leaves pages already
    /// mapped as they are). On 64 bits the image has a window of its
    /// own, and the order is as it always was.
    pub const fn image_in_direct_map(&self) -> bool {
        self.kernel_window == self.direct_map
    }

    /// Maps `range` (physical) into the direct map with `flags` (at
    /// `physical_offset` from it),
    /// rounded out to 2 MiB steps, skipping what is mapped already
    /// (mm.rs's `map_direct`, moved here for the host's tests in
    /// k175-5b-1; unchanged but for `skip`).
    ///
    /// With 4 KiB pages every step is one big page. With AArch64's 16 or
    /// 64 KiB pages (K205) a big page is 32 or 512 MiB: rounding out to
    /// that would map up to 512 MiB that is not this memory - a device's
    /// registers, as ordinary cached memory, which the CPU may read ahead
    /// at any time. So the range is still rounded to 2 MiB, as it always
    /// was, and inside it a big page goes wherever one fits whole, pages
    /// everywhere else.
    ///
    /// Only what the direct map has room for (K175): on 32 bits low memory
    /// alone, and a range above it is not mapped at all - a device's
    /// memory up there (the screen) needs a mapping of its own. On 64
    /// bits every range is mapped whole, as before.
    ///
    /// `skip`: a virtual address whose page is never mapped here - the
    /// boot stack's guard, which on 32 bits is in the direct map (the
    /// image is); on 64 bits it never is, and so is never met.
    pub fn map_direct(&self, tables: &mut PageTables, frames: &mut impl FrameSource, range: Range<u64>, flags: Flags, skip: u64) {
        const STEP: u64 = 2 * 1024 * 1024;
        let Some(range) = self.low_part(range) else { return };
        let big = PageSize::Size2M.bytes();
        let end = align_up(range.end, STEP);
        let mut physical = align_down(range.start, STEP);
        while physical < end {
            let virt = VirtAddr::new(physical.wrapping_add(self.physical_offset()));
            if physical % big == 0 && physical + big <= end {
                match tables.map(virt, PhysAddr::new(physical), PageSize::Size2M, flags, frames) {
                    Ok(()) => {
                        physical += big;
                        continue;
                    }
                    // A big page there already: done. A table of pages
                    // (an earlier range's edge, or the image's pages):
                    // fill it, below.
                    Err(MapError::AlreadyMapped) if tables.translate(virt).map(|t| t.page_size) == Some(big) => {
                        physical += big;
                        continue;
                    }
                    Err(MapError::AlreadyMapped) => {}
                    Err(error) => panic!("direct map of {physical:#x} failed: {error:?}"),
                }
            }
            // Pages, to the next big page's boundary or the end.
            let stop = align_up(physical + 1, big).min(end);
            while physical < stop {
                let virt = VirtAddr::new(physical.wrapping_add(self.physical_offset()));
                if virt.as_u64() != align_down(skip, PAGE_SIZE) {
                    match tables.map(virt, PhysAddr::new(physical), PageSize::Size4K, flags, frames) {
                        Ok(()) | Err(MapError::AlreadyMapped | MapError::HugePageInTheWay) => {}
                        Err(error) => panic!("direct map of {physical:#x} failed: {error:?}"),
                    }
                }
                physical += PAGE_SIZE;
            }
        }
    }
}

const _: () = assert!(W64.sound(0xFFFF_8000_0000_0000));
const _: () = assert!(W32.sound(0x8000_0000));
const _: () = assert!(W32_ARM.sound(0x8000_0000));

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

    #[test]
    fn armv7s_direct_map_starts_at_its_rams_base() {
        // k175-armv7-2: QEMU virt's RAM from 1 GiB, all of -m 1G in low
        // memory, the image (physical 0x4020_0000) at 0x8020_0000.
        let w = W32_ARM;
        assert_eq!((w.ram_base, w.direct_map, w.physical_offset()), (0x4000_0000, 0x8000_0000, 0x4000_0000));
        assert_eq!(w.low_memory, Some(0x4000_0000 + LOW_MEMORY_32));
        assert_eq!(w.all(), W32.all(), "the same windows as i686's");
        assert_eq!((W32.physical_offset(), W64.physical_offset()), (W32.direct_map, W64.direct_map), "the others unchanged");
        assert_eq!(w.low_part(0x4000_0000..0x8000_0000), Some(0x4000_0000..0x8000_0000), "-m 1G whole");
        assert_eq!(w.low_part(0x4000_0000..0x1_0000_0000), Some(0x4000_0000..0x9000_0000), "-m 3G cut at 1.25 GiB");
        assert_eq!(w.low_part(0x0..0x4000_0000), None, "nothing below the RAM's base");
        assert_eq!(w.low_part(0x3FFF_F000..0x4000_1000), Some(0x4000_0000..0x4000_1000));
        assert_eq!(w.low_part(0x9000_0000..0xC000_0000), None);
        assert_eq!(w.above_low_memory([0x4000_0000..0x8000_0000].into_iter()), 0);
        assert_eq!(w.above_low_memory([0x4000_0000..0x1_0000_0000].into_iter()), 0x1_0000_0000 - 0x9000_0000);
        assert_eq!(w.above_low_memory([0x3000_0000..0x4000_1000].into_iter()), 0x1000_0000, "below the base is left out too");
        // The direct map's last byte is the last of low memory.
        let low = w.low_memory.unwrap();
        assert_eq!(low - 1 + w.physical_offset(), w.direct_map + w.direct_map_size - 1);
        let bad = |x: Windows| !x.sound(0x8000_0000);
        assert!(bad(Windows { low_memory: Some(ARM_RAM_BASE + LOW_MEMORY_32 + BIG), ..W32_ARM }), "low memory past the direct map");
        assert!(bad(Windows { low_memory: Some(LOW_MEMORY_32 - BIG), ram_base: LOW_MEMORY_32, ..W32_ARM }), "low memory below the base");
        assert!(bad(Windows { ram_base: ARM_RAM_BASE + 4096, low_memory: Some(ARM_RAM_BASE + LOW_MEMORY_32), ..W32_ARM }), "a base off 2 MiB");
    }

    #[test]
    fn armv7s_direct_map_is_mapped_from_the_base() {
        use crate::paging::Format;
        let mut frames = Frames { pages: (0..32).map(|_| Page([0; 512])).collect(), next: 1 };
        let base = frames.pages.as_ptr() as u64;
        // SAFETY: every table in `frames`, at its base.
        let mut tables = unsafe { PageTables::new_in(&mut frames, base, Format::ArmLpae) }.unwrap();
        let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
        W32_ARM.map_direct(&mut tables, &mut frames, 0x4000_0000..0x8000_0000, flags, 0);
        W32_ARM.map_direct(&mut tables, &mut frames, 0x9000_0000..0x9020_0000, flags, 0);
        let at = |virt: u64| tables.translate(VirtAddr::new(virt)).map(|t| t.physical.as_u64());
        assert_eq!(at(0x8000_0000), Some(0x4000_0000));
        assert_eq!(at(0x8020_1000), Some(0x4020_1000), "the image's page");
        assert_eq!(at(0xBFFF_F000), Some(0x7FFF_F000), "the last of -m 1G");
        assert_eq!(at(0xC000_0000), None, "past the memory");
        assert_eq!(at(0xD000_0000), None, "above low memory not mapped (the heap's window)");
    }

    // ---- the direct map with the image inside it (k175-5b-1) ----------

    #[repr(C, align(4096))]
    struct Page([u64; 512]);

    /// Page-table frames in a buffer: frame n at the buffer's base plus
    /// n * 4096 (the tables' offset).
    struct Frames {
        pages: Vec<Page>,
        next: usize,
    }

    impl FrameSource for Frames {
        fn allocate_frame(&mut self) -> Option<PhysAddr> {
            (self.next < self.pages.len()).then(|| {
                self.next += 1;
                PhysAddr::new((self.next as u64 - 1) * 4096)
            })
        }
        fn free_frame(&mut self, _frame: PhysAddr) {}
    }

    #[test]
    fn the_direct_map_goes_around_the_image_and_its_guard() {
        use crate::paging::Format;
        let mut frames = Frames { pages: (0..32).map(|_| Page([0; 512])).collect(), next: 1 };
        let base = frames.pages.as_ptr() as u64;
        // SAFETY: every table in `frames`, at its base.
        let mut tables = unsafe { PageTables::new_in(&mut frames, base, Format::X86Pae) }.unwrap();
        // The image as mm.rs maps it on i686, first: code, constants,
        // variables with the guard page left out.
        let (text, rodata, data, guard) = (0x8010_0000u64, 0x8010_7000u64, 0x8014_A000u64, 0x8015_E000u64);
        let image = [(text, rodata, Flags::NONE), (rodata, data, Flags::NO_EXECUTE), (data, 0x8017_0000, Flags::WRITABLE | Flags::NO_EXECUTE)];
        for (start, end, flags) in image {
            for virt in (start..end).step_by(4096).filter(|&v| v != guard) {
                tables.map(VirtAddr::new(virt), PhysAddr::new(virt - W32.direct_map), PageSize::Size4K, flags | Flags::GLOBAL, &mut frames).unwrap();
            }
        }
        assert!(W32.image_in_direct_map() && !W64.image_in_direct_map());
        let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
        // QEMU's -m 1G map, and a range wholly above low memory.
        for range in [0..0x9_FC00, 0x10_0000..0x3FFE_0000, 0x6000_0000..0x7000_0000] {
            W32.map_direct(&mut tables, &mut frames, range, flags, guard);
        }
        let at = |virt: u64| tables.translate(VirtAddr::new(virt));
        // The image's pages kept their own permissions.
        let code = at(text + 0x1000).unwrap();
        assert!(!code.flags.contains(Flags::WRITABLE) && !code.flags.contains(Flags::NO_EXECUTE), "the code");
        let constant = at(rodata).unwrap();
        assert!(!constant.flags.contains(Flags::WRITABLE) && constant.flags.contains(Flags::NO_EXECUTE), "the constants");
        assert_eq!(at(guard), None, "the guard page is mapped");
        assert!(at(guard + 4096).unwrap().flags.contains(Flags::WRITABLE), "the boot stack");
        // Around the image, in its 2 MiB: the direct map's pages.
        for virt in [W32.direct_map, W32.direct_map + 0xF_F000, 0x8017_0000, 0x801F_F000] {
            let found = at(virt).unwrap_or_else(|| panic!("{virt:#x} not mapped"));
            assert_eq!((found.physical.as_u64(), found.page_size), (virt - W32.direct_map, 4096), "{virt:#x}");
            assert!(found.flags.contains(flags), "{virt:#x}");
        }
        // Elsewhere 2 MiB pages, to the end of the last range rounded up.
        for virt in [0x8020_0000u64, 0xBFE0_0000] {
            assert_eq!(at(virt).map(|t| t.page_size), Some(BIG), "{virt:#x}");
        }
        assert_eq!(at(0xC000_0000), None, "past the memory");
        assert_eq!(at(W32.direct_map + 0x6000_0000), None, "above low memory");
        // A second pass changes nothing (the ranges listed twice: taken
        // ones, the ACPI tables).
        let before = frames.next;
        W32.map_direct(&mut tables, &mut frames, 0..0x40_0000, flags, guard);
        assert_eq!(frames.next, before, "a new table for what was mapped");
        assert_eq!(tables.translate(VirtAddr::new(guard)), None, "the guard mapped the second time");
    }
}
