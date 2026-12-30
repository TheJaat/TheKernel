//! Pages given back when memory runs short (K89, E5).
//!
//! The kernel keeps a list of the paged objects (K88): their pages can
//! always be asked of their pagers again, so they are what can be given
//! back. When free frames fall under the swap level (three times the
//! kernel's reserve since swap-restart-1; it was the pressure level, K86,
//! twice the reserve - `memory::reclaim_level` says why), pages are taken
//! from them until free frames are a little above it again:
//!
//!   1. clean pages first: those of objects nothing maps writable (a
//!      file's pages, say), which the pager can fill again as they were;
//!   2. then a swap object's pages (E5): each sent to its pager first
//!      (`pager::STORE`), which keeps its bytes - in a file on the disk,
//!      for `swapd` - and gives them back when the page is touched again.
//!
//! Taking a page is done in steps that a touch can never get between:
//! the page is marked Evicting (a touch then waits rather than asking),
//! taken out of every mapping, its bytes sent if it is a swap page, and
//! only then marked missing and its frame freed - and those waiting look
//! again. A STORE is in the pager's channel before any FILL for the same
//! page can be, so the pager always has the bytes it is asked for.
//!
//! Which pages (reclaim-recency-1): a clock, kernel64::memory::clock.
//! One hand goes round all the paged objects - from where the last
//! reclaim stopped, not from the oldest object each time - and a page
//! used since the hand last came by keeps its place for another turn:
//! its accessed bits are read and cleared (`process::Young`), in every
//! mapping of it, and only a page none of them used is taken. Clean
//! pages and swap pages each have a hand of their own (`CLEAN`,
//! `SWAP`), since each kind is gone round in its own pass; an object's
//! own hand is where in it the hand is. Where the tables keep no
//! accessed bit (`paging::Format::accessed_bit`: ARMv7 and the CPUs
//! whose TLB the kernel fills), no page counts as used, and pages go in
//! turn as they did before. What is policy beyond that (whom to make
//! wait, which service to tell to shrink) is the user-space memory
//! manager's (K86), not this.
//!
//! It runs where waiting for the other CPUs is safe: after a system call
//! (syscall.rs), and before a pager's answer takes a frame
//! (MEMORY_SUPPLY), at most a batch at a time.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{PhysAddr, PAGE_SIZE};
use kernel64::memory::clock::{self, Found, Ring};
use kernel64::memory::workingset::{self, Shadows};

use crate::irqlock::IrqLock;
use kernel64::sync::SpinLock;
use crate::memory_object::{MemoryObject, Page, Paged};
use crate::process::{Process, Young};
use crate::{mm, process};

/// Every paged object made, while it lives.
///
/// An IrqLock, not a plain SpinLock (init-watchdog-1): the kernel
/// switches threads at the end of any interrupt, also in the middle of
/// a system call, and a holder of a plain SpinLock switched out leaves
/// every other thread that wants it spinning until the holder is chosen
/// again - each spinner a thread the scheduler may choose first. Under
/// memory pressure every MEMORY_PAGED (each swapped heap's piece since
/// k286-2, each file mapped shared since j79-shared-1) and every reclaim
/// takes this lock: stack-night-2's screenoff64 dump had CPUs 1-3
/// spinning in `paged_made` on it. What is done under it is short (a
/// pass over the list, then a push or a collect), so interrupts off for
/// it cost little.
static PAGED: IrqLock<Vec<Weak<MemoryObject>>> = IrqLock::new(Vec::new());
/// How many live (`MemoryObject`'s drop counts each down): none, nothing
/// to do. It was the list's length, dead ones too - pruned only when the
/// next was made, so once a boot had made one, reclaim was asked of after
/// every system call (with `due`, only while memory is short) for ever.
static LIVE: kernel64::memory::paged::Live = kernel64::memory::paged::Live::new();
/// One reclaim at a time: the others go on.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Pages given back so far: clean, and sent to a pager first.
pub static DROPPED: AtomicU64 = AtomicU64::new(0);
pub static STORED: AtomicU64 = AtomicU64::new(0);
/// The counts last said on the log.
static SAID: AtomicU64 = AtomicU64::new(0);
/// Whether a page sent to a pager has been said yet.
static STORED_SAID: AtomicBool = AtomicBool::new(false);

/// The pages reclaim took, as shadows, and those asked for again soon
/// after, made active (mem-fast-3, kernel64::memory::workingset): an
/// active page is not taken until a 64th of memory more was taken
/// elsewhere. Never under a paged object's pages lock (`refaulted` is
/// called after it). Interrupts off while held (`IrqLock`, as PAGED's):
/// reclaim's look on one CPU and pagers' answers on others take it, and
/// a holder switched away at an interrupt would leave them spinning.
static SHADOWS: IrqLock<Shadows> = IrqLock::new(Shadows::new());

/// Pages asked for again soon after reclaim took them, in all, and how
/// many of those the log has said (`refaulted`).
static BACK_SOON: AtomicU64 = AtomicU64::new(0);
static BACK_SOON_SAID: AtomicU64 = AtomicU64::new(0);

/// The tick of the last reclaim that took nothing while nothing held it
/// up (no pager's channel full), u64::MAX before any: reclaim runs again
/// only on a later tick (mem-fast-3). Every page there was in use - an
/// active page among them, or the clock's second chance - and looking
/// at all of them again after every system call, as it did, freed
/// nothing and cost every program its CPU: memory short is said by
/// the toucher's wait (`stalled`, then memd), not by a CPU spinning.
static EMPTY_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Page `n` of `paged` asked for by a toucher and given again (its FILL
/// answered, `Paged::supply`): active if reclaim took it soon before
/// (`workingset`). Said on the log at the first such page and each
/// 4096 after.
pub fn refaulted(paged: &Paged, n: u64) {
    let key = workingset::key(paged as *const Paged as usize, n);
    if !SHADOWS.lock().refault(key, total_frames()) {
        return;
    }
    let soon = BACK_SOON.fetch_add(1, Ordering::Relaxed) + 1;
    let said = BACK_SOON_SAID.load(Ordering::Relaxed);
    if (said == 0 || soon >= said + 4096) && BACK_SOON_SAID.compare_exchange(said, soon, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        kprintln!("[memory] reclaim: {soon} pages asked for again soon after they were taken - in use: each kept a while (mem-fast-3)");
    }
}

/// Pages taken at most in one go: a system call's return is not held up
/// for long. 256 KiB, in the kernel's pages (64 of 4 KiB, 16 of 16 KiB,
/// 4 of 64 KiB): it was 64 pages whatever their size, and with 64 KiB
/// pages one go sent 4 MiB of STOREs - each its own kernel message -
/// into a pager's queue at once (k161-pagesize-2). The aim above the
/// swap level, ABOVE, is `memory::reclaim_level`'s now (swap-stall-1),
/// scaled to the page size there.
const BATCH: usize = pages_of(256 << 10);

/// `bytes` in the kernel's pages, at least one.
const fn pages_of(bytes: u64) -> usize {
    let pages = (bytes / PAGE_SIZE) as usize;
    if pages > 0 { pages } else { 1 }
}

/// A paged object is made (MEMORY_PAGED).
pub fn paged_made(object: &Arc<MemoryObject>) {
    // Counted once, and down again by its drop (`paged_gone`).
    if object.list_for_reclaim() {
        LIVE.made();
    }
    let mut list = PAGED.lock();
    list.retain(|weak| weak.strong_count() > 0);
    list.push(Arc::downgrade(object));
}

/// A paged object that `paged_made` counted is gone (its drop).
pub fn paged_gone() {
    LIVE.gone();
}

/// Whether any paged object exists.
pub fn any_paged() -> bool {
    LIVE.any()
}

/// Whether free frames were under the swap level - reclaim wanted
/// (`reclaim_level::short` is `wanted() > 0`: that crate's
/// `the_pressure_signal_and_reclaim_start_at_one_level`) - when the
/// allocator last looked: at every `mm::with_frames`, through which
/// programs' frames are all taken, and at every tick on CPU 0 (the
/// pressure check's look), whatever took frames meanwhile.
static DUE: AtomicBool = AtomicBool::new(false);

/// `mm::with_frames`'s look, after each use of the allocator. Written
/// only when it changes: the line is read on every system call's way
/// back.
pub fn note_free(free: usize, reserve: usize) {
    let due = kernel64::memory::reclaim_level::short(free, reserve);
    if DUE.load(Ordering::Relaxed) != due {
        DUE.store(due, Ordering::Relaxed);
    }
}

/// Whether a system call's way back is to run `run` (spawn-fast-1's
/// second round): paged objects there, and memory short at the last
/// look. `any_paged` alone stayed true once any paged object had been
/// made - a swap file or a pager, on most machines - and every call
/// then took the slow way back for nothing. Memory turning short while
/// no frame is taken through `with_frames` is seen by the next tick at
/// most; `run` itself asks the allocator, as before, and so do a pager's
/// answer (`make_room`) and a first touch (`short`).
pub fn due() -> bool {
    DUE.load(Ordering::Relaxed) && any_paged()
}

/// Frames to give back now: how far free frames are under the aim, once
/// they are under the swap level (`memory::reclaim_level`). That level is
/// 3 x reserve, not 2 x reserve as it was: hole B, the user's choice of
/// 2026-12-24 (a wider margin, swap-restart-1); the pressure signal is
/// ready under the same level (swap-stall-1). A
/// program swapping now waits with twice the reserve and 256 frames
/// still above the reserve, the room a restarted file service has to
/// start in.
fn wanted() -> usize {
    mm::with_frames(|frames| kernel64::memory::reclaim_level::wanted(frames.free_frames(), frames.reserve()))
}

/// After a system call: a batch given back, if memory is short.
pub fn run() {
    if !any_paged() {
        return;
    }
    let want = wanted();
    if want > 0 && EMPTY_AT.load(Ordering::Relaxed) != crate::interrupts::ticks() {
        reclaim(want.min(BATCH));
    }
}

/// Before a pager's answer takes a frame: room made first, if short.
pub fn make_room() {
    run();
}

/// Whether memory is still short of what reclaim aims for, with paged
/// objects there to take pages of (K208): a zero-filled first touch
/// then waits for the pages sent to their pager rather than take the
/// last frames.
pub fn short() -> bool {
    any_paged() && wanted() > 0
}

/// Pages given back so far, in all: dropped clean ones and ones sent to
/// their pager. Moving, reclaim is getting somewhere.
pub fn given() -> u64 {
    DROPPED.load(Ordering::Relaxed) + STORED.load(Ordering::Relaxed)
}

/// `given()` when a first touch last stopped waiting because nothing was
/// given back (swapd-safe-1); u64::MAX before any.
static STALLED_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether reclaim has given nothing back since a first touch last found
/// it stalled: then waiting for it again is for nothing.
pub fn stalled() -> bool {
    given() == STALLED_AT.load(Ordering::Relaxed)
}

/// Notes reclaim stalled at `given` pages given back.
pub fn note_stalled(given: u64) {
    STALLED_AT.store(given, Ordering::Relaxed);
}

/// Whether the last reclaim gave back less than it wanted because a
/// pager's channel was full (m5-swap-1): swap pages are there to take,
/// and are waiting only for their pager to read what it was sent - it
/// is behind, not out of pages. A first touch then waits longer before
/// it calls reclaim stalled.
static HELD_UP: AtomicBool = AtomicBool::new(false);

/// The swap hand's passes of the list's end since a pager's channel was
/// last found full (`clock::held_up`).
static ROUNDS_SINCE_FULL: AtomicU32 = AtomicU32::new(0);

/// `HELD_UP`: reclaim is held up by a pager that has not read its
/// STOREs yet.
pub fn held_up() -> bool {
    HELD_UP.load(Ordering::Relaxed)
}

/// Gives back up to `want` pages: clean ones first, then swap pages,
/// each kind by its own hand round the list (kernel64::memory::clock).
fn reclaim(want: usize) {
    if RUNNING.swap(true, Ordering::Acquire) {
        return;
    }
    // The list's objects, held for the reclaim, in a vector kept between
    // reclaims (`OBJECTS`): one allocation in all, not one a reclaim.
    let mut objects = core::mem::take(&mut *OBJECTS.lock());
    objects.extend(PAGED.lock().iter().filter_map(Weak::upgrade));
    let now = crate::interrupts::ticks();
    let total = total_frames();
    let mut given = 0;
    let mut full = false;
    let mut rounds = 0;
    for (swap, at) in [(false, &CLEAN), (true, &SWAP)] {
        if given >= want {
            break;
        }
        // The bits cleared since the hand last passed the list's end, not
        // forgotten yet: every CPU forgets them when it next does
        // (`Ring::round`) - one shootdown per process and turn of the
        // hand, not per reclaim, which runs after every system call
        // while memory is short.
        let young = core::mem::replace(&mut *at.young.lock(), Young::new());
        let mut hand = Hand::new(&objects, swap, now, total, young);
        let swept = clock::sweep(&mut hand, at.find(&objects), want - given);
        at.rest(&objects, swept.at);
        *at.young.lock() = core::mem::replace(&mut hand.young, Young::new());
        given += swept.taken;
        full |= swept.full;
        if swap {
            rounds = hand.rounds;
        }
    }
    // Not only this reclaim's say (reclaim-recency-1): a sweep that
    // stopped short of the full object has not seen it read up.
    let (held_up, since) = clock::held_up(HELD_UP.load(Ordering::Relaxed), ROUNDS_SINCE_FULL.load(Ordering::Relaxed), full, given >= want, rounds);
    HELD_UP.store(held_up, Ordering::Relaxed);
    ROUNDS_SINCE_FULL.store(since, Ordering::Relaxed);
    // Nothing to take, and nothing holding it up: not again this tick.
    EMPTY_AT.store(if given == 0 && !full { now } else { u64::MAX }, Ordering::Relaxed);
    // Let go here, not under the lock: a last hold may free an object.
    objects.clear();
    *OBJECTS.lock() = objects;
    RUNNING.store(false, Ordering::Release);
    say();
}

/// The vector `reclaim` holds the list's objects in, kept between
/// reclaims for its room (empty between them). Taken only by the one
/// reclaim running (`RUNNING`), as `At::young`.
static OBJECTS: SpinLock<Vec<Arc<MemoryObject>>> = SpinLock::new(Vec::new());

/// The machine's frames, asked of the frame allocator once.
fn total_frames() -> u64 {
    static TOTAL: AtomicU64 = AtomicU64::new(0);
    match TOTAL.load(Ordering::Relaxed) {
        0 => {
            let total = mm::with_frames(|frames| frames.total_frames()) as u64;
            TOTAL.store(total, Ordering::Relaxed);
            total
        }
        total => total,
    }
}

/// Where one kind's hand is between reclaims: the object it is in, by
/// its address, and that object's place in the list then - the place
/// is where the hand goes on from if the object is gone meanwhile (the
/// list only loses objects that died, and gains new ones at its end).
/// Changed only under RUNNING.
struct At {
    object: AtomicUsize,
    index: AtomicUsize,
    /// The accessed bits its looks cleared since it last passed the
    /// list's end. Taken only by the one reclaim running (`RUNNING`), so
    /// never waited for: a plain lock, not an IrqLock, whose interrupts
    /// masked and unmasked twice a pass cost a reclaim more on AArch64
    /// under TCG than its looks (reclaim-recency-1's second round).
    young: SpinLock<Young>,
}

/// The clean pages' hand, and the swap pages'.
static CLEAN: At = At::new();
static SWAP: At = At::new();

impl At {
    const fn new() -> At {
        At { object: AtomicUsize::new(0), index: AtomicUsize::new(0), young: SpinLock::new(Young::new()) }
    }

    /// The hand's object's place in `objects` now.
    fn find(&self, objects: &[Arc<MemoryObject>]) -> usize {
        let object = self.object.load(Ordering::Relaxed);
        objects.iter().position(|o| Arc::as_ptr(o) as usize == object).unwrap_or_else(|| self.index.load(Ordering::Relaxed))
    }

    /// The hand rests in `objects[at]`.
    fn rest(&self, objects: &[Arc<MemoryObject>], at: usize) {
        if let Some(object) = objects.get(at) {
            self.object.store(Arc::as_ptr(object) as usize, Ordering::Relaxed);
            self.index.store(at, Ordering::Relaxed);
        }
    }
}

/// One pass of one kind - clean pages, or swap pages - as the clock
/// sees it (`clock::Ring`). Builds nothing per object: what the clock
/// asks of an object is worked out when the hand comes to it.
struct Hand<'a> {
    objects: &'a [Arc<MemoryObject>],
    /// Swap pages, or clean ones.
    swap: bool,
    /// The tick, for `Paged::held`.
    now: u64,
    /// The machine's frames, for `clock::in_turn`.
    total: u64,
    /// Objects whose pager's channel refused a page in this pass: left
    /// for the rest of it. Seldom more than one.
    full: Vec<usize>,
    /// The object the hand is in, and its mappings as last looked at.
    mappings: Option<(usize, Mappings)>,
    /// The object the hand is in, and whether its pages go in turn, with
    /// no second chance: its maker holds most of memory
    /// (`clock::in_turn`).
    in_turn: Option<(usize, bool)>,
    /// Pages there, found ahead under one hold of the object's pages'
    /// lock (`Paged::present`): the object, the page the scan began at,
    /// and (page, frame) in order - every page there from that one on, up
    /// to the last found.
    found: (usize, u64, Vec<(u64, PhysAddr)>),
    /// The accessed bits cleared since the hand last passed the list's
    /// end, for every CPU to forget when it next does.
    young: Young,
    /// Its passes of the list's end in this sweep (`clock::held_up`).
    rounds: u32,
}

/// Pages found ahead at once (`Hand::found`), and looked at, at most,
/// under one hold of an object's pages' lock.
const FOUND: usize = 32;
const SCAN: u64 = 512;

impl<'a> Hand<'a> {
    /// The pass over `objects` for swap pages (`swap`) or clean ones,
    /// at tick `now`, the machine having `total` frames.
    fn new(objects: &'a [Arc<MemoryObject>], swap: bool, now: u64, total: u64, young: Young) -> Hand<'a> {
        Hand { objects, swap, now, total, full: Vec::new(), mappings: None, in_turn: None, found: (usize::MAX, 0, Vec::with_capacity(FOUND)), young, rounds: 0 }
    }

    /// Whether object `i`'s pages go in turn (`in_turn`), worked out
    /// once while the hand is in it.
    ///
    /// By its maker's account, which is the program that uses it for a
    /// heap's swap piece (its maker and its only toucher: swapcheck's 160
    /// MiB is nine pieces, none a quarter alone). Not for the objects
    /// whose maker is a service holding them for others: a FILE object
    /// (j79-shared-1) is the file service's, charged to it, and mapped by
    /// whoever shares the file - the file service holding much of memory
    /// says nothing of how those programs use each page. Those keep their
    /// second chance; a clean object (code, read-only files) is charged
    /// to nobody and keeps it too.
    fn in_turn(&mut self, i: usize) -> bool {
        match self.in_turn {
            Some((at, in_turn)) if at == i => in_turn,
            _ => {
                let object = &self.objects[i];
                let in_turn = !object.pager().is_some_and(|paged| paged.file)
                    && object.account().is_some_and(|account| clock::in_turn(account.used(), self.total));
                self.in_turn = Some((i, in_turn));
                in_turn
            }
        }
    }
}

/// A paged object's mappings, as last looked at: (process, start), and
/// how many had been added then (`Paged::mappings`).
type Mappings = (Vec<(Arc<Process>, u64)>, u64);

/// Object `i`'s mappings (`paged`'s), kept in `slot` while the hand is
/// in it, and looked at again if any was added since the last look
/// (evict-race-1).
fn mappings_of<'m>(slot: &'m mut Option<(usize, Mappings)>, paged: &Paged, i: usize) -> &'m Vec<(Arc<Process>, u64)> {
    if slot.as_ref().is_none_or(|(at, _)| *at != i) {
        *slot = Some((i, paged.mappings()));
    }
    let (_, mappings) = slot.as_mut().expect("just set");
    paged.mappings_since(mappings);
    &mappings.0
}

impl Ring for Hand<'_> {
    fn objects(&self) -> usize {
        self.objects.len()
    }

    fn pages(&self, i: usize) -> u64 {
        let object = &self.objects[i];
        let Some(paged) = object.pager() else { return 0 };
        // Clean: nothing maps it writable, so every page is as the pager
        // gave it. A swap object's pages are written: they go to the
        // pager first.
        if paged.swap != self.swap || (!self.swap && !object.writable_mapped_now_none()) {
            return 0;
        }
        // Its pager gave a page back within the second: it keeps nothing
        // now, and a page sent would come straight back (K288,
        // swap-limits-1).
        if self.swap && paged.held(self.now) {
            return 0;
        }
        // Its pager gone (k88-restart-1): a page dropped now could not be
        // filled again until a new one is attached, if ever - a program
        // whose pages were all read before its file service died would
        // be ended by memory short. Kept.
        if !paged.has_pager() {
            return 0;
        }
        // Its pager's channel refused a page in this pass (`look`).
        if self.full.contains(&i) {
            return 0;
        }
        paged.pages()
    }

    /// The pages there from `from` on, found ahead in batches under one
    /// hold of the object's pages' lock each.
    fn next(&mut self, i: usize, from: u64, to: u64) -> u64 {
        let Some(paged) = self.objects[i].pager() else { return to };
        let (at, began, found) = &mut self.found;
        if *at == i && from >= *began {
            // What was found ahead, if it reaches this far.
            let passed = found.iter().position(|&(n, _)| n >= from).unwrap_or(found.len());
            found.drain(..passed);
            if let Some(&(n, _)) = found.first() {
                return n.min(to);
            }
        }
        *at = i;
        let mut from = from;
        loop {
            found.clear();
            *began = from;
            let stopped = paged.present(from, to, SCAN, found);
            if let Some(&(n, _)) = found.first() {
                return n;
            }
            // Not one there in SCAN pages: the lock let go, and on - unless
            // the list ended first.
            if stopped >= to || stopped <= from {
                return to;
            }
            from = stopped;
        }
    }

    fn hand(&self, i: usize) -> u64 {
        self.objects[i].pager().map_or(0, |paged| paged.hand.load(Ordering::Relaxed))
    }

    fn set_hand(&mut self, i: usize, page: u64) {
        if let Some(paged) = self.objects[i].pager() {
            paged.hand.store(page, Ordering::Relaxed);
        }
    }

    /// Past the list's end: every CPU forgets the entries whose bits
    /// were cleared since the last time, before the hand comes back to
    /// any of them. No lock is held between looks.
    fn round(&mut self) {
        self.young.forget();
        self.rounds = self.rounds.saturating_add(1);
    }

    /// Page `n` of object `i`: kept if used since the hand last came by,
    /// else taken - out of every mapping, sent to its pager first if it
    /// is a swap page, and its frame freed.
    fn look(&mut self, i: usize, n: u64) -> Found {
        let objects = self.objects;
        let object = &objects[i];
        let Some(paged) = object.pager() else { return Found::Absent };
        // Found ahead (`next`), as it was then: begin_eviction below looks
        // again under the lock.
        let found = match &self.found {
            (at, _, found) if *at == i => found.iter().find(|(page, _)| *page == n).map(|&(_, frame)| frame),
            _ => None,
        };
        let frame = match found {
            Some(frame) => frame,
            None => match paged.page(n) {
                Page::Present(frame) => frame,
                _ => return Found::Absent,
            },
        };
        // A swap page goes only if its STORE can: the pager's channel is
        // looked at before the page is taken out of its mappings
        // (swap-stall-1). Looked at only after, as it was, each reclaim
        // while swapd was behind unmapped a page, copied it into a
        // message the channel refused, and put it back - and reclaim
        // runs after every system call while memory is short: in round
        // 5's aarch64-swap-test it ran ~6000 times a second with swapd's
        // channel full, each time a TLB invalidation and the toucher's
        // fault again, while swapd, which was to empty the channel,
        // waited for the CPU. Now the page is not touched at all.
        //
        // The look is made at a page that is there, and the hand moves
        // past it (`Found::Full`): the page is left for the hand's next
        // round, so the order pages go in is as it was. Looked at before
        // the hand moved, the hand waited at the page and evicted
        // strictly in order - and a program reading its memory in order,
        // as swapcheck does, found every page gone just before it got
        // there: 48763 STOREs by the end of swapcheck 160's first run,
        // not ~16000, and its read back three times slower (a boot of
        // that version). (The channel can still fill between the look
        // and the send: the page is then kept, below, as before.)
        // The rest of the object is left for this sweep, not looked at
        // again if the hand comes round to it (`pages`): the others' pages
        // go meanwhile.
        if paged.swap && !paged.can_store() {
            self.full.push(i);
            return Found::Full;
        }
        // Used since the hand last came by, in any mapping: kept, the
        // bits cleared - its second chance. Not for a program holding
        // most of memory: its pages go in turn (`clock::in_turn`).
        // An active page is not taken yet, used since or not (mem-fast-3:
        // asked for again soon after it was taken - `workingset`).
        let key = workingset::key(paged as *const Paged as usize, n);
        if SHADOWS.lock().active(key) {
            return Found::Used;
        }
        if !self.in_turn(i) && self.young.used(mappings_of(&mut self.mappings, paged, i), object, n, frame) {
            return Found::Used;
        }
        let Some(evicting) = paged.begin_eviction(n) else { return Found::Absent };
        // Another frame since it was found (filled again meanwhile): its
        // bits were not the ones read. Left for the next round.
        if evicting != frame {
            paged.end_eviction(n, true);
            return Found::Absent;
        }
        // A mapping made since the look above may hold the page
        // (evict-race-1): looked at again.
        for (process, start) in mappings_of(&mut self.mappings, paged, i) {
            process::unmap_paged(process, object, *start, n, frame);
        }
        // A swap page's bytes to its pager first; if its channel will
        // not take them, the page stays (and is mapped again when next
        // touched).
        if paged.swap && !paged.store(n, frame) {
            paged.end_eviction(n, true);
            self.full.push(i);
            return Found::Full;
        }
        // Its shadow before the page is Missing (the review): a toucher
        // asking for it at once, and a quick pager, could else place it
        // before the shadow was there - a refault missed.
        SHADOWS.lock().taken(key);
        paged.end_eviction(n, false);
        free(object, frame);
        if paged.swap {
            STORED.fetch_add(1, Ordering::Relaxed);
        } else {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        Found::Taken
    }
}

/// A page's frame given back, and its maker's count of it.
fn free(object: &MemoryObject, frame: PhysAddr) {
    mm::with_frames(|frames| frames.free(frame));
    if let Some(account) = object.account() {
        account.uncharge(1);
    }
}

/// On the log, now and then: what was given back so far.
fn say() {
    let (dropped, stored) = (DROPPED.load(Ordering::Relaxed), STORED.load(Ordering::Relaxed));
    let total = dropped + stored;
    // At the first, at the first sent to a pager, and then every 4096
    // pages.
    let last = SAID.load(Ordering::Relaxed);
    let first_stored = stored > 0 && !STORED_SAID.swap(true, Ordering::Relaxed);
    if total > 0 && (last == 0 || first_stored || total >= last + 4096) && SAID.compare_exchange(last, total, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        kprintln!("[memory] memory short: {dropped} clean pages of paged objects given back, {stored} sent to their pagers first (K89, E5)");
    }
}
