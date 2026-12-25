//! A paged memory object's pages (K88), and the shared zero page for the
//! pages of a ZERO object never written (K92, k92-objects-1).
//!
//! The states and the decisions a touch makes under the object's pages
//! lock live here, in the library, so that the host tests below can play
//! every order of touches, fills, evictions and discards against them;
//! `memory_object.rs` and `process.rs` in the kernel hold the lock and do
//! what is decided (map, unmap, tell the CPUs).
//!
//! **The zero page in an object (k92-objects-1).** A read of a ZERO
//! object's page that is Fresh (never written, or discarded) maps the
//! machine's one frame of zeros, read-only and not owned, and the page
//! stays Fresh: no frame taken, nothing charged - as reserved memory's
//! read has done since entry 273. The first write that is the object's
//! (a writable shared mapping's, or the kernel's into one) takes a frame
//! of its own; and since other mappings - other processes' - may still
//! show the zero page for that page, they must lose it before anyone
//! can see the new frame, or a reader would go on reading zeros where a
//! writer wrote (a shared object no longer shared).
//!
//! The order is eviction's (evict-race-1), with one more state:
//!
//! 1. under the lock, Fresh -> **Filling(frame)** (`begin_fill`), if any
//!    zero entry was ever made for this object (`shown`); else straight
//!    to Present - no mapping can hold the zero page for it;
//! 2. the object's mappings looked at *after* that change, and in each,
//!    an entry naming the zero frame (and not a private copy, OWNED)
//!    taken out, every CPU of that process told (`takes_out`);
//! 3. under the lock, Filling -> Present (`end_fill`), waiters woken.
//!
//! While Filling nobody maps the page: a touch waits (`waited`), as for
//! an eviction. A mapping that made a zero entry made it while the page
//! was Fresh, under the lock, after its mapping was noted - so the look
//! in step 2, after step 1, finds it. Nothing maps the zero page once
//! the page is not Fresh.
//!
//! Filling is what the design (k92-objects-design-1) did not have: it
//! made the page Present at step 1. Then reclaim, which takes only
//! Present pages, could evict the page between steps 1 and 2 - its
//! frame stored, the page Missing - and a toucher could bring it back
//! and write it, while the zero entries step 2 had not reached yet still
//! showed zeros to their processes, with no fault to correct them: the
//! silent loss the design itself named as the risk. The host test
//! `an_eviction_cannot_come_between_the_fill_and_the_zero_pages_going`
//! is that order.

use alloc::vec::Vec;
use core::ops::{Deref, DerefMut};

use super::addr::PhysAddr;

/// A page of a paged object (K88).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    /// Not there, and never sent to the pager (a ZERO object's, K208):
    /// zero-filled by the kernel at its first write - or, read first,
    /// shown as the shared zero page until then (K92).
    Fresh,
    /// Not there; the pager not asked yet.
    Missing,
    /// Not there; the pager asked.
    Asked,
    /// Not there; the pager answered, but the page would have taken the
    /// object's maker past its limit (supply-limit-1). The toucher
    /// waiting for it is ended "out of memory", as at a first touch of
    /// reserved memory, and the page is Missing again.
    Refused,
    /// Not there; the pager answered that it cannot be had (K294: a
    /// MEMORY_SUPPLY of no page - swapd's copy unreadable, its file
    /// gone). The toucher waiting for it is ended "a page lost", not left
    /// waiting for good, and the page is Missing again (`take_loss`):
    /// asked for at the next touch. If that toucher was ended first, by
    /// something else, the page stays Lost and the next toucher is ended
    /// at once, unasked - the loss is lasting, as swapd says it is.
    Lost,
    /// There.
    Present(PhysAddr),
    /// Being taken out of every mapping and given back (K89, E5): wait.
    Evicting(PhysAddr),
    /// A Fresh page's first write (K92): its frame, zeroed and charged,
    /// not shown to anyone until the zero page is out of every mapping
    /// of the page (the module's step 2): wait.
    Filling(PhysAddr),
}

impl Page {
    /// The frame it holds - its own, charged to the object's maker:
    /// Present, Evicting or Filling. What the object gives back when it
    /// goes.
    pub fn frame(self) -> Option<PhysAddr> {
        match self {
            Page::Present(frame) | Page::Evicting(frame) | Page::Filling(frame) => Some(frame),
            _ => None,
        }
    }

    /// Whether a toucher waits for it to change: the pager asked, or the
    /// page on its way out or in.
    pub fn waited(self) -> bool {
        matches!(self, Page::Asked | Page::Evicting(_) | Page::Filling(_))
    }
}

/// A mapping's page-table entry for the page, as the toucher finds it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    /// None.
    Empty,
    /// The shared zero page.
    Zero,
    /// Any other frame: the page's own, or a private copy (K201).
    Other,
}

impl Entry {
    /// The entry for `found` (the frame an entry names, if any).
    pub fn of(found: Option<PhysAddr>, zero: PhysAddr) -> Entry {
        match found {
            None => Entry::Empty,
            Some(frame) if frame == zero => Entry::Zero,
            Some(_) => Entry::Other,
        }
    }
}

/// What a touch does, decided under the pages lock (`Pages::touch`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Touch {
    /// Map the page's frame where there was nothing.
    Map(PhysAddr),
    /// The zero page's entry replaced by the page's frame, and every CPU
    /// of the process told. Not met while the order above holds (the
    /// zero page leaves every mapping before the page is Present): a
    /// guard, so that a mapping missed would be corrected at its next
    /// write fault rather than fault for ever.
    Replace(PhysAddr),
    /// Map the zero page, read-only and not owned: a read of a ZERO
    /// object's page never written (K92).
    MapZero,
    /// The entry is right already: run the instruction again.
    Done,
    /// Not decided here: the fill, the pager, or a wait - the fault's
    /// loop, after the lock.
    Later,
}

/// What `begin_fill` did with the frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fill {
    /// The page is Present with it now: no zero entry can exist.
    Taken,
    /// The page is Filling with it: the zero page must leave every
    /// mapping of the page, then `end_fill`.
    TakeOut,
    /// The page was not Fresh (another toucher filled it, or a discard
    /// or the pager got there): the frame is not used, and goes back.
    NotFresh,
}

/// A paged object's pages, and whether the zero page was ever shown for
/// one of them. A slice of pages to everything else (`Deref`).
pub struct Pages {
    list: Vec<Page>,
    /// A ZERO object's (K208): Fresh pages are its own to fill.
    zero: bool,
    /// Whether a touch ever mapped the zero page for a page of this
    /// object (K92). Until one does, a first write needs no look at the
    /// mappings - the common case, a heap written before it is read,
    /// pays nothing for K92. Set and read under the pages lock; never
    /// cleared (a zero entry may outlive any count of them).
    shown: bool,
}

impl Pages {
    /// `count` pages, Fresh in a ZERO object, Missing in any other. None
    /// if the list has no room.
    pub fn new(count: u64, zero: bool) -> Option<Pages> {
        let mut list = Vec::new();
        list.try_reserve_exact(count as usize).ok()?;
        list.resize(count as usize, if zero { Page::Fresh } else { Page::Missing });
        Some(Pages { list, zero, shown: false })
    }

    /// Whether the zero page was ever mapped for one of its pages.
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// A touch of page `n` (a number from a faulting address, which the
    /// program chose: masked, K278) by a mapping whose entry for it is
    /// `entry`; `writes`: a write that is the object's - from a writable
    /// shared mapping. A private mapping's write is not (K201): it
    /// reads the object, and its copy is made from what it read - the
    /// zero page's zeros, for a Fresh page.
    pub fn touch(&mut self, n: u64, writes: bool, entry: Entry) -> Touch {
        let Some(&page) = crate::nospec::get(&self.list, n as usize) else { return Touch::Later };
        match page {
            Page::Present(frame) => match entry {
                Entry::Empty => Touch::Map(frame),
                Entry::Zero => Touch::Replace(frame),
                Entry::Other => Touch::Done,
            },
            // A read of a page never written: the zero page, and the page
            // stays Fresh - no frame, no charge (K92).
            Page::Fresh if self.zero && !writes => match entry {
                Entry::Empty => {
                    self.shown = true;
                    Touch::MapZero
                }
                // The zero page there already (another thread's read), or
                // a private copy of it.
                Entry::Zero | Entry::Other => Touch::Done,
            },
            _ => Touch::Later,
        }
    }

    /// The first write's change (the module's step 1): page `n`, if
    /// Fresh, takes `frame` - zeroed and charged by the caller.
    pub fn begin_fill(&mut self, n: u64, frame: PhysAddr) -> Fill {
        let shown = self.shown;
        match crate::nospec::get_mut(&mut self.list, n as usize) {
            Some(slot) if *slot == Page::Fresh => {
                if shown {
                    *slot = Page::Filling(frame);
                    Fill::TakeOut
                } else {
                    *slot = Page::Present(frame);
                    Fill::Taken
                }
            }
            _ => Fill::NotFresh,
        }
    }

    /// Its pager gone (K88, k88-restart-1): every page asked of it
    /// Missing again - asked of the next pager, attached in its place, or
    /// found unanswerable once none comes (`orphan_deadline`). A page
    /// asked of a pager that is gone would otherwise be waited for for
    /// ever: nobody is left to answer it. How many were asked.
    pub fn forget_asked(&mut self) -> usize {
        let mut asked = 0;
        for page in self.list.iter_mut().filter(|page| **page == Page::Asked) {
            *page = Page::Missing;
            asked += 1;
        }
        asked
    }

    /// Ends a fill (step 3): page `n` Present, if it was Filling. Only
    /// its filler calls this, once every mapping has lost the zero page.
    pub fn end_fill(&mut self, n: u64) -> bool {
        match crate::nospec::get_mut(&mut self.list, n as usize) {
            Some(slot) => match *slot {
                Page::Filling(frame) => {
                    *slot = Page::Present(frame);
                    true
                }
                _ => false,
            },
            None => false,
        }
    }
}

impl Deref for Pages {
    type Target = [Page];
    fn deref(&self) -> &[Page] {
        &self.list
    }
}

impl DerefMut for Pages {
    fn deref_mut(&mut self) -> &mut [Page] {
        &mut self.list
    }
}

/// Whether a fill's step 2 takes an entry out: it names the zero page,
/// and is not a private copy (OWNED, the process's own). Only those: an
/// entry naming any other frame is right already - it was made for the
/// page's frame after the fill, or it is a private copy.
pub fn takes_out(found: PhysAddr, owned: bool, zero: PhysAddr) -> bool {
    found == zero && !owned
}

/// A paged object's pager is there (k88-restart-1): `Paged::orphaned`'s
/// value then.
pub const HAS_PAGER: u64 = 0;
/// Its pager gone and no other to come (MEMORY_ATTACH with no channel):
/// `Paged::orphaned`'s value then. The deadline below is then long past.
pub const NO_PAGER_TO_COME: u64 = u64::MAX;

/// `Paged::orphaned`'s value for a pager found gone at `now`: never one
/// of the two above (a clock read 0 at boot, say).
pub fn orphaned_at(now: u64) -> u64 {
    now.clamp(HAS_PAGER + 1, NO_PAGER_TO_COME - 1)
}

/// Until when a toucher of a paged object waits for a new pager, its
/// pager gone since `orphaned` (nanoseconds of the clock; HAS_PAGER: it
/// has one), the wait `patience` long (abi::pager::ORPHAN_WAIT_NS). None
/// while it has a pager. Past the deadline, a touch of a page not there
/// fails at once (SIGBUS; EFAULT for a system call).
pub fn orphan_deadline(orphaned: u64, patience: u64) -> Option<u64> {
    match orphaned {
        HAS_PAGER => None,
        NO_PAGER_TO_COME => Some(0),
        since => Some(since.saturating_add(patience)),
    }
}

#[cfg(test)]
mod orphan_tests {
    use super::*;

    #[test]
    fn a_pager_gone_makes_every_page_asked_of_it_missing_again() {
        let mut pages = Pages::new(6, false).unwrap();
        pages[1] = Page::Asked;
        pages[2] = Page::Present(PhysAddr::new(0x5000));
        pages[3] = Page::Asked;
        pages[4] = Page::Lost;
        pages[5] = Page::Evicting(PhysAddr::new(0x6000));
        assert_eq!(pages.forget_asked(), 2);
        assert_eq!(
            &pages[..],
            &[Page::Missing, Page::Missing, Page::Present(PhysAddr::new(0x5000)), Page::Missing, Page::Lost, Page::Evicting(PhysAddr::new(0x6000))],
            "only Asked pages change: what is there stays there"
        );
        assert_eq!(pages.forget_asked(), 0, "twice is nothing more");
        assert!(!pages.iter().any(|page| page.waited() && *page == Page::Asked));
    }

    #[test]
    fn a_toucher_waits_for_a_new_pager_only_so_long() {
        assert_eq!(orphan_deadline(HAS_PAGER, 20), None, "a pager there: no deadline");
        assert_eq!(orphan_deadline(1000, 20), Some(1020));
        assert_eq!(orphan_deadline(u64::MAX - 5, 20), Some(u64::MAX), "never wraps to the past");
        // Given up (MEMORY_ATTACH of no channel): past at any time - the
        // wait is over at once.
        assert_eq!(orphan_deadline(NO_PAGER_TO_COME, 20), Some(0));
        // A pager found gone at the clock's first moments is gone, not
        // there; and never "none to come" by its time alone.
        assert_eq!(orphan_deadline(orphaned_at(0), 20), Some(21));
        assert_eq!(orphaned_at(5), 5);
        assert_eq!(orphan_deadline(orphaned_at(u64::MAX), 20), Some(u64::MAX));
    }
}

#[cfg(test)]
mod tests {
    //! A model of one ZERO object, its mappings in several processes, the
    //! frames and the two accounts, driven only through the decisions
    //! above - as `process.rs` drives them (`paged_fault`, `fill_zero`'s
    //! three steps, `unmap_paged`, reclaim's and MEMORY_DISCARD's
    //! eviction order). Every step is followed by the checks of
    //! `Machine::check`: the zero page never writable and never written,
    //! every mapping reading what the object holds, every frame counted
    //! once.

    use super::*;
    use std::collections::{HashMap, HashSet};

    const ZERO: PhysAddr = PhysAddr::new(0x1000);

    #[derive(Clone, Copy, Debug)]
    struct Pte {
        frame: PhysAddr,
        writable: bool,
        owned: bool,
    }

    struct Mapping {
        entries: HashMap<u64, Pte>,
        writable: bool,
        private: bool,
        alive: bool,
        /// Private copies charged to this mapping's process.
        own_charged: u64,
    }

    struct Machine {
        pages: Pages,
        maps: Vec<Mapping>,
        /// One byte stands for a frame's bytes.
        memory: HashMap<PhysAddr, u8>,
        next: u64,
        allocated: HashSet<PhysAddr>,
        /// The object maker's account.
        charged: u64,
        /// The pager's copies (a swap object's).
        swap: HashMap<u64, u8>,
        /// What the object's page holds: what every mapping that is not
        /// a private copy must read.
        truth: Vec<u8>,
        /// `Touch::Replace`s met: none while the order holds.
        replaced: u64,
    }

    impl Machine {
        fn new(pages: u64) -> Machine {
            let mut memory = HashMap::new();
            memory.insert(ZERO, 0);
            Machine {
                pages: Pages::new(pages, true).unwrap(),
                maps: Vec::new(),
                memory,
                next: 0x10_0000,
                allocated: HashSet::new(),
                charged: 0,
                swap: HashMap::new(),
                truth: vec![0; pages as usize],
                replaced: 0,
            }
        }

        fn allocate(&mut self, byte: u8) -> PhysAddr {
            let frame = PhysAddr::new(self.next);
            self.next += 0x1000;
            assert!(self.allocated.insert(frame));
            self.memory.insert(frame, byte);
            frame
        }

        fn free(&mut self, frame: PhysAddr) {
            assert_ne!(frame, ZERO, "the zero page given back");
            assert!(self.allocated.remove(&frame), "a frame given back twice, or never taken: {frame:?}");
            // Poisoned: a stale entry would read this, not the bytes.
            self.memory.insert(frame, 0xEE);
        }

        /// MEMORY_MAP: the pages there now mapped (`process::map_object`).
        fn map(&mut self, writable: bool, private: bool) -> usize {
            let mut entries = HashMap::new();
            for (n, page) in self.pages.iter().enumerate() {
                if let Page::Present(frame) = *page {
                    entries.insert(n as u64, Pte { frame, writable: writable && !private, owned: false });
                }
            }
            self.maps.push(Mapping { entries, writable, private, alive: true, own_charged: 0 });
            self.maps.len() - 1
        }

        /// The mapping gone: its private copies given back, nothing else.
        fn unmap(&mut self, m: usize) {
            let owned: Vec<PhysAddr> = self.maps[m].entries.values().filter(|pte| pte.owned).map(|pte| pte.frame).collect();
            for frame in owned {
                self.free(frame);
            }
            let mapping = &mut self.maps[m];
            mapping.entries.clear();
            mapping.alive = false;
            mapping.own_charged = 0;
        }

        /// `paged_fault`'s look under the lock, and what it then maps.
        fn touch(&mut self, m: usize, n: u64, writes: bool) -> Touch {
            let found = self.maps[m].entries.get(&n).map(|pte| pte.frame);
            let touch = self.pages.touch(n, writes, Entry::of(found, ZERO));
            let writable = self.maps[m].writable && !self.maps[m].private;
            match touch {
                Touch::Map(frame) => {
                    self.maps[m].entries.insert(n, Pte { frame, writable, owned: false });
                }
                Touch::Replace(frame) => {
                    self.replaced += 1;
                    self.maps[m].entries.insert(n, Pte { frame, writable, owned: false });
                }
                Touch::MapZero => {
                    self.maps[m].entries.insert(n, Pte { frame: ZERO, writable: false, owned: false });
                }
                Touch::Done | Touch::Later => {}
            }
            touch
        }

        /// A pager's answer to a page reclaim sent it (MEMORY_SUPPLY).
        fn swap_in(&mut self, n: u64) {
            if !matches!(self.pages[n as usize], Page::Missing | Page::Asked) {
                return;
            }
            let byte = self.swap[&n];
            let frame = self.allocate(byte);
            self.charged += 1;
            self.pages[n as usize] = Page::Present(frame);
        }

        /// A read by mapping `m`: what it reads, or None if it would wait.
        fn read(&mut self, m: usize, n: u64) -> Option<u8> {
            for _ in 0..8 {
                if let Some(pte) = self.maps[m].entries.get(&n) {
                    return Some(self.memory[&pte.frame]);
                }
                match self.touch(m, n, false) {
                    Touch::Later => match self.pages[n as usize] {
                        Page::Missing | Page::Asked => self.swap_in(n),
                        page if page.waited() => return None,
                        page => panic!("a read left at {page:?}"),
                    },
                    _ => {}
                }
            }
            panic!("a read of page {n} that never lands: it would fault for ever");
        }

        /// The first write's step 1 (`fill_zero`): the frame taken,
        /// zeroed and charged, then given to the page under the lock.
        fn fill_begin(&mut self, n: u64) -> Fill {
            let frame = self.allocate(0);
            self.charged += 1;
            let fill = self.pages.begin_fill(n, frame);
            if fill == Fill::NotFresh {
                self.free(frame);
                self.charged -= 1;
            }
            fill
        }

        /// Step 2: the zero page out of every mapping of page `n`, the
        /// mappings looked at now - after step 1.
        fn fill_take_out(&mut self, n: u64) {
            for mapping in self.maps.iter_mut().filter(|mapping| mapping.alive) {
                if let Some(pte) = mapping.entries.get(&n) {
                    if takes_out(pte.frame, pte.owned, ZERO) {
                        mapping.entries.remove(&n);
                    }
                }
            }
        }

        fn fill_end(&mut self, n: u64) {
            assert!(self.pages.end_fill(n));
        }

        /// A write of `byte` by mapping `m`: false if it would wait.
        fn write(&mut self, m: usize, n: u64, byte: u8) -> bool {
            let private = self.maps[m].private;
            assert!(self.maps[m].writable, "the model writes only through writable mappings");
            for _ in 0..8 {
                match self.maps[m].entries.get(&n).copied() {
                    Some(pte) if pte.writable => {
                        self.memory.insert(pte.frame, byte);
                        if !private {
                            self.truth[n as usize] = byte;
                        }
                        return true;
                    }
                    // A private mapping's write: a copy of what it reads
                    // (`copy_on_write`, `own_copy`), its process's own.
                    Some(pte) if private => {
                        let copy = self.allocate(self.memory[&pte.frame]);
                        self.maps[m].own_charged += 1;
                        self.maps[m].entries.insert(n, Pte { frame: copy, writable: true, owned: true });
                        continue;
                    }
                    None if private => {
                        self.touch(m, n, false);
                        if self.maps[m].entries.get(&n).is_none() {
                            match self.pages[n as usize] {
                                Page::Missing | Page::Asked => self.swap_in(n),
                                _ => return false,
                            }
                        }
                        continue;
                    }
                    _ => {}
                }
                match self.touch(m, n, true) {
                    Touch::Later => match self.pages[n as usize] {
                        Page::Fresh => match self.fill_begin(n) {
                            Fill::TakeOut => {
                                self.fill_take_out(n);
                                self.fill_end(n);
                            }
                            Fill::Taken | Fill::NotFresh => {}
                        },
                        Page::Missing | Page::Asked => self.swap_in(n),
                        page if page.waited() => return false,
                        page => panic!("a write left at {page:?}"),
                    },
                    _ => {}
                }
            }
            panic!("a write of page {n} that never lands: it would fault for ever");
        }

        /// Reclaim's eviction of page `n` (K89, E5): only a Present page;
        /// its frame out of every mapping, its bytes to the pager.
        fn evict(&mut self, n: u64) -> bool {
            let Page::Present(frame) = self.pages[n as usize] else { return false };
            self.pages[n as usize] = Page::Evicting(frame);
            for mapping in &mut self.maps {
                if mapping.entries.get(&n).is_some_and(|pte| pte.frame == frame && !pte.owned) {
                    mapping.entries.remove(&n);
                }
            }
            self.swap.insert(n, self.memory[&frame]);
            self.pages[n as usize] = Page::Missing;
            self.free(frame);
            self.charged -= 1;
            true
        }

        /// MEMORY_DISCARD of page `n` (`begin_discard`, `end_discard`):
        /// false if it would wait (Evicting or Filling).
        fn discard(&mut self, n: u64) -> bool {
            match self.pages[n as usize] {
                Page::Present(frame) => {
                    self.pages[n as usize] = Page::Evicting(frame);
                    for mapping in &mut self.maps {
                        if mapping.entries.get(&n).is_some_and(|pte| pte.frame == frame && !pte.owned) {
                            mapping.entries.remove(&n);
                        }
                    }
                    self.pages[n as usize] = Page::Fresh;
                    self.free(frame);
                    self.charged -= 1;
                }
                Page::Missing | Page::Asked | Page::Refused | Page::Lost => self.pages[n as usize] = Page::Fresh,
                Page::Fresh => {}
                Page::Evicting(_) | Page::Filling(_) => return false,
            }
            self.swap.remove(&n);
            self.truth[n as usize] = 0;
            true
        }

        /// Every rule, after every step.
        fn check(&self) {
            assert_eq!(self.memory[&ZERO], 0, "the zero page was written");
            let mut referenced = HashSet::new();
            for page in self.pages.iter() {
                if let Some(frame) = page.frame() {
                    assert!(referenced.insert(frame), "a frame in two pages: {frame:?}");
                }
            }
            assert_eq!(self.charged, referenced.len() as u64, "the maker charged {} for {} frames", self.charged, referenced.len());
            for (m, mapping) in self.maps.iter().enumerate() {
                let mut owned = 0;
                for (&n, pte) in &mapping.entries {
                    let page = self.pages[n as usize];
                    if pte.frame == ZERO {
                        assert!(!pte.writable, "mapping {m}: the zero page writable at page {n}");
                        assert!(!pte.owned, "mapping {m}: the zero page owned at page {n}");
                        assert!(matches!(page, Page::Fresh | Page::Filling(_)), "mapping {m}: the zero page shown for page {n}, which is {page:?}");
                    }
                    if pte.owned {
                        assert!(mapping.private, "mapping {m}: an owned frame in a shared mapping");
                        assert!(referenced.insert(pte.frame), "a private copy counted twice: {:?}", pte.frame);
                        owned += 1;
                        continue;
                    }
                    if pte.frame != ZERO {
                        assert_eq!(page, Page::Present(pte.frame), "mapping {m}: page {n} maps a frame not its own");
                    }
                    assert_eq!(self.memory[&pte.frame], self.truth[n as usize], "mapping {m} reads page {n} wrong ({page:?})");
                }
                assert_eq!(owned, mapping.own_charged, "mapping {m}: copies charged");
            }
            assert_eq!(referenced, self.allocated, "a frame taken that nobody holds, or held and not taken");
        }
    }

    #[test]
    fn a_read_of_an_untouched_page_maps_the_zero_page_uncharged() {
        let mut machine = Machine::new(4);
        let a = machine.map(true, false);
        for n in 0..4 {
            assert_eq!(machine.read(a, n), Some(0));
            machine.check();
        }
        assert!(machine.maps[a].entries.values().all(|pte| pte.frame == ZERO && !pte.writable && !pte.owned));
        assert_eq!(machine.charged, 0, "reads cost nothing");
        assert!(machine.allocated.is_empty(), "no frame taken");
        assert!(machine.pages.iter().all(|page| *page == Page::Fresh));
        assert!(machine.pages.shown());
        // The first write: one page, one frame, charged once.
        assert!(machine.write(a, 2, 7));
        machine.check();
        assert_eq!(machine.charged, 1);
        assert_eq!(machine.read(a, 2), Some(7));
        assert_eq!(machine.read(a, 1), Some(0));
    }

    #[test]
    fn the_first_write_takes_the_zero_page_out_of_every_mapping() {
        let mut machine = Machine::new(8);
        let a = machine.map(true, false);
        let b = machine.map(true, false);
        let reader = machine.map(false, false);
        let private = machine.map(false, true);
        for n in 0..8 {
            for m in [a, b, reader, private] {
                assert_eq!(machine.read(m, n), Some(0));
            }
        }
        machine.check();
        // B writes every page; everyone then reads B's bytes.
        for n in 0..8 {
            assert!(machine.write(b, n, 0x40 + n as u8));
            machine.check();
        }
        for n in 0..8 {
            for m in [a, b, reader, private] {
                assert_eq!(machine.read(m, n), Some(0x40 + n as u8), "mapping {m}, page {n}");
            }
        }
        // The other way round, after a discard made them Fresh again.
        for n in 0..8 {
            assert!(machine.discard(n));
            for m in [a, b, reader, private] {
                assert_eq!(machine.read(m, n), Some(0));
            }
            assert!(machine.write(a, n, 0x80 + n as u8));
            machine.check();
            for m in [a, b, reader, private] {
                assert_eq!(machine.read(m, n), Some(0x80 + n as u8));
            }
        }
        assert_eq!(machine.charged, 8);
        assert_eq!(machine.replaced, 0, "no mapping was left with the zero page for a page there");
    }

    #[test]
    fn a_write_first_object_never_looks_at_its_mappings() {
        let mut machine = Machine::new(4);
        let a = machine.map(true, false);
        for n in 0..4 {
            assert_eq!(machine.fill_begin(n), Fill::Taken, "no zero page ever shown: Present at once");
            machine.check();
        }
        assert!(!machine.pages.shown());
        assert_eq!(machine.charged, 4);
        assert!(machine.write(a, 3, 9));
        assert_eq!(machine.read(a, 3), Some(9));
    }

    #[test]
    fn an_eviction_cannot_come_between_the_fill_and_the_zero_pages_going() {
        let mut machine = Machine::new(2);
        let reader = machine.map(false, false);
        let writer = machine.map(true, false);
        assert_eq!(machine.read(reader, 0), Some(0));
        // The writer's step 1; reclaim runs on another CPU before step 2.
        assert_eq!(machine.fill_begin(0), Fill::TakeOut);
        machine.check();
        assert!(!machine.evict(0), "reclaim took a page still Filling");
        // A third mapping's touch, and a discard, wait.
        let late = machine.map(true, false);
        assert_eq!(machine.read(late, 0), None, "a page Filling was mapped");
        assert!(!machine.discard(0));
        assert!(machine.pages[0].waited());
        machine.fill_take_out(0);
        machine.check();
        machine.fill_end(0);
        machine.check();
        assert!(machine.write(writer, 0, 0x5A));
        // Now an eviction, a swap-in by another, and a write: the reader
        // reads it, with no zero page left to hide it.
        assert!(machine.evict(0));
        machine.check();
        assert!(machine.write(late, 0, 0x5B));
        machine.check();
        assert_eq!(machine.read(reader, 0), Some(0x5B));
        assert_eq!(machine.replaced, 0);
    }

    #[test]
    fn a_page_only_read_is_never_sent_to_the_pager_and_reads_zeros_after_a_discard() {
        let mut machine = Machine::new(4);
        let a = machine.map(true, false);
        for n in 0..4 {
            assert_eq!(machine.read(a, n), Some(0));
        }
        for n in 0..4 {
            assert!(!machine.evict(n), "a page never written was evicted");
            assert!(machine.discard(n));
            machine.check();
            assert_eq!(machine.read(a, n), Some(0));
        }
        assert!(machine.swap.is_empty(), "the pager was sent a page of zeros");
        assert_eq!(machine.charged, 0);
    }

    #[test]
    fn a_private_copy_of_the_zero_page_is_its_own_and_stays() {
        let mut machine = Machine::new(2);
        let shared = machine.map(true, false);
        let private = machine.map(true, true);
        assert_eq!(machine.read(private, 0), Some(0));
        assert!(machine.write(private, 0, 0x11));
        machine.check();
        assert_eq!(machine.pages[0], Page::Fresh, "a private write is not the object's");
        assert_eq!(machine.charged, 0);
        assert_eq!(machine.maps[private].own_charged, 1);
        assert_eq!(machine.read(shared, 0), Some(0));
        assert!(machine.write(shared, 0, 0x22));
        machine.check();
        assert_eq!(machine.read(private, 0), Some(0x11), "the object's write took the private copy away");
        machine.unmap(private);
        machine.check();
    }

    #[test]
    fn the_decisions() {
        let mut pages = Pages::new(3, true).unwrap();
        // A write that is the object's never maps the zero page.
        assert_eq!(pages.touch(0, true, Entry::Empty), Touch::Later);
        assert!(!pages.shown());
        assert_eq!(pages.touch(0, false, Entry::Empty), Touch::MapZero);
        assert!(pages.shown());
        assert_eq!(pages.touch(0, false, Entry::Zero), Touch::Done);
        // Past the end: nothing decided, nothing mapped.
        assert_eq!(pages.touch(3, false, Entry::Empty), Touch::Later);
        assert_eq!(pages.begin_fill(3, PhysAddr::new(0x9000)), Fill::NotFresh);
        assert_eq!(pages.begin_fill(0, PhysAddr::new(0x9000)), Fill::TakeOut);
        assert_eq!(pages.begin_fill(0, PhysAddr::new(0xA000)), Fill::NotFresh, "filled twice");
        assert_eq!(pages.touch(0, false, Entry::Empty), Touch::Later);
        assert_eq!(pages.touch(0, true, Entry::Zero), Touch::Later, "a page Filling is never mapped");
        assert!(pages.end_fill(0));
        assert!(!pages.end_fill(0));
        assert_eq!(pages[0], Page::Present(PhysAddr::new(0x9000)));
        assert_eq!(pages.touch(0, true, Entry::Empty), Touch::Map(PhysAddr::new(0x9000)));
        assert_eq!(pages.touch(0, true, Entry::Zero), Touch::Replace(PhysAddr::new(0x9000)));
        assert_eq!(pages.touch(0, false, Entry::Other), Touch::Done);
        // Not a ZERO object: Fresh is the pager's to fill, never the zero page.
        let mut other = Pages::new(1, false).unwrap();
        assert_eq!(other[0], Page::Missing);
        other[0] = Page::Fresh;
        assert_eq!(other.touch(0, false, Entry::Empty), Touch::Later);
        // Step 2's rule.
        let frame = PhysAddr::new(0x9000);
        assert!(takes_out(ZERO, false, ZERO));
        assert!(!takes_out(ZERO, true, ZERO), "a private copy is never taken");
        assert!(!takes_out(frame, false, ZERO), "the page's own frame stays");
        assert_eq!(Entry::of(None, ZERO), Entry::Empty);
        assert_eq!(Entry::of(Some(ZERO), ZERO), Entry::Zero);
        assert_eq!(Entry::of(Some(frame), ZERO), Entry::Other);
        assert_eq!(Page::Filling(frame).frame(), Some(frame), "a Filling page's frame is the object's to give back");
    }

    /// A small fixed generator: the same steps every run.
    struct Steps(u64);

    impl Steps {
        fn next(&mut self, below: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % below
        }
    }

    #[test]
    fn any_order_of_reads_writes_fills_evictions_discards_and_mappings_keeps_every_rule() {
        const PAGES: u64 = 6;
        for seed in 1..=64u64 {
            let mut machine = Machine::new(PAGES);
            let mut steps = Steps(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            machine.map(true, false);
            machine.map(false, false);
            machine.map(true, true);
            // Fills under way on "other CPUs": page, and how far.
            let mut filling: Vec<(u64, u8)> = Vec::new();
            for _ in 0..3000 {
                let n = steps.next(PAGES);
                let live: Vec<usize> = (0..machine.maps.len()).filter(|&m| machine.maps[m].alive).collect();
                let m = live[steps.next(live.len() as u64) as usize];
                match steps.next(9) {
                    0 | 1 => {
                        machine.read(m, n);
                    }
                    2 | 3 if machine.maps[m].writable => {
                        machine.write(m, n, (steps.next(250) + 1) as u8);
                    }
                    // A first write stopped after step 1 or 2, to be
                    // ended later, with other steps between.
                    4 if machine.pages[n as usize] == Page::Fresh && !filling.iter().any(|&(p, _)| p == n) => {
                        if machine.fill_begin(n) == Fill::TakeOut {
                            filling.push((n, 1));
                        }
                    }
                    5 if !filling.is_empty() => {
                        let at = steps.next(filling.len() as u64) as usize;
                        let (page, done) = filling[at];
                        if done == 1 {
                            machine.fill_take_out(page);
                            filling[at].1 = 2;
                        } else {
                            machine.fill_end(page);
                            filling.remove(at);
                        }
                    }
                    6 => {
                        machine.evict(n);
                    }
                    7 => {
                        machine.discard(n);
                    }
                    8 if live.len() < 6 && steps.next(4) == 0 => {
                        let writable = steps.next(2) == 0;
                        machine.map(writable, steps.next(3) == 0);
                    }
                    8 if live.len() > 2 => machine.unmap(m),
                    _ => {}
                }
                machine.check();
            }
            assert_eq!(machine.replaced, 0, "seed {seed}: a mapping kept the zero page for a page there");
        }
    }
}
