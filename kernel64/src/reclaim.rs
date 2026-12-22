//! Pages given back when memory runs short (K89, E5).
//!
//! The kernel keeps a list of the paged objects (K88): their pages can
//! always be asked of their pagers again, so they are what can be given
//! back. When free frames fall under the pressure level (K86, twice the
//! kernel's reserve), pages are taken from them until free frames are a
//! little above it again:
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
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::PhysAddr;
use kernel64::sync::SpinLock;

use crate::memory_object::MemoryObject;
use crate::{mm, process};

/// Every paged object made, while it lives.
static PAGED: SpinLock<Vec<Weak<MemoryObject>>> = SpinLock::new(Vec::new());
/// How many are in the list (stale ones too): none, nothing to do.
static PAGED_COUNT: AtomicUsize = AtomicUsize::new(0);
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
/// for long.
const BATCH: usize = 64;
/// Frames above the pressure level a reclaim aims for.
const ABOVE: usize = 256;

/// A paged object is made (MEMORY_PAGED).
pub fn paged_made(object: &Arc<MemoryObject>) {
    let mut list = PAGED.lock();
    list.retain(|weak| weak.strong_count() > 0);
    list.push(Arc::downgrade(object));
    PAGED_COUNT.store(list.len(), Ordering::Relaxed);
}

/// Whether any paged object may exist.
pub fn any_paged() -> bool {
    PAGED_COUNT.load(Ordering::Relaxed) > 0
}

/// Frames to give back now: how far free frames are under the aim.
fn wanted() -> usize {
    mm::with_frames(|frames| {
        let aim = frames.reserve().saturating_mul(2) + ABOVE;
        if crate::pressure::low(frames.free_frames(), frames.reserve()) { aim.saturating_sub(frames.free_frames()) } else { 0 }
    })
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

/// Gives back up to `want` pages: clean ones first, then swap pages.
fn reclaim(want: usize) {
    if RUNNING.swap(true, Ordering::Acquire) {
        return;
    }
    let objects: Vec<Arc<MemoryObject>> = PAGED.lock().iter().filter_map(Weak::upgrade).collect();
    let mut given = 0;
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
            given += take_pages(object, want - given);
        }
    }
    RUNNING.store(false, Ordering::Release);
    say();
}

/// Up to `want` pages of `object`, from its hand on: how many went.
fn take_pages(object: &Arc<MemoryObject>, want: usize) -> usize {
    let Some(paged) = object.pager() else { return 0 };
    let pages = paged.pages();
    let mut mappings = paged.mappings();
    // MUTANT (never pushed): pagecheck's object (clean, 512 pages) only,
    // a 20 ms window after the look at the mappings.
    if !paged.swap && pages == 512 {
        let until = crate::threads::now_ns() + 20_000_000;
        while crate::threads::now_ns() < until {
            core::hint::spin_loop();
        }
    }
    let mut given = 0;
    for _ in 0..pages {
        if given >= want {
            break;
        }
        let n = paged.hand.fetch_add(1, Ordering::Relaxed) % pages;
        let Some(frame) = paged.begin_eviction(n) else { continue };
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
            break;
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
    given
}

/// A page's frame given back, and its maker's count of it.
fn free(object: &MemoryObject, frame: PhysAddr) {
    // MUTANT (never pushed): a freed frame poisoned, so a mapping left
    // on it reads 0xA5, not the bytes it had.
    // SAFETY: the frame is no one's now (that is what is tested).
    unsafe { kernel64::memory::addr::phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0xA5, kernel64::memory::addr::PAGE_SIZE as usize) };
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
