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

use super::addr::{PhysAddr, PAGE_SIZE};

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
    /// Map the page's frame where there was nothing, **read-only**
    /// whatever the mapping allows: a page of a FILE object not written
    /// since its pager last took it (j79-shared-1) - the first write
    /// must fault, to be marked.
    MapClean(PhysAddr),
    /// A write to a FILE object's page mapped read-only (j79-shared-1):
    /// the page is marked dirty now, under the lock, and the entry made
    /// writable - same frame, more rights, so no other CPU need be told
    /// (one that remembers it read-only faults once more and lands here
    /// again).
    Upgrade(PhysAddr),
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

/// What `Pages::begin_discard` did with a page (K208, K291).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Discard {
    /// It was there: now Evicting with this frame, to be taken out of
    /// every mapping, freed, and made Fresh (`end_discard`).
    Frame(PhysAddr),
    /// It was not there (Missing, Refused, Lost, or Asked - then `asked`,
    /// its toucher to be woken to zero-fill it): Fresh now.
    Dropped { asked: bool },
    /// Left as it was: Fresh already, or on its way out or in (Evicting,
    /// Filling) - an eviction or a fill that began after the discard
    /// waited them out, the page touched again meanwhile.
    Passed,
}

/// What `begin_clean` found (j79-shared-1, MEMORY_SUPPLY's
/// SUPPLY_TAKE_DIRTY).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clean {
    /// The page was dirty and there: its mark cleared, and it is
    /// Evicting with this frame - touchers wait - until the caller has
    /// taken it out of every mapping, copied it, and called `end_clean`.
    Taken(PhysAddr),
    /// Dirty, and on its way out (a STORE being made of it - that STORE
    /// carries its bytes) or in: the pager asks again once it has read
    /// what came.
    Moving,
    /// Not dirty: nothing to take.
    NotDirty,
}

/// Lists for `Pages::grow_with`, made ready before its lock is taken:
/// room for `count` pages (and their dirty bits and STORE counts if
/// kept), empty. None if there is no memory for them.
pub struct Room {
    list: Vec<Page>,
    dirty: Vec<u64>,
    stores: Vec<u16>,
}

impl Room {
    pub fn new(count: u64, tracked: bool, stores: bool) -> Option<Room> {
        let count = count as usize;
        let mut room = Room { list: Vec::new(), dirty: Vec::new(), stores: Vec::new() };
        room.list.try_reserve_exact(count).ok()?;
        if tracked {
            room.dirty.try_reserve_exact(count.div_ceil(64)).ok()?;
        }
        if stores {
            room.stores.try_reserve_exact(count).ok()?;
        }
        Some(room)
    }
}

/// A paged object's pages, and whether the zero page was ever shown for
/// one of them. A slice of pages to everything else (`Deref`).
pub struct Pages {
    list: Vec<Page>,
    /// A FILE object's (j79-shared-1): which pages were written since
    /// their pager last took them, a bit each. Empty for every other
    /// object. Set only by a write fault (`touch` with `writes`), under
    /// this lock, as the entry is made writable; cleared only by
    /// `begin_clean` (the pager taking the page) and by an eviction that
    /// sent the page (`evicted`). A page whose bit is clear has no
    /// writable entry anywhere: every mapping of it was made read-only
    /// (`MapClean`), or taken out by whoever cleared the bit.
    dirty: Vec<u64>,
    tracked: bool,
    /// A swap object's (K288): how many times each page was sent to the
    /// pager in a STORE or DROP and dropped, wrapping - changed only by an
    /// eviction's end, under this lock (`store_sent`). A pager that counts
    /// the STOREs it reads (in order, on one channel) knows from the same
    /// count which bytes are the latest: `give_back` takes its copy only
    /// if the counts agree. Empty for every other object (`keep_stores`).
    stores: Vec<u16>,
    /// A ZERO object's (K208): Fresh pages are its own to fill.
    zero: bool,
    /// Whether a touch ever mapped the zero page for a page of this
    /// object (K92). Until one does, a first write needs no look at the
    /// mappings - the common case, a heap written before it is read,
    /// pays nothing for K92. Set and read under the pages lock; never
    /// cleared (a zero entry may outlive any count of them).
    shown: bool,
    /// A ZERO object's (K291): for each page, the pager's answers still
    /// to come to FILLs whose page a discard made Fresh meanwhile - each
    /// stale, passed over when it comes (`stale_answer`). Empty for any
    /// other object.
    owed: Vec<u8>,
}

impl Pages {
    /// `count` pages, Fresh in a ZERO object, Missing in any other. None
    /// if the list has no room.
    pub fn new(count: u64, zero: bool) -> Option<Pages> {
        Pages::new_tracked(count, zero, false)
    }

    /// `new`, and if `tracked` (a FILE object's, j79-shared-1) its dirty
    /// marks, all clear. Never with `zero`: None.
    pub fn new_tracked(count: u64, zero: bool, tracked: bool) -> Option<Pages> {
        if tracked && zero {
            return None;
        }
        let mut list = Vec::new();
        list.try_reserve_exact(count as usize).ok()?;
        list.resize(count as usize, if zero { Page::Fresh } else { Page::Missing });
        let mut dirty = Vec::new();
        if tracked {
            let words = count.div_ceil(64) as usize;
            dirty.try_reserve_exact(words).ok()?;
            dirty.resize(words, 0);
        }
        // A ZERO object's owed answers (K291); never tracked (above).
        let mut owed = Vec::new();
        if zero {
            owed.try_reserve_exact(count as usize).ok()?;
            owed.resize(count as usize, 0);
        }
        Some(Pages { list, dirty, tracked, zero, stores: Vec::new(), shown: false, owed })
    }

    /// Its pages' STORE counts kept from now on (a swap object's, K288),
    /// all 0. False if there is no room for them.
    pub fn keep_stores(&mut self) -> bool {
        if self.stores.try_reserve_exact(self.list.len()).is_err() {
            return false;
        }
        self.stores.resize(self.list.len(), 0);
        true
    }

    /// Page `n`'s STOREs and DROPs sent so far (K288), wrapping; 0 if its
    /// counts are not kept.
    pub fn stores(&self, n: u64) -> u16 {
        self.stores.get(n as usize).copied().unwrap_or(0)
    }

    /// One more STORE or DROP of page `n` sent.
    pub fn store_sent(&mut self, n: u64) {
        if let Some(count) = self.stores.get_mut(n as usize) {
            *count = count.wrapping_add(1);
        }
    }

    /// What the lists of `count` pages cost, in whole pages of kernel
    /// memory (the fourth review): an entry a page, and if `tracked` a
    /// dirty bit, and if `stores` a STORE count - charged to the object's
    /// maker, so that no program can fill the kernel's heap with them.
    pub fn cost(count: u64, tracked: bool, stores: bool) -> u64 {
        let entries = count.saturating_mul(core::mem::size_of::<Page>() as u64);
        let marks = if tracked { count.div_ceil(64).saturating_mul(8) } else { 0 };
        let counts = if stores { count.saturating_mul(2) } else { 0 };
        entries.saturating_add(marks).saturating_add(counts).div_ceil(PAGE_SIZE)
    }

    /// Longer, to `count` pages (a FILE object grown by its pager, the
    /// third review: one object per file, as long as its longest
    /// mapping): the new pages Missing, clean, never sent, in the lists
    /// `room` made ready outside any lock (`Room::new` for `count`). Never
    /// shorter - a mapping made before keeps every page it maps. Ok with
    /// the old lists, to free once the lock is let go, if it is `count`
    /// pages long now; Err with `room` itself, unused, if it was not made
    /// longer (it was as long already, or `room` is too short for a list:
    /// filling it would allocate here, under the lock).
    pub fn grow_with(&mut self, count: u64, mut room: Room) -> Result<Room, Room> {
        let count = count as usize;
        let short = room.list.capacity() < count
            || (self.tracked && room.dirty.capacity() < count.div_ceil(64))
            || (!self.stores.is_empty() && room.stores.capacity() < count);
        // A ZERO object never grows (only a FILE object does, never
        // ZERO): its owed answers (K291) have no room in `room`, and
        // would be left short.
        if count <= self.list.len() || short || self.zero {
            return Err(room);
        }
        // Within the room made: nothing is allocated here.
        room.list.extend_from_slice(&self.list);
        room.list.resize(count, if self.zero { Page::Fresh } else { Page::Missing });
        core::mem::swap(&mut self.list, &mut room.list);
        if self.tracked {
            room.dirty.extend_from_slice(&self.dirty);
            room.dirty.resize(count.div_ceil(64), 0);
            core::mem::swap(&mut self.dirty, &mut room.dirty);
        }
        if !self.stores.is_empty() {
            room.stores.extend_from_slice(&self.stores);
            room.stores.resize(count, 0);
            core::mem::swap(&mut self.stores, &mut room.stores);
        }
        Ok(room)
    }

    /// The pages a new mapping of `count` pages maps at once (premap):
    /// each one there, with whether it may be writable now
    /// (`writable_now`). Never one past `count`, however long the object
    /// has grown since the mapping's length was read (the fourth review:
    /// a page past it would be an entry outside the mapping).
    pub fn premapped(&self, count: u64) -> impl Iterator<Item = (u64, PhysAddr, bool)> + '_ {
        self.list.iter().take(count as usize).enumerate().filter_map(|(n, page)| match *page {
            Page::Present(frame) => Some((n as u64, frame, self.writable_now(n as u64))),
            _ => None,
        })
    }

    /// Whether its pages' writes are tracked (a FILE object's).
    pub fn tracked(&self) -> bool {
        self.tracked
    }

    /// Whether page `n` was written since its pager last took it. False
    /// for an untracked object, or a number past the end.
    pub fn is_dirty(&self, n: u64) -> bool {
        self.dirty.get((n / 64) as usize).is_some_and(|word| word & (1 << (n % 64)) != 0)
    }

    fn set_dirty(&mut self, n: u64, on: bool) {
        if let Some(word) = self.dirty.get_mut((n / 64) as usize) {
            if on {
                *word |= 1 << (n % 64);
            } else {
                *word &= !(1 << (n % 64));
            }
        }
    }

    /// Whether a mapping that may write may map page `n` writable now
    /// (`process::map_object`'s first mappings): always, but for a
    /// tracked object's clean page - read-only, so that its first write
    /// faults and marks it.
    pub fn writable_now(&self, n: u64) -> bool {
        !self.tracked || self.is_dirty(n)
    }

    /// The first dirty page at or after `from`, if any.
    pub fn next_dirty(&self, from: u64) -> Option<u64> {
        let count = if self.tracked { self.list.len() as u64 } else { 0 };
        let mut n = from;
        while n < count {
            let word = self.dirty[(n / 64) as usize] >> (n % 64);
            if word != 0 {
                let found = n + u64::from(word.trailing_zeros());
                return (found < count).then_some(found);
            }
            n = (n / 64 + 1) * 64;
        }
        None
    }

    /// The pager takes page `n` if it is dirty (SUPPLY_TAKE_DIRTY's first
    /// step, `Clean`): the mark cleared and the page Evicting at once,
    /// under this lock - so no touch maps it until `end_clean`, and a
    /// write after the caller's copy faults and marks it again.
    pub fn begin_clean(&mut self, n: u64) -> Clean {
        if !self.is_dirty(n) {
            return Clean::NotDirty;
        }
        match self.list.get(n as usize).copied() {
            Some(Page::Present(frame)) => {
                self.set_dirty(n, false);
                self.list[n as usize] = Page::Evicting(frame);
                Clean::Taken(frame)
            }
            Some(Page::Evicting(_) | Page::Filling(_)) => Clean::Moving,
            // A dirty page that is not there: not met (an eviction that
            // sends it clears the mark); dropped as a guard.
            _ => {
                self.set_dirty(n, false);
                Clean::NotDirty
            }
        }
    }

    /// Ends a clean: page `n` Present again with its frame, if it is
    /// still Evicting. Only the pager that took it calls this.
    pub fn end_clean(&mut self, n: u64) -> bool {
        match self.list.get(n as usize).copied() {
            Some(Page::Evicting(frame)) => {
                self.list[n as usize] = Page::Present(frame);
                true
            }
            _ => false,
        }
    }

    /// Ends a clean whose bytes never reached the pager (its buffer
    /// failed): page `n` Present again and dirty, in one step under the
    /// lock - so no eviction can see it clean in between and drop bytes
    /// that are nowhere else. False if it was not Evicting.
    pub fn end_clean_dirty(&mut self, n: u64) -> bool {
        match self.list.get(n as usize).copied() {
            Some(Page::Evicting(frame)) => {
                self.list[n as usize] = Page::Present(frame);
                self.set_dirty(n, true);
                true
            }
            _ => false,
        }
    }

    /// The pager drops page `n` of a tracked object itself
    /// (SUPPLY_EVICT, j79-shared-1: its room for pages full): only a
    /// clean page that is there - its bytes are the file's - set
    /// Evicting at once, under this lock, so no touch maps it and no
    /// take or eviction starts on it; the caller takes it out of every
    /// mapping and ends with `end_drop`. A dirty page is not dropped:
    /// its bytes are not the file's yet (the pager writes it back first).
    /// A clean page has no writable entry anywhere (one is made only with
    /// the mark set), so nothing can write it once it is Evicting.
    pub fn begin_drop(&mut self, n: u64) -> Option<PhysAddr> {
        if !self.tracked || self.is_dirty(n) {
            return None;
        }
        match self.list.get(n as usize).copied() {
            Some(Page::Present(frame)) => {
                self.list[n as usize] = Page::Evicting(frame);
                Some(frame)
            }
            _ => None,
        }
    }

    /// Ends `begin_drop`: page `n` Missing - its next touch asks the
    /// pager. True if it was still Evicting (its frame the caller's to
    /// free).
    pub fn end_drop(&mut self, n: u64) -> bool {
        match self.list.get(n as usize).copied() {
            Some(Page::Evicting(_)) => {
                self.list[n as usize] = Page::Missing;
                self.set_dirty(n, false);
                true
            }
            _ => false,
        }
    }

    /// Page `n` was sent to its pager and dropped (an eviction's end):
    /// its bytes are the pager's now - clean.
    pub fn evicted(&mut self, n: u64) {
        self.set_dirty(n, false);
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
            // A tracked object's (j79-shared-1): a write marks the page
            // dirty, here, under the lock, as it gets a writable entry;
            // a read of a clean page maps it read-only.
            Page::Present(frame) if self.tracked => match entry {
                Entry::Empty if writes => {
                    self.set_dirty(n, true);
                    Touch::Map(frame)
                }
                Entry::Empty if self.is_dirty(n) => Touch::Map(frame),
                Entry::Empty => Touch::MapClean(frame),
                Entry::Other if writes => {
                    self.set_dirty(n, true);
                    Touch::Upgrade(frame)
                }
                // Never met: a tracked object is never ZERO, so no zero
                // entry is made for it. Taken out like any other.
                Entry::Zero if writes => {
                    self.set_dirty(n, true);
                    Touch::Replace(frame)
                }
                Entry::Zero | Entry::Other => Touch::Done,
            },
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

    /// Fault-around (mem-fast-1): what a read's touch of page `n` by a
    /// mapping with no entry for it would map, if the page is there -
    /// its frame, and whether it is a tracked object's clean page (to be
    /// mapped read-only, so its first write faults and marks it) - and
    /// nothing changed: no zero page, no ask, no mark. The touch a
    /// neighbour of a faulting page would take later, taken now
    /// (`Touch::Map`, `Touch::MapClean`); None for any other page,
    /// which is left to its own touch.
    pub fn around(&self, n: u64) -> Option<(PhysAddr, bool)> {
        match crate::nospec::get(&self.list, n as usize) {
            Some(&Page::Present(frame)) => Some((frame, self.tracked && !self.is_dirty(n))),
            _ => None,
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

impl Pages {
    /// MEMORY_DISCARD's change to page `n` of a ZERO object (K208),
    /// under the pages' lock: see `Discard`. A page the pager was asked
    /// for is dropped too (K291): its answer, if it comes, is stale and
    /// passed over.
    pub fn begin_discard(&mut self, n: u64) -> Discard {
        let Some(slot) = crate::nospec::get_mut(&mut self.list, n as usize) else { return Discard::Passed };
        match *slot {
            Page::Present(frame) => {
                *slot = Page::Evicting(frame);
                Discard::Frame(frame)
            }
            Page::Missing | Page::Refused | Page::Lost => {
                *slot = Page::Fresh;
                Discard::Dropped { asked: false }
            }
            Page::Asked => {
                *slot = Page::Fresh;
                // Its FILL's answer is still to come, and is stale: noted,
                // so that it is passed over whatever the page is by then.
                if let Some(owed) = self.owed.get_mut(n as usize) {
                    *owed = owed.saturating_add(1);
                }
                Discard::Dropped { asked: true }
            }
            Page::Fresh | Page::Evicting(_) | Page::Filling(_) => Discard::Passed,
        }
    }
}

impl Pages {
    /// The pager answers page `n` (MEMORY_SUPPLY of a page, or of none):
    /// true if the answer is stale, to be passed over - one to a FILL
    /// sent before a discard made the page Fresh (K291). Called first,
    /// whatever the page is now, so that each stale answer is counted
    /// off once.
    ///
    /// Without it (k291-1 as reviewed: an Asked page made Fresh, not
    /// waited for) the answer was passed over only while the page was
    /// still Fresh. But the page may be touched, written and evicted
    /// before the pager reads that FILL - its new STORE behind the FILL
    /// on the channel - and be Missing, or Asked again, by the time the
    /// answer comes: the pager's old copy then became the page, the
    /// program's later write lost (swapkeep's model, 20000 seeds: "page
    /// 1 is older than its program wrote"). A pager answers a page's
    /// FILLs in the order they were sent, each once (swapd does), so the
    /// first answers after such a discard are the stale ones. 255 owed
    /// at most: a page discarded more often than that while its pager
    /// answers none is past counting (the pager is not answering).
    pub fn stale_answer(&mut self, n: u64) -> bool {
        match self.owed.get_mut(n as usize) {
            Some(owed) if *owed > 0 => {
                *owed -= 1;
                true
            }
            _ => false,
        }
    }
}

/// The pages one MEMORY_DISCARD dropped, gathered into the pager's
/// FORGETs (K291, `abi::pager::FORGET`): runs of pages side by side,
/// each with its STORE count as it was when the page was dropped, at
/// most FORGET_PAGES_MAX a run. A page passed over ends a run. A run
/// none of whose pages was ever stored (every count 0) is not sent:
/// the pager holds nothing of it, and a heap that never swapped sends
/// nothing at all.
///
/// The counts are what make a FORGET right whenever it arrives. It is
/// sent after the pages were dropped, not under the lock that dropped
/// them, so a page may have been touched, written and stored again in
/// between - its STORE then ahead of the FORGET on the channel. The
/// pager has read one STORE more than the FORGET says, and keeps that
/// copy: the page's latest bytes. Without the counts it would drop them,
/// and the page would come back as zeros.
pub struct Forgets {
    first: u64,
    /// Pages in the run so far.
    pages: u64,
    /// Their counts - empty while all are 0, so that a heap that never
    /// swapped allocates nothing at its discards.
    counts: Vec<u16>,
}

impl Forgets {
    pub const fn new() -> Forgets {
        Forgets { first: 0, pages: 0, counts: Vec::new() }
    }

    /// Page `n` dropped, `stores` its STORE count then. `send(first,
    /// counts)` is called for a run that is done.
    pub fn dropped(&mut self, n: u64, stores: u16, send: &mut impl FnMut(u64, &[u16])) {
        if self.pages > 0 && (self.first + self.pages != n || self.pages >= abi::pager::FORGET_PAGES_MAX as u64) {
            self.end_run(send);
        }
        if self.pages == 0 {
            self.first = n;
        }
        if stores != 0 && self.counts.is_empty() {
            // The run's first page ever stored: room for a whole run,
            // once, and the zeros before it. None to be had: the run is
            // not told - its copies wait for their object's end, as for
            // a full channel.
            if self.counts.try_reserve_exact(abi::pager::FORGET_PAGES_MAX).is_err() {
                self.pages = 0;
                return;
            }
            self.counts.resize(self.pages as usize, 0);
        }
        if !self.counts.is_empty() || stores != 0 {
            self.counts.push(stores);
        }
        self.pages += 1;
    }

    /// A page not dropped (`Discard::Passed`), or the discard's end: the
    /// run so far sent, if any page of it was ever stored.
    pub fn end_run(&mut self, send: &mut impl FnMut(u64, &[u16])) {
        if !self.counts.is_empty() {
            send(self.first, &self.counts);
        }
        self.counts.clear();
        self.pages = 0;
    }
}

impl Default for Forgets {
    fn default() -> Forgets {
        Forgets::new()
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

/// What the pager finds when it reads or writes a page of its own object
/// in place (j79-shared-1, MEMORY_PAGED_ACCESS): a file's shared
/// writable mapping, whose pages are the file's newest bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InPlace {
    /// There: its frame read or written, under the pages' lock.
    There(PhysAddr),
    /// Not there - its bytes are the pager's (the file), or on their way
    /// to it in a STORE: nothing done.
    NotThere,
    /// On its way out (a STORE being made of it) or in (a fill's zero
    /// pages going): nothing done; the pager asks again in a moment.
    Moving,
}

impl InPlace {
    /// The pager's view of a page in state `page`.
    pub fn of(page: Page) -> InPlace {
        match page {
            Page::Present(frame) => InPlace::There(frame),
            Page::Evicting(_) | Page::Filling(_) => InPlace::Moving,
            Page::Fresh | Page::Missing | Page::Asked | Page::Refused | Page::Lost => InPlace::NotThere,
        }
    }

    /// MEMORY_PAGED_ACCESS's answer's low byte: 0 done, 1 not there, 2
    /// moving (abi::pager::IN_PLACE_*).
    pub fn code(self) -> u64 {
        match self {
            InPlace::There(_) => 0,
            InPlace::NotThere => 1,
            InPlace::Moving => 2,
        }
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
mod dirty_tests {
    //! A FILE object's dirty marks (j79-shared-1): a model of one page,
    //! its mappings' entries in several processes (each entry's frame
    //! and whether it is writable - what a CPU may use: an entry taken
    //! out is gone from every CPU of its process, `take_out_paged`'s
    //! shootdown), writers, and the pager's SUPPLY_TAKE_DIRTY in its
    //! steps - mark cleared under the lock, every mapping's entry taken
    //! out, the bytes copied, the page Present again - with writes put
    //! between any two of those steps. The rules: an entry is writable
    //! only while the page is dirty or being taken; and every byte
    //! written is in the pager's copy, or the page is dirty still.

    use super::*;

    const FRAME: PhysAddr = PhysAddr::new(0x7000);

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Entry2 {
        writable: bool,
    }

    struct Model {
        pages: Pages,
        /// Each mapping's entry for page 0 (None: not mapped), and
        /// whether the mapping may write.
        entries: Vec<(Option<Entry2>, bool)>,
        /// The frame's byte.
        byte: u8,
        /// What the pager took last.
        taken: Option<u8>,
    }

    impl Model {
        fn new(mappings: &[bool]) -> Model {
            let mut pages = Pages::new_tracked(1, false, true).unwrap();
            pages[0] = Page::Present(FRAME);
            Model { pages, entries: mappings.iter().map(|&w| (None, w)).collect(), byte: 0, taken: None }
        }

        /// `paged_fault`'s decision for mapping `m`, applied.
        fn touch(&mut self, m: usize, writes: bool) -> Touch {
            let entry = if self.entries[m].0.is_some() { Entry::Other } else { Entry::Empty };
            let touch = self.pages.touch(0, writes, entry);
            let may = self.entries[m].1;
            match touch {
                Touch::Map(_) | Touch::Upgrade(_) | Touch::Replace(_) => self.entries[m].0 = Some(Entry2 { writable: may }),
                Touch::MapClean(_) => self.entries[m].0 = Some(Entry2 { writable: false }),
                _ => {}
            }
            touch
        }

        /// A write of `byte` by mapping `m`: false if it waits (the page
        /// being taken).
        fn write(&mut self, m: usize, byte: u8) -> bool {
            assert!(self.entries[m].1, "the model writes through writable mappings only");
            for _ in 0..4 {
                if self.entries[m].0.is_some_and(|e| e.writable) {
                    self.byte = byte;
                    return true;
                }
                if self.touch(m, true) == Touch::Later {
                    return false;
                }
            }
            panic!("a write that never lands");
        }

        fn read(&mut self, m: usize) -> Option<u8> {
            if self.entries[m].0.is_none() && self.touch(m, false) == Touch::Later {
                return None;
            }
            Some(self.byte)
        }

        fn check(&self) {
            let taking = matches!(self.pages[0], Page::Evicting(_));
            for (m, (entry, _)) in self.entries.iter().enumerate() {
                if entry.is_some_and(|e| e.writable) {
                    assert!(self.pages.is_dirty(0) || taking, "mapping {m} may write a clean page");
                }
            }
        }
    }

    #[test]
    fn a_read_maps_a_clean_page_read_only_and_the_first_write_marks_it() {
        let mut model = Model::new(&[true, false]);
        assert_eq!(model.read(0), Some(0));
        assert_eq!(model.entries[0].0, Some(Entry2 { writable: false }), "read-only until written");
        assert!(!model.pages.is_dirty(0));
        assert!(!model.pages.writable_now(0));
        assert!(model.write(0, 5));
        assert!(model.pages.is_dirty(0));
        assert!(model.pages.writable_now(0));
        assert_eq!(model.entries[0].0, Some(Entry2 { writable: true }));
        // A read-only mapping's read of the dirty page: read-only still.
        assert_eq!(model.read(1), Some(5));
        assert_eq!(model.entries[1].0, Some(Entry2 { writable: false }));
        model.check();
        // An untracked object: every page writable at once, nothing marked.
        let mut plain = Pages::new(1, false).unwrap();
        plain[0] = Page::Present(FRAME);
        assert_eq!(plain.touch(0, false, Entry::Empty), Touch::Map(FRAME));
        assert_eq!(plain.touch(0, true, Entry::Other), Touch::Done);
        assert!(!plain.is_dirty(0) && plain.writable_now(0) && plain.next_dirty(0).is_none());
        assert_eq!(plain.begin_clean(0), Clean::NotDirty);
        assert!(Pages::new_tracked(1, true, true).is_none(), "never ZERO and tracked");
    }

    /// The take's steps: 0 mark cleared (Evicting), 1..=M mapping k-1's
    /// entry taken out, M+1 the bytes copied and the page Present again.
    fn take_step(model: &mut Model, step: usize) {
        let mappings = model.entries.len();
        match step {
            0 => assert_eq!(model.pages.begin_clean(0), Clean::Taken(FRAME)),
            k if k <= mappings => model.entries[k - 1].0 = None,
            _ => {
                model.taken = Some(model.byte);
                assert!(model.pages.end_clean(0));
            }
        }
    }

    #[test]
    fn a_write_racing_the_take_is_in_the_copy_or_leaves_the_page_dirty() {
        // Two writers and a reader; the page written first (dirty), every
        // mapping holding an entry. Then one take, with two writes - each
        // by either writer - put before any of its steps, or after all.
        let mappings = [true, true, false];
        let steps = mappings.len() + 2;
        let mut cases = 0;
        for first_at in 0..=steps {
            for second_at in first_at..=steps {
                for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let mut model = Model::new(&mappings);
                    assert!(model.write(0, 1));
                    assert_eq!(model.read(1), Some(1));
                    assert!(model.write(1, 2));
                    assert_eq!(model.read(2), Some(2));
                    model.check();
                    let mut waiting: Vec<(usize, u8)> = Vec::new();
                    let mut written = 2;
                    for step in 0..=steps {
                        for (at, who, byte) in [(first_at, a, 10), (second_at, b, 11)] {
                            if at == step {
                                if model.write(who, byte) {
                                    written = byte;
                                } else {
                                    waiting.push((who, byte));
                                }
                                model.check();
                            }
                        }
                        if step < steps {
                            take_step(&mut model, step);
                            model.check();
                        }
                    }
                    // The writers that waited run on, in order.
                    for (who, byte) in waiting {
                        assert!(model.write(who, byte), "a write still waiting after the take ended");
                        written = byte;
                        model.check();
                    }
                    assert_eq!(model.byte, written);
                    // The rule: the pager's copy has every byte, or the
                    // page is marked for the next take.
                    if !model.pages.is_dirty(0) {
                        assert_eq!(model.taken, Some(written), "case {first_at},{second_at},{a},{b}: a write lost, page clean");
                    } else {
                        take_step(&mut model, 0);
                        for k in 1..=mappings.len() + 1 {
                            take_step(&mut model, k);
                        }
                        assert_eq!(model.taken, Some(written), "the next take has it");
                        assert!(!model.pages.is_dirty(0));
                    }
                    // And every mapping reads the frame's bytes.
                    for m in 0..mappings.len() {
                        assert_eq!(model.read(m), Some(written));
                    }
                    model.check();
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 4 * (steps + 1) * (steps + 2) / 2);
    }

    #[test]
    fn a_dirty_page_on_its_way_out_is_moving_and_its_eviction_clears_it() {
        let mut pages = Pages::new_tracked(130, false, true).unwrap();
        for n in [3u64, 64, 129] {
            pages[n as usize] = Page::Present(PhysAddr::new(0x1000 * (n + 1)));
            assert_eq!(pages.touch(n, true, Entry::Empty), Touch::Map(PhysAddr::new(0x1000 * (n + 1))));
        }
        assert_eq!(pages.next_dirty(0), Some(3));
        assert_eq!(pages.next_dirty(4), Some(64));
        assert_eq!(pages.next_dirty(65), Some(129));
        assert_eq!(pages.next_dirty(130), None);
        // Reclaim began evicting page 64 (its STORE carries its bytes).
        pages[64] = Page::Evicting(PhysAddr::new(0x41000));
        assert_eq!(pages.begin_clean(64), Clean::Moving);
        assert!(pages.is_dirty(64), "still dirty until its STORE is sent");
        pages[64] = Page::Missing;
        pages.evicted(64);
        assert!(!pages.is_dirty(64));
        assert_eq!(pages.next_dirty(4), Some(129));
        // A clean page is not taken; a taken page waits its touchers.
        pages[5] = Page::Present(PhysAddr::new(0x6000));
        assert_eq!(pages.begin_clean(5), Clean::NotDirty);
        assert_eq!(pages.begin_clean(3), Clean::Taken(PhysAddr::new(0x4000)));
        assert!(pages[3].waited());
        assert_eq!(pages.touch(3, true, Entry::Empty), Touch::Later);
        assert!(!pages.is_dirty(3), "a touch while taken marks nothing");
        assert!(pages.end_clean(3));
        assert!(!pages.end_clean(3), "only once");
        assert_eq!(pages.touch(3, false, Entry::Empty), Touch::MapClean(PhysAddr::new(0x4000)));
        assert_eq!(pages.touch(3, true, Entry::Other), Touch::Upgrade(PhysAddr::new(0x4000)));
        assert!(pages.is_dirty(3));
    }

    #[test]
    fn fault_around_maps_only_pages_there_as_a_read_would_and_changes_nothing() {
        // A tracked object: clean pages read-only, dirty ones writable.
        let mut pages = Pages::new_tracked(6, false, true).unwrap();
        pages[0] = Page::Present(PhysAddr::new(0x1000));
        pages[1] = Page::Present(PhysAddr::new(0x2000));
        assert_eq!(pages.touch(1, true, Entry::Empty), Touch::Map(PhysAddr::new(0x2000)));
        pages[2] = Page::Evicting(PhysAddr::new(0x3000));
        pages[3] = Page::Asked;
        let before: Vec<Page> = (0..6).map(|n| pages[n]).collect();
        assert_eq!(pages.around(0), Some((PhysAddr::new(0x1000), true)));
        assert_eq!(pages.around(1), Some((PhysAddr::new(0x2000), false)));
        for n in [2, 3, 4, 5, 6, u64::MAX] {
            assert_eq!(pages.around(n), None, "page {n}");
        }
        assert_eq!((0..6).map(|n| pages[n]).collect::<Vec<_>>(), before);
        assert!(!pages.is_dirty(0) && pages.is_dirty(1), "no mark made");
        // The same as a read's touch of an empty entry.
        assert_eq!(pages.touch(0, false, Entry::Empty), Touch::MapClean(PhysAddr::new(0x1000)));
        // An untracked ZERO object: a Fresh page is not mapped around
        // (no zero page shown), a present one writable as its touch.
        let mut zero = Pages::new_tracked(2, true, false).unwrap();
        zero[1] = Page::Present(PhysAddr::new(0x5000));
        assert_eq!(zero.around(0), None);
        assert!(!zero.shown(), "the zero page is shown only by a touch");
        assert_eq!(zero.around(1), Some((PhysAddr::new(0x5000), false)));
        assert_eq!(zero.touch(1, false, Entry::Empty), Touch::Map(PhysAddr::new(0x5000)));
    }

    #[test]
    fn a_grown_object_keeps_its_pages_marks_and_counts_and_adds_clean_missing_ones() {
        let mut pages = Pages::new_tracked(70, false, true).unwrap();
        assert!(pages.keep_stores());
        pages[3] = Page::Present(FRAME);
        assert!(matches!(pages.touch(3, true, Entry::Empty), Touch::Map(_)));
        pages.store_sent(69);
        let old = pages.grow_with(200, Room::new(200, true, true).unwrap()).ok().unwrap();
        assert_eq!(old.list.len(), 70, "the old lists given back, to free outside the lock");
        assert_eq!(pages.len(), 200);
        assert_eq!((pages[3], pages.is_dirty(3), pages.stores(69)), (Page::Present(FRAME), true, 1));
        assert!((70..200).all(|n| pages[n as usize] == Page::Missing && !pages.is_dirty(n) && pages.stores(n) == 0));
        assert_eq!(pages.next_dirty(4), None);
        // Marks and counts reach the new pages.
        pages[150] = Page::Present(FRAME);
        assert!(matches!(pages.touch(150, true, Entry::Empty), Touch::Map(_)));
        pages.store_sent(199);
        assert_eq!((pages.next_dirty(4), pages.stores(199)), (Some(150), 1));
        // Never shorter; and a room too small for the lists is not used
        // (it would allocate under the lock).
        let unused = pages.grow_with(10, Room::new(10, true, true).unwrap()).err().unwrap();
        assert_eq!((pages.len(), unused.list.capacity()), (200, 10));
        let unused = pages.grow_with(300, Room::new(300, true, false).unwrap()).err().unwrap();
        assert_eq!((pages.len(), unused.list.capacity()), (200, 300), "no room for the STORE counts: not grown, told so");
        // An object without counts gets none.
        let mut plain = Pages::new_tracked(1, false, true).unwrap();
        assert!(plain.grow_with(65, Room::new(65, true, false).unwrap()).is_ok());
        plain.store_sent(64);
        assert_eq!((plain.len(), plain.stores(64)), (65, 0));
    }

    #[test]
    fn a_new_mapping_maps_at_once_only_its_own_pages_however_the_object_grew() {
        // The fourth review: a mapping as long as the object was when it
        // was made (3 pages); the object grows to 8 before the premap.
        let mut pages = Pages::new_tracked(3, false, true).unwrap();
        assert!(pages.grow_with(8, Room::new(8, true, false).unwrap()).is_ok());
        for n in [0, 2, 5, 7] {
            pages[n] = Page::Present(FRAME);
        }
        assert!(matches!(pages.touch(2, true, Entry::Empty), Touch::Map(_)));
        let mapped: Vec<(u64, bool)> = pages.premapped(3).map(|(n, _, writable)| (n, writable)).collect();
        assert_eq!(mapped, [(0, false), (2, true)], "page 5 and 7 are past the mapping; a clean page read-only");
    }

    #[test]
    fn lists_cost_whole_pages_of_their_bytes() {
        let entry = core::mem::size_of::<Page>() as u64;
        assert_eq!(Pages::cost(0, true, true), 0);
        assert_eq!(Pages::cost(1, false, false), 1);
        assert_eq!(Pages::cost(1 << 20, true, true), ((1 << 20) * entry + (1 << 20) / 8 + (2 << 20)).div_ceil(PAGE_SIZE));
        assert!(Pages::cost(1 << 20, true, true) > Pages::cost(1 << 20, false, false));
        assert_eq!(Pages::cost(u64::MAX, true, true), u64::MAX.div_ceil(PAGE_SIZE), "never wraps");
    }

    #[test]
    fn the_pager_drops_only_a_clean_page_that_is_there() {
        // SUPPLY_EVICT (j79-shared-1, the second review): the file service
        // makes room by dropping clean pages itself.
        let mut pages = Pages::new_tracked(4, false, true).unwrap();
        let frame = PhysAddr::new(0x4000);
        pages[0] = Page::Present(frame);
        pages[1] = Page::Present(PhysAddr::new(0x5000));
        assert_eq!(pages.touch(1, true, Entry::Empty), Touch::Map(PhysAddr::new(0x5000)));
        assert_eq!(pages.begin_drop(1), None, "dirty: its bytes are not the file's yet");
        assert_eq!(pages.begin_drop(2), None, "not there");
        assert_eq!(pages.begin_drop(0), Some(frame));
        assert_eq!(pages.begin_drop(0), None, "once");
        assert_eq!(pages.begin_clean(0), Clean::NotDirty);
        assert_eq!(pages.touch(0, true, Entry::Empty), Touch::Later, "a touch waits for the drop");
        assert!(!pages.is_dirty(0));
        assert!(pages.end_drop(0));
        assert_eq!(pages[0], Page::Missing, "asked for again at its next touch");
        assert!(!pages.end_drop(0));
        // Never for an untracked object: its pages' writes are not known.
        let mut plain = Pages::new(1, false).unwrap();
        plain[0] = Page::Present(frame);
        assert_eq!(plain.begin_drop(0), None);
    }

    #[test]
    fn a_take_whose_copy_failed_is_dirty_again_before_anyone_sees_it() {
        // The second review: the mark put back in the same step that ends
        // the take, so no eviction sees the page clean in between.
        let mut pages = Pages::new_tracked(1, false, true).unwrap();
        let frame = PhysAddr::new(0x4000);
        pages[0] = Page::Present(frame);
        assert_eq!(pages.touch(0, true, Entry::Empty), Touch::Map(frame));
        assert_eq!(pages.begin_clean(0), Clean::Taken(frame));
        assert_eq!(pages.begin_drop(0), None, "taken: not droppable");
        assert!(pages.end_clean_dirty(0));
        assert!(pages.is_dirty(0));
        assert_eq!(pages[0], Page::Present(frame));
        assert_eq!(pages.begin_drop(0), None, "dirty again: never dropped as clean");
        assert!(!pages.end_clean_dirty(0), "only while taken");
    }
}

#[cfg(test)]
mod in_place_tests {
    use super::*;

    #[test]
    fn only_a_page_there_is_read_or_written_in_place() {
        let frame = PhysAddr::new(0x5000);
        assert_eq!(InPlace::of(Page::Present(frame)), InPlace::There(frame));
        assert_eq!(InPlace::of(Page::Evicting(frame)), InPlace::Moving, "its STORE is being made");
        assert_eq!(InPlace::of(Page::Filling(frame)), InPlace::Moving, "not shown to anyone yet");
        for page in [Page::Fresh, Page::Missing, Page::Asked, Page::Refused, Page::Lost] {
            assert_eq!(InPlace::of(page), InPlace::NotThere, "{page:?}");
        }
        assert_eq!(InPlace::There(frame).code(), 0);
        assert_eq!(InPlace::NotThere.code(), 1);
        assert_eq!(InPlace::Moving.code(), 2);
    }
}

/// How many paged objects live (reclaim's `any_paged`, spawn-fast-1's
/// second round). Counted up as each is made and down as each goes: the
/// list of them it replaced as the count held its dead ones too, until
/// the next was made - after a boot's first swapped heap, for ever.
pub struct Live(core::sync::atomic::AtomicUsize);

impl Live {
    pub const fn new() -> Live {
        Live(core::sync::atomic::AtomicUsize::new(0))
    }

    /// One more made.
    pub fn made(&self) {
        self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }

    /// One gone, of those made: never below none (a `gone` without its
    /// `made` would be the caller's bug, not a count that wraps to say
    /// "many" for ever).
    pub fn gone(&self) {
        let _ = self.0.try_update(core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1));
    }

    /// Whether any lives.
    pub fn any(&self) -> bool {
        self.0.load(core::sync::atomic::Ordering::Relaxed) > 0
    }
}

#[cfg(test)]
mod live_tests {
    use super::Live;

    #[test]
    fn the_count_follows_each_object_made_and_gone() {
        let live = Live::new();
        assert!(!live.any());
        live.made();
        live.made();
        assert!(live.any());
        live.gone();
        assert!(live.any(), "one is still there");
        live.gone();
        assert!(!live.any(), "both gone: none, as at the start");
        live.made();
        assert!(live.any(), "counted again after none");
    }

    #[test]
    fn a_gone_without_its_made_never_wraps() {
        let live = Live::new();
        live.gone();
        assert!(!live.any());
        live.made();
        assert!(live.any());
        live.gone();
        assert!(!live.any());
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
                Touch::MapClean(_) | Touch::Upgrade(_) => panic!("an untracked object's touch: {touch:?}"),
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
            // The waits first, as `discard_paged` does; then the
            // library's own decision (K291).
            if matches!(self.pages[n as usize], Page::Evicting(_) | Page::Filling(_)) {
                return false;
            }
            match self.pages.begin_discard(n) {
                Discard::Frame(frame) => {
                    assert_eq!(self.pages[n as usize], Page::Evicting(frame));
                    for mapping in &mut self.maps {
                        if mapping.entries.get(&n).is_some_and(|pte| pte.frame == frame && !pte.owned) {
                            mapping.entries.remove(&n);
                        }
                    }
                    self.pages[n as usize] = Page::Fresh;
                    self.free(frame);
                    self.charged -= 1;
                }
                Discard::Dropped { .. } | Discard::Passed => {}
            }
            assert_eq!(self.pages[n as usize], Page::Fresh);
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

    #[test]
    fn a_discard_drops_what_is_not_on_its_way_and_says_so() {
        let frame = PhysAddr::new(0x5000);
        let mut pages = Pages::new(8, true).unwrap();
        pages[0] = Page::Present(frame);
        pages[1] = Page::Missing;
        pages[2] = Page::Asked;
        pages[3] = Page::Refused;
        pages[4] = Page::Lost;
        pages[5] = Page::Evicting(frame);
        pages[6] = Page::Filling(frame);
        assert_eq!(pages.begin_discard(0), Discard::Frame(frame));
        assert_eq!(pages[0], Page::Evicting(frame), "taken out of the mappings before it is Fresh");
        assert_eq!(pages.begin_discard(1), Discard::Dropped { asked: false });
        assert_eq!(pages.begin_discard(2), Discard::Dropped { asked: true }, "its toucher woken");
        assert_eq!(pages.begin_discard(3), Discard::Dropped { asked: false });
        assert_eq!(pages.begin_discard(4), Discard::Dropped { asked: false });
        assert!(pages[1..5].iter().all(|&page| page == Page::Fresh));
        assert_eq!(pages.begin_discard(5), Discard::Passed);
        assert_eq!(pages.begin_discard(6), Discard::Passed);
        assert_eq!(pages.begin_discard(7), Discard::Passed, "Fresh already");
        assert_eq!(pages.begin_discard(8), Discard::Passed, "past the end");
        assert_eq!(pages[5], Page::Evicting(frame));
        assert_eq!(pages[6], Page::Filling(frame));
    }

    #[test]
    fn an_answer_to_a_fill_from_before_a_discard_is_passed_over_whatever_the_page_is() {
        let mut pages = Pages::new(3, true).unwrap();
        pages[0] = Page::Asked;
        pages[1] = Page::Missing;
        // Asked, discarded: one answer owed, stale.
        assert_eq!(pages.begin_discard(0), Discard::Dropped { asked: true });
        // Touched, written, evicted, asked again - twice discarded.
        pages[0] = Page::Asked;
        assert_eq!(pages.begin_discard(0), Discard::Dropped { asked: true });
        // Missing, not asked: nothing owed.
        assert_eq!(pages.begin_discard(1), Discard::Dropped { asked: false });
        // The page asked for a third time; the answers come in order:
        // the two stale ones passed over, the third is the page's.
        pages[0] = Page::Asked;
        assert!(pages.stale_answer(0));
        assert!(pages.stale_answer(0));
        assert!(!pages.stale_answer(0), "the page's own answer");
        assert!(!pages.stale_answer(1));
        assert!(!pages.stale_answer(3), "past the end");
        // Not a ZERO object: no discard, nothing owed, nothing kept.
        let mut other = Pages::new(2, false).unwrap();
        other[0] = Page::Asked;
        assert!(!other.stale_answer(0));
    }

    /// The FORGETs (K291) one discard's pages make: (first, counts).
    fn forgets(steps: &[(u64, Option<u16>)]) -> Vec<(u64, Vec<u16>)> {
        let mut sent = Vec::new();
        let mut send = |first: u64, counts: &[u16]| sent.push((first, counts.to_vec()));
        let mut forgets = Forgets::new();
        for &(n, stores) in steps {
            match stores {
                Some(stores) => forgets.dropped(n, stores, &mut send),
                None => forgets.end_run(&mut send),
            }
        }
        forgets.end_run(&mut send);
        sent
    }

    #[test]
    fn a_discard_tells_the_pager_in_runs_of_pages_once_stored() {
        // Side by side: one run, its counts in order, zeros among them.
        assert_eq!(forgets(&[(4, Some(1)), (5, Some(0)), (6, Some(7))]), [(4, vec![1, 0, 7])]);
        // A page passed over, or a gap, ends a run.
        assert_eq!(forgets(&[(4, Some(1)), (5, None), (6, Some(2)), (9, Some(3))]), [(4, vec![1]), (6, vec![2]), (9, vec![3])]);
        // Never stored: nothing sent - a heap that never swapped tells
        // swapd nothing.
        assert!(forgets(&[(0, Some(0)), (1, Some(0)), (2, None), (3, Some(0))]).is_empty());
        assert_eq!(forgets(&[(0, Some(0)), (1, None), (2, Some(0)), (3, Some(5))]), [(2, vec![0, 5])]);
        // A long run in pieces of FORGET_PAGES_MAX.
        let max = abi::pager::FORGET_PAGES_MAX as u64;
        let long: Vec<(u64, Option<u16>)> = (10..10 + 2 * max + 3).map(|n| (n, Some(n as u16))).collect();
        let sent = forgets(&long);
        assert_eq!(sent.iter().map(|(first, counts)| (*first, counts.len())).collect::<Vec<_>>(), [(10, max as usize), (10 + max, max as usize), (10 + 2 * max, 3)]);
        assert!(sent.iter().all(|(first, counts)| counts.iter().enumerate().all(|(i, &c)| c == (first + i as u64) as u16)));
    }

    /// One page of a swap object, its STOREs and a discard's FORGET on
    /// one channel, in every order the kernel allows: the discard drops
    /// the page under the lock, but sends its FORGET later, so a touch,
    /// a write and a whole eviction (its STORE sent, its count raised)
    /// may come in between. The pager drops its copy only if it has read
    /// as many STOREs as the FORGET says. Checked: the page's latest
    /// bytes are always somewhere - there, or the pager's copy - and the
    /// pager's copy of a page discarded and not stored since is gone
    /// once it has read everything.
    #[test]
    fn a_forget_late_never_drops_a_later_store() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Msg {
            Store(u32),
            Forget(u16),
        }
        // The pager reads one message: a STORE's bytes kept and counted;
        // a FORGET drops the copy only if the counts agree.
        fn read(message: Msg, copy: &mut Option<u32>, pager_count: &mut u16, forgot: &mut u32, later: &mut u32) {
            match message {
                Msg::Store(bytes) => {
                    *copy = Some(bytes);
                    *pager_count = pager_count.wrapping_add(1);
                }
                Msg::Forget(count) if count == *pager_count => {
                    *forgot += u32::from(copy.is_some());
                    *copy = None;
                }
                Msg::Forget(_) => *later += 1,
            }
        }
        let mut total = (0, 0);
        for seed in 1..=300u64 {
            let mut steps = Steps(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            // The kernel: the page (None: Fresh or missing, as `there`
            // says), what the program last wrote (0: zeros), the count.
            let (mut there, mut missing, mut latest, mut kernel_count, mut version) = (Some(0u32), false, 0u32, 0u16, 1u32);
            // Whether the last thing done to the page was a discard: no
            // STORE since, so the pager is to hold nothing at the end.
            let mut discarded_last = false;
            let (mut forgot, mut later) = (0, 0);
            // A discard dropped the page and has not sent its FORGET yet.
            let mut unsent: Option<u16> = None;
            let mut channel: std::collections::VecDeque<Msg> = Default::default();
            // The pager: its copy and its count.
            let (mut copy, mut pager_count): (Option<u32>, u16) = (None, 0);
            for _ in 0..400 {
                match steps.next(6) {
                    // A write (the page fetched back first if missing).
                    0 => {
                        if missing {
                            // Its FILL goes behind what is on the
                            // channel: the pager reads all that first.
                            while let Some(message) = channel.pop_front() {
                                read(message, &mut copy, &mut pager_count, &mut forgot, &mut later);
                            }
                            there = copy;
                            assert_eq!(there, Some(latest), "seed {seed}: the page came back old or lost");
                            missing = false;
                        }
                        there = Some(version);
                        latest = version;
                        version += 1;
                    }
                    // An eviction, whole: STORE sent, then counted.
                    1 => {
                        if let Some(bytes) = there.take() {
                            channel.push_back(Msg::Store(bytes));
                            kernel_count = kernel_count.wrapping_add(1);
                            missing = true;
                            discarded_last = false;
                        }
                    }
                    // A discard's drop, under the lock: the count then.
                    2 if unsent.is_none() => {
                        if there.is_some() || missing {
                            // Waited out the pager's bytes on their way
                            // in: none here, the page simply missing.
                            there = None;
                            missing = false;
                            latest = 0;
                            unsent = Some(kernel_count);
                            discarded_last = true;
                        }
                    }
                    // Its FORGET sent, later.
                    3 => {
                        if let Some(count) = unsent.take() {
                            channel.push_back(Msg::Forget(count));
                        }
                    }
                    // The pager reads.
                    _ => {
                        if let Some(message) = channel.pop_front() {
                            read(message, &mut copy, &mut pager_count, &mut forgot, &mut later);
                        }
                    }
                }
                if missing {
                    let sent = channel.iter().any(|&m| m == Msg::Store(latest));
                    assert!(sent || copy == Some(latest), "seed {seed}: the page's latest bytes are nowhere");
                }
            }
            // Everything sent and read: a page discarded and not stored
            // since leaves the pager nothing.
            if let Some(count) = unsent.take() {
                channel.push_back(Msg::Forget(count));
            }
            while let Some(message) = channel.pop_front() {
                read(message, &mut copy, &mut pager_count, &mut forgot, &mut later);
            }
            if discarded_last {
                assert_eq!(copy, None, "seed {seed}: a discarded page's copy kept");
            }
            if missing {
                assert_eq!(copy, Some(latest), "seed {seed}: the page's latest bytes are lost");
            }
            total.0 += forgot;
            total.1 += later;
        }
        // Not a test of nothing: copies forgotten, and FORGETs that came
        // after a later STORE (the race the counts are for), many times.
        assert!(total.0 > 1000 && total.1 > 100, "{total:?}");
    }
}
