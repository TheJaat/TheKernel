//! Refaults (mem-fast-3): a page reclaim took that was asked for again
//! soon after, as Linux's workingset detection sees it (mm/workingset.c,
//! the refault distance) - here to stop reclaim's livelock.
//!
//! **The livelock** (batch1-hib-fix): hibernate held most of a 256 MiB
//! machine in memory reclaim cannot take, and its own heap - 256 swap
//! pages - was the only memory in swap. At the swap level reclaim took
//! those pages, hibernate touched them again at once, they were filled,
//! and reclaim took them again: the same pages stored and filled more
//! than 100000 times, the program getting nowhere. Its pages went in
//! turn (`clock::in_turn`: its account held more than a quarter of
//! memory, the image), so none had a second chance, however hot.
//!
//! **What is kept.** Each page taken is noted here with the count of
//! pages reclaim had taken by then (`Shadows::evicted`), as Linux keeps
//! a shadow entry in the page cache's tree. When the same page is asked
//! for again (a toucher's FILL answered), the pages taken in between are
//! its refault distance. A page back after fewer than `soon`'s distance
//! was in use: taking it freed nothing - its frame is needed again at
//! once - and it is marked active. Reclaim does not take an active page
//! until as many pages again have been taken elsewhere (`soon`'s
//! distance), as Linux's active list keeps a refaulted page until the
//! inactive list has turned over. Then it is an ordinary page again. A
//! second chance alone (taken only once the hand found it unused) was
//! not enough: in the livelock the toucher's own faults drive the hand,
//! which then comes by twice between two touches of a page - the test
//! (heapswap thrash) thrashed as before with it, 12289 pages back soon.
//! Cold pages of such a program still go in turn, as `in_turn` wants.
//!
//! **Why it ends the livelock, and what then.** The hot pages stay; the
//! sweep takes others' pages, or nothing.
//! A reclaim that gives nothing is what the kernel already handles: the
//! toucher waits a while, reclaim is called stalled, and memd chooses
//! (`process.rs`'s first touch, memory-manager) - memory pressure said
//! and acted on, not a CPU spinning on the same pages.
//!
//! **Why not every refault.** A program reading more memory than there
//! is, in order (swapcheck), refaults each page after reclaim took most
//! of the others: a distance near what is in memory. Keeping its pages
//! would only take others' in their place (`clock`'s note on in_turn),
//! so the distance that counts is short: `SOON_MIN` pages, or 1/64 of
//! memory. Active pages are few: each was taken within the last two
//! such distances (back within one, active for one), so at most 1/32 of
//! memory (2 MiB on a machine under 64 MiB) is active at once - and
//! never more than the table's SLOTS.
//!
//! **The table.** Fixed, `SLOTS` entries, a page's slot found by a hash
//! of (object, page): a slot taken by another page is overwritten. A
//! shadow lost only means a refault not seen - reclaim as before - and
//! another page in the slot is told apart by the key (two pages share a
//! key only if a page number reaches 2^23 - an object over 32 GiB of
//! 4 KiB pages - and then one may be kept a while it did not earn,
//! nothing worse). No
//! memory is allocated and nothing grows; an object's pages noted here
//! when it goes are overwritten in time, and a new object at the same
//! address can only have a page kept a while that it did not earn.

use crate::memory::addr::PAGE_SIZE;

/// Entries in the table: 1024 of 24 bytes, 24 KiB.
pub const SLOTS: usize = 1024;

/// The shortest refault distance that is not soon (`soon`): pages taken
/// in between - 1 MiB of them, whatever the page's size (the review: 256
/// pages were 16 MiB of 64 KiB pages).
pub const SOON_MIN: u64 = {
    let pages = (1u64 << 20) / PAGE_SIZE;
    if pages > 0 { pages } else { 1 }
};

/// Whether a page back after `distance` pages were taken, on a machine
/// of `total` pages, came back soon: under `SOON_MIN`, or 1/64 of the
/// machine (1024 pages of 256 MiB, 16384 of 4 GiB).
pub const fn soon(distance: u64, total: u64) -> bool {
    distance < soon_limit(total)
}

/// `soon`'s distance: SOON_MIN pages, or 1/64 of the machine's `total`.
pub const fn soon_limit(total: u64) -> u64 {
    let limit = total / 64;
    if limit > SOON_MIN { limit } else { SOON_MIN }
}

/// One slot: the page's key and what is known of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Empty,
    /// Taken by reclaim when `at` pages had been taken.
    Shadow { key: u64, at: u64 },
    /// Back soon after it was taken: not taken again before reclaim has
    /// taken `until` pages in all.
    Active { key: u64, until: u64 },
}

/// A page's key: its object (an address) and its number in it.
pub fn key(object: usize, page: u64) -> u64 {
    // Objects are kernel heap addresses, 8-aligned, their top bits all
    // the same: rotated, the address's own bits land at 23 and up, past
    // any page number under 2^23.
    (object as u64).rotate_left(20) ^ page
}

/// The table (see the top of this file).
pub struct Shadows {
    slots: [Slot; SLOTS],
    /// Pages taken by reclaim so far: the clock refault distances are
    /// counted in.
    evicted: u64,
}

impl Default for Shadows {
    fn default() -> Self {
        Self::new()
    }
}

impl Shadows {
    pub const fn new() -> Shadows {
        Shadows { slots: [Slot::Empty; SLOTS], evicted: 0 }
    }

    fn slot(key: u64) -> usize {
        // Fibonacci hashing: neighbouring pages land far apart.
        (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize % SLOTS
    }

    /// Page `key` taken by reclaim: its shadow, with the count.
    pub fn taken(&mut self, key: u64) {
        self.evicted = self.evicted.wrapping_add(1);
        self.slots[Self::slot(key)] = Slot::Shadow { key, at: self.evicted };
    }

    /// Page `key` asked for and given again, on a machine of `total`
    /// pages: made active if it was taken soon before. Whether it was.
    pub fn refault(&mut self, key: u64, total: u64) -> bool {
        let slot = &mut self.slots[Self::slot(key)];
        match *slot {
            Slot::Shadow { key: found, at } if found == key => {
                let back_soon = soon(self.evicted.wrapping_sub(at), total);
                *slot = if back_soon { Slot::Active { key, until: self.evicted.saturating_add(soon_limit(total)) } } else { Slot::Empty };
                back_soon
            }
            _ => false,
        }
    }

    /// Whether page `key` is active: reclaim does not take it yet.
    pub fn active(&self, key: u64) -> bool {
        matches!(self.slots[Self::slot(key)], Slot::Active { key: found, until } if found == key && self.evicted < until)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    const TOTAL: u64 = 65536;

    #[test]
    fn soon_is_a_64th_of_memory_and_never_under_the_floor() {
        assert!(soon(1023, 65536));
        assert!(!soon(1024, 65536));
        assert!(soon(255, 1024));
        assert!(!soon(256, 1024));
        assert!(soon(16383, 1 << 20));
    }

    #[test]
    fn a_page_back_at_once_is_active_and_one_back_late_is_not() {
        let mut shadows = Shadows::new();
        let hot = key(0x1000, 3);
        shadows.taken(hot);
        assert!(!shadows.active(hot));
        assert!(shadows.refault(hot, TOTAL));
        assert!(shadows.active(hot));
        let cold = key(0x1000, 4);
        shadows.taken(cold);
        others(&mut shadows, cold, 2000);
        assert!(!shadows.refault(cold, TOTAL));
        assert!(!shadows.active(cold));
    }

    /// Active until a 64th of memory more was taken elsewhere - however
    /// long that takes: in the livelock nothing else is taken, and the
    /// pages stay.
    #[test]
    fn an_active_page_stays_until_a_64th_of_memory_was_taken_since() {
        let mut shadows = Shadows::new();
        let page = key(0x7000, 9);
        shadows.taken(page);
        assert!(shadows.refault(page, TOTAL));
        others(&mut shadows, page, 1023);
        assert!(shadows.active(page), "1023 taken since");
        others(&mut shadows, page, 1);
        assert!(!shadows.active(page), "1024 taken since: an ordinary page again");
    }

    #[test]
    fn an_active_page_taken_again_is_a_shadow_again() {
        let mut shadows = Shadows::new();
        let page = key(0x2000, 7);
        shadows.taken(page);
        assert!(shadows.refault(page, TOTAL));
        shadows.taken(page);
        assert!(!shadows.active(page));
    }

    #[test]
    fn a_page_never_taken_is_no_refault() {
        let mut shadows = Shadows::new();
        assert!(!shadows.refault(key(0x3000, 1), TOTAL));
        assert!(!shadows.active(key(0x3000, 1)));
    }

    #[test]
    fn another_page_in_the_same_slot_is_not_taken_for_it() {
        let mut shadows = Shadows::new();
        let first = key(0x4000, 0);
        let slot = Shadows::slot(first);
        let other = (1..1_000_000u64).map(|n| key(0x4000, n)).find(|&k| Shadows::slot(k) == slot).unwrap();
        shadows.taken(first);
        shadows.taken(other);
        assert!(!shadows.refault(first, TOTAL), "the other page overwrote its shadow");
        assert!(shadows.refault(other, TOTAL));
        assert!(!shadows.active(first));
    }

    /// The livelock's shape: one object's 256 pages, the only pages to
    /// take, touched again at once after each is taken. All come back
    /// soon; every one is active after one round.
    #[test]
    fn the_hibernate_thrash_makes_every_page_active_in_one_round() {
        let mut shadows = Shadows::new();
        for page in 0..256 {
            shadows.taken(key(0x5000, page));
            assert!(shadows.refault(key(0x5000, page), TOTAL));
        }
        assert!((0..256).all(|page| shadows.active(key(0x5000, page))));
    }

    /// Pages other than `page`, in other slots, taken `count` times.
    fn others(shadows: &mut Shadows, page: u64, count: u64) {
        let slot = Shadows::slot(page);
        let mut n = 0;
        let mut taken = 0;
        while taken < count {
            let other = key(0x9000, 100_000 + n);
            n += 1;
            if Shadows::slot(other) != slot {
                shadows.taken(other);
                taken += 1;
            }
        }
    }

    /// The distance is what decides, at its edge: swapcheck's pages come
    /// back after about as many others as there is room for - far past
    /// a 64th of memory.
    #[test]
    fn back_after_a_64th_of_memory_is_late_and_just_before_is_soon() {
        let mut shadows = Shadows::new();
        let page = key(0x6000, 1);
        shadows.taken(page);
        others(&mut shadows, page, 1023);
        assert!(shadows.refault(page, TOTAL), "1023 others taken since: soon");
        shadows.taken(page);
        others(&mut shadows, page, 1024);
        assert!(!shadows.refault(page, TOTAL), "1024 others taken since: late");
    }
}
