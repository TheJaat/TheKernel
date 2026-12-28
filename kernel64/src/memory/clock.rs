//! Reclaim's clock (reclaim-recency-1): which page is taken next when
//! memory runs short, in the library to be host-tested; the kernel's
//! reclaim.rs is its one user.
//!
//! The paged objects form one ring, in the order they were made, and
//! one hand goes round it: from where the last reclaim stopped, through
//! the rest of that object's pages, then the next object's from its
//! first, and so on round. At each page it asks the kernel
//! (`Ring::look`), which reads the page's accessed bits:
//!
//! - used since the hand last came by: the bits cleared, and the page
//!   kept - its second chance (`Found::Used`);
//! - not used since: taken (`Found::Taken`);
//! - not in memory, or not to be had now: passed (`Found::Absent`);
//! - its pager's channel full: the object left for this sweep, its own
//!   hand past the page, which waits for the next round, and the hand
//!   on to the next object (`Found::Full`). Not the sweep stopped: any
//!   program may make a swap object on a channel it never reads
//!   (`memory_paged`), and every other object's pages would then wait
//!   for it (the review).
//!
//! So a page survives as long as it is used once in every turn of the
//! hand, and how long a turn takes is set by how fast memory is needed
//! and how much of it there is - not, as before, by where each reclaim
//! began: it began at the oldest object every time, the services' heaps
//! made at boot, and took their pages again a moment after each use
//! (init-watchdog-1's thrash).
//!
//! But not for a program that holds most of memory (`in_turn`): its
//! pages go in turn, as every page went before, with no second chance.
//! It is where most pages must come from anyway, and one that touches
//! more memory than there is - swapcheck writes 160 MiB on a 192 MiB
//! machine, then reads it back, each page once in each pass - gains
//! nothing from a second chance: each of its pages would only be kept
//! one more turn, at the cost of a look, a clear and a shootdown more,
//! and the turn would be slower for everyone else's pages. Measured in
//! swap64-test under KVM, with the services' heaps in swap and the
//! sweep then stopping at a full channel: its first swapcheck 160 took
//! 7217 and 11841 ticks with this, 8837 without (24506 and 40699 before
//! the clock; about 6000 with no services' heaps in swap at all). The others' pages - the services',
//! the shell's - keep their second chance, which is what they need:
//! little of memory each, used now and then.
//!
//! A sweep looks at most once round the whole ring (`sweep`'s budget):
//! when every page in memory was used, their bits are all clear by
//! then, and the next reclaim - after the next system call - takes those
//! still not used again.

use core::sync::atomic::{AtomicBool, Ordering};

/// Past this share of the machine's memory, a program's pages go in
/// turn (`in_turn`): a quarter.
pub const MOST_OF_MEMORY: u64 = 4;

/// Whether the pages of a program using `used` of the machine's `total`
/// pages go in turn, with no second chance: it holds more than a
/// quarter of memory (`MOST_OF_MEMORY`).
pub const fn in_turn(used: u64, total: u64) -> bool {
    used > total / MOST_OF_MEMORY
}

/// What the hand found at a page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Found {
    /// Not in memory, or being filled or taken already: passed.
    Absent,
    /// Used since the hand last came by: its accessed bits cleared, and
    /// the page kept for another turn.
    Used,
    /// Not used since: taken.
    Taken,
    /// Could not be taken for its pager's full channel: the rest of the
    /// object is left for this sweep, its hand past the page.
    Full,
}

/// The objects the hand goes round, as reclaim sees them for one sweep.
pub trait Ring {
    /// How many objects (the ring's slots).
    fn objects(&self) -> usize;
    /// Object `i`'s pages, if the hand is to look at them in this sweep;
    /// 0 for one it passes over whole (another sweep's kind, held, its
    /// pager gone, or its pager's channel full since a look in this
    /// sweep) - its own hand is then left where it is.
    fn pages(&self, i: usize) -> u64;
    /// Object `i`'s own hand: the next of its pages to look at.
    fn hand(&self, i: usize) -> u64;
    fn set_hand(&mut self, i: usize, page: u64);
    /// Page `page` of object `i` looked at, and taken if not used since
    /// the last look. The accessed bits its look clears count from when
    /// every CPU has forgotten the entries - at the latest when the hand
    /// next passes the ring's end (`round`), before it comes back to the
    /// page.
    fn look(&mut self, i: usize, page: u64) -> Found;
    /// The first page of object `i` from `from` (before `to`) that is in
    /// memory, or `to`: the pages between are passed over without a look
    /// (reclaim.rs reads many under one lock).
    fn next(&mut self, _i: usize, from: u64, _to: u64) -> u64 {
        from
    }
    /// The hand went past the ring's end, from its last object to its
    /// first. Between two looks at a page the hand goes once round, so
    /// it passes the end once in between: the accessed bits cleared
    /// before need every CPU to forget them only by now (reclaim.rs).
    fn round(&mut self) {}
}

/// What a sweep did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Swept {
    /// Pages taken.
    pub taken: usize,
    /// Whether a pager's full channel refused a page.
    pub full: bool,
    /// The object the hand is in now: where the next sweep starts.
    pub at: usize,
}

/// Pages looked at, at most, for each page a sweep wants: a reclaim
/// runs after every system call while memory is short, so what one may
/// cost is bounded by what it is asked for, not by the ring - the next
/// one goes on from where it stopped. Pages not in memory are passed
/// over without a look (`Ring::next`) and not counted. Only once it has
/// taken one: a sweep that has taken nothing goes on, round at most, so
/// that a reclaim gives nothing only when there is nothing to give (a
/// first touch calls reclaim stalled after a few such, `process.rs`).
pub const LOOKS_PER_PAGE: u64 = 8;
/// And at least this many, however few pages are wanted.
pub const LOOKS_MIN: u64 = 64;

/// Up to `want` pages taken, the hand starting in object `start` (taken
/// modulo the ring's length) at that object's own hand. Goes at most
/// once round: each object once, and the first again only up to where
/// the sweep began in it; and looks at `LOOKS_PER_PAGE` pages for each
/// page wanted at most (`LOOKS_MIN` at least).
pub fn sweep(ring: &mut impl Ring, start: usize, want: usize) -> Swept {
    let objects = ring.objects();
    let mut swept = Swept { taken: 0, full: false, at: if objects == 0 { 0 } else { start % objects } };
    // A start past the end (objects gone since): the hand went past it.
    if start >= objects && objects > 0 {
        ring.round();
    }
    if want == 0 || objects == 0 {
        return swept;
    }
    let budget = (want as u64).saturating_mul(LOOKS_PER_PAGE).max(LOOKS_MIN);
    // Where a turn begins in its first object: its hand, or its start if
    // the hand is past its end.
    fn first_hand_of(ring: &impl Ring, first: usize) -> u64 {
        match ring.hand(first) {
            hand if hand < ring.pages(first) => hand,
            _ => 0,
        }
    }
    let mut first = swept.at;
    let mut first_hand = first_hand_of(&*ring, first);
    let mut looked = 0u64;
    // Objects come to: once round, and the first again, up to its hand.
    let mut visited = 0usize;
    // A turn that found every page used took none (their bits cleared,
    // and forgotten at the list's end): a second turn then takes them,
    // as textbook CLOCK does - a reclaim that gives nothing while every
    // page could go would have a first touch call reclaim stalled.
    let mut used_seen = false;
    let mut second = false;
    loop {
        let i = swept.at;
        let pages = ring.pages(i);
        if pages > 0 {
            // An object's hand past its end: it was made shorter than
            // the hand thought (never, today: objects only grow), so
            // from its start.
            let mut page = ring.hand(i);
            if page >= pages {
                page = 0;
            }
            // Back in the first object, once round: only up to where
            // this sweep began in it.
            let again = visited == objects && i == first;
            let end = if again { first_hand.min(pages) } else { pages };
            let mut full_here = false;
            while page < end {
                if swept.taken >= want || (looked >= budget && swept.taken > 0) {
                    ring.set_hand(i, page);
                    return swept;
                }
                page = ring.next(i, page, end);
                if page >= end {
                    break;
                }
                looked += 1;
                match ring.look(i, page) {
                    Found::Absent => {}
                    Found::Used => used_seen = true,
                    Found::Taken => swept.taken += 1,
                    Found::Full => {
                        swept.full = true;
                        ring.set_hand(i, page + 1);
                        full_here = true;
                        break;
                    }
                }
                page += 1;
            }
            // Round this object: its hand back at its start for the
            // next turn, and the hand on to the next.
            if full_here {
            } else if again {
                // Where it began: the hand rests here - or, the turn
                // having taken nothing of used pages, goes round again.
                ring.set_hand(i, page.min(end));
                if second || swept.taken > 0 || swept.full || !used_seen {
                    return swept;
                }
                second = true;
                visited = 0;
                first = i;
                first_hand = first_hand_of(&*ring, first);
                continue;
            } else {
                ring.set_hand(i, 0);
            }
        }
        swept.at = (i + 1) % objects;
        if swept.at == 0 {
            ring.round();
        }
        visited += 1;
        if swept.taken >= want || (looked >= budget && swept.taken > 0) {
            return swept;
        }
        if visited > objects {
            if second || swept.taken > 0 || swept.full || !used_seen {
                return swept;
            }
            second = true;
            visited = 0;
            first = swept.at;
            first_hand = first_hand_of(&*ring, first);
        }
    }
}

/// Whether reclaim reads the accessed bits at all (reclaim-recency-1):
/// only where the hardware sets them for nothing - x86's A, AArch64's AF
/// with FEAT_HAFDBS, RISC-V's A with Svadu. Where every first use after
/// a clear is a fault the kernel takes (AArch64 without HAFDBS, RISC-V
/// without Svadu), the faults cost more than the second chances save:
/// on AArch64 under TCG swapcheck 160's median went from 21394 ticks to
/// 27120. There, and on the ports that read no bit, pages go in turn,
/// as before. Set once at boot, before the other CPUs start.
static RECENCY: AtomicBool = AtomicBool::new(false);

/// Sets `recency` (at boot); what the boot's log says of it.
pub fn set_recency(on: bool) -> &'static str {
    RECENCY.store(on, Ordering::Relaxed);
    recency_said(on)
}

/// Whether reclaim reads the accessed bits (`RECENCY`).
pub fn recency() -> bool {
    RECENCY.load(Ordering::Relaxed)
}

/// The boot's line for `set_recency`.
pub const fn recency_said(on: bool) -> &'static str {
    if on {
        "[memory] reclaim: recency on (hardware accessed bit): a page used since the hand last came by is kept"
    } else {
        "[memory] reclaim: recency off (no hardware accessed bit): pages go in turn"
    }
}

/// Whether a RISC-V hart sets A (and D) itself (`RECENCY`): it has
/// Svadu, and not Svade as well - with both, whether it does is
/// `menvcfg.ADUE`'s, which the kernel neither reads nor asks the
/// firmware to set, so it takes the faulting behaviour as the one there.
pub const fn riscv_hardware_accessed(svadu: bool, svade: bool) -> bool {
    svadu && !svade
}

/// Whether reclaim is held up by a full pager's channel (m5-swap-1),
/// after a reclaim that met a full channel (`full`) or not, gave all it
/// wanted (`met`) or not, and saw the swap hand pass the list's end
/// `rounds` times; `was` the answer before, `since` the hand's rounds
/// since a channel was last full. The new answer, and `since`.
///
/// A sweep looks at a few pages only, then stops (its budget): one that
/// did not come to the object whose channel is full has not seen it
/// read up. So held up stays until a reclaim gives all it wanted, or
/// the hand has passed the list's end twice with no channel full - by
/// then it came to that object again.
pub fn held_up(was: bool, since: u32, full: bool, met: bool, rounds: u32) -> (bool, u32) {
    if full {
        (!met, 0)
    } else if met {
        (false, since.saturating_add(rounds))
    } else {
        let since = since.saturating_add(rounds);
        (was && since < 2, since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// A page of the simulation.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Page {
        Out,
        /// In memory; whether used since the hand last cleared it.
        In { used: bool },
        /// Its pager's channel refuses it.
        Refused,
    }

    /// Objects of pages, a hand each, and what the kernel's side did.
    struct Sim {
        objects: Vec<Vec<Page>>,
        hands: Vec<u64>,
        skipped: Vec<bool>,
        looks: Vec<(usize, u64)>,
        /// A look that forgets to clear (the mutant "never clear").
        keep_bits: bool,
        /// Objects whose pages go in turn (`in_turn`): no second chance.
        in_turn: Vec<bool>,
        /// How many looks there had been at each `round`.
        rounds: Vec<usize>,
    }

    impl Sim {
        fn new(objects: Vec<Vec<Page>>) -> Sim {
            let n = objects.len();
            Sim { objects, hands: vec![0; n], skipped: vec![false; n], looks: Vec::new(), keep_bits: false, in_turn: vec![false; n], rounds: Vec::new() }
        }

        fn of(sizes: &[usize], page: Page) -> Sim {
            Sim::new(sizes.iter().map(|&n| vec![page; n]).collect())
        }

        fn touch(&mut self, i: usize, page: usize) {
            self.objects[i][page] = Page::In { used: true };
        }

        fn is_in(&self, i: usize, page: usize) -> bool {
            matches!(self.objects[i][page], Page::In { .. })
        }
    }

    impl Ring for Sim {
        fn objects(&self) -> usize {
            self.objects.len()
        }
        fn pages(&self, i: usize) -> u64 {
            if self.skipped[i] { 0 } else { self.objects[i].len() as u64 }
        }
        fn hand(&self, i: usize) -> u64 {
            self.hands[i]
        }
        fn set_hand(&mut self, i: usize, page: u64) {
            self.hands[i] = page;
        }
        fn round(&mut self) {
            self.rounds.push(self.looks.len());
        }
        // As reclaim's ring: pages not in memory passed over unlooked.
        fn next(&mut self, i: usize, from: u64, to: u64) -> u64 {
            (from..to).find(|&page| self.objects[i][page as usize] != Page::Out).unwrap_or(to)
        }
        fn look(&mut self, i: usize, page: u64) -> Found {
            self.looks.push((i, page));
            let keep = self.keep_bits;
            let in_turn = self.in_turn[i];
            let slot = &mut self.objects[i][page as usize];
            match *slot {
                Page::Out => Found::Absent,
                // As reclaim's ring: the object left for this sweep.
                Page::Refused => {
                    self.skipped[i] = true;
                    Found::Full
                }
                Page::In { used: true } if !in_turn => {
                    if !keep {
                        *slot = Page::In { used: false };
                    }
                    Found::Used
                }
                Page::In { .. } => {
                    *slot = Page::Out;
                    Found::Taken
                }
            }
        }
    }

    const IDLE: Page = Page::In { used: false };
    const USED: Page = Page::In { used: true };

    #[test]
    fn idle_pages_go_in_order_and_the_hand_stays_where_it_stopped() {
        let mut sim = Sim::of(&[4, 4], IDLE);
        let swept = sweep(&mut sim, 0, 3);
        assert_eq!(swept, Swept { taken: 3, full: false, at: 0 });
        assert_eq!(sim.looks, [(0, 0), (0, 1), (0, 2)]);
        assert_eq!(sim.hands, [3, 0]);
        // The next goes on from there, into the next object.
        let swept = sweep(&mut sim, swept.at, 3);
        assert_eq!(swept, Swept { taken: 3, full: false, at: 1 });
        assert_eq!(sim.looks[3..], [(0, 3), (1, 0), (1, 1)]);
        assert_eq!(sim.hands, [0, 2], "round object 0: its hand back at its start");
    }

    /// The second chance: a used page is kept, its bit cleared, and goes
    /// at the next turn only if not used again meanwhile.
    #[test]
    fn a_used_page_is_kept_once_and_goes_if_not_used_again() {
        let mut sim = Sim::new(vec![vec![USED, IDLE, USED, IDLE]]);
        let swept = sweep(&mut sim, 0, 4);
        assert_eq!(swept.taken, 2, "only the two not used");
        assert!(sim.is_in(0, 0) && sim.is_in(0, 2));
        assert_eq!(sim.objects[0][0], IDLE, "its bit cleared");
        // Page 2 is used again; page 0 is not.
        sim.touch(0, 2);
        let swept = sweep(&mut sim, swept.at, 4);
        assert_eq!(swept.taken, 1);
        assert!(!sim.is_in(0, 0), "not used since: taken");
        assert!(sim.is_in(0, 2), "used again: kept again");
    }

    /// Every page used: the first turn clears every bit and takes
    /// nothing; the same sweep goes round once more - its bits forgotten
    /// at the list's end between - and takes what it wants then, as
    /// textbook CLOCK does. A reclaim of all-hot pages still gives.
    #[test]
    fn all_pages_used_a_second_turn_takes_them() {
        let mut sim = Sim::of(&[3, 2], USED);
        sim.hands[0] = 1;
        let swept = sweep(&mut sim, 0, 2);
        assert_eq!(swept.taken, 2);
        assert_eq!(sim.looks[..5], [(0, 1), (0, 2), (1, 0), (1, 1), (0, 0)], "the first turn: every page once, round from where it was");
        assert_eq!(sim.looks[5..], [(0, 1), (0, 2)], "the second: from where the first began");
        assert!(sim.rounds.iter().any(|&at| at <= 5), "the list's end passed between the two looks at a page");
        // Wanting more than there is: two turns at most, then it ends.
        let mut sim = Sim::of(&[3, 2], USED);
        let swept = sweep(&mut sim, 0, 10);
        assert_eq!(swept.taken, 5);
        assert_eq!(sim.looks.len(), 10);
    }

    /// A turn that took a page, met a full channel, or found nothing
    /// used goes round once only.
    #[test]
    fn a_second_turn_only_when_the_first_found_only_used_pages() {
        let mut sim = Sim::new(vec![vec![USED, IDLE, USED]]);
        let swept = sweep(&mut sim, 0, 3);
        assert_eq!((swept.taken, sim.looks.len()), (1, 3));
        let mut sim = Sim::new(vec![vec![USED, Page::Refused], vec![USED]]);
        let swept = sweep(&mut sim, 0, 3);
        assert!(swept.full);
        assert_eq!((swept.taken, sim.looks.len()), (0, 3));
        let mut sim = Sim::of(&[3], Page::Out);
        assert_eq!(sweep(&mut sim, 0, 3).taken, 0);
        assert!(sim.looks.is_empty());
    }

    /// The first object's hand past its end (made shorter): the sweep
    /// starts it from its start, and so, back at it once round, has
    /// nothing more to look at there - no page is looked at twice in a
    /// turn.
    #[test]
    fn a_hand_past_its_objects_end_starts_it_from_its_start_once() {
        let mut sim = Sim::of(&[3], IDLE);
        sim.hands[0] = 5;
        sim.objects[0][2] = USED;
        let swept = sweep(&mut sim, 0, 3);
        assert_eq!(swept.taken, 2);
        assert_eq!(sim.looks, [(0, 0), (0, 1), (0, 2)]);
        assert_eq!(sim.hands[0], 0);
    }

    /// RISC-V: recency only where the hart updates A itself.
    #[test]
    fn a_riscv_hart_sets_a_itself_only_with_svadu_alone() {
        assert!(riscv_hardware_accessed(true, false));
        assert!(!riscv_hardware_accessed(true, true));
        assert!(!riscv_hardware_accessed(false, false));
        assert!(!riscv_hardware_accessed(false, true));
    }

    #[test]
    fn recency_is_off_until_set_and_said_either_way() {
        assert!(recency_said(true).contains("recency on") && recency_said(false).contains("recency off"));
        assert_eq!(set_recency(true), recency_said(true));
        assert!(recency());
        assert_eq!(set_recency(false), recency_said(false));
        assert!(!recency());
    }

    /// Held up stays over sweeps that did not come to the full object,
    /// until the hand passed the list's end twice, or a reclaim met its
    /// want.
    #[test]
    fn held_up_lasts_until_the_hand_has_been_round_again() {
        assert_eq!(held_up(false, 7, true, false, 0), (true, 0));
        assert_eq!(held_up(false, 7, true, true, 0), (false, 0));
        // Short, no channel full: still held up within the turn.
        assert_eq!(held_up(true, 0, false, false, 0), (true, 0));
        assert_eq!(held_up(true, 0, false, false, 1), (true, 1));
        assert_eq!(held_up(true, 1, false, false, 1), (false, 2));
        assert_eq!(held_up(true, 0, false, false, 2), (false, 2));
        // Never held up from nothing.
        assert_eq!(held_up(false, 0, false, false, 0), (false, 0));
        // A reclaim that gave all it wanted ends it.
        assert_eq!(held_up(true, 0, false, true, 0), (false, 0));
    }

    /// The mutant "never clear": with the bits never cleared, a used page
    /// would never go - a sweep over used pages takes nothing, ever,
    /// its second turn included.
    #[test]
    fn never_clearing_the_bit_takes_nothing() {
        let mut sim = Sim::of(&[4], USED);
        sim.keep_bits = true;
        for _ in 0..3 {
            assert_eq!(sweep(&mut sim, 0, 4).taken, 0);
        }
    }

    #[test]
    fn a_full_channel_leaves_its_object_and_the_sweep_goes_on() {
        let mut sim = Sim::new(vec![vec![IDLE, Page::Refused, IDLE], vec![IDLE, IDLE]]);
        let swept = sweep(&mut sim, 0, 3);
        assert_eq!(swept, Swept { taken: 3, full: true, at: 0 });
        assert_eq!(sim.looks, [(0, 0), (0, 1), (1, 0), (1, 1)], "the other object's pages taken");
        assert_eq!(sim.hands[0], 2, "the refused page left for the next round");
        // The pager read its channel: the page goes at the next round.
        sim.objects[0][1] = IDLE;
        sim.skipped[0] = false;
        let swept = sweep(&mut sim, swept.at, 3);
        assert_eq!(sim.looks[4..], [(0, 2), (0, 1)], "pages not in memory passed over unlooked");
        assert_eq!(swept, Swept { taken: 2, full: false, at: 0 });
    }

    /// Every object refusing: the sweep still ends, a look at each.
    #[test]
    fn every_channel_full_ends_the_sweep() {
        let mut sim = Sim::new(vec![vec![Page::Refused; 3], vec![Page::Refused; 2]]);
        let swept = sweep(&mut sim, 0, 4);
        assert_eq!(swept.taken, 0);
        assert!(swept.full);
        assert_eq!(sim.looks, [(0, 0), (1, 0)]);
    }

    /// A big object refusing beside a small one: the small one is gone
    /// round once, not again and again for the big one's pages.
    #[test]
    fn a_big_full_object_does_not_send_the_hand_round_a_small_one_again() {
        let mut sim = Sim::new(vec![vec![Page::Refused; 40], vec![USED, IDLE]]);
        let swept = sweep(&mut sim, 0, 100);
        assert_eq!(swept.taken, 1, "the idle page; the used one keeps its chance");
        assert_eq!(sim.looks, [(0, 0), (1, 0), (1, 1)]);
    }

    /// An object passed over in this sweep (pages 0) keeps its own hand,
    /// and costs no look.
    #[test]
    fn an_object_passed_over_keeps_its_hand() {
        let mut sim = Sim::of(&[2, 3, 2], IDLE);
        sim.skipped[1] = true;
        sim.hands[1] = 2;
        let swept = sweep(&mut sim, 0, 4);
        assert_eq!(swept.taken, 4);
        assert_eq!(sim.looks, [(0, 0), (0, 1), (2, 0), (2, 1)]);
        assert_eq!(sim.hands[1], 2);
        assert_eq!(swept.at, 0, "round to the start: the hand is in object 0 again");
    }

    #[test]
    fn nothing_to_do() {
        let mut sim = Sim::of(&[], IDLE);
        assert_eq!(sweep(&mut sim, 3, 5), Swept { taken: 0, full: false, at: 0 });
        let mut sim = Sim::of(&[0, 0], IDLE);
        assert_eq!(sweep(&mut sim, 1, 5).taken, 0);
        let mut sim = Sim::of(&[4], IDLE);
        assert_eq!(sweep(&mut sim, 0, 0).taken, 0);
        assert!(sim.looks.is_empty());
        // A start past the end, as a ring that shrank leaves it; and
        // round an object exactly, the hand is in the next.
        let mut sim = Sim::of(&[1, 1], IDLE);
        assert_eq!(sweep(&mut sim, 5, 1), Swept { taken: 1, full: false, at: 0 });
        assert_eq!(sim.looks, [(1, 0)]);
        let mut sim = Sim::of(&[1, 1, 1], IDLE);
        assert_eq!(sweep(&mut sim, 4, 1).taken, 1);
        assert_eq!(sim.looks, [(1, 0)], "round the ring, not stopped at its end");
        // An object's hand past its end: from its start.
        let mut sim = Sim::of(&[2], IDLE);
        sim.hands[0] = 9;
        sweep(&mut sim, 0, 1);
        assert_eq!(sim.looks, [(0, 0)]);
    }

    /// What init-watchdog-1 saw, in small: services' pages made first,
    /// each used now and then, and a program streaming through more
    /// memory than there is. With the hand going round and the second
    /// chance, the services keep the pages they use; the streamer's,
    /// written once and not used again until much later, are what go.
    /// The old way - each reclaim from the first object, no bits -
    /// takes the services' pages over and over. (Counted once the
    /// stream has gone round memory a few times: at the first shortage
    /// every page's bit is set, the first turn clears them all and
    /// takes none, and the next follows at once - the one time a page
    /// used now and then can go.)
    #[test]
    fn services_used_now_and_then_keep_their_pages_while_a_program_streams() {
        const SERVICES: usize = 8;
        const SERVICE_PAGES: usize = 16;
        const STREAM: usize = 4000;
        const MEMORY: usize = 600;
        const WARM: usize = 1000;
        fn run(recency: bool) -> usize {
            let mut objects: Vec<Vec<Page>> = (0..SERVICES).map(|_| vec![USED; SERVICE_PAGES]).collect();
            objects.push(vec![Page::Out; STREAM]);
            let mut sim = Sim::new(objects);
            let mut at = 0;
            let mut refaults = 0;
            let mut resident = SERVICES * SERVICE_PAGES;
            for written in 0..STREAM {
                // Every 50 pages written, each service answers a request
                // using a quarter of its pages; one taken comes back in.
                if written % 50 == 0 {
                    for s in 0..SERVICES {
                        for p in 0..SERVICE_PAGES / 4 {
                            if !sim.is_in(s, p) {
                                refaults += usize::from(written >= WARM);
                                resident += 1;
                            }
                            sim.touch(s, p);
                        }
                    }
                }
                sim.objects[SERVICES][written] = USED;
                resident += 1;
                while resident > MEMORY {
                    let swept = if recency {
                        sweep(&mut sim, at, 8)
                    } else {
                        // No bits: every page counts as unused, and each
                        // reclaim starts at the first object (each
                        // object's own hand kept, as it was).
                        for object in sim.objects.iter_mut() {
                            for page in object.iter_mut() {
                                if *page == USED {
                                    *page = IDLE;
                                }
                            }
                        }
                        sweep(&mut sim, 0, 8)
                    };
                    at = swept.at;
                    resident -= swept.taken;
                }
            }
            refaults
        }
        let with = run(true);
        let without = run(false);
        assert!(with * 10 < without, "the services' pages taken back in: {with} with recency, {without} without");
        assert_eq!(with, 0, "the pages used every turn are never taken");
    }

    #[test]
    fn a_program_holding_more_than_a_quarter_of_memory_goes_in_turn() {
        assert!(!in_turn(0, 1000));
        assert!(!in_turn(250, 1000));
        assert!(in_turn(251, 1000));
        assert!(!in_turn(0, 0));
    }

    /// A program holding most of memory, its pages in turn: each taken
    /// as the hand comes to it, used or not, its bits left as they are -
    /// and the services' pages beside it keep their second chance.
    #[test]
    fn pages_in_turn_go_used_or_not_and_the_others_keep_their_chance() {
        let mut sim = Sim::new(vec![vec![USED, IDLE, USED], vec![USED, USED, IDLE, USED]]);
        sim.in_turn[1] = true;
        let swept = sweep(&mut sim, 0, 10);
        assert_eq!(swept.taken, 5, "the first object's idle page and all four of the second's");
        assert_eq!(sim.objects[0], [IDLE, Page::Out, IDLE], "the used ones kept, their bits cleared");
        assert_eq!(sim.objects[1], [Page::Out; 4]);
    }

    /// The services and a streaming program in small, its pages in turn
    /// as `in_turn` has them: the services still keep the pages they
    /// use, as with every page given a second chance.
    #[test]
    fn services_keep_their_pages_beside_a_program_whose_pages_go_in_turn() {
        const SERVICES: usize = 8;
        const SERVICE_PAGES: usize = 16;
        const STREAM: usize = 4000;
        const MEMORY: usize = 600;
        const WARM: usize = 1000;
        let mut objects: Vec<Vec<Page>> = (0..SERVICES).map(|_| vec![USED; SERVICE_PAGES]).collect();
        objects.push(vec![Page::Out; STREAM]);
        let mut sim = Sim::new(objects);
        sim.in_turn[SERVICES] = true;
        let (mut at, mut resident, mut back) = (0, SERVICES * SERVICE_PAGES, 0);
        for written in 0..STREAM {
            if written % 50 == 0 {
                for s in 0..SERVICES {
                    for p in 0..SERVICE_PAGES / 4 {
                        if !sim.is_in(s, p) {
                            back += usize::from(written >= WARM);
                            resident += 1;
                        }
                        sim.touch(s, p);
                    }
                }
            }
            sim.objects[SERVICES][written] = USED;
            resident += 1;
            while resident > MEMORY {
                let swept = sweep(&mut sim, at, 8);
                at = swept.at;
                resident -= swept.taken;
            }
        }
        assert_eq!(back, 0, "a service's page used every turn was taken");
    }

    /// Between any two looks at a page the hand passes the ring's end
    /// (`round`), where reclaim makes every CPU forget the bits it
    /// cleared: sweeps of every size, from wherever the last stopped,
    /// pages used again and again, one taken now and then.
    #[test]
    fn a_round_comes_between_two_looks_at_a_page() {
        let mut sim = Sim::of(&[5, 1, 7, 3], USED);
        let mut at = 0;
        for step in 0..400usize {
            let swept = sweep(&mut sim, at, 1 + step % 9);
            at = swept.at;
            for (i, object) in sim.objects.iter_mut().enumerate() {
                for (n, page) in object.iter_mut().enumerate() {
                    if (i + n + step) % 3 != 0 {
                        *page = USED;
                    }
                }
            }
        }
        let mut last = std::collections::BTreeMap::new();
        for (index, look) in sim.looks.iter().enumerate() {
            if let Some(before) = last.insert(*look, index) {
                assert!(sim.rounds.iter().any(|&r| before < r && r <= index), "{look:?} looked at {before} and {index} with no round between");
            }
        }
        assert!(sim.rounds.len() > 10);
        // A start past the end, objects gone since: the hand passed it.
        let mut sim = Sim::of(&[2, 2], IDLE);
        sweep(&mut sim, 3, 1);
        assert_eq!(sim.rounds, [0]);
    }

    /// A sweep's cost is bounded by what it is asked for: eight looks for
    /// each page wanted (sixty-four at least), the next sweep going on
    /// from there; pages not in memory cost no look.
    #[test]
    fn a_sweep_looks_at_a_few_pages_for_each_page_wanted() {
        let mut sim = Sim::new(vec![[vec![IDLE], vec![USED; 300]].concat()]);
        let swept = sweep(&mut sim, 0, 2);
        assert_eq!((swept.taken, sim.looks.len()), (1, LOOKS_MIN as usize));
        assert_eq!(sim.hands[0], LOOKS_MIN);
        // One that has taken nothing yet goes on past it - round at most,
        // as before the budget: a reclaim that gives nothing would have
        // a first touch call reclaim stalled while pages are still there
        // to take once their bits are cleared.
        let swept = sweep(&mut sim, swept.at, 1);
        assert_eq!(swept.taken, 1);
        assert_eq!(sim.looks[LOOKS_MIN as usize], (0, LOOKS_MIN), "on from where the last stopped");
        assert_eq!(sim.looks.len(), LOOKS_MIN as usize + (301 - LOOKS_MIN as usize) + 1);
        assert_eq!(*sim.looks.last().unwrap(), (0, 1));
        // Pages not in memory: passed over, no look.
        let mut sim = Sim::new(vec![[vec![Page::Out; 1000], vec![IDLE]].concat()]);
        assert_eq!(sweep(&mut sim, 0, 1).taken, 1);
        assert_eq!(sim.looks, [(0, 1000)]);
    }
}
