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
//! Which pages, of which object: each object has a hand that moves on
//! from where it stopped - every page gets its turn, and the one just
//! filled is the last to go. What is policy beyond that (whom to make
//! wait, which service to tell to shrink) is the user-space memory
//! manager's (K86), not this.
//!
//! It runs where waiting for the other CPUs is safe: after a system call
//! (syscall.rs), and before a pager's answer takes a frame
//! (MEMORY_SUPPLY), at most a batch at a time.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::memory::addr::{PhysAddr, PAGE_SIZE};

use crate::irqlock::IrqLock;
use crate::memory_object::MemoryObject;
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
    if want > 0 {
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

/// `HELD_UP`: reclaim is held up by a pager that has not read its
/// STOREs yet.
pub fn held_up() -> bool {
    HELD_UP.load(Ordering::Relaxed)
}

/// Gives back up to `want` pages: clean ones first, then swap pages.
fn reclaim(want: usize) {
    if RUNNING.swap(true, Ordering::Acquire) {
        return;
    }
    let objects: Vec<Arc<MemoryObject>> = PAGED.lock().iter().filter_map(Weak::upgrade).collect();
    let mut given = 0;
    let mut full = false;
    let now = crate::interrupts::ticks();
    for swap in [false, true] {
        for object in &objects {
            if given >= want {
                break;
            }
            let Some(paged) = object.pager() else { continue };
            // Clean: nothing maps it writable, so every page is as the
            // pager gave it. A swap object's pages are written: they go
            // to the pager first.
            if paged.swap != swap || (!swap && !object.writable_mapped_now_none()) {
                continue;
            }
            // Its pager gave a page back within the second: it keeps
            // nothing now, and a page sent would come straight back
            // (K288, swap-limits-1).
            if swap && paged.held(now) {
                continue;
            }
            // Its pager gone (k88-restart-1): a page dropped now could not
            // be filled again until a new one is attached, if ever - a
            // program whose pages were all read before its file service
            // died would be ended by memory short. Kept.
            if !paged.has_pager() {
                continue;
            }
            let (taken, stopped) = take_pages(object, want - given);
            given += taken;
            full |= stopped;
        }
    }
    HELD_UP.store(given < want && full, Ordering::Relaxed);
    RUNNING.store(false, Ordering::Release);
    say();
}

/// Up to `want` pages of `object`, from its hand on: how many went, and
/// whether it stopped at its pager's full channel.
fn take_pages(object: &Arc<MemoryObject>, want: usize) -> (usize, bool) {
    let Some(paged) = object.pager() else { return (0, false) };
    let pages = paged.pages();
    let mut mappings = paged.mappings();
    let mut given = 0;
    for _ in 0..pages {
        if given >= want {
            break;
        }
        let n = paged.hand.fetch_add(1, Ordering::Relaxed) % pages;
        let Some(frame) = paged.begin_eviction(n) else { continue };
        // A swap page goes only if its STORE can: the pager's channel is
        // looked at before the page is taken out of its mappings
        // (swap-stall-1). Looked at only after, as it was, each reclaim
        // while swapd was behind unmapped a page, copied it into a
        // message the channel refused, and put it back - and reclaim
        // runs after every system call while memory is short: in round
        // 5's aarch64-swap-test it ran ~6000 times a second with swapd's
        // channel full, each time a TLB invalidation and the toucher's
        // fault again, while swapd, which was to empty the channel,
        // waited for the CPU. Now the page is only marked and unmarked,
        // still mapped.
        //
        // The look is after the hand has moved on to a page that is
        // there, as the refused STORE was: the page is left for the
        // hand's next round, so the order pages go in is as it was.
        // Looked at before the hand moved, the hand waited at the page
        // and evicted strictly in order - and a program reading its
        // memory in order, as swapcheck does, found every page gone just
        // before it got there: 48763 STOREs by the end of swapcheck
        // 160's first run, not ~16000, and its read back three times
        // slower (a boot of that version). (The channel can still fill
        // between the look and the send: the page is then kept, below,
        // as before.)
        if paged.swap && !paged.can_store() {
            paged.end_eviction(n, true);
            return (given, true);
        }
        // A mapping made since the look above may hold the page
        // (evict-race-1): looked at again.
        paged.mappings_since(&mut mappings);
        for (process, start) in &mappings.0 {
            process::unmap_paged(process, object, *start, n, frame);
        }
        // A swap page's bytes to its pager first; if its channel will
        // not take them, the page stays (and is mapped again when next
        // touched).
        if paged.swap && !paged.store(n, frame) {
            paged.end_eviction(n, true);
            return (given, true);
        }
        paged.end_eviction(n, false);
        free(object, frame);
        given += 1;
        if paged.swap {
            STORED.fetch_add(1, Ordering::Relaxed);
        } else {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    (given, false)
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
