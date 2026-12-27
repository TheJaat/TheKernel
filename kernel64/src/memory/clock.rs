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

/// Up to `want` pages taken, the hand starting in object `start` (taken
/// modulo the ring's length) at that object's own hand. Looks at most
/// once at every page that the ring holds at the start.
pub fn sweep(ring: &mut impl Ring, start: usize, want: usize) -> Swept {
    let objects = ring.objects();
    let mut swept = Swept { taken: 0, full: false, at: if objects == 0 { 0 } else { start % objects } };
    // A start past the end (objects gone since): the hand went past it.
    if start >= objects && objects > 0 {
        ring.round();
    }
    let budget: u64 = (0..objects).map(|i| ring.pages(i)).fold(0, u64::saturating_add);
    if want == 0 || budget == 0 {
        return swept;
    }
    let mut looked = 0u64;
    // Objects come to: once round, and the first again, up to its hand.
    // The budget alone ends no sweep in which objects left for it (a
    // full channel) take their pages out of the count.
    let mut visited = 0usize;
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
            let mut round = true;
            while page < pages {
                if swept.taken >= want || looked >= budget {
                    ring.set_hand(i, page);
                    return swept;
                }
                looked += 1;
                match ring.look(i, page) {
                    Found::Absent | Found::Used => {}
                    Found::Taken => swept.taken += 1,
                    Found::Full => {
                        swept.full = true;
                        ring.set_hand(i, page + 1);
                        round = false;
                        break;
                    }
                }
                page += 1;
            }
            // Round this object: its hand back at its start for the
            // next turn, and the hand on to the next.
            if round {
                ring.set_hand(i, 0);
            }
        }
        swept.at = (i + 1) % objects;
        if swept.at == 0 {
            ring.round();
        }
        visited += 1;
        if swept.taken >= want || looked >= budget || visited > objects {
            return swept;
        }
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

    /// A sweep looks at each page at most once: when every page was used
    /// it takes none, and the next one takes those not used since.
    #[test]
    fn one_turn_at_most_then_the_next_reclaim_takes() {
        let mut sim = Sim::of(&[3, 2], USED);
        sim.hands[0] = 1;
        let swept = sweep(&mut sim, 0, 10);
        assert_eq!(swept.taken, 0);
        assert_eq!(sim.looks, [(0, 1), (0, 2), (1, 0), (1, 1), (0, 0)], "every page once, round from where it was");
        assert_eq!(swept.at, 0);
        assert_eq!(sim.hands[0], 1, "it ends where it began");
        let swept = sweep(&mut sim, swept.at, 10);
        assert_eq!(swept.taken, 5, "not used since: all taken");
    }

    /// The mutant "never clear": with the bits never cleared, a used page
    /// would never go - a sweep over used pages takes nothing, ever.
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
        assert_eq!(sim.looks[4..], [(0, 2), (1, 0), (1, 1), (0, 0), (0, 1)]);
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
        assert_eq!(sweep(&mut sim, 1, 5), Swept { taken: 0, full: false, at: 1 });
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
}
