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
//!     0xF800_0000  temporary mappings (k175-8), 124 MiB: 16 slots
//!                  for each of 32 CPUs in its first 2 MiB
//!     0xFFC0_0000  a guard, 4 MiB, to the end of the address space
//! ```
//!
//! **Low memory only, on 32 bits.** The direct map there covers
//! physical `ram_base`..`low_memory` (`ram_base` 0 but on ARMv7-A and
//! RV32, below) and nothing above: a frame above it has no
//! address the kernel can reach it at until temporary mappings exist
//! (k175-8, "high memory"). So mm.rs hands the frame allocator only the
//! memory below `low_memory` - `low_part` cuts every range to it - and
//! the rest of the RAM is left out, with a line in the log. That also
//! keeps every frame (the page tables' root included, which PAE's CR3
//! takes in 32 bits) below 4 GiB and below any CPU's MAXPHYADDR. On
//! 64 bits `low_memory` is None and `low_part` changes nothing.
//!
//! **The RAM's base (K175, k175-rv32-1).** The direct map holds
//! physical `ram_base..`, not `0..`: 0 on the PC, but QEMU `virt`'s RAM
//! starts at 1 GiB on ARMv7-A and at 2 GiB on RV32 - from 0, ARMv7's low
//! memory would hold only the RAM's first 256 MiB and RV32's none of it.
//! `W32_ARM` (k175-armv7-2) is W32 with the direct map starting at
//! physical 0x4000_0000 (at 0x8000_0000), and `WRV32` with it starting
//! at physical 0x8000_0000: the RAM at the same virtual address as its
//! physical one, the physical offset (mm.rs's DIRECT_MAP) 0.
//!
//! **High memory (k175-8).** The RAM above low memory goes to the frame
//! allocator too, as high memory (memory::frame's `set_low_limit`):
//! programs' own pages, never the kernel's heap, page tables or DMA.
//! The kernel reaches a high frame's contents through `with_frame`: a
//! short-lived mapping in one of this CPU's slots of the temporary
//! window (`Temporary`), its TLB entry forgotten on this CPU when the
//! mapping goes - a slot is only ever one CPU's, so no other CPU is told
//! (Linux's kmap_local). A low frame is reached through the direct map
//! as before, with no mapping at all, and on 64 bits every frame is.
//! What decides is `reaches`, which (as `low_part`) starts at the RAM's
//! base: ARMv7's direct map holds 0x4000_0000..0x9000_0000 (W32_ARM),
//! RV32's 0x8000_0000..0xD000_0000 (WRV32; k175-rv32-2).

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
    /// The direct map: physical address p at `direct_map + (p - ram_base)`.
    pub direct_map: u64,
    /// The address space the direct map has, from `direct_map`.
    pub direct_map_size: u64,
    /// The physical address the direct map starts with: physical p at
    /// `direct_map + (p - ram_base)`. 0 but on ARMv7-A (k175-armv7-2)
    /// and RV32 (k175-rv32-1), whose RAM on QEMU's `virt` starts at 1
    /// and 2 GiB: from 0 the direct map's low memory would hold only
    /// ARMv7's first 256 MiB of RAM, and none of RV32's.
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

/// RISC-V 64's (k169-sv39-1): Sv39's 256 GiB upper half, the same under
/// Sv48 - where `crate::riscv64::half` puts each region - with what the
/// kernel uses of each as on the PC (256 MiB of heap, 1 GiB of stacks,
/// 1 GiB of device registers). (stack-night-1: k175-4's windows met
/// k169-sv39-2's RISC-V half, which mm.rs had chosen by CPU.)
pub const SV39: Windows = Windows {
    kernel_window: crate::riscv64::KERNEL_WINDOW,
    direct_map: crate::riscv64::half::DIRECT_MAP,
    direct_map_size: crate::riscv64::half::DIRECT_MAP_SIZE,
    ram_base: 0,
    low_memory: None,
    heap: crate::riscv64::half::HEAP_START,
    heap_size: 256 * MIB,
    stacks: crate::riscv64::half::STACKS_START,
    stacks_size: GIB,
    mmio: crate::riscv64::half::MMIO_START,
    mmio_size: GIB,
    temporary: 0,
    temporary_size: 0,
    end: 0,
};


/// MIPS64 (K173): the architecture fixes the kernel's half - addresses
/// above 2^47 with the top bits set are no addresses there. The direct
/// map is xkphys's cached window (no TLB, no tables: `map_direct` is
/// never asked on MIPS), the rest xkseg at the same low 48 bits as
/// `W64`'s (kernel64::mips64's layout); the image in ckseg0, as `W64`.
pub const WMIPS: Windows = Windows {
    direct_map: crate::mips64::CACHED_PHYSICAL,
    heap: crate::mips64::KERNEL_MAPPED | 0xC000_0000_0000,
    stacks: crate::mips64::KERNEL_MAPPED | 0xD800_0000_0000,
    mmio: crate::mips64::KERNEL_MAPPED | 0xE000_0000_0000,
    ..W64
};

/// SPARC64 (K173): `W64`, but the image's window below 4 GiB, in the
/// kernel's own context (kernel64::sparc64 says why).
pub const WSPARC: Windows = Windows { kernel_window: crate::sparc64::KERNEL_WINDOW, ..W64 };

/// PowerPC64 (K171): radix's quadrant 3 (kernel64::ppc64's layout) -
/// the direct map at 0xC000_0000_0000_0000, the image inside it at its
/// physical address (so it runs before translation is on, in real
/// mode), the rest at `W64`'s low 48 bits. Every window below 2^52 in
/// the quadrant, which is all a POWER9 radix tree takes.
pub const WPPC64: Windows = Windows {
    kernel_window: crate::ppc64::KERNEL_BASE,
    direct_map: crate::ppc64::KERNEL_BASE,
    direct_map_size: 0xC000_0000_0000,
    heap: crate::ppc64::KERNEL_BASE | 0xC000_0000_0000,
    stacks: crate::ppc64::KERNEL_BASE | 0xD800_0000_0000,
    mmio: crate::ppc64::KERNEL_BASE | 0xE000_0000_0000,
    ..W64
};

/// Where ARMv7-A's RAM starts on QEMU's `virt` (k175-armv7-2): 1 GiB.
pub const ARM_RAM_BASE: u64 = 0x4000_0000;

/// ARMv7-A's (k175-armv7-2): W32 with the direct map starting at the
/// RAM's base, so that low memory is the RAM's first 1.25 GiB - all of
/// `-m 1G`. What lies above (`virt` takes up to 3 GiB below 4 GiB with
/// `highmem=off`) is left out, as on i686, until high memory (k175-8)
/// gives the frame allocator the rest.
pub const W32_ARM: Windows = Windows { ram_base: ARM_RAM_BASE, low_memory: Some(ARM_RAM_BASE + LOW_MEMORY_32), ..W32 };

/// RV32's (K175, k175-rv32-1): W32 over QEMU `virt`'s RAM, at 2 GiB -
/// low memory is physical 0x8000_0000..0xD000_0000, at the same virtual
/// addresses. The kernel image, loaded at 0x8040_0000, is linked there.
pub const RAM_BASE_RV32: u64 = 0x8000_0000;
pub const WRV32: Windows = Windows { ram_base: RAM_BASE_RV32, low_memory: Some(RAM_BASE_RV32 + LOW_MEMORY_32), ..W32 };

#[cfg(all(target_pointer_width = "64", not(any(target_arch = "mips64", target_arch = "sparc64", target_arch = "powerpc64"))))]
pub const NATIVE: Windows = if cfg!(target_arch = "riscv64") { SV39 } else { W64 };
#[cfg(target_arch = "powerpc64")]
pub const NATIVE: Windows = WPPC64;
#[cfg(target_arch = "sparc64")]
pub const NATIVE: Windows = WSPARC;
#[cfg(target_arch = "mips64")]
pub const NATIVE: Windows = WMIPS;
#[cfg(all(target_pointer_width = "32", not(target_arch = "arm"), not(target_arch = "riscv32")))]
pub const NATIVE: Windows = W32;
#[cfg(all(target_pointer_width = "32", target_arch = "arm"))]
pub const NATIVE: Windows = W32_ARM;
#[cfg(target_arch = "riscv32")]
pub const NATIVE: Windows = WRV32;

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
            Some(low) => low > self.ram_base && low - self.ram_base <= self.direct_map_size && low % BIG == 0 && self.ram_base % BIG == 0,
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
        // The tree's big page: 4 MiB with Sv32 (K175).
        let big = tables.format().covers(2);
        let end = align_up(range.end, STEP);
        let mut physical = align_down(range.start, STEP);
        while physical < end {
            let virt = VirtAddr::new(physical.wrapping_add(self.physical_offset()));
            // Big pages where the tables take them (s390x without
            // EDAT-1 has none: `PageTables::big_pages`).
            if tables.big_pages() && physical % big == 0 && physical + big <= end {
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
                    // Inside a 1 GiB page `mm::map_giant` made first
                    // (K91): mapped already.
                    Err(MapError::HugePageInTheWay) => {
                        physical += big;
                        continue;
                    }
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

// ---- temporary mappings of high memory (k175-8) --------------------------

/// Pages one CPU may have mapped at once in the temporary window. They
/// nest, last taken first given back: a copy between two high frames
/// takes two; nothing takes more than a few.
pub const SLOTS_PER_CPU: usize = 16;

/// The temporary window's slots: CPU `c`'s slot `s` is the page at
/// `base + (c * slots + s) * PAGE_SIZE`. Each slot belongs to one CPU,
/// so its translation is only ever in that CPU's TLB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Temporary {
    pub base: u64,
    pub cpus: usize,
    pub slots: usize,
}

/// Entries in one table of 4 KiB pages under a big page: PAE's and
/// LPAE's 8-byte entries, 512 to a table.
pub const ENTRIES: usize = (BIG / PAGE_SIZE) as usize;

impl Temporary {
    /// `cpus` CPUs' slots, `slots` each, from the start of `windows`'s
    /// temporary window.
    pub const fn of(windows: &Windows, cpus: usize, slots: usize) -> Temporary {
        Temporary { base: windows.temporary, cpus, slots }
    }

    pub const fn pages(&self) -> u64 {
        (self.cpus * self.slots) as u64
    }

    /// The addresses all the slots take.
    pub const fn span(&self) -> Range<u64> {
        self.base..self.base + self.pages() * PAGE_SIZE
    }

    /// How many tables of 4 KiB pages the slots need (one per big page).
    pub const fn tables(&self) -> usize {
        (self.pages() as usize).div_ceil(ENTRIES)
    }

    /// Whether the slots lie inside `windows`'s temporary window, from a
    /// big page's start (so `table_and_entry` counts tables from it).
    pub const fn fits(&self, windows: &Windows) -> bool {
        windows.temporary_size > 0
            && self.base == windows.temporary
            && self.base % BIG == 0
            && self.cpus > 0
            && self.slots > 0
            && self.pages() * PAGE_SIZE <= windows.temporary_size
    }

    /// CPU `cpu`'s slot `slot`.
    pub const fn address(&self, cpu: usize, slot: usize) -> u64 {
        assert!(cpu < self.cpus && slot < self.slots, "no such slot");
        self.base + ((cpu * self.slots + slot) as u64) * PAGE_SIZE
    }

    /// Which of the slots' tables holds the entry for the slot at `virt`,
    /// and which entry of it.
    pub const fn table_and_entry(&self, virt: u64) -> (usize, usize) {
        let page = ((virt - self.base) / PAGE_SIZE) as usize;
        (page / ENTRIES, page % ENTRIES)
    }
}

/// What `Windows::with_frame` needs from the kernel: which CPU this is,
/// that CPU's count of slots in use, the slot's entry and this CPU's TLB.
/// The kernel calls `with_frame` with interrupts off (mm.rs's
/// `with_page`): no thread switch moves the caller to another CPU, and
/// no interrupt handler takes a slot, between taking one and giving it
/// back.
pub trait SlotMmu {
    fn cpu(&self) -> usize;
    /// The slots CPU `cpu` has in use now.
    fn depth(&self, cpu: usize) -> &core::sync::atomic::AtomicUsize;
    /// Writes the entry for the page at `virt`: `frame` mapped writable
    /// and never executable, or nothing (None).
    fn set_entry(&self, virt: u64, frame: Option<u64>);
    /// Forgets `virt`'s translation in this CPU's TLB.
    fn forget_local(&self, virt: u64);
}

impl Windows {
    /// Whether the direct map holds physical address `physical`: all of
    /// memory on 64 bits, low memory on 32 - from `ram_base` (0 but on
    /// ARMv7-A and RV32) to below `low_memory`, as `low_part` counts.
    pub const fn reaches(&self, physical: u64) -> bool {
        match self.low_memory {
            None => true,
            Some(limit) => physical >= self.ram_base && physical < limit,
        }
    }

    /// Runs `work` with the virtual address of physical `physical`: in
    /// the direct map where it reaches; else in this CPU's next slot of
    /// `temporary`, mapped to `physical`'s page for `work` alone, then
    /// unmapped and forgotten in this CPU's TLB (so the slot's next use
    /// cannot see this frame). The address is `physical`'s own, in-page
    /// offset kept, and good for that page only.
    pub fn with_frame<M: SlotMmu, R>(&self, temporary: &Temporary, mmu: &M, physical: u64, work: impl FnOnce(u64) -> R) -> R {
        use core::sync::atomic::Ordering::Relaxed;
        if self.reaches(physical) {
            return work(physical.wrapping_add(self.physical_offset()));
        }
        let cpu = mmu.cpu();
        let depth = mmu.depth(cpu);
        let slot = depth.load(Relaxed);
        assert!(slot < temporary.slots, "temporary mappings nested deeper than {} on CPU {cpu}", temporary.slots);
        depth.store(slot + 1, Relaxed);
        let virt = temporary.address(cpu, slot);
        mmu.set_entry(virt, Some(align_down(physical, PAGE_SIZE)));
        // Nothing to forget before: no CPU keeps a translation of a page
        // that was not mapped (x86, ARM), and the last use of the slot
        // forgot its own.
        let result = work(virt + physical % PAGE_SIZE);
        mmu.set_entry(virt, None);
        mmu.forget_local(virt);
        depth.store(slot, Relaxed);
        result
    }
}

/// The kernel's slots on 32 bits: 32 CPUs' (smp.rs's MAX_CPUS there;
/// mm.rs checks the two agree), from the temporary window's start.
pub const TEMPORARY_32: Temporary = Temporary::of(&W32, 32, SLOTS_PER_CPU);

const _: () = assert!(TEMPORARY_32.fits(&W32));
// RV32's and ARMv7's windows are W32's but for the direct map's start:
// the same slots.
const _: () = assert!(TEMPORARY_32.fits(&WRV32) && TEMPORARY_32.fits(&W32_ARM));

/// The boot checks' own pages on 32 bits (k175-9): the three pages just
/// past every CPU's slots - selftest.rs's paging check the first, the
/// i686, ARMv7 and RV32 mmu.rs checks the second, ARMv7's TLB check (smp.rs)
/// the third. Never a slot (a check mapping one would map over a frame
/// a CPU reaches there), and below ARMv7's early device window
/// (0xFF80_0000), where the window's last page was.
pub const TEST_PAGES_32: u64 = TEMPORARY_32.span().end;
const _: () = assert!(TEST_PAGES_32 + 3 * PAGE_SIZE <= 0xFF80_0000 && TEST_PAGES_32 + 3 * PAGE_SIZE <= W32.temporary + W32.temporary_size);

const _: () = assert!(W64.sound(0xFFFF_8000_0000_0000));
const _: () = assert!(W32.sound(0x8000_0000));
const _: () = assert!(SV39.sound(crate::riscv64::half::START));
// Each region inside the room the RISC-V half gives it.
const _: () = assert!(
    SV39.heap_size <= crate::riscv64::half::HEAP_SIZE
        && SV39.stacks_size <= crate::riscv64::half::STACKS_SIZE
        && SV39.mmio_size <= crate::riscv64::half::MMIO_SIZE
);
const _: () = assert!(WPPC64.sound(crate::ppc64::KERNEL_BASE));
const _: () = assert!(W32_ARM.sound(0x8000_0000));
const _: () = assert!(WRV32.sound(0x8000_0000));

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
    fn the_powerpc_windows_are_radix_quadrant_three() {
        let all = WPPC64.all();
        for (name, r) in all.iter().filter(|(_, r)| !r.is_empty()) {
            assert!(crate::ppc64::translatable(r.start) && crate::ppc64::translatable(r.end - 1), "{name} {r:#x?}");
        }
        assert!(WPPC64.image_in_direct_map());
        // The image: linked where its physical address is in the direct map.
        assert_eq!(WPPC64.direct_map + crate::ppc64::LOAD_ADDRESS, 0xC000_0000_0040_0000);
        // The heap, stacks and devices at W64's low 48 bits.
        for (a, b) in [(WPPC64.heap, W64.heap), (WPPC64.stacks, W64.stacks), (WPPC64.mmio, W64.mmio)] {
            assert_eq!(a & 0xFFFF_FFFF_FFFF, b & 0xFFFF_FFFF_FFFF);
        }
        assert_eq!(WPPC64.direct_map + WPPC64.direct_map_size, WPPC64.heap);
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
    fn rv32s_direct_map_starts_at_its_ram() {
        // W32 but for where the direct map's memory starts.
        assert_eq!(Windows { ram_base: 0, low_memory: Some(LOW_MEMORY_32), ..WRV32 }, W32);
        assert_eq!((W32.physical_offset(), WRV32.physical_offset(), W64.physical_offset()), (0x8000_0000, 0, 0xFFFF_8000_0000_0000));
        // virt's -m 1G: all of it low memory; below the RAM, nothing.
        assert_eq!(WRV32.low_part(0x8000_0000..0xC000_0000), Some(0x8000_0000..0xC000_0000));
        assert_eq!(WRV32.low_part(0x8000_0000..0x1_8000_0000), Some(0x8000_0000..0xD000_0000), "cut at 1.25 GiB of RAM");
        assert_eq!(WRV32.low_part(0x1000..0x8000_0000), None, "below the RAM");
        assert_eq!(WRV32.low_part(0x7FFF_F000..0x8000_1000), Some(0x8000_0000..0x8000_1000));
        assert_eq!(WRV32.above_low_memory([0x8000_0000..0x1_0000_0000].into_iter()), 0x1_0000_0000 - 0xD000_0000);
        assert_eq!(WRV32.above_low_memory([0x7000_0000..0x8000_1000].into_iter()), 0x1000_0000, "below the base");
        assert!(!Windows { ram_base: 0x8010_0000, ..WRV32 }.sound(0x8000_0000), "the base off a big page");
        assert!(!Windows { low_memory: Some(0x8000_0000), ..WRV32 }.sound(0x8000_0000), "no low memory");
        assert!(!Windows { low_memory: Some(0xD040_0000), ..WRV32 }.sound(0x8000_0000), "more than the direct map holds");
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

    #[test]
    fn rv32s_direct_map_is_its_ram_where_it_is() {
        use crate::paging::Format;
        let mut frames = Frames { pages: (0..32).map(|_| Page([0; 512])).collect(), next: 1 };
        let base = frames.pages.as_ptr() as u64;
        // SAFETY: every table in `frames`, at its base.
        let mut tables = unsafe { PageTables::new_in(&mut frames, base, Format::Sv32) }.unwrap();
        // The image's pages first, at 0x8040_0000 (as mm.rs does), then
        // virt's 1 GiB with OpenSBI's 256 KiB at its start.
        let image = 0x8040_0000u64;
        for virt in (image..image + 0x2_0000).step_by(4096) {
            tables.map(VirtAddr::new(virt), PhysAddr::new(virt), PageSize::Size4K, Flags::GLOBAL, &mut frames).unwrap();
        }
        let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
        WRV32.map_direct(&mut tables, &mut frames, 0x8000_0000..0xC000_0000, flags, 0);
        WRV32.map_direct(&mut tables, &mut frames, 0x1000_0000..0x1000_1000, flags, 0);
        let at = |virt: u64| tables.translate(VirtAddr::new(virt));
        assert_eq!(at(0x8000_0000).map(|t| (t.physical.as_u64(), t.page_size)), Some((0x8000_0000, 4 << 20)), "a megapage");
        assert_eq!(at(0xBFFF_FFF8).map(|t| t.physical.as_u64()), Some(0xBFFF_FFF8));
        let code = at(image + 0x1000).unwrap();
        assert!(!code.flags.contains(Flags::WRITABLE) && code.page_size == 4096, "the image's page kept");
        assert_eq!(at(image + 0x2_0000).map(|t| (t.physical.as_u64(), t.page_size)), Some((image + 0x2_0000, 4096)), "around the image");
        assert_eq!(at(0xC000_0000), None, "past the RAM");
        assert_eq!(at(0x1000_0000), None, "a device below the RAM is not in the direct map");
        assert_eq!(at(0x9000_0000), Some(crate::paging::Translation { physical: PhysAddr::new(0x9000_0000), flags: flags | Flags::PRESENT | Flags::HUGE, page_size: 4 << 20 }));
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

#[cfg(test)]
mod temporary_tests {
    use super::*;
    use core::cell::{Cell, RefCell};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::collections::BTreeMap;

    const CPUS: usize = 4;
    const T: Temporary = Temporary::of(&W32, CPUS, SLOTS_PER_CPU);
    /// Two frames above low memory (one above 4 GiB) and one in it.
    const HIGH_A: u64 = LOW_MEMORY_32 + 0x1234_5000;
    const HIGH_B: u64 = 0x1_8000_0000;
    const HIGH_C: u64 = 0xF_FFFF_F000;
    const LOW: u64 = 0x20_0000;

    /// A CPU model: the entries the kernel writes, each CPU's TLB (which
    /// keeps a translation until told to forget it, as a real one may),
    /// and the frames' bytes.
    struct Fake {
        cpu: Cell<usize>,
        depths: [AtomicUsize; CPUS],
        entries: RefCell<BTreeMap<u64, u64>>,
        tlbs: RefCell<Vec<BTreeMap<u64, u64>>>,
        memory: RefCell<BTreeMap<u64, Vec<u8>>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                cpu: Cell::new(0),
                depths: Default::default(),
                entries: RefCell::new(BTreeMap::new()),
                tlbs: RefCell::new(vec![BTreeMap::new(); CPUS]),
                memory: RefCell::new(BTreeMap::new()),
            }
        }

        /// The frame and offset this CPU's access at `virt` reaches.
        fn frame_of(&self, virt: u64) -> (u64, usize) {
            let page = align_down(virt, PAGE_SIZE);
            let offset = (virt % PAGE_SIZE) as usize;
            if (W32.direct_map..W32.direct_map + W32.direct_map_size).contains(&virt) {
                return (page - W32.direct_map, offset);
            }
            let cpu = self.cpu.get();
            if let Some(&frame) = self.tlbs.borrow()[cpu].get(&page) {
                return (frame, offset);
            }
            let frame = *self.entries.borrow().get(&page).unwrap_or_else(|| panic!("{virt:#x} is not mapped"));
            self.tlbs.borrow_mut()[cpu].insert(page, frame);
            (frame, offset)
        }

        fn write(&self, virt: u64, bytes: &[u8]) {
            let (frame, offset) = self.frame_of(virt);
            let mut memory = self.memory.borrow_mut();
            let page = memory.entry(frame).or_insert_with(|| vec![0; PAGE_SIZE as usize]);
            page[offset..offset + bytes.len()].copy_from_slice(bytes);
        }

        fn read(&self, virt: u64, length: usize) -> Vec<u8> {
            let (frame, offset) = self.frame_of(virt);
            let memory = self.memory.borrow();
            memory.get(&frame).map_or(vec![0; length], |page| page[offset..offset + length].to_vec())
        }

        /// A frame's bytes, as they are in memory.
        fn frame(&self, frame: u64) -> Vec<u8> {
            self.memory.borrow().get(&frame).cloned().unwrap_or(vec![0; PAGE_SIZE as usize])
        }

        fn set_frame(&self, frame: u64, byte: u8) {
            self.memory.borrow_mut().insert(frame, vec![byte; PAGE_SIZE as usize]);
        }

        /// Nothing mapped and nothing remembered in any slot, no slot in use.
        fn quiet(&self) -> bool {
            let span = T.span();
            self.entries.borrow().keys().all(|v| !span.contains(v))
                && self.tlbs.borrow().iter().all(|tlb| tlb.keys().all(|v| !span.contains(v)))
                && self.depths.iter().all(|d| d.load(Ordering::Relaxed) == 0)
        }
    }

    impl SlotMmu for Fake {
        fn cpu(&self) -> usize {
            self.cpu.get()
        }
        fn depth(&self, cpu: usize) -> &AtomicUsize {
            &self.depths[cpu]
        }
        fn set_entry(&self, virt: u64, frame: Option<u64>) {
            assert!(T.span().contains(&virt) && virt % PAGE_SIZE == 0, "an entry outside the slots: {virt:#x}");
            match frame {
                Some(frame) => {
                    assert!(frame % PAGE_SIZE == 0);
                    self.entries.borrow_mut().insert(virt, frame);
                }
                None => {
                    self.entries.borrow_mut().remove(&virt);
                }
            }
        }
        fn forget_local(&self, virt: u64) {
            self.tlbs.borrow_mut()[self.cpu.get()].remove(&virt);
        }
    }

    #[test]
    fn the_slots_fit_the_window_one_table_for_32_cpus() {
        assert!(TEMPORARY_32.fits(&W32) && T.fits(&W32));
        assert!(!TEMPORARY_32.fits(&W64), "no temporary window on 64 bits");
        assert_eq!(TEMPORARY_32.span(), 0xF800_0000..0xF820_0000);
        // The boot checks' pages (k175-9): past the slots, below ARMv7's
        // early device window.
        assert_eq!(TEST_PAGES_32, 0xF820_0000);
        assert!((0..3).all(|n| !TEMPORARY_32.span().contains(&(TEST_PAGES_32 + n * PAGE_SIZE))));
        assert_eq!(TEMPORARY_32.tables(), 1);
        assert_eq!(TEMPORARY_32.address(0, 0), 0xF800_0000);
        assert_eq!(TEMPORARY_32.address(1, 0), 0xF800_0000 + 16 * 4096, "CPU 1 after CPU 0's 16");
        assert_eq!(TEMPORARY_32.address(31, 15), 0xF81F_F000, "the last slot, the span's last page");
        assert_eq!(TEMPORARY_32.table_and_entry(0xF81F_F000), (0, 511));
        assert_eq!(Temporary { cpus: 33, ..TEMPORARY_32 }.table_and_entry(TEMPORARY_32.span().end), (1, 0));
        assert_eq!(Temporary { cpus: 33, ..TEMPORARY_32 }.tables(), 2);
        assert!(!Temporary { base: W32.temporary + 4096, ..TEMPORARY_32 }.fits(&W32), "off the window's start");
        assert!(Temporary { cpus: 32 * 62, ..TEMPORARY_32 }.fits(&W32), "the whole window");
        assert!(!Temporary { cpus: 32 * 62 + 1, ..TEMPORARY_32 }.fits(&W32), "past the window");
        // Every slot its own page.
        let mut all: Vec<u64> = (0..32).flat_map(|c| (0..SLOTS_PER_CPU).map(move |s| TEMPORARY_32.address(c, s))).collect();
        all.dedup();
        assert_eq!(all.len(), 512);
    }

    #[test]
    #[should_panic(expected = "no such slot")]
    fn a_cpu_past_the_last_has_no_slot() {
        TEMPORARY_32.address(32, 0);
    }

    #[test]
    fn low_memory_needs_no_mapping_64_bits_never_does() {
        let fake = Fake::new();
        assert!(W32.reaches(LOW) && W32.reaches(LOW_MEMORY_32 - 1) && !W32.reaches(LOW_MEMORY_32) && !W32.reaches(HIGH_C));
        assert!(W64.reaches(HIGH_C) && W64.reaches(u64::MAX));
        let virt = W32.with_frame(&T, &fake, LOW + 8, |virt| {
            assert_eq!(fake.depths[0].load(Ordering::Relaxed), 0, "a slot taken for low memory");
            virt
        });
        assert_eq!(virt, W32.direct_map + LOW + 8);
        assert!(fake.entries.borrow().is_empty());
        assert_eq!(W64.with_frame(&T, &fake, HIGH_C, |virt| virt), W64.direct_map + HIGH_C);
        assert!(fake.quiet());
    }

    #[test]
    fn armv7s_direct_map_reaches_from_its_rams_base() {
        // k175-9: W32_ARM's low memory is 0x4000_0000..0x9000_0000, at
        // 0x8000_0000 in the direct map; above it a slot, as on i686.
        let fake = Fake::new();
        let w = W32_ARM;
        assert!(w.reaches(ARM_RAM_BASE) && w.reaches(0x8FFF_FFFF));
        assert!(!w.reaches(0x9000_0000) && !w.reaches(ARM_RAM_BASE - 1) && !w.reaches(0));
        assert_eq!(w.with_frame(&T, &fake, ARM_RAM_BASE + 8, |virt| virt), 0x8000_0008);
        assert_eq!(w.with_frame(&T, &fake, 0x8FFF_F010, |virt| virt), 0xCFFF_F010);
        assert!(fake.entries.borrow().is_empty(), "a slot for the direct map's memory");
        let virt = w.with_frame(&T, &fake, 0x9000_0010, |virt| {
            assert_eq!(fake.depths[0].load(Ordering::Relaxed), 1);
            virt
        });
        assert_eq!(virt, T.address(0, 0) + 0x10);
        assert!(fake.quiet());
    }

    #[test]
    fn a_high_frame_is_reached_in_a_slot_and_left_unmapped() {
        let fake = Fake::new();
        fake.set_frame(HIGH_A, 0x5A);
        let got = W32.with_frame(&T, &fake, HIGH_A + 0x10, |virt| {
            assert_eq!(virt, T.address(0, 0) + 0x10, "CPU 0's first slot, the offset kept");
            fake.write(virt, &[1, 2, 3]);
            fake.read(virt - 0x10, 0x14)
        });
        assert_eq!(&got[..0x10], &[0x5A; 0x10]);
        assert_eq!(&got[0x10..], &[1, 2, 3, 0x5A]);
        assert_eq!(&fake.frame(HIGH_A)[0x10..0x13], &[1, 2, 3], "written to the frame itself");
        assert!(fake.quiet(), "the slot left mapped or remembered");
    }

    #[test]
    fn a_slot_used_again_never_shows_the_last_frame() {
        let fake = Fake::new();
        fake.set_frame(HIGH_A, 0xAA);
        fake.set_frame(HIGH_B, 0xBB);
        // Touched, so this CPU's TLB has the slot's translation.
        assert_eq!(W32.with_frame(&T, &fake, HIGH_A, |v| fake.read(v, 1)), [0xAA]);
        assert_eq!(W32.with_frame(&T, &fake, HIGH_B, |v| fake.read(v, 1)), [0xBB], "the slot still showed the frame before");
        // Zeroing through a window: that frame only.
        fake.set_frame(HIGH_C, 0xCC);
        W32.with_frame(&T, &fake, HIGH_B, |v| fake.write(v, &[0; PAGE_SIZE as usize]));
        assert_eq!(fake.frame(HIGH_B), vec![0; PAGE_SIZE as usize]);
        assert_eq!(fake.frame(HIGH_A), vec![0xAA; PAGE_SIZE as usize]);
        assert_eq!(fake.frame(HIGH_C), vec![0xCC; PAGE_SIZE as usize]);
        assert!(fake.quiet());
    }

    #[test]
    fn windows_nest_a_copy_between_two_high_frames() {
        let fake = Fake::new();
        fake.set_frame(HIGH_A, 0x11);
        fake.set_frame(HIGH_B, 0x22);
        W32.with_frame(&T, &fake, HIGH_A, |from| {
            W32.with_frame(&T, &fake, HIGH_B + 0x800, |to| {
                assert_eq!((from, to), (T.address(0, 0), T.address(0, 1) + 0x800), "the next slot");
                let bytes = fake.read(from, 0x800);
                fake.write(to, &bytes);
            });
            // The inner one gone, the outer one still there.
            assert_eq!(fake.depths[0].load(Ordering::Relaxed), 1);
            assert_eq!(fake.read(from, 1), [0x11]);
            // And the next one takes the slot the inner one gave back.
            W32.with_frame(&T, &fake, HIGH_C, |v| assert_eq!(v, T.address(0, 1)));
        });
        let b = fake.frame(HIGH_B);
        assert!(b[..0x800].iter().all(|&x| x == 0x22) && b[0x800..].iter().all(|&x| x == 0x11));
        assert!(fake.quiet());
    }

    #[test]
    fn each_cpu_has_its_own_slots() {
        // CPU 0 holds a window when CPU 2 takes one (an interleaving on two
        // CPUs): different slots, each its own frame, and neither CPU's
        // TLB is touched by the other's.
        let fake = Fake::new();
        fake.set_frame(HIGH_A, 0xA0);
        fake.set_frame(HIGH_B, 0xB0);
        W32.with_frame(&T, &fake, HIGH_A, |on_0| {
            assert_eq!(fake.read(on_0, 1), [0xA0]);
            fake.cpu.set(2);
            W32.with_frame(&T, &fake, HIGH_B, |on_2| {
                assert_eq!(on_2, T.address(2, 0), "CPU 2's first slot");
                assert_eq!(fake.read(on_2, 1), [0xB0]);
                fake.write(on_2, &[0xB1]);
            });
            assert_eq!(fake.depths[2].load(Ordering::Relaxed), 0);
            fake.cpu.set(0);
            assert_eq!(fake.read(on_0, 1), [0xA0], "CPU 0's window lost its frame");
            assert_eq!(fake.depths[0].load(Ordering::Relaxed), 1);
        });
        assert_eq!(fake.frame(HIGH_B)[0], 0xB1);
        assert!(fake.quiet());
    }

    /// RV32 (k175-rv32-2): its direct map is the RAM at its own address,
    /// from 0x8000_0000 to below 0xD000_0000. `reaches` starts at the RAM's
    /// base, and a low frame's address is the frame's own; the RAM above
    /// is high memory, reached through the same slots as W32's.
    #[test]
    fn rv32s_low_memory_starts_at_its_ram_base() {
        let base = RAM_BASE_RV32;
        let limit = base + LOW_MEMORY_32;
        assert_eq!(limit, 0xD000_0000);
        assert!(WRV32.reaches(base) && WRV32.reaches(base + 0x1234_5000) && WRV32.reaches(limit - 1));
        assert!(!WRV32.reaches(base - 1) && !WRV32.reaches(0) && !WRV32.reaches(0x1000_0000), "below the RAM: not in the direct map");
        assert!(!WRV32.reaches(limit) && !WRV32.reaches(0xFFFF_F000) && !WRV32.reaches(0x1_3FFF_F000), "above low memory: high");
        // W32's (the PC's, ARMv7's) unchanged: from 0.
        assert!(W32.reaches(0) && W32.reaches(LOW_MEMORY_32 - 1) && !W32.reaches(LOW_MEMORY_32));
        let fake = Fake::new();
        let low = base + 0x40_0000;
        assert_eq!(WRV32.with_frame(&T, &fake, low + 8, |virt| virt), low + 8, "a low frame at its own address");
        assert!(fake.entries.borrow().is_empty() && fake.quiet(), "a slot taken for low memory");
        // 2 GiB and 3 GiB of RAM: everything from 0xD000_0000 to the end
        // is high (the last frame of 3 GiB above 4 GiB, Sv32's 34 bits).
        let high = 0x1_3FFF_F000;
        fake.set_frame(high, 0x3C);
        let got = WRV32.with_frame(&T, &fake, high + 4, |virt| {
            assert_eq!(virt, T.address(0, 0) + 4, "a high frame in CPU 0's first slot");
            fake.read(virt, 1)
        });
        assert_eq!(got, [0x3C]);
        assert!(fake.quiet());
        assert_eq!(WRV32.low_part(0x8000_0000..0x1_4000_0000), Some(0x8000_0000..0xD000_0000));
        assert_eq!(WRV32.above_low_memory([0x8000_0000..0x1_0000_0000].into_iter()), 768 << 20, "2 GiB: 768 MiB high");
        assert_eq!(WRV32.above_low_memory([0x8000_0000..0x1_4000_0000].into_iter()), 1792 << 20, "3 GiB: 1.75 GiB high");
    }

    #[test]
    #[should_panic(expected = "nested deeper")]
    fn too_deep_a_nest_is_caught() {
        let fake = Fake::new();
        fn nest(fake: &Fake, n: usize) {
            if n > 0 {
                W32.with_frame(&T, fake, HIGH_A, |_| nest(fake, n - 1));
            }
        }
        nest(&fake, SLOTS_PER_CPU + 1);
    }

    #[test]
    fn as_deep_as_the_slots_go() {
        let fake = Fake::new();
        fn nest(fake: &Fake, n: usize, seen: &mut Vec<u64>) {
            if n > 0 {
                W32.with_frame(&T, fake, HIGH_A + (n as u64) * PAGE_SIZE, |v| {
                    seen.push(v);
                    nest(fake, n - 1, seen)
                });
            }
        }
        let mut seen = Vec::new();
        nest(&fake, SLOTS_PER_CPU, &mut seen);
        assert_eq!(seen, (0..SLOTS_PER_CPU).map(|s| T.address(0, s)).collect::<Vec<_>>());
        assert!(fake.quiet());
    }
}
