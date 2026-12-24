//! Where reclaim starts and where it stops (K89, E5): the arithmetic of
//! `reclaim.rs`, kept here so the host tests can check it.
//!
//! Three levels of free frames, from the bottom up:
//!
//!   reserve            the kernel's (K85, `mm::kernel_reserve`): programs
//!                      never take it
//!   2 x reserve        memory pressure (K86): caches give back
//!   swap level         reclaim runs, and a swap page's first touch waits
//!                      for it rather than take a frame
//!   aim                what reclaim frees up to: the swap level + ABOVE
//!
//! The room between the swap level and the reserve is kept for what
//! swap itself runs through. A program swapping waits at the swap level,
//! but the file service its pages are written through does not, and
//! neither does swapd. Restarted while a program swaps, the file service
//! has only that room to start in. Until it is serving again no page can
//! be written out, so nothing else frees a frame.
//!
//! **Hole B** (r2-test-1, round 4's aarch64-swap-test in swap-restart-1):
//! the swap level used to be the pressure level, 2 x reserve. A restarted
//! fs then had about reserve + 256 frames to start in (1660 on 192 MiB),
//! and needed about that much (1100 at its mount and up to 1720, measured
//! before fs-mount-mem-1). When it reached the reserve it waited for
//! memory. swapd waited on it, and memd ended the program that was
//! swapping. **The user's choice (2026-12-24): a wider margin**, r2-test-1's
//! option 1. The swap level is now 3 x reserve, with the aim at
//! 3 x reserve + 256. That leaves 2 x reserve + 256 frames above the
//! reserve (3064 on 192 MiB), at a cost of about 5.5 MiB that programs
//! there can use before they swap.
//!
//! **How it scales.** The margin above the pressure level is the reserve
//! again: a 32nd of what was free at boot, from 1 MiB up to 64 MiB. A
//! bigger machine runs a bigger file service, with more open files and a
//! bigger cache, and more programs whose pages wait. Its share stays
//! 1/32. On small machines the margin has a floor, RESTART_FLOOR (4 MiB).
//! Below about 128 MiB free, a 32nd is less than a restarted fs needs
//! without its cache. fs-mount-mem-1 stops the cache growing at the
//! pressure level, which leaves fs's image (about 360 frames), its heap,
//! and a write's whole-file block lists (about 240 frames at the peak)
//! - rounded up to 4 MiB. At 192 MiB, where the user chose it, the floor
//! does not apply: 3 x reserve exactly.

use crate::memory::addr::PAGE_SIZE;

/// Frames above the swap level that a reclaim aims for.
pub const ABOVE: usize = 256;

/// The least margin between the pressure level and the swap level: 4 MiB
/// of frames (above).
pub const RESTART_FLOOR: usize = ((4u64 << 20) / PAGE_SIZE) as usize;

/// The margin above the pressure level: the reserve again, at least
/// RESTART_FLOOR.
pub fn margin(reserve: usize) -> usize {
    reserve.max(RESTART_FLOOR)
}

/// Under this many free frames reclaim runs, and a swap page's first
/// touch waits: 2 x reserve + the margin (3 x reserve when the reserve
/// is the margin).
pub fn swap_level(reserve: usize) -> usize {
    reserve.saturating_mul(2).saturating_add(margin(reserve))
}

/// What reclaim frees up to: the swap level + ABOVE.
pub fn aim(reserve: usize) -> usize {
    swap_level(reserve).saturating_add(ABOVE)
}

/// Frames reclaim is to give back now: how far `free` is under the aim,
/// once it is under the swap level; none above it.
pub fn wanted(free: usize, reserve: usize) -> usize {
    if free < swap_level(reserve) { aim(reserve) - free } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 192 MiB, the swap tests' machine: the user's numbers.
    /// "[memory] the kernel's reserve: 1424 frames" on AArch64, 1404 on
    /// x86-64.
    #[test]
    fn on_192_mib_the_aim_is_three_reserves_and_256() {
        for reserve in [1404, 1424] {
            assert_eq!(swap_level(reserve), 3 * reserve);
            assert_eq!(aim(reserve), 3 * reserve + 256);
            // The room a restarted fs has above the reserve: 3064 frames
            // with the x86-64 reserve, where it was 1660 (hole B).
            assert_eq!(aim(reserve) - reserve, 2 * reserve + 256);
        }
        assert_eq!(aim(1404) - 1404, 3064);
    }

    /// The pressure level, 2 x reserve, stays below the swap level by
    /// at least the floor, and the aim is above the swap level: reclaim
    /// that ran ends with free frames back above the level that starts it.
    #[test]
    fn the_levels_are_in_order_at_every_size() {
        for reserve in [0, 1, 255, 256, 1023, 1024, 1025, 1404, 4096, 16384, usize::MAX / 4] {
            let pressure = reserve * 2;
            assert!(swap_level(reserve) >= pressure + RESTART_FLOOR, "reserve {reserve}");
            assert!(swap_level(reserve) >= pressure + reserve, "reserve {reserve}");
            assert_eq!(aim(reserve), swap_level(reserve) + ABOVE);
        }
        // No overflow at the top: saturates.
        assert_eq!(swap_level(usize::MAX), usize::MAX);
    }

    /// The floor: 4 MiB on a machine whose reserve is less (the 1 MiB
    /// reserve of a machine with 32 MiB free), the reserve above it.
    #[test]
    fn small_machines_get_the_floor_big_ones_the_reserve() {
        let mib = (1u64 << 20) as usize / PAGE_SIZE as usize;
        assert_eq!(RESTART_FLOOR, 4 * mib);
        assert_eq!(margin(mib), 4 * mib);
        assert_eq!(swap_level(mib), 2 * mib + 4 * mib);
        // 64 MiB, the most the reserve is.
        assert_eq!(margin(64 * mib), 64 * mib);
        assert_eq!(swap_level(64 * mib), 192 * mib);
    }

    /// Reclaim wants nothing at or above the swap level, and below it
    /// what brings free frames to the aim.
    #[test]
    fn reclaim_wants_up_to_the_aim_only_under_the_swap_level() {
        let reserve = 1404;
        let level = swap_level(reserve);
        assert_eq!(wanted(level, reserve), 0);
        assert_eq!(wanted(level + 1, reserve), 0);
        assert_eq!(wanted(level - 1, reserve), ABOVE + 1);
        // Under the old level (2 x reserve) too, and down to nothing free.
        assert_eq!(wanted(2 * reserve - 1, reserve), aim(reserve) - (2 * reserve - 1));
        assert_eq!(wanted(0, reserve), aim(reserve));
        // Between the pressure level and the swap level: wanted now (hole
        // B's room), where it was not before.
        assert!(wanted(2 * reserve + 10, reserve) > 0);
    }
}
