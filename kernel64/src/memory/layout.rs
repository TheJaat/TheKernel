//! Finding room in physical memory before there is an allocator.
//!
//! The frame allocator needs somewhere to keep its bitmap, and the
//! bitmap has to be placed before the allocator exists. So the very
//! first placement decision is made by hand: the first spot, in memory
//! the firmware calls usable, that nothing else already occupies.

use core::ops::Range;

use super::addr::align_up;

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

/// The lowest address `a` such that `a..a + size`:
///   - lies inside one of the `usable` ranges
///   - overlaps none of the `reserved` ranges
///   - is aligned to `align` (a power of two)
///   - ends at or below `limit`
pub fn find_free_space<U>(
    usable: U,
    reserved: &[Range<u64>],
    size: u64,
    align: u64,
    limit: u64,
) -> Option<u64>
where
    U: IntoIterator<Item = Range<u64>>,
{
    find_free_space_avoiding(usable, || reserved.iter().cloned(), size, align, limit)
}

/// The same, with the reserved ranges given as a function that lists
/// them - for when they come from more than one place (a firmware's
/// map and the kernel's own knowledge, say) and there is no heap yet
/// to gather them into one array.
pub fn find_free_space_avoiding<U, R, I>(usable: U, reserved: R, size: u64, align: u64, limit: u64) -> Option<u64>
where
    U: IntoIterator<Item = Range<u64>>,
    R: Fn() -> I,
    I: IntoIterator<Item = Range<u64>>,
{
    for region in usable {
        let mut candidate = align_up(region.start, align);

        // Try a spot; if it hits a reservation, jump past that
        // reservation and try again. Each retry moves strictly forward,
        // so this ends.
        'retry: while candidate.checked_add(size)? <= region.end.min(limit) {
            let wanted = candidate..candidate + size;
            for taken in reserved() {
                if overlaps(&wanted, &taken) {
                    candidate = align_up(taken.end, align);
                    continue 'retry;
                }
            }
            return Some(candidate);
        }
    }
    None
}

/// The part of `range` that is inside `window`, if any of it is.
pub fn inside(range: &Range<u64>, window: &Range<u64>) -> Option<Range<u64>> {
    let part = range.start.max(window.start)..range.end.min(window.end);
    (part.start < part.end).then_some(part)
}

/// The parts of `range` that are not inside `window`: what is below
/// it, and what is above it. Either may be empty.
pub fn outside(range: &Range<u64>, window: &Range<u64>) -> [Range<u64>; 2] {
    let below = range.start..range.end.min(window.start);
    let above = range.start.max(window.end)..range.end;
    let tidy = |part: Range<u64>| if part.start < part.end { part } else { 0..0 };
    [tidy(below), tidy(above)]
}

/// Every `size`-aligned window `w..w + size` that the `ranges`
/// together cover whole, lowest first - where a page of `size` (K91: the
/// direct map's 1 GiB pages) may go over nothing but them. The ranges
/// may overlap, touch and come in any order, as firmware memory maps do
/// (a UEFI map lists one stretch of RAM as many regions of different
/// kinds); a function lists them, since there is no heap to sort them
/// in yet. Each window comes once: from the stretch of touching ranges
/// it is in, found from the lowest range that starts it.
pub fn covered_windows<R, I>(ranges: R, size: u64) -> impl Iterator<Item = u64>
where
    R: Fn() -> I + Clone,
    I: Iterator<Item = Range<u64>>,
{
    // Each stretch is visited from its lowest start, by the first range
    // in the list that starts there; ranges inside a stretch, or with
    // its start but later in the list, lead nowhere.
    let starts = ranges.clone();
    starts().enumerate().filter(|(_, r)| r.start < r.end).flat_map(move |(n, first)| {
        let stretch = stretch_of(&ranges, &first);
        let leads = stretch.start == first.start
            && !ranges().take(n).any(|r| r.start < r.end && r.start == first.start);
        let from = align_up(stretch.start, size);
        let to = stretch.end & !(size - 1);
        let count = if leads && to > from { (to - from) / size } else { 0 };
        (0..count).map(move |k| from + k * size)
    })
}

/// The stretch of touching or overlapping `ranges` that `range` is in:
/// grown until no range reaches past either end.
fn stretch_of<R, I>(ranges: &R, range: &Range<u64>) -> Range<u64>
where
    R: Fn() -> I,
    I: Iterator<Item = Range<u64>>,
{
    let mut stretch = range.clone();
    loop {
        let mut grown = stretch.clone();
        for r in ranges() {
            if r.start < r.end && r.start <= grown.end && grown.start <= r.end {
                grown = grown.start.min(r.start)..grown.end.max(r.end);
            }
        }
        if grown == stretch {
            return stretch;
        }
        stretch = grown;
    }
}

/// `range` (page-aligned) in pieces to map: `(start, true)` for each
/// `big`-aligned window wholly inside it that does not hold `avoid`,
/// `(start, false)` for each `page` everywhere else - where the kernel's
/// image (K91) may have big pages: each section's whole windows, but
/// not the boot stack's guard page's, which stays unmapped.
pub fn big_pieces(range: Range<u64>, big: u64, page: u64, avoid: Option<u64>) -> impl Iterator<Item = (u64, bool)> {
    let mut at = range.start;
    core::iter::from_fn(move || {
        if at >= range.end {
            return None;
        }
        let whole = at.is_multiple_of(big) && at.checked_add(big).is_some_and(|end| end <= range.end);
        let piece = (at, whole && avoid.is_none_or(|avoid| !(at..at + big).contains(&avoid)));
        at += if piece.1 { big } else { page };
        Some(piece)
    })
}

#[cfg(test)]
// Arrays of one range are exactly what these tests mean.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;

    #[test]
    fn takes_the_first_fit() {
        let found = find_free_space([0..MIB], &[], 4 * KIB, 4 * KIB, u64::MAX);
        assert_eq!(found, Some(0));
    }

    #[test]
    fn steps_over_reservations() {
        // The QEMU layout: low memory, then RAM from 1 MiB with the
        // kernel at its start.
        let usable = [0..0x9fc00, MIB..512 * MIB];
        let reserved = [0..MIB, MIB..MIB + 0x1a000];
        let found = find_free_space(usable, &reserved, 16 * KIB, 4 * KIB, u64::MAX);
        assert_eq!(found, Some(MIB + 0x1a000));
    }

    #[test]
    fn steps_over_several_reservations_in_any_order() {
        let reserved = [0x5000..0x6000, 0x0..0x2000, 0x2000..0x5000];
        let found = find_free_space([0..0x10000], &reserved, 0x1000, 0x1000, u64::MAX);
        assert_eq!(found, Some(0x6000));
    }

    #[test]
    fn respects_alignment_and_limit() {
        let found = find_free_space([0x1234..0x100000], &[], 0x1000, 0x10000, u64::MAX);
        assert_eq!(found, Some(0x10000));
        assert_eq!(find_free_space([0x1000..0x100000], &[], 0x1000, 0x1000, 0x1800), None);
    }

    #[test]
    fn moves_to_the_next_region_when_one_is_too_small() {
        let usable = [0..0x800, 0x10000..0x20000];
        let found = find_free_space(usable, &[], 0x1000, 0x1000, u64::MAX);
        assert_eq!(found, Some(0x10000));
    }

    #[test]
    fn reports_when_nothing_fits() {
        assert_eq!(find_free_space([0..0x1000], &[0..0x1000], 0x1000, 0x1000, u64::MAX), None);
        assert_eq!(find_free_space(Vec::<Range<u64>>::new(), &[], 1, 1, u64::MAX), None);
    }

    #[test]
    fn reservations_can_come_from_a_function() {
        // Two lists, chained: neither alone would give the answer.
        let firmware = [0x0..0x3000];
        let kernel = [0x3000..0x8000];
        let both = || firmware.iter().cloned().chain(kernel.iter().cloned());
        assert_eq!(find_free_space_avoiding([0..0x10000], both, 0x1000, 0x1000, u64::MAX), Some(0x8000));
    }

    #[test]
    fn an_empty_reservation_is_in_nobodys_way() {
        assert_eq!(find_free_space([0..0x10000], &[0..0], 0x1000, 0x1000, u64::MAX), Some(0));
    }

    #[test]
    fn a_range_is_cut_at_a_window() {
        let window = 0x4000..0x8000;
        // Wholly inside, across each edge, across both, wholly outside.
        assert_eq!(inside(&(0x5000..0x6000), &window), Some(0x5000..0x6000));
        assert_eq!(inside(&(0x1000..0x5000), &window), Some(0x4000..0x5000));
        assert_eq!(inside(&(0x7000..0x9000), &window), Some(0x7000..0x8000));
        assert_eq!(inside(&(0x1000..0x9000), &window), Some(0x4000..0x8000));
        assert_eq!(inside(&(0x1000..0x4000), &window), None);
        assert_eq!(inside(&(0x8000..0x9000), &window), None);

        assert_eq!(outside(&(0x5000..0x6000), &window), [0..0, 0..0]);
        assert_eq!(outside(&(0x1000..0x5000), &window), [0x1000..0x4000, 0..0]);
        assert_eq!(outside(&(0x7000..0x9000), &window), [0..0, 0x8000..0x9000]);
        assert_eq!(outside(&(0x1000..0x9000), &window), [0x1000..0x4000, 0x8000..0x9000]);
        assert_eq!(outside(&(0x1000..0x4000), &window), [0x1000..0x4000, 0..0]);
        assert_eq!(outside(&(0x8000..0x9000), &window), [0..0, 0x8000..0x9000]);
    }

    #[test]
    fn inside_and_outside_together_are_the_whole_range() {
        let window = 0x4000_0000..0x8000_0000u64;
        for range in [0..0x1_0000_0000u64, 0x4000_0000..0x6000_0000, 0x7fff_f000..0x8000_1000, 0..0x1000] {
            let kept = inside(&range, &window).map_or(0, |part| part.end - part.start);
            let left: u64 = outside(&range, &window).iter().map(|part| part.end - part.start).sum();
            assert_eq!(kept + left, range.end - range.start, "{range:x?}");
        }
    }
    const GIB: u64 = 1024 * MIB;

    fn windows(ranges: &[Range<u64>], size: u64) -> Vec<u64> {
        covered_windows(|| ranges.iter().cloned(), size).collect()
    }

    #[test]
    fn covered_windows_are_the_whole_aligned_ones() {
        // A PC with 6 GiB: the first GiB has the low holes; 1-3 GiB is
        // RAM to just below 3 GiB; 4-7 GiB above the PCI hole.
        let pc = [0..0x9_FC00, MIB..3 * GIB - 128 * KIB, 4 * GIB..7 * GIB];
        assert_eq!(windows(&pc, GIB), [GIB, 4 * GIB, 5 * GIB, 6 * GIB]);
        // AArch64's virt board: 1 GiB at 1 GiB, one window.
        assert_eq!(windows(&[GIB..2 * GIB], GIB), [GIB]);
        // Too short, crooked, or nothing.
        assert_eq!(windows(&[GIB + 4 * KIB..2 * GIB], GIB), Vec::<u64>::new());
        assert_eq!(windows(&[GIB / 2..GIB + GIB / 2], GIB), Vec::<u64>::new());
        assert_eq!(windows(&[], GIB), Vec::<u64>::new());
        assert_eq!(windows(&[5..5, GIB..GIB], GIB), Vec::<u64>::new());
    }

    #[test]
    fn covered_windows_join_touching_and_overlapping_ranges_in_any_order() {
        // A UEFI map: one stretch of RAM in pieces, out of order, one
        // inside another, one listed twice.
        let pieces = [
            3 * GIB..4 * GIB,
            GIB + 3 * MIB..2 * GIB + 5 * MIB,
            GIB..GIB + 3 * MIB,
            GIB + 4 * MIB..GIB + 8 * MIB,
            2 * GIB + 5 * MIB..3 * GIB,
            GIB..GIB + 3 * MIB,
        ];
        assert_eq!(windows(&pieces, GIB), [GIB, 2 * GIB, 3 * GIB], "each once");
        // A gap of one page breaks the window it is in.
        let gap = [GIB..GIB + 4 * MIB, GIB + 4 * MIB + 4 * KIB..3 * GIB];
        assert_eq!(windows(&gap, GIB), [2 * GIB]);
        // 2 MiB windows, as a check of the size.
        assert_eq!(windows(&[MIB..7 * MIB], 2 * MIB), [2 * MIB, 4 * MIB]);
    }

    #[test]
    fn big_pieces_take_whole_windows_but_the_guards() {
        let page = 4 * KIB;
        let big = 2 * MIB;
        let pieces = |range: Range<u64>, avoid| big_pieces(range, big, page, avoid).collect::<Vec<_>>();
        // An image's rodata from 0x1f5000 to 0xe61000: 3 MiB and 7 MiB
        // ends in pages, 2 MiB to 14 MiB in six big pages.
        let rodata = pieces(0x1f_5000..0xe6_1000, None);
        let bigs: Vec<u64> = rodata.iter().filter(|p| p.1).map(|p| p.0).collect();
        assert_eq!(bigs, [2 * MIB, 4 * MIB, 6 * MIB, 8 * MIB, 10 * MIB, 12 * MIB]);
        assert_eq!(rodata.iter().filter(|p| !p.1).count() as u64, (0x20_0000 - 0x1f_5000 + 0xe6_1000 - 0xe0_0000) / page);
        // Every byte once, in order.
        let mut at = 0x1f_5000;
        for (start, is_big) in &rodata {
            assert_eq!(*start, at);
            at += if *is_big { big } else { page };
        }
        assert_eq!(at, 0xe6_1000);
        // The guard's window stays in pages, the guard among them.
        let data = pieces(2 * MIB..6 * MIB, Some(4 * MIB + 8 * KIB));
        assert_eq!(data.iter().filter(|p| p.1).map(|p| p.0).collect::<Vec<_>>(), [2 * MIB]);
        assert!(data.contains(&(4 * MIB + 8 * KIB, false)));
        assert_eq!(data.len() as u64, 1 + 2 * MIB / page);
        // Exactly one window: one big page.
        assert_eq!(pieces(2 * MIB..4 * MIB, None), [(2 * MIB, true)]);
        // Smaller than a window: pages only; empty: nothing.
        assert!(pieces(2 * MIB..3 * MIB, None).iter().all(|p| !p.1));
        assert_eq!(pieces(MIB..MIB, None), []);
        // A window at the very top of the addresses.
        let top = u64::MAX - 2 * MIB + 1;
        assert_eq!(big_pieces(top..u64::MAX & !(page - 1), big, page, Some(0)).next(), Some((top, false)));
    }
}

