//! Memory objects: physical pages as a kernel object.
//!
//! A memory object is a list of physical frames. A handle to one lets a
//! process map those frames into its address space - and two processes
//! mapping the same object see the same bytes, with no copying: what
//! one writes, the other reads. That is how large data moves between
//! processes (pixels, file contents, network packets), where copying it
//! through channel messages would cost too much.
//!
//! Lifetime: the frames are freed when the last reference goes - and a
//! mapping is a reference, not just a handle. Closing the handle of an
//! object that is still mapped leaves the mapping working; the pages go
//! once the mapping is gone too. So no process can ever be left with a
//! mapping of a page that was freed and reused for something else.
//!
//! Most objects own their frames. A device object instead names fixed
//! physical memory - the framebuffer - and frees nothing.
//!
//! A composed object (spawn-5) is made of pages of other objects, all
//! sealed: their frames, not copies, and it holds the objects it took
//! them from, so the frames stay while it does. It is sealed itself, so
//! no page of it is ever written. That is how a program's image shares
//! libc.so's pages with every other program's: imaged composes each
//! image of the program's own pages and those of one sealed copy of the
//! library.
//!
//! A paged object (K88) has no frames to begin with: each page is asked
//! of a program, its pager, the first time it is touched, and may be
//! dropped again when memory runs low (K89) - after the pager has been
//! given its bytes, for a swap object (E5). Its pages are in `Paged`.
//!
//! A clean paged object (J29 part 2, `abi::pager::CLEAN`) is a file's
//! bytes as they were when it was made: sealed from the start, its pages
//! counted against nobody and given back first when memory runs low,
//! since its pager - the file service - fills them again as they were.
//! A program can be started from one: its read-only pages are then the
//! object's, read in only when first touched (`process::file_fault`).
//! Made another program's own by MEMORY_COMPOSE (its maker's limit and
//! priority for what is started from it), it is an alias: an object of
//! no frames of its own that is the clean object whole (`alias`).
//!
//! A mixed object (j29-paged-2) is what imaged makes of a linked program
//! with a big library or a big program file: MEMORY_COMPOSE of pieces of
//! plain sealed memory (the image's own pages, zeroes, small libraries'
//! copies) and pieces of clean paged objects (the big files' read-only
//! pages, never read by imaged). It has no frames of its own, and no
//! frames list: its pages are its pieces' (`mixed`, `piece_page`). Only a
//! program is started from one - it is never mapped, copied, given to a
//! device, composed again or marked linked - and the loader maps each
//! clean piece's pages at their first touch, as a clean program file's.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use alloc::sync::{Arc, Weak};

use kernel64::account::Account;
use kernel64::memory::addr::{phys_to_virt, PhysAddr, BIG_PAGE_FRAMES, BIG_PAGE_ORDER, PAGE_SIZE};
use kernel64::paging::Flags;

use crate::irqlock::IrqLock;
use crate::mm;
use crate::threads::WaitQueue;

// A paged object's pages, and the decisions made under their lock: in
// the library, host-tested (k92-objects-1).
pub use kernel64::memory::paged::{Clean, Discard, Fill, Forgets, Page};
use kernel64::memory::paged::{Pages, Room};

/// Why a Fresh page could not be filled (K208).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ZeroRefused {
    /// The account is at its limit: the toucher is ended for it.
    OverLimit,
    /// No frame free: the toucher waits for memory, as for reserved memory.
    NoFrame,
}

/// A paged object's pages, and its pager (K88).
pub struct Paged {
    /// Bytes; only ever larger (`grow`).
    size: AtomicU64,
    pages: IrqLock<Pages>,
    /// The channel end the kernel asks on; the pager reads the other.
    /// Replaced by MEMORY_ATTACH once the pager is gone (k88-restart-1).
    /// Taken after the pages' lock when both are held.
    pager: IrqLock<crate::ipc::Object>,
    /// The key in each message to the pager: MEMORY_PAGED's, or the
    /// attached pager's.
    key: AtomicU64,
    /// Since when its pager has been gone, in nanoseconds of the clock
    /// (k88-restart-1, `kernel64::memory::paged::orphan_deadline`):
    /// HAS_PAGER while it has one, NO_PAGER_TO_COME once told none will
    /// come. Set when the kernel first finds the pager's end closed.
    orphaned: AtomicU64,
    /// A swap object (E5): pages written by programs, kept by the pager.
    pub swap: bool,
    /// Pages never stored are zero-filled here, not asked for (K208).
    pub zero: bool,
    /// A clean object (J29 part 2, `abi::pager::CLEAN`): a file's bytes,
    /// sealed from the start, counted against nobody.
    pub clean: bool,
    /// A file's shared object (j79-shared-1, `abi::pager::FILE`): its
    /// pages' writes tracked (`Pages`' dirty marks), a clean page dropped
    /// with a DROP rather than a STORE, and every pager call needing
    /// `rights::PAGER`.
    pub file: bool,
    /// A FILE object's STOREs and DROPs sent so far, all pages together,
    /// wrapping - changed only by `end_eviction`, under the pages' lock:
    /// what SUPPLY_TAKE_DIRTY tells its pager, which counts those it read,
    /// so that it knows whether a page's bytes are still on their way.
    sent: AtomicU32,
    /// Woken when a page arrives or an eviction ends.
    pub changed: WaitQueue,
    /// Where it is mapped: (process, start), for an eviction to take a
    /// page out of every mapping. Stale entries are passed over.
    mapped: IrqLock<Vec<(Weak<crate::process::Process>, u64)>>,
    /// Mappings added so far (evict-race-1): an eviction that looked at
    /// `mapped` before a page was Evicting looks again if this moved -
    /// a mapping made meanwhile may have mapped the page.
    mapped_count: AtomicU64,
    /// Where the next eviction looks first.
    pub hand: AtomicU64,
    /// A swap object's (K288, TheTaaJ's swap-limits-1): reclaim passes
    /// it over until this tick. Set when its pager gives a page back -
    /// the pager keeps nothing now (the disk full), so a page sent would
    /// come straight back: sending them anyway was a loop, every frame
    /// freed taken again a moment later, memory never really short and
    /// the program never ended for it (swaplimit64-test's first boot:
    /// three million STOREs in four minutes, all given back). Passed
    /// over, the shortage is real and the kernel's own answer to it
    /// comes (memd). A tick, not a flag, so that no call is needed to
    /// end it: once the pager keeps pages again it gives none back, and
    /// the hold runs out.
    held_until: AtomicU64,
    /// Counted among reclaim's live paged objects (`reclaim::paged_made`):
    /// its drop counts it down (`reclaim::paged_gone`).
    listed: AtomicBool,
    /// Who pays for its lists' kernel memory (`Pages::cost` of their
    /// length, the fourth review): its maker, charged before they were
    /// made or grown, given back when it goes. None for an object made
    /// by the kernel itself.
    lists_account: Option<Arc<Account>>,
}

/// What `give_back` did (K288).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GiveBack {
    /// The page is the object's again, from the pager's bytes.
    Taken,
    /// Not taken, and nothing changed: the page is there already (or
    /// Fresh, discarded), or a later STORE of it is on its way to the
    /// pager - whose bytes, not these, are the latest.
    Stale,
}

/// Places in a pager's channel that STOREs leave to FILLs (`can_store`):
/// a toucher's page-in is never refused for a channel full of its
/// program's pages on their way out - only past FILL_ROOM page-ins at
/// once, which then wait a tick as before.
pub const FILL_ROOM: usize = 4;

impl Paged {
    pub fn pages(&self) -> u64 {
        self.size() / PAGE_SIZE
    }

    /// What lists of `pages` pages cost its maker (`Pages::cost`): a
    /// FILE object's have dirty bits, a swap object's STORE counts.
    pub fn lists_cost(pages: u64, file: bool, swap: bool) -> u64 {
        Pages::cost(pages, file, swap)
    }

    /// Its size in bytes: only ever larger (`grow`). Stored under the
    /// pages' lock after the lists grew, so a number below it is a page of
    /// every list by the time the lock is taken to look at it.
    pub fn size(&self) -> u64 {
        self.size.load(Ordering::Acquire)
    }

    /// A FILE object made `pages` long by its pager (MEMORY_SUPPLY's
    /// SUPPLY_GROW, the third review): one object per file, as long as
    /// its longest mapping. Never shorter. The mappings made before keep
    /// their lengths - each was as long as the object then - and lose no
    /// page; a mapping made after maps the whole object. OutOfMemory if
    /// the lists have no room.
    /// The longer lists are made before the pages' lock is taken (the
    /// fourth review: no allocation with interrupts off), and their cost
    /// charged to the maker under it - OutOfMemory past its limit.
    pub fn grow(&self, pages: u64) -> Result<(), abi::Error> {
        if !self.file || pages.checked_mul(PAGE_SIZE).is_none_or(|size| size > abi::MEMORY_MAX) {
            return Err(abi::Error::InvalidArgument);
        }
        let now = self.pages();
        if pages <= now {
            return Ok(());
        }
        // Charged before anything is allocated (the fifth review): the
        // most it can cost - the object only grows meanwhile - settled
        // under the lock. A grow refused never holds uncharged memory.
        let most = Paged::lists_cost(pages, self.file, self.swap).saturating_sub(Paged::lists_cost(now, self.file, self.swap));
        if self.lists_account.as_ref().is_some_and(|account| !account.charge(most)) {
            return Err(abi::Error::OutOfMemory);
        }
        let give_back = |count: u64| {
            if let Some(account) = &self.lists_account {
                account.uncharge(count);
            }
        };
        // Made through the gate as `MemoryObject::paged`'s lists are
        // (k85-half-1): only from above the half of the reserve it keeps.
        let room_bytes = Paged::lists_cost(pages, self.file, self.swap).saturating_mul(PAGE_SIZE);
        let Some(room) = mm::with_heap_share(room_bytes, || Room::new(pages, self.file, self.swap)).flatten() else {
            give_back(most);
            return Err(abi::Error::OutOfMemory);
        };
        let (freed, result) = {
            let mut list = self.pages.lock();
            let now = self.pages();
            if pages <= now {
                give_back(most);
                (room, Ok(()))
            } else {
                match list.grow_with(pages, room) {
                    // Its size never past its lists.
                    Ok(old) if list.len() as u64 == pages => {
                        let cost = Paged::lists_cost(pages, self.file, self.swap).saturating_sub(Paged::lists_cost(now, self.file, self.swap));
                        give_back(most.saturating_sub(cost));
                        self.size.store(pages * PAGE_SIZE, Ordering::Release);
                        (old, Ok(()))
                    }
                    Ok(old) | Err(old) => {
                        give_back(most);
                        (old, Err(abi::Error::OutOfMemory))
                    }
                }
            }
        };
        // The old lists (or the room unused) freed with the lock let go.
        drop(freed);
        result
    }

    /// Page `n`'s state.
    pub fn page(&self, n: u64) -> Page {
        self.pages.lock().get(n as usize).copied().unwrap_or(Page::Missing)
    }

    /// The pages there from `from` on, before `to`, into `found` (its
    /// room at most), under one hold of the pages' lock, which looks at
    /// `scan` pages at most (reclaim-recency-1: reclaim's look took the
    /// lock once per page). Returns the page the scan stopped before.
    pub fn present(&self, from: u64, to: u64, scan: u64, found: &mut Vec<(u64, PhysAddr)>) -> u64 {
        let pages = self.pages.lock();
        let to = to.min(pages.len() as u64).min(from.saturating_add(scan));
        let mut n = from;
        while n < to && found.len() < found.capacity() {
            if let Page::Present(frame) = pages[n as usize] {
                found.push((n, frame));
            }
            n += 1;
        }
        n
    }

    /// `work` with the pages locked: what maps a page holds this, so an
    /// eviction cannot start between the look and the mapping.
    pub fn with_pages<R>(&self, work: impl FnOnce(&mut Pages) -> R) -> R {
        work(&mut self.pages.lock())
    }

    /// Asks the pager for page `n` if nobody has. QueueFull if its
    /// channel has no room now (pages on their way to it, say: ask again
    /// in a moment); PeerClosed if the pager is gone.
    pub fn ask(&self, n: u64) -> Result<(), abi::Error> {
        let mut pages = self.pages.lock();
        match pages.get(n as usize) {
            Some(Page::Missing) => {}
            // Fresh is a ZERO object's alone (made so, or discarded): the
            // toucher zero-fills it and never asks. One in another object
            // would be asked for as missing - not left Fresh, which the
            // toucher's loop would find again and again for ever, spinning
            // (k208-zero-1's "Not done": unreachable today, a guard).
            Some(Page::Fresh) if !self.zero => {}
            Some(_) => return Ok(()),
            None => return Err(abi::Error::InvalidArgument),
        }
        let message = abi::pager::encode(abi::pager::FILL, self.key.load(Ordering::Relaxed), n * PAGE_SIZE);
        // The pager in place under the pages' lock: MEMORY_ATTACH changes
        // it under the same lock, so a page is never left Asked of a
        // pager that was replaced meanwhile (`attach` makes those
        // Missing again).
        let sent = crate::ipc::kernel_send(&self.pager.lock(), &message, Vec::new());
        if sent == Err(abi::Error::PeerClosed) {
            drop(pages);
            self.found_gone();
            return Err(abi::Error::PeerClosed);
        }
        sent?;
        pages[n as usize] = Page::Asked;
        Ok(())
    }

    /// Its pager's end of the channel, as it is now: held while waiting
    /// on it, so that its close can wake the waiter (`wait_while_waited`).
    fn pager_end(&self) -> crate::ipc::Object {
        self.pager.lock().clone()
    }

    /// Whether its pager is there: the other end of its channel open
    /// (k88-restart-1). Reclaim (K89) drops no page of an object whose
    /// pager is gone: nobody could fill it again.
    pub fn has_pager(&self) -> bool {
        !crate::ipc::kernel_peer_closed(&self.pager.lock())
    }

    /// The pager found gone (k88-restart-1): noted, once, with the time
    /// - when a toucher stops waiting for a new one - and every page
    /// asked of it Missing again, its waiters woken to ask the next
    /// pager or give up (`wait_for_pager`). Nothing if a new pager is in
    /// place by now, or the gone one was noted already.
    fn found_gone(&self) {
        let forgot = {
            let mut pages = self.pages.lock();
            let pager = self.pager.lock();
            if !crate::ipc::kernel_peer_closed(&pager) {
                return;
            }
            let now = kernel64::memory::paged::orphaned_at(crate::threads::now_ns());
            if self.orphaned.compare_exchange(kernel64::memory::paged::HAS_PAGER, now, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return;
            }
            pages.forget_asked()
        };
        kprintln!(
            "[memory] a paged object's pager is gone ({} pages waited for): its touchers wait up to {} s for a new one (MEMORY_ATTACH, K88)",
            forgot,
            abi::pager::ORPHAN_WAIT_NS / 1_000_000_000
        );
        self.changed.wake_all();
    }

    /// Waits while page `n` is waited for (`Page::waited`): asked of the
    /// pager, or on its way in or out - and, for a page asked, only while
    /// its pager is there: the close of the pager's end wakes the wait
    /// too, and the page is made Missing again (`found_gone`), for the
    /// toucher to ask the next pager or give up (k88-restart-1). Before
    /// it, a toucher whose pager had died with the FILL unanswered waited
    /// until it was killed. False if the wait was cut short (a kill, a
    /// signal).
    pub fn wait_while_waited(&self, n: u64) -> bool {
        self.wait_while_waited_until(n, None) == crate::threads::Waited::Done
    }

    /// `wait_while_waited`, giving up at `deadline` (nanoseconds of the
    /// clock, `threads::now_ns`) if there is one (loader-safe-1:
    /// MEMORY_READ with a deadline). No lock is held while it waits.
    pub fn wait_while_waited_until(&self, n: u64, deadline: Option<u64>) -> crate::threads::Waited {
        let end = self.pager_end();
        let closed = crate::ipc::kernel_closed_queue(&end);
        let waited = |page: Page| page.waited() && !(page == Page::Asked && crate::ipc::kernel_peer_closed(&end));
        // For the dump (cmake-hang-1): a thread stopped on a page names it.
        let noted = crate::threads::note_wait(kernel64::waitnote::Note::new(kernel64::waitnote::Call::PageIn).at(self as *const Self as u64, n));
        let done = match (closed, deadline) {
            (Some(closed), _) => crate::threads::wait_any_until_ns(&[&self.changed, closed], deadline, || waited(self.page(n))),
            (None, Some(_)) => crate::threads::wait_any_until_ns(&[&self.changed], deadline, || waited(self.page(n))),
            (None, None) => {
                if self.changed.wait_while(|| waited(self.page(n))) {
                    crate::threads::Waited::Done
                } else {
                    crate::threads::Waited::Interrupted
                }
            }
        };
        drop(noted);
        if done == crate::threads::Waited::Done && self.page(n) == Page::Asked {
            self.found_gone();
        }
        done
    }

    /// For a toucher whose ask found the pager gone (PeerClosed): waits
    /// for a new pager (MEMORY_ATTACH) up to `abi::pager::ORPHAN_WAIT_NS`
    /// from when it was found gone. Ok once one is attached - the
    /// toucher asks again; BadAddress once the wait is over, or none will
    /// come (the touch fails: SIGBUS, EFAULT); Interrupted if a kill or a
    /// signal cut it short.
    pub fn wait_for_pager(&self) -> Result<(), abi::Error> {
        self.wait_for_pager_until(None)
    }

    /// `wait_for_pager`, giving up with TimedOut at the caller's own
    /// `deadline` (nanoseconds of the clock), if there is one and it
    /// comes before the wait for a new pager is over (loader-safe-1).
    pub fn wait_for_pager_until(&self, deadline: Option<u64>) -> Result<(), abi::Error> {
        self.found_gone();
        let since = self.orphaned.load(Ordering::Acquire);
        let Some(orphan_deadline) = kernel64::memory::paged::orphan_deadline(since, abi::pager::ORPHAN_WAIT_NS) else {
            return Ok(()); // attached meanwhile
        };
        let mine = deadline.is_some_and(|deadline| deadline < orphan_deadline);
        let until = if mine { deadline } else { Some(orphan_deadline) };
        // Woken by MEMORY_ATTACH, which changes `orphaned` first.
        match crate::threads::wait_any_until_ns(&[&self.changed], until, || self.orphaned.load(Ordering::Acquire) == since) {
            crate::threads::Waited::Done => {
                // A new pager - or word that none will come, which the
                // toucher's next ask finds at once.
                Ok(())
            }
            crate::threads::Waited::TimedOut if mine => Err(abi::Error::TimedOut),
            crate::threads::Waited::TimedOut => Err(abi::Error::BadAddress),
            crate::threads::Waited::Interrupted => Err(abi::Error::Interrupted),
        }
    }

    /// MEMORY_ATTACH (k88-restart-1): `pager`, with `key`, its pager from
    /// now on - or, with None, word that none will come. AccessDenied
    /// while the old one is there. Every page still asked of the old one is
    /// Missing again, and every waiter woken: each asks the new pager,
    /// or finds that none will come.
    pub fn attach(&self, pager: Option<crate::ipc::Object>, key: u64) -> Result<(), abi::Error> {
        {
            let mut pages = self.pages.lock();
            let mut current = self.pager.lock();
            if !crate::ipc::kernel_peer_closed(&current) {
                return Err(abi::Error::AccessDenied);
            }
            pages.forget_asked();
            match pager {
                Some(pager) => {
                    // The old end is dropped after the locks (below).
                    let old = core::mem::replace(&mut *current, pager);
                    self.key.store(key, Ordering::Relaxed);
                    self.orphaned.store(kernel64::memory::paged::HAS_PAGER, Ordering::Release);
                    drop(current);
                    drop(pages);
                    drop(old);
                }
                None => self.orphaned.store(kernel64::memory::paged::NO_PAGER_TO_COME, Ordering::Release),
            }
        }
        self.changed.wake_all();
        Ok(())
    }

    /// The pager's answer: page `n` from `bytes`. Nothing if it is
    /// there already (or being evicted). OutOfMemory without a frame.
    /// Whether the page was placed: a pager that counts the pages it has
    /// there (the file service's room, j79-shared-1) counts only those.
    pub fn supply(&self, n: u64, bytes: &[u8], account: Option<&Arc<Account>>) -> Result<bool, abi::Error> {
        let (answer, wake) = self.place(n, bytes, account);
        if wake {
            self.changed.wake_all();
        }
        answer
    }

    /// The pager's answer for a run of pages (MEMORY_SUPPLY's
    /// SUPPLY_RUN, mem-fast-3): the `count` pages from `first`, page `n`
    /// of the run's bytes from `bytes_of(n)` (copied in from the pager a
    /// page at a time: no allocation of the whole run), each placed as
    /// `supply` would place it - the waiters woken once, at the end, not
    /// once a page. Stops at the first page that cannot be copied or
    /// placed (no memory): the number handled before it, placed or
    /// there already, and how many of those were placed. That page's
    /// refusal itself if it was the first.
    pub fn supply_run(&self, first: u64, count: u64, mut bytes_of: impl FnMut(u64) -> Result<Vec<u8>, abi::Error>, account: Option<&Arc<Account>>) -> Result<(u64, u64), abi::Error> {
        if count == 0 || first.checked_add(count).is_none_or(|end| end > self.pages()) {
            return Err(abi::Error::InvalidArgument);
        }
        let mut handled = 0;
        let mut placed = 0;
        let mut woken = false;
        let mut failed = None;
        for i in 0..count {
            let page = match bytes_of(i) {
                Ok(page) => page,
                Err(error) => {
                    // No room in the kernel's heap for the copy: the page
                    // Missing again if it was asked for, its toucher woken
                    // to ask once more - not left waiting for an answer
                    // that will not come (the second review; as a frame
                    // not had in `place`).
                    if error == abi::Error::OutOfMemory {
                        let mut pages = self.pages.lock();
                        if pages.get((first + i) as usize) == Some(&Page::Asked) {
                            pages[(first + i) as usize] = Page::Missing;
                            woken = true;
                        }
                    }
                    failed = Some(error);
                    break;
                }
            };
            let (answer, wake) = self.place(first + i, &page, account);
            woken |= wake;
            match answer {
                Ok(was_placed) => {
                    handled += 1;
                    placed += u64::from(was_placed);
                }
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            }
        }
        if woken {
            self.changed.wake_all();
        }
        match failed {
            Some(error) if handled == 0 => Err(error),
            _ => Ok((handled, placed)),
        }
    }

    /// Whether page `n` has a frame: there, or on its way in or out
    /// (MEMORY_SUPPLY's SUPPLY_THERE, mem-fast-3) - a pager asked for a
    /// page it gave in a run just now need not read it again.
    pub fn there(&self, n: u64) -> bool {
        self.page(n).frame().is_some()
    }

    /// `supply`'s work, without the wake: the answer, and whether the
    /// page's waiters are to be woken.
    fn place(&self, n: u64, bytes: &[u8], account: Option<&Arc<Account>>) -> (Result<bool, abi::Error>, bool) {
        if n >= self.pages() || bytes.len() != PAGE_SIZE as usize {
            return (Err(abi::Error::InvalidArgument), false);
        }
        // An answer to a FILL sent before a discard made the page Fresh
        // (K291): stale, whatever the page is now - Missing or Asked
        // again, after a write and a new STORE, it would bring back old
        // bytes (`Pages::stale_answer`).
        if self.pages.lock().stale_answer(n) {
            return (Ok(false), false);
        }
        // There already (or on its way in or out: a frame of its own);
        // or Fresh in a ZERO object - never asked for, so an answer to it
        // is stale: one asked for before a discard made it Fresh (K291),
        // whose old bytes must not come back.
        if self.page(n).frame().is_some() || (self.zero && self.page(n) == Page::Fresh) {
            return (Ok(false), false);
        }
        if account.is_some_and(|account| !account.charge(1)) {
            // Its toucher told, not left waiting for an answer that will
            // not come (1136's hang): the pager tries again a while, but
            // the toucher, like one of reserved memory, is ended now.
            let refused = {
                let mut pages = self.pages.lock();
                let asked = pages.get(n as usize) == Some(&Page::Asked);
                if asked {
                    pages[n as usize] = Page::Refused;
                }
                asked
            };
            return (Err(abi::Error::OutOfMemory), refused);
        }
        let Some(frame) = mm::with_frames(|frames| frames.allocate_for_program()) else {
            if let Some(account) = account {
                account.uncharge(1);
            }
            // No frame now: the page Missing again, and its toucher asks
            // once more when memory is less short - not left waiting on
            // a pager that has given up (supply-limit-1). The pager need
            // not try again itself.
            let given_back = {
                let mut pages = self.pages.lock();
                let asked = pages.get(n as usize) == Some(&Page::Asked);
                if asked {
                    pages[n as usize] = Page::Missing;
                }
                asked
            };
            return (Err(abi::Error::OutOfMemory), given_back);
        };
        // SAFETY: a fresh frame, through the direct map.
        unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().copy_from_nonoverlapping(bytes.as_ptr(), PAGE_SIZE as usize) };
        let mut asked = false;
        let taken = {
            let mut pages = self.pages.lock();
            let slot = &mut pages[n as usize];
            match slot {
                // Fresh only in an object without ZERO (the guard in
                // `ask`): a ZERO object's Fresh page is passed over, as
                // above, should a discard have come meanwhile.
                Page::Missing | Page::Asked | Page::Refused | Page::Lost => {
                    asked = *slot == Page::Asked;
                    *slot = Page::Present(frame);
                    true
                }
                Page::Fresh if !self.zero => {
                    *slot = Page::Present(frame);
                    true
                }
                _ => false,
            }
        };
        if !taken {
            mm::with_frames(|frames| frames.free(frame));
            if let Some(account) = account {
                account.uncharge(1);
            }
        }
        // A toucher's page back (mem-fast-3): soon after reclaim took it,
        // it is in use (`reclaim::refaulted`). After the pages' lock.
        if asked {
            crate::reclaim::refaulted(self, n);
        }
        (Ok(taken), true)
    }

    /// The pager gives page `n` back unasked (K288: swapd, which cannot
    /// write it - the disk full): `bytes` are what it holds from the
    /// `stores`-th STORE of the page it read. Taken only if that STORE is
    /// the page's last (`Paged::stores`) and the page is not there: then
    /// these are its latest bytes, whatever has happened since. A page
    /// being evicted is waited out first - its STORE may be the very one
    /// the pager read, sent before the page is marked missing - and then
    /// looked at again. Nothing changes unless it is taken: over the
    /// maker's limit, or with no frame, OutOfMemory, and the pager keeps
    /// its copy (a toucher waiting for the page is answered as before,
    /// by its FILL). Interrupted if the wait was cut short.
    pub fn give_back(&self, n: u64, bytes: &[u8], account: Option<&Arc<Account>>, stores: u16) -> Result<GiveBack, abi::Error> {
        if !self.swap || n >= self.pages() || bytes.len() != PAGE_SIZE as usize {
            return Err(abi::Error::InvalidArgument);
        }
        if !self.changed.wait_while(|| matches!(self.page(n), Page::Evicting(_))) {
            return Err(abi::Error::Interrupted);
        }
        // Looked at under the lock, now and again at the end: what was
        // seen may change while the frame is made (a discard, a touch and
        // a new eviction on another CPU), and the count with it.
        let latest = |pages: &Pages| {
            let page = pages[n as usize];
            let missing = matches!(page, Page::Missing | Page::Asked | Page::Refused | Page::Lost) || (page == Page::Fresh && !self.zero);
            missing && pages.stores(n) == stores
        };
        if !latest(&self.pages.lock()) {
            return Ok(GiveBack::Stale);
        }
        if account.is_some_and(|account| !account.charge(1)) {
            return Err(abi::Error::OutOfMemory);
        }
        let Some(frame) = mm::with_frames(|frames| frames.allocate_for_program()) else {
            if let Some(account) = account {
                account.uncharge(1);
            }
            return Err(abi::Error::OutOfMemory);
        };
        // SAFETY: a fresh frame, through the direct map.
        unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().copy_from_nonoverlapping(bytes.as_ptr(), PAGE_SIZE as usize) };
        let taken = {
            let mut pages = self.pages.lock();
            let taken = latest(&pages);
            if taken {
                pages[n as usize] = Page::Present(frame);
            }
            taken
        };
        if !taken {
            mm::with_frames(|frames| frames.free(frame));
            if let Some(account) = account {
                account.uncharge(1);
            }
            return Ok(GiveBack::Stale);
        }
        self.changed.wake_all();
        Ok(GiveBack::Taken)
    }

    /// Copies `out.len()` bytes of page `n`, from `within` on, into
    /// `out` - the pager asked for the page first if it is not there,
    /// and waited for (J29 part 2: the kernel reading a program file that
    /// is a paged object, to load it). Never with a lock held: it may
    /// wait. The bytes are copied under the pages' lock, so an eviction
    /// cannot free the frame meanwhile. Interrupted if the wait was cut
    /// short (a kill, a signal); BadAddress if the pager is gone and no
    /// new one came in time (k88-restart-1); OutOfMemory if the page was
    /// refused at its maker's limit; BadAddress if the pager said it
    /// cannot be had (K294).
    ///
    /// With a `deadline` (nanoseconds of the clock, loader-safe-1:
    /// MEMORY_READ's fifth word), TimedOut once it comes while the page
    /// is still waited for - however the pager behaves, the call ends
    /// by then (or sooner, Interrupted, at a kill or a signal).
    pub fn read_page(&self, n: u64, within: usize, out: &mut [u8], account: Option<&Arc<Account>>, deadline: Option<u64>) -> Result<(), abi::Error> {
        if n >= self.pages() || within + out.len() > PAGE_SIZE as usize {
            return Err(abi::Error::InvalidArgument);
        }
        loop {
            let copied = self.with_pages(|pages| match pages.get(n as usize).copied() {
                Some(Page::Present(frame)) => {
                    // SAFETY: the page's frame, through the direct map;
                    // the pages' lock keeps it the page's while it is
                    // read, and `within + out.len()` stays inside it.
                    let page = unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) };
                    out.copy_from_slice(&page[within..within + out.len()]);
                    true
                }
                _ => false,
            });
            if copied {
                return Ok(());
            }
            if self.take_refusal(n, account) {
                return Err(abi::Error::OutOfMemory);
            }
            if self.take_loss(n) {
                return Err(abi::Error::BadAddress);
            }
            // A deadline with less than ASK_LEAST_NS left (or gone): not
            // asked at all (loader-safe-1's review) - else a reader with a
            // deadline already past could sweep a file, filling its
            // pager's channel with asks it never waits for.
            if deadline.is_some_and(|deadline| !abi::memory_read::may_ask(crate::threads::now_ns(), deadline)) {
                return Err(abi::Error::TimedOut);
            }
            match self.ask(n) {
                Ok(()) => {}
                // Its channel full: asked again in a moment - or, the
                // deadline come, not at all.
                Err(abi::Error::QueueFull) => {
                    let slept = match deadline {
                        None => crate::threads::sleep(1),
                        Some(deadline) if crate::threads::now_ns() >= deadline => return Err(abi::Error::TimedOut),
                        Some(deadline) => crate::threads::sleep_until_ns(deadline.min(crate::threads::tick_ns(crate::interrupts::ticks() + 1))),
                    };
                    if !slept {
                        return Err(abi::Error::Interrupted);
                    }
                    continue;
                }
                // Its pager gone (k88-restart-1): a new one waited for,
                // so long - then BadAddress, as for a page lost.
                Err(abi::Error::PeerClosed) => {
                    self.wait_for_pager_until(deadline)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
            match self.wait_while_waited_until(n, deadline) {
                crate::threads::Waited::Done => {}
                crate::threads::Waited::Interrupted => return Err(abi::Error::Interrupted),
                crate::threads::Waited::TimedOut => return Err(abi::Error::TimedOut),
            }
        }
    }

    /// Reclaim passes it over until tick `until` (K288, `held_until`).
    pub fn hold(&self, until: u64) {
        self.held_until.fetch_max(until, Ordering::Relaxed);
    }

    /// Whether reclaim passes it over at tick `now`.
    pub fn held(&self, now: u64) -> bool {
        self.held_until.load(Ordering::Relaxed) > now
    }

    /// Notes a mapping of the object at `start` in `process`.
    /// Called before the new mapping maps any page (under the pages'
    /// lock): what `mappings_since` relies on.
    pub fn mapped_at(&self, process: &Arc<crate::process::Process>, start: u64) {
        let mut mapped = self.mapped.lock();
        mapped.retain(|(process, _)| process.strong_count() > 0);
        mapped.push((Arc::downgrade(process), start));
        self.mapped_count.fetch_add(1, Ordering::Release);
    }

    /// Its mappings now: (process, start), of the processes still alive,
    /// and how many mappings had been added when they were looked at.
    pub fn mappings(&self) -> (Vec<(Arc<crate::process::Process>, u64)>, u64) {
        let mapped = self.mapped.lock();
        let count = self.mapped_count.load(Ordering::Acquire);
        (mapped.iter().filter_map(|(process, start)| process.upgrade().map(|process| (process, *start))).collect(), count)
    }

    /// For a page made Evicting (or dropped) after `seen` was looked at
    /// (evict-race-1): the mappings again if any was added since - one
    /// may have mapped the page before it was Evicting, and must lose it
    /// too, or its frame would be freed under it. A mapping added after
    /// the page was Evicting found it so, and did not map it: the pages'
    /// lock, taken by both, orders them.
    pub fn mappings_since(&self, seen: &mut (Vec<(Arc<crate::process::Process>, u64)>, u64)) {
        if self.mapped_count.load(Ordering::Acquire) != seen.1 {
            *seen = self.mappings();
        }
    }

    /// A Fresh page given a frame of its own, zeroed (K208), charged to
    /// `account` - its first write. `Fill::TakeOut` if the zero page may
    /// be shown for it somewhere (K92, k92-objects-1): the page is then
    /// Filling, and the caller must take the zero page out of every
    /// mapping of it, then `end_fill` (`process::zero_page_out`).
    /// `Fill::NotFresh` if it is not Fresh any more, whoever made it so.
    pub fn fill_zero(&self, n: u64, account: Option<&Arc<Account>>) -> Result<Fill, ZeroRefused> {
        if self.page(n) != Page::Fresh {
            return Ok(Fill::NotFresh);
        }
        if account.is_some_and(|account| !account.charge(1)) {
            return Err(ZeroRefused::OverLimit);
        }
        let Some(frame) = mm::with_frames(|frames| frames.allocate_for_program()) else {
            if let Some(account) = account {
                account.uncharge(1);
            }
            return Err(ZeroRefused::NoFrame);
        };
        // SAFETY: a fresh frame, through the direct map: zeroed, so that
        // what its last owner left there does not leak.
        unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0, PAGE_SIZE as usize) };
        let fill = self.pages.lock().begin_fill(n, frame);
        if fill == Fill::NotFresh {
            mm::with_frames(|frames| frames.free(frame));
            if let Some(account) = account {
                account.uncharge(1);
            }
        }
        Ok(fill)
    }

    /// Ends a fill that was `Fill::TakeOut`, once the zero page is out of
    /// every mapping of page `n`: Present, and its waiters woken.
    pub fn end_fill(&self, n: u64) {
        self.pages.lock().end_fill(n);
        self.changed.wake_all();
    }

    /// Starts dropping page `n` of a ZERO object for MEMORY_DISCARD
    /// (K208), the decision the library's (`Pages::begin_discard`):
    /// `Discard::Frame` if it is there (now Evicting, to be taken out of
    /// every mapping and freed by `end_discard`). A page not there is
    /// Fresh at once - its copy at the pager never asked for again. A
    /// page the pager is asked for is Fresh at once too (K291), its
    /// toucher woken to zero-fill it: the pager's answer, if it ever
    /// comes, is stale and `supply` passes it over - a discard never
    /// waits for a pager, which may be gone. A page being evicted, or
    /// filled (Filling, K92), stays: the caller waits that out first
    /// (`process::discard_paged`; both always end), so one found here
    /// began in the meantime - a fill's page holds zeros, as a discard
    /// leaves it. A Fresh page showing the zero page stays Fresh, and the
    /// zero page stays right.
    ///
    /// With it, the page's STORE count as it is now (K291), read under
    /// the same lock: what the pager's FORGET says (`forget`).
    pub fn begin_discard(&self, n: u64) -> (Discard, u16) {
        let (discard, stores) = {
            let mut pages = self.pages.lock();
            let discard = pages.begin_discard(n);
            (discard, pages.stores(n))
        };
        if discard == (Discard::Dropped { asked: true }) {
            self.changed.wake_all();
        }
        (discard, stores)
    }

    /// Tells a swap object's pager that the pages from `first`, their
    /// STORE counts `counts`, were discarded (K291, `pager::FORGET`): it
    /// may drop its copies. Never waits: a channel with no room drops
    /// it (QueueFull), as a pager gone does. Not sent again later: the
    /// kernel would have to keep it, for a pager that may never read -
    /// and what the pager keeps meanwhile is only a copy no one asks for,
    /// in the room it set aside for the whole object anyway, given back
    /// when the object goes (swapd: when its session ends).
    pub fn forget(&self, first: u64, counts: &[u16]) {
        if !self.swap || counts.is_empty() || counts.len() > abi::pager::FORGET_PAGES_MAX {
            return;
        }
        let mut message = Vec::new();
        if message.try_reserve_exact(abi::pager::HEADER + 2 * counts.len()).is_err() {
            return;
        }
        message.extend_from_slice(&abi::pager::encode(abi::pager::FORGET, self.key.load(Ordering::Relaxed), first * PAGE_SIZE));
        for count in counts {
            message.extend_from_slice(&count.to_le_bytes());
        }
        // The pager as it is now (k88-restart-1: MEMORY_ATTACH may replace
        // it): a FORGET for a replaced one is only a copy it drops anyway.
        let _ = crate::ipc::kernel_send(&self.pager_end(), &message, Vec::new());
    }

    /// The pager's "cannot be had" for page `n` (K294): Lost if it was
    /// asked for, and its waiters woken; nothing otherwise (there by now,
    /// or not asked: no toucher waits on it).
    pub fn lose(&self, n: u64) -> Result<(), abi::Error> {
        if n >= self.pages() {
            return Err(abi::Error::InvalidArgument);
        }
        let lost = {
            let mut pages = self.pages.lock();
            // An answer to a FILL from before a discard (K291): stale,
            // as in `supply` - and counted off here too, or the next
            // answer, the page's real one, would be taken for it.
            if pages.stale_answer(n) {
                return Ok(());
            }
            let asked = pages[n as usize] == Page::Asked;
            if asked {
                pages[n as usize] = Page::Lost;
            }
            asked
        };
        if lost {
            self.changed.wake_all();
        }
        Ok(())
    }

    /// The toucher's half of a Lost page: Missing again, and true - the
    /// toucher is to be ended. False if someone else took it first, or
    /// the page came meanwhile.
    pub fn take_loss(&self, n: u64) -> bool {
        let mut pages = self.pages.lock();
        let lost = pages.get(n as usize) == Some(&Page::Lost);
        if lost {
            pages[n as usize] = Page::Missing;
        }
        lost
    }

    /// The toucher's half of a Refused page: Missing again (asked for
    /// at the next touch), and true - the toucher is to be ended - if it
    /// was Refused and `account` is at its limit still. False if someone
    /// else took the refusal first, the page came, or the account has
    /// room now (memory given back since; the toucher asks again).
    pub fn take_refusal(&self, n: u64, account: Option<&Arc<Account>>) -> bool {
        let refused = {
            let mut pages = self.pages.lock();
            let refused = pages.get(n as usize) == Some(&Page::Refused);
            if refused {
                pages[n as usize] = Page::Missing;
            }
            refused
        };
        refused && account.is_some_and(|account| account.used() >= account.limit())
    }

    /// Ends `begin_discard`: the page Fresh, its waiters woken.
    pub fn end_discard(&self, n: u64) {
        {
            let mut pages = self.pages.lock();
            if let Some(Page::Evicting(_)) = pages.get(n as usize) {
                pages[n as usize] = Page::Fresh;
            }
        }
        self.changed.wake_all();
    }

    /// Starts evicting page `n` if it is there: its frame, now Evicting.
    pub fn begin_eviction(&self, n: u64) -> Option<PhysAddr> {
        let mut pages = self.pages.lock();
        match pages.get(n as usize).copied() {
            Some(Page::Present(frame)) => {
                pages[n as usize] = Page::Evicting(frame);
                Some(frame)
            }
            _ => None,
        }
    }

    /// Ends an eviction: page `n` missing again (or, if `kept`, there
    /// still - a STORE could not be sent); waiters look again.
    pub fn end_eviction(&self, n: u64, kept: bool) {
        {
            let mut pages = self.pages.lock();
            if let Some(Page::Evicting(frame)) = pages.get(n as usize).copied() {
                pages[n as usize] = if kept { Page::Present(frame) } else { Page::Missing };
                // Dropped after its STORE (K288): counted, under the lock
                // `give_back` looks under. A FILE object's page is clean
                // now - its bytes the pager's (j79-shared-1) - and the
                // object's count moves too.
                if !kept {
                    pages.store_sent(n);
                    pages.evicted(n);
                    self.sent.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.changed.wake_all();
    }

    /// The pager of a FILE object writes `bytes` into page `n` from
    /// `within` on, in place, if the page is there (j79-shared-1,
    /// MEMORY_SUPPLY's SUPPLY_WRITE): a write() to the file put into the
    /// pages every mapping shows. The page's dirty mark is left as it
    /// was: these are the file's bytes, not a mapping's. Under the pages'
    /// lock, so an eviction cannot take the frame meanwhile; a page on
    /// its way out or in is left alone (`Moving`), and the pager asks
    /// again. With what it found, the number of STOREs and DROPs of the
    /// page sent so far (K288's count, wrapping): a pager that counts
    /// those it has read knows from it whether one is still on its way -
    /// its bytes older than this write.
    pub fn write_in_place(&self, n: u64, within: usize, bytes: &[u8]) -> (kernel64::memory::paged::InPlace, u16) {
        use kernel64::memory::paged::InPlace;
        let pages = self.pages.lock();
        let found = pages.get(n as usize).copied().map(InPlace::of).unwrap_or(InPlace::NotThere);
        if let InPlace::There(frame) = found {
            // SAFETY: the page's frame, through the direct map; the
            // pages' lock keeps it the page's while it is written, and
            // the caller keeps `within + bytes.len()` inside one page.
            let page = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(frame).as_mut_ptr::<u8>(), PAGE_SIZE as usize) };
            page[within..within + bytes.len()].copy_from_slice(bytes);
        }
        let stores = pages.stores(n);
        (found, stores)
    }

    /// SUPPLY_TAKE_DIRTY's first step (j79-shared-1): the first dirty
    /// page at or after `from`, and what `Pages::begin_clean` did with
    /// it - (page, Taken(frame) or Moving) - with the object's count of
    /// STOREs and DROPs sent, read under the same lock. None for the page
    /// when no page from `from` on is dirty.
    pub fn begin_clean(&self, from: u64) -> (Option<(u64, Clean)>, u32) {
        let mut pages = self.pages.lock();
        let mut at = from;
        let found = loop {
            match pages.next_dirty(at) {
                Some(n) => match pages.begin_clean(n) {
                    Clean::NotDirty => at = n + 1,
                    clean => break Some((n, clean)),
                },
                None => break None,
            }
        };
        (found, self.sent.load(Ordering::Relaxed))
    }

    /// Ends a take (`begin_clean`'s Taken): page `n` Present again, its
    /// touchers woken. Only once every mapping has lost its entry for
    /// it and its bytes reached the pager; if they did not (`delivered`
    /// false: its buffer failed), the page is marked dirty again in the
    /// same step - its bytes are still not the file's, and no eviction
    /// may drop it as clean meanwhile (the second review).
    pub fn end_clean(&self, n: u64, delivered: bool) {
        {
            let mut pages = self.pages.lock();
            if delivered {
                pages.end_clean(n);
            } else {
                pages.end_clean_dirty(n);
            }
        }
        self.changed.wake_all();
    }

    /// SUPPLY_EVICT's first step (j79-shared-1): page `n` Evicting if it
    /// is there and clean (`Pages::begin_drop`); its frame.
    pub fn begin_drop(&self, n: u64) -> Option<PhysAddr> {
        self.pages.lock().begin_drop(n)
    }

    /// SUPPLY_EVICT's last step: page `n` Missing, its touchers woken.
    /// No STORE or DROP was sent, so no count moves: the pager knows.
    /// True if the frame is the caller's to free.
    pub fn end_drop(&self, n: u64) -> bool {
        let ended = self.pages.lock().end_drop(n);
        self.changed.wake_all();
        ended
    }

    /// Whether the pager's channel would take a STORE now (swap-stall-1):
    /// looked at before a page is taken out of its mappings for one. With
    /// FILL_ROOM places left over (reclaim-recency-1): STOREs never fill
    /// the channel, so a toucher's FILL always finds a place, and is not
    /// left sleeping a tick at a time behind its own program's STOREs.
    pub fn can_store(&self) -> bool {
        crate::ipc::kernel_room(&self.pager.lock()) > FILL_ROOM
    }

    /// Sends the pager page `n`'s bytes, read from `frame`, before it is
    /// dropped (E5). False if the channel would not take them.
    pub fn store(&self, n: u64, frame: PhysAddr) -> bool {
        // A FILE object's clean page (j79-shared-1): its bytes are the
        // file's already - a DROP, no bytes, so the pager counts it. The
        // mark is final here: the page is Evicting, and a clean page had
        // no writable entry to change it through.
        if self.file && !self.pages.lock().is_dirty(n) {
            let message = abi::pager::encode(abi::pager::DROP, self.key.load(Ordering::Relaxed), n * PAGE_SIZE);
            return crate::ipc::kernel_send(&self.pager.lock(), &message, Vec::new()).is_ok();
        }
        let mut message = Vec::new();
        if message.try_reserve_exact(abi::pager::HEADER + PAGE_SIZE as usize).is_err() {
            return false;
        }
        message.extend_from_slice(&abi::pager::encode(abi::pager::STORE, self.key.load(Ordering::Relaxed), n * PAGE_SIZE));
        // SAFETY: the page's frame, through the direct map; nothing maps
        // it any more, so nothing changes it while it is read.
        message.extend_from_slice(unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) });
        crate::ipc::kernel_send(&self.pager.lock(), &message, Vec::new()).is_ok()
    }
}

pub struct MemoryObject {
    frames: Vec<PhysAddr>,
    owned: bool,
    /// Extra page flags for every mapping - caching, for devices.
    pub cache: Flags,
    /// The account its pages are counted against, if any: its maker's
    /// (MEMORY_CREATE). They are given back when it goes.
    account: Option<Arc<Account>>,
    /// Its maker's priority (MEMORY_CREATE), for a program started from
    /// it: a child takes its parent's `nice` (K190, journal entry 130).
    maker_priority: Option<i64>,
    /// Its writable mappings, and SEALED (J58): sealed, no writable
    /// mapping can be made again. One word, so that a seal and a writable
    /// mapping cannot both pass their checks at once.
    writers: AtomicU64,
    /// Whether it can be sealed: only plain memory. A device's, or DMA
    /// memory, can be written by hardware or the kernel whatever the
    /// mappings say.
    sealable: bool,
    /// A paged object's pages (K88); None for every other.
    paged: Option<Box<Paged>>,
    /// What it holds of something else, given back when it goes - before
    /// its frames are: a display controller's screens hold the device's
    /// budget for them and its IOMMU mappings (`device::ScreensGrant`).
    /// Without this a restarted GPU driver's new screens counted against
    /// a budget never given back.
    on_free: Option<Box<dyn OnFree>>,
    /// Its frames are never freed (k221-rest-2's third review): a device
    /// may still reach them - its IOMMU unit did not confirm that it
    /// forgot their mapping (`keep_frames`, or `OnFree::free` false).
    kept: AtomicBool,
    /// A composed object's (spawn-5): the objects its frames are, held so
    /// that they are not freed while it lives. Its frames are theirs:
    /// it frees none, and is charged none.
    parts: Vec<Arc<MemoryObject>>,
    /// A mixed object's pieces (j29-paged-2), in order, none empty: its
    /// pages, in place of `frames` (empty). Empty for every other object.
    mixed: Vec<Piece>,
}

/// A piece of a mixed object (j29-paged-2): `pages` pages from page
/// `at` of the mixed object on, which are `part`'s from page `first` on.
/// `part` is a clean paged object, or plain sealed memory.
pub struct Piece {
    pub at: u64,
    pub pages: u64,
    pub first: u64,
    pub part: Arc<MemoryObject>,
}

/// What a page of a mixed object is (`MemoryObject::piece_page`).
pub enum PiecePage<'a> {
    /// A frame of plain sealed memory.
    Frame(PhysAddr),
    /// Page `n` of the clean paged object.
    Clean(&'a Arc<MemoryObject>, u64),
}

/// What a memory object holds of something else (`hold_until_freed`):
/// given back as it goes, before its frames are freed.
pub trait OnFree: Send + Sync {
    /// Gives it back. False if a device may still reach the object's
    /// frames (its IOMMU unit did not confirm): they are then never freed.
    fn free(&mut self) -> bool;
}

/// Frames in a big page: 512, a 2 MiB page (fewer bigger ones with
/// AArch64's bigger pages: K205).
pub const BIG_FRAMES: u64 = BIG_PAGE_FRAMES;

/// `writers`' bit for a sealed object.
const SEALED: u64 = 1 << 63;
/// Linked by imaged (shlib-8, MEMORY_MARK_LINKED): set only once sealed,
/// so never on an object that can still change; PROCESS_MAP_IMAGE maps
/// nothing else. In the same word as SEALED, which it never goes
/// without.
const LINKED: u64 = 1 << 62;

/// The bytes of a list of `count` `T`s, made in one block on the kernel's
/// heap (k85-half-1, `mm::with_heap_share`).
fn list_bytes<T>(count: u64) -> u64 {
    count.saturating_mul(core::mem::size_of::<T>() as u64)
}

impl MemoryObject {
    /// `pages` fresh, zeroed frames. None if memory runs out.
    pub fn new(pages: u64) -> Option<MemoryObject> {
        let mut object = MemoryObject {
            frames: Vec::new(),
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(0),
            sealable: true,
            paged: None,
            on_free: None,
            kept: AtomicBool::new(false),
            parts: Vec::new(),
            mixed: Vec::new(),
        };
        // The list's room first, refused rather than a panic if the heap
        // has none (K85) - or if it would take from the half of the
        // reserve the gate keeps (k85-half-1: 8 MiB for 4 GiB); then a
        // program's frames, outside the kernel's reserve.
        mm::with_heap_share(list_bytes::<PhysAddr>(pages), || object.frames.try_reserve_exact(pages as usize).ok())??;
        // The frames taken under the allocator's lock; zeroed after it,
        // with interrupts on. The lock is an IrqLock: zeroing bigobj's
        // 1.5 GiB inside it took 1.46 s, in which this CPU took no
        // interrupt and every other CPU wanting a page waited - CPU 0
        // "had no tick for 1470 ms", and a service init pinged then
        // could not answer in its 2 s once the host was busy too
        // (K?-watchdog-under-load). Nobody else can
        // see these frames yet. Should taking them fail part-way, the
        // object is dropped, and gives back what it had.
        mm::with_frames(|frames| {
            // 2 MiB at a time while it can (K93): 512 frames side by side,
            // which a mapping can then map as one big page.
            while pages - object.frames.len() as u64 >= BIG_FRAMES && frames.program_can_take(BIG_FRAMES as usize) {
                let Some(block) = frames.allocate_block(BIG_PAGE_ORDER as usize) else { break };
                object.frames.extend((0..BIG_FRAMES).map(|n| PhysAddr::new(block.as_u64() + n * PAGE_SIZE)));
            }
            while (object.frames.len() as u64) < pages {
                let frame = frames.allocate_for_program()?;
                object.frames.push(frame);
            }
            Some(())
        })?;
        for &frame in &object.frames {
            // SAFETY: a fresh frame of this object's, through the direct
            // map. Zeroed: whatever the last owner left there must not leak.
            unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0, PAGE_SIZE as usize) };
        }
        Some(object)
    }

    /// `pages` fresh, zeroed frames side by side, and where they start -
    /// for DMA: a device that reads and writes memory itself knows only
    /// physical addresses, and a buffer must be one unbroken range of
    /// them. None if no run that long is free.
    pub fn contiguous(pages: u64) -> Option<(MemoryObject, u64)> {
        let mut frames: Vec<PhysAddr> = Vec::new();
        mm::with_heap_share(list_bytes::<PhysAddr>(pages), || frames.try_reserve_exact(pages as usize).ok())??;
        let start = mm::with_frames(|frames| frames.allocate_contiguous_for_program(pages as usize))?;
        frames.extend((0..pages).map(|n| PhysAddr::new(start.as_u64() + n * PAGE_SIZE)));
        // SAFETY: fresh frames, through the direct map.
        unsafe { phys_to_virt(start).as_mut_ptr::<u8>().write_bytes(0, (pages * PAGE_SIZE) as usize) };
        let object = MemoryObject {
            frames,
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(0),
            sealable: false,
            paged: None,
            on_free: None,
            kept: AtomicBool::new(false),
            parts: Vec::new(),
            mixed: Vec::new(),
        };
        Some((object, start.as_u64()))
    }

    /// `pages` fresh, zeroed frames in runs side by side of at most
    /// `run_max` each, and the runs (where each starts, how many pages) -
    /// for a GPU's screens (K232): bigger than one contiguous block may
    /// be, mapped as one by the CPU, and a list of pieces for the device.
    /// A run shorter than `run_max` when no run that long is free, down
    /// to 16 pages. None if memory runs out, or it takes more than
    /// `runs_max` runs (what it took is given back as it is dropped).
    /// Gives `grant` back when this object goes (dropped before its
    /// frames are freed).
    pub fn hold_until_freed(&mut self, grant: Box<dyn OnFree>) {
        self.on_free = Some(grant);
    }

    /// Its frames never freed (k221-rest-2's third review): a device may
    /// still reach them through a mapping its IOMMU unit did not confirm
    /// forgetting (`device::DmaMapping`). Freed, they would be another
    /// program's, or the kernel's, under the device's stale translation.
    /// A composed object's frames are its parts': kept there.
    pub fn keep_frames(&self) {
        self.kept.store(true, Ordering::Release);
        for part in &self.parts {
            part.keep_frames();
        }
    }

    pub fn pieces(pages: u64, run_max: u64, runs_max: usize) -> Option<(MemoryObject, Vec<(u64, u64)>)> {
        const RUN_MIN: u64 = 16;
        let mut runs: Vec<(u64, u64)> = Vec::new();
        runs.try_reserve_exact(runs_max).ok()?;
        let mut object = MemoryObject {
            frames: Vec::new(),
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(0),
            sealable: false,
            paged: None,
            on_free: None,
            kept: AtomicBool::new(false),
            // spawn-shlib.md C: merged without a conflict, but needed.
            parts: Vec::new(),
            mixed: Vec::new(),
        };
        mm::with_heap_share(list_bytes::<PhysAddr>(pages), || object.frames.try_reserve_exact(pages as usize).ok())??;
        let mut want = run_max.max(1);
        while (object.frames.len() as u64) < pages {
            if runs.len() == runs_max {
                return None;
            }
            let size = want.min(pages - object.frames.len() as u64);
            match mm::with_frames(|frames| frames.allocate_contiguous_for_program(size as usize)) {
                Some(start) => {
                    // SAFETY: fresh frames, through the direct map.
                    unsafe { phys_to_virt(start).as_mut_ptr::<u8>().write_bytes(0, (size * PAGE_SIZE) as usize) };
                    object.frames.extend((0..size).map(|n| PhysAddr::new(start.as_u64() + n * PAGE_SIZE)));
                    runs.push((start.as_u64(), size));
                }
                None if size > RUN_MIN => want = (size / 2).max(RUN_MIN),
                None => return None,
            }
        }
        Some((object, runs))
    }

    /// Fixed physical memory - a device's - starting at `physical`.
    pub fn device(physical: u64, bytes: u64, cache: Flags) -> MemoryObject {
        let first = physical & !(PAGE_SIZE - 1);
        let end = (physical + bytes + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let frames = (first..end).step_by(PAGE_SIZE as usize).map(PhysAddr::new).collect();
        MemoryObject { frames, owned: false, cache, account: None, maker_priority: None, writers: AtomicU64::new(0), sealable: false, paged: None, on_free: None, kept: AtomicBool::new(false), parts: Vec::new(), mixed: Vec::new() }
    }

    /// A paged object of `pages` pages, none there yet (K88): asked of
    /// the pager through `pager` as they are touched. None if the list
    /// of its pages has no room. A `clean` one (J29 part 2) is sealed
    /// from the start.
    /// A `file` one (j79-shared-1) is SWAP without ZERO, its writes
    /// tracked.
    #[allow(clippy::too_many_arguments)]
    pub fn paged(pages: u64, pager: crate::ipc::Object, key: u64, swap: bool, zero: bool, clean: bool, file: bool) -> Option<MemoryObject> {
        // Its lists (k85-half-1): 16 bytes a page, and 2 for a swap
        // object - 18 MiB for 4 GiB, in this one call - a FILE object's
        // dirty bits and a ZERO object's owed answers (K291), only from
        // above the half of the reserve the gate keeps. Each list is one
        // block of the heap; all are counted in one promise. (The STORE
        // counts live in `Pages` since j79-shared-1, so that a FILE
        // object's lists grow together.)
        let need = list_bytes::<kernel64::memory::paged::Page>(pages)
            + if swap { list_bytes::<u16>(pages) } else { 0 }
            + if file { list_bytes::<u64>(pages.div_ceil(64)) } else { 0 }
            + if zero { list_bytes::<u8>(pages) } else { 0 };
        let list = mm::with_heap_share(need, || -> Option<Pages> {
            let mut list = Pages::new_tracked(pages, zero, file)?;
            // A swap object's STORE counts (K288): two bytes a page.
            if swap && !list.keep_stores() {
                return None;
            }
            Some(list)
        })??;
        let paged = Paged {
            size: AtomicU64::new(pages * PAGE_SIZE),
            pages: IrqLock::new(list),
            pager: IrqLock::new(pager),
            key: AtomicU64::new(key),
            orphaned: AtomicU64::new(kernel64::memory::paged::HAS_PAGER),
            swap,
            zero,
            clean,
            file,
            sent: AtomicU32::new(0),
            changed: WaitQueue::new(),
            mapped: IrqLock::new(Vec::new()),
            mapped_count: AtomicU64::new(0),
            hand: AtomicU64::new(0),
            held_until: AtomicU64::new(0),
            listed: AtomicBool::new(false),
            lists_account: None,
        };
        Some(MemoryObject {
            frames: Vec::new(),
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            // Clean (J29 part 2): sealed now, so never mapped writable -
            // every page is as its pager gave it.
            writers: AtomicU64::new(if clean { SEALED } else { 0 }),
            sealable: clean,
            paged: Some(Box::new(paged)),
            on_free: None,
            kept: AtomicBool::new(false),
            parts: Vec::new(),
            mixed: Vec::new(),
        })
    }

    /// The most pieces one composed object may be made of: imaged's
    /// images are a few dozen.
    pub const PIECES_MAX: usize = 1024;

    /// A composed object (spawn-5): for each piece, `pages` pages of
    /// `object` from page `first`, in order - their frames, shared, not
    /// copied. Every piece's object must be sealed plain memory, not
    /// paged: then none of the frames can ever change, nor go while this
    /// holds the objects. It is sealed itself. InvalidArgument for a
    /// piece that is not, or out of range; OutOfMemory if its list of
    /// frames finds no room.
    pub fn composed(pieces: &[(Arc<MemoryObject>, u64, u64)]) -> Result<MemoryObject, abi::Error> {
        if pieces.is_empty() || pieces.len() > Self::PIECES_MAX {
            return Err(abi::Error::InvalidArgument);
        }
        // A clean paged object whole, alone (J29 part 2): an alias of it
        // (`alias`) - no frames to take, they come as they are touched.
        if let [(object, 0, pages)] = pieces {
            if let Some(clean) = object.clean_object() {
                if *pages != clean.size() / PAGE_SIZE {
                    return Err(abi::Error::InvalidArgument);
                }
                let mut parts = Vec::new();
                parts.try_reserve_exact(1).map_err(|_| abi::Error::OutOfMemory)?;
                parts.push(Arc::clone(clean));
                return Ok(MemoryObject {
                    frames: Vec::new(),
                    owned: true,
                    cache: Flags::NONE,
                    account: None,
                    maker_priority: None,
                    writers: AtomicU64::new(SEALED),
                    sealable: true,
                    paged: None,
                    parts,
                    mixed: Vec::new(),
                    on_free: None,
                    kept: AtomicBool::new(false),
                });
            }
        }
        // Any piece of a clean paged object (j29-paged-2): a mixed object,
        // its pages its pieces' - the clean ones' come as touched.
        if pieces.iter().any(|(object, _, _)| object.clean_object().is_some()) {
            return Self::mixed_of(pieces);
        }
        let mut total = 0u64;
        for (object, first, pages) in pieces {
            let sealed_memory = object.sealed() && object.owned && object.paged.is_none() && object.cache == Flags::NONE;
            let inside = first.checked_add(*pages).is_some_and(|end| end <= object.frames.len() as u64);
            if !sealed_memory || !inside || *pages == 0 {
                return Err(abi::Error::InvalidArgument);
            }
            total = total.checked_add(*pages).ok_or(abi::Error::InvalidArgument)?;
        }
        if total > abi::MEMORY_MAX / PAGE_SIZE {
            return Err(abi::Error::InvalidArgument);
        }
        let mut frames = Vec::new();
        // Pieces may repeat one object (k85-half-1): 1024 pieces of 4 MiB
        // ask for an 8 MiB list with no memory behind it.
        mm::with_heap_share(list_bytes::<PhysAddr>(total), || frames.try_reserve_exact(total as usize))
            .ok_or(abi::Error::OutOfMemory)?
            .map_err(|_| abi::Error::OutOfMemory)?;
        let mut parts: Vec<Arc<MemoryObject>> = Vec::new();
        for (object, first, pages) in pieces {
            frames.extend_from_slice(&object.frames[*first as usize..(*first + *pages) as usize]);
            if !parts.iter().any(|part| Arc::ptr_eq(part, object)) {
                parts.try_reserve(1).map_err(|_| abi::Error::OutOfMemory)?;
                parts.push(Arc::clone(object));
            }
        }
        Ok(MemoryObject {
            frames,
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(SEALED),
            sealable: true,
            paged: None,
            parts,
            mixed: Vec::new(),
            on_free: None,
            kept: AtomicBool::new(false),
        })
    }

    /// A mixed object (j29-paged-2) of `pieces`: each a clean paged
    /// object (or an alias of one), or plain sealed memory as `composed`
    /// takes it, the pages asked inside it. A mixed object is no piece:
    /// its frames list is empty, so it is refused as memory too small.
    fn mixed_of(pieces: &[(Arc<MemoryObject>, u64, u64)]) -> Result<MemoryObject, abi::Error> {
        let mut list: Vec<Piece> = Vec::new();
        list.try_reserve_exact(pieces.len()).map_err(|_| abi::Error::OutOfMemory)?;
        let mut parts: Vec<Arc<MemoryObject>> = Vec::new();
        let mut at = 0u64;
        for (object, first, pages) in pieces {
            let part = match object.clean_object() {
                Some(clean) => {
                    let inside = first.checked_add(*pages).is_some_and(|end| end <= clean.size().div_ceil(PAGE_SIZE));
                    if !inside {
                        return Err(abi::Error::InvalidArgument);
                    }
                    clean
                }
                None => {
                    let sealed_memory = object.sealed() && object.owned && object.paged.is_none() && object.mixed.is_empty() && object.cache == Flags::NONE;
                    let inside = first.checked_add(*pages).is_some_and(|end| end <= object.frames.len() as u64);
                    if !sealed_memory || !inside {
                        return Err(abi::Error::InvalidArgument);
                    }
                    object
                }
            };
            if *pages == 0 {
                return Err(abi::Error::InvalidArgument);
            }
            list.push(Piece { at, pages: *pages, first: *first, part: Arc::clone(part) });
            at = at.checked_add(*pages).ok_or(abi::Error::InvalidArgument)?;
            if !parts.iter().any(|have| Arc::ptr_eq(have, part)) {
                parts.try_reserve(1).map_err(|_| abi::Error::OutOfMemory)?;
                parts.push(Arc::clone(part));
            }
        }
        if at > abi::MEMORY_MAX / PAGE_SIZE {
            return Err(abi::Error::InvalidArgument);
        }
        Ok(MemoryObject {
            frames: Vec::new(),
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(SEALED),
            sealable: true,
            paged: None,
            parts,
            mixed: list,
            on_free: None,
            kept: AtomicBool::new(false),
        })
    }

    /// Whether it is a mixed object (j29-paged-2): composed of pieces of
    /// which some are clean paged objects. Started as a program only.
    pub fn is_mixed(&self) -> bool {
        !self.mixed.is_empty()
    }

    /// The piece of a mixed object that page `n` is in (j29-paged-2).
    pub fn piece_of(&self, n: u64) -> Option<&Piece> {
        let at = self.mixed.partition_point(|piece| piece.at + piece.pages <= n);
        self.mixed.get(at).filter(|piece| piece.at <= n)
    }

    /// What page `n` of a mixed object is (j29-paged-2): a frame of plain
    /// memory, or a page of a clean paged object. None past its end, or
    /// for any other object.
    pub fn piece_page(&self, n: u64) -> Option<PiecePage<'_>> {
        let piece = self.piece_of(n)?;
        let k = piece.first + (n - piece.at);
        if piece.part.paged.is_some() {
            return Some(PiecePage::Clean(&piece.part, k));
        }
        piece.part.frames.get(k as usize).copied().map(PiecePage::Frame)
    }

    /// The account of whoever made it, for the limit of a program
    /// started from it (process::load_limited) - nothing charged to it.
    /// A composed object only.
    pub fn limited_by(&mut self, account: Arc<Account>) {
        debug_assert!(!self.parts.is_empty());
        self.account = Some(account);
    }

    /// Notes it counted among reclaim's paged objects: true the first
    /// time, false after, or if it is not itself a paged object (an alias
    /// is not: its clean object is counted).
    pub fn list_for_reclaim(&self) -> bool {
        self.paged.as_deref().is_some_and(|paged| !paged.listed.swap(true, Ordering::Relaxed))
    }

    /// Its pages and pager, if it is a paged object (K88) - or an alias
    /// of a clean one (J29 part 2), whose pages and pager are that
    /// object's: whatever refuses a paged object refuses an alias too.
    pub fn pager(&self) -> Option<&Paged> {
        self.paged.as_deref().or_else(|| self.alias().and_then(|clean| clean.paged.as_deref()))
    }

    /// The clean paged object an alias is (J29 part 2): a composed object
    /// of no frames of its own, made of that object whole.
    fn alias(&self) -> Option<&Arc<MemoryObject>> {
        if !self.frames.is_empty() || self.paged.is_some() || !self.mixed.is_empty() {
            return None;
        }
        self.parts.first().filter(|part| part.paged.is_some())
    }

    /// The clean paged object (J29 part 2) this one is - itself, given
    /// as `this`, or the one it is an alias of: what a program started
    /// from it reads its file's pages from, as they are touched.
    pub fn clean_of(this: &Arc<MemoryObject>) -> Option<Arc<MemoryObject>> {
        if this.paged.as_deref().is_some_and(|paged| paged.clean) {
            return Some(Arc::clone(this));
        }
        this.alias().cloned()
    }

    /// `clean_of` without the Arc: the clean object, if this is one, or
    /// an alias of one.
    fn clean_object<'a>(self: &'a Arc<Self>) -> Option<&'a Arc<MemoryObject>> {
        if self.paged.as_deref().is_some_and(|paged| paged.clean) {
            return Some(self);
        }
        self.alias()
    }

    /// Whether it is a clean paged object, or an alias of one (J29 part
    /// 2): a program file the kernel may start a program from.
    pub fn is_clean(&self) -> bool {
        self.pager().is_some_and(|paged| paged.clean)
    }

    /// Whether it is a file's shared object, or an alias of one
    /// (j79-shared-1, `abi::pager::FILE`): MEMORY_READ reads it with a
    /// deadline (fs-pages-2).
    pub fn is_file(&self) -> bool {
        self.pager().is_some_and(|paged| paged.file)
    }

    /// Copies `out.len()` bytes from `offset` of a paged object (or an
    /// alias) into `out`, asking its pager for each page not there and
    /// waiting (`Paged::read_page`). Never with a lock held.
    pub fn read_paged(&self, offset: u64, out: &mut [u8]) -> Result<(), abi::Error> {
        self.read_paged_until(offset, out, None)
    }

    /// `read_paged`, each wait for a page given up at `deadline`
    /// (nanoseconds of the clock), if there is one: TimedOut then
    /// (loader-safe-1, MEMORY_READ's fifth word).
    pub fn read_paged_until(&self, offset: u64, out: &mut [u8], deadline: Option<u64>) -> Result<(), abi::Error> {
        if self.is_mixed() {
            return self.read_mixed(offset, out, deadline);
        }
        let paged = self.pager().ok_or(abi::Error::InvalidArgument)?;
        let account = self.alias().map_or(self.account.as_ref(), |clean| clean.account.as_ref());
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let within = (at % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - within).min(out.len() - done);
            paged.read_page(at / PAGE_SIZE, within, &mut out[done..done + n], account, deadline)?;
            done += n;
        }
        Ok(())
    }

    /// `read_paged` of a mixed object (j29-paged-2): each page from its
    /// piece - a clean one's asked of its pager and waited for, plain
    /// memory's copied from its frame.
    fn read_mixed(&self, offset: u64, out: &mut [u8], deadline: Option<u64>) -> Result<(), abi::Error> {
        if offset.checked_add(out.len() as u64).is_none_or(|end| end > self.size()) {
            return Err(abi::Error::InvalidArgument);
        }
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let within = (at % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - within).min(out.len() - done);
            match self.piece_page(at / PAGE_SIZE).ok_or(abi::Error::InvalidArgument)? {
                PiecePage::Clean(clean, k) => {
                    let paged = clean.paged.as_deref().ok_or(abi::Error::InvalidArgument)?;
                    paged.read_page(k, within, &mut out[done..done + n], clean.account.as_ref(), deadline)?;
                }
                PiecePage::Frame(frame) => {
                    // SAFETY: a frame of a sealed part this object holds,
                    // through the direct map; `within + n` stays inside it.
                    let page = unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) };
                    out[done..done + n].copy_from_slice(&page[within..within + n]);
                }
            }
            done += n;
        }
        Ok(())
    }

    /// Counts its pages against `account` from now on - they were
    /// charged to it already - until it is dropped.
    pub fn charged_to(&mut self, account: Arc<Account>) {
        self.account = Some(account);
    }

    /// A paged object's lists counted against `account` from now on
    /// (`Pages::cost` of their length, charged to it already: see
    /// `Paged::lists_cost`), and their growth charged to it too, until
    /// it is dropped (the fourth review).
    pub fn lists_charged_to(&mut self, account: Arc<Account>) {
        if let Some(paged) = self.paged.as_mut() {
            paged.lists_account = Some(account);
        }
    }

    /// Records its maker's priority, for a program started from it.
    pub fn made_at(&mut self, priority: i64) {
        self.maker_priority = Some(priority);
    }

    /// Its maker's priority, if a program made it.
    pub fn maker_priority(&self) -> Option<i64> {
        self.maker_priority
    }

    /// The account its pages are counted against: its maker's.
    pub fn account(&self) -> Option<&Arc<Account>> {
        self.account.as_ref()
    }

    /// Seals it (J58): no writable mapping from now on. AccessDenied while
    /// one exists; InvalidArgument if it is not plain memory.
    pub fn seal(&self) -> Result<(), abi::Error> {
        if !self.sealable {
            return Err(abi::Error::InvalidArgument);
        }
        match self.writers.compare_exchange(0, SEALED, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(()),
            Err(n) if n & SEALED != 0 => Ok(()),
            Err(_) => Err(abi::Error::AccessDenied),
        }
    }

    pub fn sealed(&self) -> bool {
        self.writers.load(Ordering::Acquire) & SEALED != 0
    }

    /// Counts a writable mapping about to be made; false if sealed. Each
    /// true is given back by `writable_unmapped`.
    pub fn writable_mapped(&self) -> bool {
        self.writers.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n & SEALED == 0).then_some(n + 1)).is_ok()
    }

    /// Whether nothing maps it writable now (and it is not sealed: a
    /// sealed one is never written either).
    pub fn writable_mapped_now_none(&self) -> bool {
        self.writers.load(Ordering::Acquire) & !(SEALED | LINKED) == 0
    }

    /// Marks it linked by imaged (shlib-8): only a sealed object, so
    /// what was marked never changes after. InvalidArgument if it is not
    /// sealed. Marking twice is not an error.
    pub fn mark_linked(&self) -> Result<(), abi::Error> {
        // Not a paged object, nor an alias (J29 part 2): a late image is
        // mapped from its frames (`process::map_image`). A mixed object
        // may be (k261-rest-1): imaged's image of a library's file pages,
        // which MEMORY_READ then reads; PROCESS_MAP_IMAGE never maps one
        // (`abi::may_map_late`).
        if self.pager().is_some() {
            return Err(abi::Error::InvalidArgument);
        }
        self.writers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n & SEALED != 0).then_some(n | LINKED))
            .map(|_| ())
            .map_err(|_| abi::Error::InvalidArgument)
    }

    /// Whether imaged linked it (`mark_linked`): what PROCESS_MAP_IMAGE
    /// asks of an image before it maps it.
    pub fn linked(&self) -> bool {
        self.writers.load(Ordering::Acquire) & (SEALED | LINKED) == SEALED | LINKED
    }

    /// Gives back one `writable_mapped`. Never below none
    /// (k249-lifetime-1, `kernel64::memory::fewer_writers`): one too many
    /// would borrow SEALED and LINKED from the count - a written object
    /// marked sealed and linked. Refused and said instead: a miscount is
    /// a bug, and the object stays unsealable rather than falsely sealed.
    pub fn writable_unmapped(&self) {
        let flags = SEALED | LINKED;
        if self.writers.try_update(Ordering::AcqRel, Ordering::Acquire, |n| kernel64::memory::fewer_writers(n, flags)).is_err() {
            kprintln!("[memory] a writable mapping given back that was never counted: a bug - the count kept at none");
        }
    }

    /// Whether the object's frames are its own (not a device's).
    pub fn owned(&self) -> bool {
        self.owned
    }

    /// What it is, for MEMORY_INFO (webkit-1): `abi::memory_info`'s
    /// kinds. Only PLAIN can never make a touch wait on a pager.
    /// `pager()`, not `paged`: an alias of a clean object has no pages of
    /// its own, is owned and sealable, and still waits on that pager.
    pub fn kind(&self) -> u64 {
        abi::memory_info::kind_of(self.pager().is_some(), self.is_mixed(), self.owned, self.sealable)
    }

    /// A new object holding a copy of this one's bytes - for the kernel
    /// to read what a process prepared (a program file) without anyone
    /// changing it meanwhile, when someone else could. In fresh frames,
    /// not the kernel's heap: they go back to the frame allocator when
    /// the copy is dropped, however big it was. None if memory runs out.
    pub fn copy(&self) -> Option<MemoryObject> {
        // A mixed object (j29-paged-2) has no frames to copy.
        if self.is_mixed() {
            return None;
        }
        let copy = MemoryObject::new(self.frames.len() as u64)?;
        for (&from, &to) in self.frames.iter().zip(&copy.frames) {
            // SAFETY: two frames, through the direct map: `to` is the
            // copy's own and fresh; `from` is this object's.
            unsafe {
                phys_to_virt(to)
                    .as_mut_ptr::<u8>()
                    .copy_from_nonoverlapping(phys_to_virt(from).as_ptr::<u8>(), PAGE_SIZE as usize)
            };
        }
        Some(copy)
    }

    pub fn frames(&self) -> &[PhysAddr] {
        &self.frames
    }

    pub fn size(&self) -> u64 {
        // A mixed object (j29-paged-2): its pieces'.
        if let Some(last) = self.mixed.last() {
            return (last.at + last.pages) * PAGE_SIZE;
        }
        match (&self.paged, self.alias()) {
            (Some(paged), _) => paged.size(),
            (None, Some(clean)) => clean.size(),
            (None, None) => self.frames.len() as u64 * PAGE_SIZE,
        }
    }
}

/// A program file is read straight out of the object's pages.
impl kernel64::elf::Source for MemoryObject {
    fn file_size(&self) -> u64 {
        self.size()
    }

    fn read(&self, offset: u64, out: &mut [u8]) {
        // A paged object, or an alias (J29 part 2): through its pager.
        // A page that cannot be had reads as zeros here; the loader reads
        // such a file through `process::PagedFile`, which tells it so.
        if self.pager().is_some() || self.is_mixed() {
            if self.read_paged(offset, out).is_err() {
                out.fill(0);
            }
            return;
        }
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let frame = self.frames[(at / PAGE_SIZE) as usize];
            let within = (at % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - within).min(out.len() - done);
            // SAFETY: a frame of this object, through the direct map;
            // `within + n` stays inside the page.
            let page = unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) };
            out[done..done + n].copy_from_slice(&page[within..within + n]);
            done += n;
        }
    }
}

impl Drop for MemoryObject {
    fn drop(&mut self) {
        // Out of reclaim's count of paged objects first, whatever else it
        // holds (spawn-fast-1's second round).
        if self.paged.as_deref().is_some_and(|paged| paged.listed.load(Ordering::Relaxed)) {
            crate::reclaim::paged_gone();
        }
        // First what it holds of others (its device's mappings of it),
        // so that nothing reaches its frames once they are free - unless
        // that could not be made sure of: then they are never freed.
        if let Some(mut grant) = self.on_free.take() {
            if !grant.free() {
                self.keep_frames();
            }
        }
        // A composed object's frames are its parts', and nothing was
        // charged for them here: the parts give them back, when the last
        // of their holders - this among them - goes (spawn-5).
        if !self.parts.is_empty() {
            return;
        }
        // A paged object's pages that are there (K88): charged one by
        // one as they came. Never the zero page (K92): a page showing it
        // is Fresh, and holds no frame.
        if let Some(paged) = &self.paged {
            // Never kept: DMA_MAP and DMA memory refuse a pager's object
            // (k221-rest-2's fourth review).
            debug_assert!(!self.kept.load(Ordering::Acquire), "a paged object's frames kept");
            let frames: Vec<PhysAddr> = paged.pages.lock().iter().filter_map(|page| page.frame()).collect();
            if let Some(account) = &self.account {
                account.uncharge(frames.len() as u64);
            }
            if let Some(account) = &paged.lists_account {
                account.uncharge(Paged::lists_cost(paged.pages(), paged.file, paged.swap));
            }
            mm::with_frames(|allocator| frames.iter().for_each(|&frame| allocator.free(frame)));
            return;
        }
        if let Some(account) = &self.account {
            account.uncharge(self.frames.len() as u64);
        }
        if !self.owned {
            return;
        }
        // Kept (a device may still reach them): out of the program's
        // account, which goes with it, and counted where they stay -
        // in the log and in `KEPT_FRAMES` (k221-rest-2's fourth review:
        // not given back without a trace).
        if self.kept.load(Ordering::Acquire) {
            let pages = self.frames.len() as u64;
            let all = KEPT_FRAMES.fetch_add(pages, Ordering::AcqRel) + pages;
            if QUIET_KEEPS.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_err() {
                kprintln!("[memory] {pages} page(s) never freed: a device may still reach them, its IOMMU unit not having confirmed forgetting them ({all} kept in all)");
            }
            return;
        }
        mm::with_frames(|frames| {
            for &frame in &self.frames {
                frames.free(frame);
            }
        });
    }
}

/// Frames never freed because a device may still reach them through an
/// IOMMU unit that did not confirm forgetting their mapping (`keep_frames`,
/// k221-rest-2's fourth review): lost until the machine restarts.
pub static KEPT_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Kept objects whose drop is not logged: the IOMMU selftest's own,
/// kept on purpose and freed by hand (`device::dma_selftest`), which
/// would otherwise say "never freed" on every boot.
pub static QUIET_KEEPS: AtomicU64 = AtomicU64::new(0);
