//! One call's share of the kernel's reserve (K85, k85-half-1): the
//! arithmetic of `mm::with_share`, kept here so the host tests can check
//! it.
//!
//! The gate in `syscall.rs` refuses a call that allocates once half the
//! reserve is gone; a call let through finds what it needs in the other
//! half. That holds for a call that needs a little: a channel, a handle,
//! a thread. A few calls need much more at once, in proportion to a size
//! the program chooses:
//!
//!   - MEMORY_CREATE, MEMORY_PAGED, MEMORY_COMPOSE: the object's list of
//!     pages, from the kernel's heap, before any of its memory (8 bytes a
//!     page for a plain object; 16, and 2 more for swap, for a paged one).
//!     A 4 GiB paged object asks the heap for 18 MiB in one call.
//!   - MEMORY_MAP: the page tables of the whole mapping, in that call. A
//!     4 GiB object mapped in pages of 4 KiB (a private mapping, a device's,
//!     or a composed object whose pieces are not in 2 MiB runs) needs
//!     2048 page tables: 8 MiB.
//!
//! The reserve is a 32nd of what was free at boot, from 1 to 64 MiB: on a
//! machine with 512 MiB, about 15 MiB, so half of it is 7.5 MiB. Either
//! call above could take the whole of the kept half, and every call let
//! through on another CPU would then find no memory - a panic in the
//! kernel, which is what K85 is there to rule out.
//!
//! **The rule.** A call that needs more than SMALL frames at once may
//! take them only from above the kept half: free frames, less what other
//! such calls have promised themselves and not yet given back, must be at
//! least half the reserve plus what it needs. Otherwise it is refused
//! (OutOfMemory) before it has taken anything. When memory is plentiful
//! the frames come from what programs could have had, as before; when it
//! is short, the kept half stays whole for the calls the gate let through.
//!
//! **The heap's own ceiling.** The kernel's heap is at most 256 MiB of
//! addresses (mm.rs's HEAP_MAX), whatever the machine has. A paged
//! object's list is charged to nobody (its pages are, as they arrive),
//! so sixteen 4 GiB paged objects - 16 MiB of list each - fill it on a
//! machine with frames to spare, and the next allocation anywhere in the
//! kernel finds none. So a list made in one block must also leave a
//! quarter of the heap's ceiling for everything else (`heap_fits`).
//!
//! A promise is counted from the moment the call asks until its work is
//! done, whether it took the frames yet or not: two such calls on two
//! CPUs each see the other's. One that has taken its frames and not yet
//! given back its promise is counted twice - a refusal too many, at a
//! moment memory is short, never a share too many.

use crate::memory::addr::{PhysAddr, BIG_PAGE_FRAMES, PAGE_SIZE};

/// The most frames a call may take at once without a promise: what the
/// gate's kept half is for (64 KiB; the half is at least 512 KiB).
pub const SMALL: usize = 16;

/// Entries in a page table: one table maps this many of the level below.
const ENTRIES: u64 = 512;

/// Frames the kernel's heap needs to give out `bytes` in one block: the
/// block's pages, and one for where it starts in a page and the heap's
/// own words. (The heap grows by 1 MiB at a time, but a growth takes the
/// frames there are and stops: only the block itself must be found.)
pub fn heap_frames(bytes: u64) -> usize {
    usize::try_from(bytes.div_ceil(PAGE_SIZE).saturating_add(1)).unwrap_or(usize::MAX)
}

/// Frames of page tables a mapping of `pages` pages may need, `leaves`
/// of them mapped through tables of the last level (the rest as 2 MiB
/// pages): one last-level table for each 2 MiB window of those, one
/// table above for each 1 GiB, and two more for the levels above that
/// and a mapping that straddles a boundary.
pub fn table_frames(pages: u64, leaves: u64) -> usize {
    let windows = pages.div_ceil(ENTRIES);
    let leaf_tables = leaves.div_ceil(ENTRIES).min(windows);
    let upper = pages.div_ceil(ENTRIES * ENTRIES) + 2;
    usize::try_from(leaf_tables.saturating_add(upper)).unwrap_or(usize::MAX)
}

/// How many of `frames`' 2 MiB windows (512 frames from the start, in
/// turn) can be one big page: all 512 there, the first on a 2 MiB
/// boundary, each the frame after the one before - as `map_memory`
/// decides. A mapping of these starts on a 2 MiB boundary.
pub fn big_windows(frames: &[PhysAddr]) -> u64 {
    let big = BIG_PAGE_FRAMES as usize;
    frames
        .chunks(big)
        .filter(|run| {
            run.len() == big
                && run[0].as_u64() % (big as u64 * PAGE_SIZE) == 0
                && run.iter().enumerate().all(|(i, f)| f.as_u64() == run[0].as_u64() + i as u64 * PAGE_SIZE)
        })
        .count() as u64
}

/// Whether a call that needs `need` frames at once may go ahead: free
/// frames `free`, the kernel's `reserve`, and `promised` frames other
/// such calls have counted for themselves and not given back.
pub fn fits(free: usize, reserve: usize, promised: usize, need: usize) -> bool {
    if need <= SMALL {
        return true;
    }
    free.saturating_sub(promised) >= (reserve / 2).saturating_add(need)
}

/// Whether a block of `need` bytes may be made on the kernel's heap,
/// which is at most `max` bytes, `used` of them given out and `promised`
/// counted by other such calls: a quarter of `max` must be left for
/// every other call after it. (The heap's frames are `fits`'s to judge.)
pub fn heap_fits(max: usize, used: usize, promised: usize, need: usize) -> bool {
    max.saturating_sub(used).saturating_sub(promised) >= (max / 4).saturating_add(need)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_little_always_fits_the_kept_half_is_for_it() {
        assert!(fits(0, 256, 0, SMALL), "the gate already let it through");
        assert!(fits(10, 256, 1000, 1));
        assert!(!fits(0, 256, 0, SMALL + 1));
    }

    #[test]
    fn more_comes_only_from_above_the_kept_half() {
        // A reserve of 3840 frames (15 MiB); half is 1920.
        assert!(fits(1920 + 4608, 3840, 0, 4608), "exactly above the half");
        assert!(!fits(1920 + 4607, 3840, 0, 4608), "one frame into the half");
        assert!(fits(1_000_000, 3840, 0, 4608), "plenty: from what programs could have had");
    }

    #[test]
    fn what_others_promised_is_not_there_for_this_one() {
        assert!(fits(1920 + 4608 + 100, 3840, 100, 4608));
        assert!(!fits(1920 + 4608 + 100, 3840, 101, 4608));
        assert!(!fits(100, 3840, 1_000_000, 4608), "promised more than free: no underflow");
    }

    #[test]
    fn a_quarter_of_the_heap_is_left_for_the_others() {
        const MIB: usize = 1 << 20;
        // 256 MiB at most: 64 kept.
        assert!(heap_fits(256 * MIB, 0, 0, 16 * MIB));
        assert!(heap_fits(256 * MIB, 176 * MIB, 0, 16 * MIB), "exactly 64 left after it");
        assert!(!heap_fits(256 * MIB, 176 * MIB + 1, 0, 16 * MIB));
        assert!(!heap_fits(256 * MIB, 160 * MIB, 16 * MIB + 1, 16 * MIB), "another's promise counts");
        assert!(!heap_fits(256 * MIB, 300 * MIB, 0, 1), "more used than the most: no underflow");
        assert!(!heap_fits(256 * MIB, 0, 0, usize::MAX), "no overflow");
    }

    #[test]
    fn a_lists_frames() {
        assert_eq!(heap_frames(0), 1);
        assert_eq!(heap_frames(8), 2, "one page and the heap's words");
        assert_eq!(heap_frames(PAGE_SIZE * 15), 16, "a list of 15 pages: still a little");
        assert!(heap_frames(PAGE_SIZE * 15 + 1) > SMALL);
        // A 4 GiB paged object's lists: 16 bytes a page, and 2 for swap.
        assert_eq!(heap_frames((1 << 20) * 18), (1 << 20) * 18 / PAGE_SIZE as usize + 1);
        assert!(heap_frames(u64::MAX) > 0, "no overflow");
    }

    #[test]
    fn page_tables_for_a_mapping() {
        // 4 GiB in pages of 4 KiB: 2048 last-level tables, 4 above, 2 more.
        assert_eq!(table_frames(1 << 20, 1 << 20), 2048 + 4 + 2);
        // The same as 2 MiB pages: no last-level tables.
        assert_eq!(table_frames(1 << 20, 0), 4 + 2);
        // One page.
        assert_eq!(table_frames(1, 1), 1 + 1 + 2);
        // Leaves never count more tables than the mapping has windows.
        assert_eq!(table_frames(512, 5000), 1 + 1 + 2);
        // A 1.5 GiB mapping, half of it 4 KiB pages.
        assert_eq!(table_frames(393216, 196608), 384 + 2 + 2);
    }

    fn run(start: u64, count: u64) -> impl Iterator<Item = PhysAddr> {
        (0..count).map(move |n| PhysAddr::new(start + n * PAGE_SIZE))
    }

    #[test]
    fn windows_that_can_be_big_pages() {
        const BIG: u64 = 2 << 20;
        let aligned: alloc::vec::Vec<PhysAddr> = run(4 * BIG, 1024).collect();
        assert_eq!(big_windows(&aligned), 2);
        let off: alloc::vec::Vec<PhysAddr> = run(4 * BIG + PAGE_SIZE, 1024).collect();
        assert_eq!(big_windows(&off), 0, "not on a 2 MiB boundary");
        let mut broken = aligned.clone();
        broken[700] = PhysAddr::new(64 * BIG);
        assert_eq!(big_windows(&broken), 1, "the second window has a frame out of order");
        let short: alloc::vec::Vec<PhysAddr> = run(4 * BIG, 1000).collect();
        assert_eq!(big_windows(&short), 1, "the last window short of 512");
        assert_eq!(big_windows(&[]), 0);
    }
}
