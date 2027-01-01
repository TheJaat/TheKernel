//! A process's memory account: how many pages it has taken, and how
//! many it may.
//!
//! Without one, a single program can take every frame the machine has:
//! a compiler on a big crate, or a loop that maps memory and never
//! gives it back. The services - the file system, the console - then
//! find none for themselves, and the whole system fails because of one
//! program. With an account, that program is stopped at its limit, and
//! told so, and the rest carry on.
//!
//! What is counted: the pages a program's file is loaded into, its
//! stack, every page of reserved memory as it is first touched, the
//! memory objects it makes (counted against it for as long as the
//! object lives, wherever its handle went), and its page tables
//! (map-limit-1: counted as they are made, given back with the process
//! - one object mapped again and again took tables, with nothing
//! counted, until the machine had no memory left). Not counted: the
//! kernel's own bookkeeping, which is bounded per process instead (its
//! mappings by abi::MAPPINGS_MAX, its handles, threads, channels).
//!
//! The limit can only go down (MEMORY_LIMIT): a program may promise to
//! use less, never claim more. A new program starts with its parent's
//! limit, or the machine's default if that is lower - so a shell that
//! lowers its own limit lowers it for everything it runs.
//!
//! In pages, and lock-free: a page fault on one CPU and a system call
//! on another may charge the same account at the same moment.
//!
//! Kernel objects too (K103): the channels a program makes, the bytes
//! of its messages waiting in queues (the sender's, until received) and
//! the programs it starts - each counted against it while it lives,
//! refused at a limit. Its threads (THREADS_MAX) and handles
//! (HANDLES_MAX) have limits of their own, per process; with the
//! processes counted, they too are bounded for each account. Without them one program could
//! fill the kernel's heap with channels or queued messages, which no
//! page count sees; with them, what any one can take is bounded, and
//! the kernel's reserve (K85) is enough for all of them.

use core::sync::atomic::{AtomicU64, Ordering};

/// The kinds of kernel object an account counts (K103).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Object {
    /// Channels made (a pair of ends is one).
    Channels,
    /// Bytes of messages sent and not yet received.
    MessageBytes,
    /// Programs started and not yet ended.
    Processes,
}

const KINDS: usize = 3;

/// A charge held by what it pays for (K103): given back when it is
/// dropped - with the message received, say, or the channel it waited
/// in gone.
pub struct Charge {
    account: alloc::sync::Arc<Account>,
    kind: Object,
    count: u64,
}

impl Charge {
    /// `count` of `kind` charged to `account`, or None at its limit.
    pub fn take(account: &alloc::sync::Arc<Account>, kind: Object, count: u64) -> Option<Charge> {
        account.charge_object(kind, count).then(|| Charge { account: alloc::sync::Arc::clone(account), kind, count })
    }

    /// Whether two messages' charges are one payer's (pipe-capacity-1):
    /// the same account's and kind, or neither charged - so one message
    /// can be joined to the other, its charge `absorb`ed.
    pub fn same_payer(a: &Option<Charge>, b: &Option<Charge>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => alloc::sync::Arc::ptr_eq(&a.account, &b.account) && a.kind == b.kind,
            _ => false,
        }
    }

    /// `other`'s count held by this charge from now on, and given back
    /// with it: a message joined to another (pipe-capacity-1). The same
    /// payer's only (`same_payer`).
    pub fn absorb(&mut self, mut other: Charge) {
        debug_assert!(alloc::sync::Arc::ptr_eq(&self.account, &other.account) && self.kind == other.kind);
        self.count += other.count;
        other.count = 0; // given back with this one, not now
    }

    /// `count` of this charge given back now, the rest kept: part of a
    /// message delivered, the rest still waiting (pipe-capacity-1).
    pub fn give_back(&mut self, count: u64) {
        let count = count.min(self.count);
        self.account.uncharge_object(self.kind, count);
        self.count -= count;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.account.uncharge_object(self.kind, self.count);
    }
}

/// What one program may hold of each, unless it lowers it: far past what
/// any program TheTaaJ has needs, and far below what fills the kernel's
/// heap.
pub const OBJECT_LIMITS: [u64; KINDS] = [4096, 4 << 20, 512];

impl Object {
    fn index(self) -> usize {
        match self {
            Object::Channels => 0,
            Object::MessageBytes => 1,
            Object::Processes => 2,
        }
    }
}

pub struct Account {
    used: AtomicU64,
    limit: AtomicU64,
    objects: [AtomicU64; KINDS],
    object_limits: [AtomicU64; KINDS],
}

impl Account {
    pub const fn new(limit: u64) -> Account {
        Account {
            used: AtomicU64::new(0),
            limit: AtomicU64::new(limit),
            objects: [const { AtomicU64::new(0) }; KINDS],
            object_limits: [
                AtomicU64::new(OBJECT_LIMITS[0]),
                AtomicU64::new(OBJECT_LIMITS[1]),
                AtomicU64::new(OBJECT_LIMITS[2]),
            ],
        }
    }

    /// Takes `count` more of `kind` if they fit under its limit; false if
    /// not, and then nothing is taken (K103).
    pub fn charge_object(&self, kind: Object, count: u64) -> bool {
        let i = kind.index();
        let limit = self.object_limits[i].load(Ordering::Relaxed);
        self.objects[i]
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| held.checked_add(count).filter(|&total| total <= limit))
            .is_ok()
    }

    /// Gives back `count` of `kind` taken earlier.
    pub fn uncharge_object(&self, kind: Object, count: u64) {
        let before = self.objects[kind.index()].fetch_sub(count, Ordering::AcqRel);
        debug_assert!(before >= count, "gave back more {kind:?} than were taken");
    }

    /// How many of `kind` are held now.
    pub fn objects(&self, kind: Object) -> u64 {
        self.objects[kind.index()].load(Ordering::Acquire)
    }

    /// Lowers the limit on `kind`, if that is lower; the limit now. As
    /// with pages, only ever down.
    pub fn lower_object_limit(&self, kind: Object, limit: u64) -> u64 {
        self.object_limits[kind.index()].fetch_min(limit, Ordering::AcqRel).min(limit)
    }

    /// Takes `pages` more if they fit under the limit; false if not, and
    /// then nothing is taken.
    pub fn charge(&self, pages: u64) -> bool {
        let limit = self.limit.load(Ordering::Relaxed);
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(pages).filter(|&total| total <= limit)
            })
            .is_ok()
    }

    /// Takes `pages` whether they fit or not (map-limit-1): a process's
    /// page tables, counted once made - a table is made deep inside a
    /// mapping or a page fault, and refusing it there would leave the
    /// work half done. Whoever may make more asks whether the account is
    /// past its limit first (`over`), so it goes past by at most what
    /// one call or one fault makes.
    pub fn charge_forced(&self, pages: u64) {
        self.used.fetch_add(pages, Ordering::AcqRel);
    }

    /// Whether more is taken than the limit allows (map-limit-1): a
    /// forced charge took it there, or the limit was lowered below what
    /// was taken.
    pub fn over(&self) -> bool {
        self.used() > self.limit()
    }

    /// Gives back `pages` taken earlier.
    pub fn uncharge(&self, pages: u64) {
        let before = self.used.fetch_sub(pages, Ordering::AcqRel);
        debug_assert!(before >= pages, "gave back more than was taken");
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Acquire)
    }

    /// Lowers the limit to `pages`, if that is lower; returns the limit
    /// now. Pages already taken stay taken, even above it: only what is
    /// asked for next is refused.
    pub fn lower_limit(&self, pages: u64) -> u64 {
        self.limit.fetch_min(pages, Ordering::AcqRel).min(pages)
    }
}

/// The right MEMORY_SAME_ACCOUNT needs on both handles (K290, swap-
/// limits-1, TheJat-WSL's review, mail 492): WRITE. The answer says
/// whether two objects were made by one program - where a handle came
/// from - and a handle stripped of its rights is often passed on as a
/// token, which must not tell that. WRITE is what a pager holds: swapd
/// is given each piece with WRITE and TRANSFER, the least it needs to
/// answer FILLs (MEMORY_SUPPLY needs WRITE); a token has no WRITE, and
/// whoever holds WRITE can already change the object's bytes, far more
/// than learning who made it. Both handles, not only the first: the
/// answer is as much about the second's maker as the first's.
pub const SAME_ACCOUNT_NEEDS: u32 = abi::rights::WRITE;

/// MEMORY_SAME_ACCOUNT's two objects, from handles `a` and `b` of
/// `table`: each must carry SAME_ACCOUNT_NEEDS (AccessDenied if not).
/// Here, and generic, so that the host tests check the refusal the call
/// makes.
pub fn same_account_objects<T>(table: &crate::cap::CapTable<T>, a: crate::cap::Handle, b: crate::cap::Handle) -> Result<(&T, &T), abi::Error> {
    let needs = crate::cap::Rights(SAME_ACCOUNT_NEEDS);
    Ok((table.get(a, needs)?, table.get(b, needs)?))
}

/// MEMORY_SAME_ACCOUNT's answer: both counted against one account. An
/// object counted against none (the kernel's own) is the same as
/// nothing.
pub fn same_account(a: Option<&alloc::sync::Arc<Account>>, b: Option<&alloc::sync::Arc<Account>>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if alloc::sync::Arc::ptr_eq(a, b))
}

/// The limit a program gets when nothing lower was asked for: all the
/// memory the machine had free when the kernel started, but a reserve -
/// a sixteenth, at least 16 MiB - that no single program can take, so
/// the services and the kernel's own page tables always find some.
pub fn default_limit(free_pages: u64) -> u64 {
    let reserve = (free_pages / 16).max((16 << 20) / crate::memory::addr::PAGE_SIZE);
    free_pages.saturating_sub(reserve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_stop_at_the_limit() {
        let account = Account::new(10);
        assert!(account.charge(4));
        assert!(account.charge(6), "exactly to the limit");
        assert!(!account.charge(1), "one past it");
        assert_eq!(account.used(), 10, "a refused charge takes nothing");
        account.uncharge(3);
        assert!(account.charge(3));
        assert!(!account.charge(u64::MAX), "no overflow");
    }

    /// map-limit-1: a forced charge is taken past the limit, and says
    /// so; a plain charge is then refused until enough is given back.
    #[test]
    fn a_forced_charge_goes_past_the_limit_and_says_so() {
        let account = Account::new(10);
        assert!(account.charge(9));
        assert!(!account.over());
        account.charge_forced(3);
        assert_eq!(account.used(), 12, "taken whatever the limit");
        assert!(account.over(), "past its limit");
        assert!(!account.charge(1), "nothing more until it is given back");
        account.uncharge(2);
        assert!(!account.over(), "at its limit is not past it");
        assert!(!account.charge(1), "but has no room");
        account.uncharge(1);
        assert!(account.charge(1));
    }

    #[test]
    fn the_limit_only_goes_down() {
        let account = Account::new(100);
        assert!(account.charge(50));
        assert_eq!(account.lower_limit(200), 100, "raising is ignored");
        assert_eq!(account.lower_limit(40), 40);
        assert_eq!(account.used(), 50, "taken stays taken");
        assert!(!account.charge(1), "above the limit now");
        account.uncharge(20);
        assert!(!account.charge(11), "30 + 11 > 40");
        assert!(account.charge(10));
    }

    #[test]
    fn objects_are_counted_kind_by_kind() {
        let account = Account::new(10);
        assert_eq!(account.lower_object_limit(Object::Channels, 3), 3);
        assert!(account.charge_object(Object::Channels, 2));
        assert!(account.charge_object(Object::Channels, 1), "exactly to the limit");
        assert!(!account.charge_object(Object::Channels, 1), "one past it");
        assert_eq!(account.objects(Object::Channels), 3, "a refused charge takes nothing");
        // The other kinds, and the pages, are their own.
        assert!(account.charge_object(Object::Processes, 1));
        assert!(account.charge(10));
        assert_eq!(account.objects(Object::Processes), 1);
        account.uncharge_object(Object::Channels, 2);
        assert!(account.charge_object(Object::Channels, 2));
        assert!(!account.charge_object(Object::MessageBytes, u64::MAX), "no overflow");
        assert_eq!(account.lower_object_limit(Object::Processes, u64::MAX), OBJECT_LIMITS[2], "raising is ignored");
    }

    #[test]
    fn a_charge_gives_itself_back() {
        let account = alloc::sync::Arc::new(Account::new(0));
        account.lower_object_limit(Object::MessageBytes, 100);
        let first = Charge::take(&account, Object::MessageBytes, 60).unwrap();
        assert!(Charge::take(&account, Object::MessageBytes, 60).is_none(), "120 > 100");
        assert_eq!(account.objects(Object::MessageBytes), 60);
        drop(first);
        assert_eq!(account.objects(Object::MessageBytes), 0);
        assert!(Charge::take(&account, Object::MessageBytes, 100).is_some());
    }

    /// MEMORY_SAME_ACCOUNT needs WRITE on both handles (mail 492): a
    /// token - a copy without WRITE - is refused, either way round, and
    /// tells nothing; swapd's copy (WRITE and TRANSFER) is answered.
    #[test]
    fn same_account_is_refused_without_write() {
        use crate::cap::{CapTable, Rights};
        use abi::rights::{READ, TRANSFER, WRITE};
        use alloc::sync::Arc;
        let one = Arc::new(Account::new(10));
        let other = Arc::new(Account::new(10));
        let mut t: CapTable<Option<Arc<Account>>> = CapTable::new(16);
        let ask = |t: &CapTable<Option<Arc<Account>>>, a, b| same_account_objects(t, a, b).map(|(a, b)| same_account(a.as_ref(), b.as_ref()));
        let pagers = t.insert(Some(Arc::clone(&one)), Rights(WRITE | TRANSFER)).unwrap();
        let sibling = t.insert(Some(Arc::clone(&one)), Rights(WRITE | TRANSFER)).unwrap();
        let stranger = t.insert(Some(Arc::clone(&other)), Rights(WRITE)).unwrap();
        let kernels = t.insert(None, Rights(WRITE)).unwrap();
        let token = t.insert(Some(Arc::clone(&one)), Rights(TRANSFER)).unwrap();
        let bare = t.insert(Some(Arc::clone(&one)), Rights(0)).unwrap();
        let reader = t.insert(Some(Arc::clone(&one)), Rights(READ | TRANSFER)).unwrap();
        assert_eq!(ask(&t, pagers, sibling), Ok(true));
        assert_eq!(ask(&t, pagers, pagers), Ok(true));
        assert_eq!(ask(&t, pagers, stranger), Ok(false));
        assert_eq!(ask(&t, kernels, kernels), Ok(false), "none is the same as nothing");
        assert_eq!(ask(&t, pagers, kernels), Ok(false));
        for weak in [token, bare, reader] {
            assert_eq!(ask(&t, pagers, weak), Err(abi::Error::AccessDenied), "the second without WRITE");
            assert_eq!(ask(&t, weak, pagers), Err(abi::Error::AccessDenied), "the first without WRITE");
        }
    }

    #[test]
    fn the_default_keeps_a_reserve() {
        let mib = 256; // pages per MiB
        assert_eq!(default_limit(4096 * mib), 4096 * mib - 256 * mib, "a sixteenth of 4 GiB");
        assert_eq!(default_limit(128 * mib), 112 * mib, "16 MiB when a sixteenth is less");
        assert_eq!(default_limit(8 * mib), 0, "a tiny machine: nothing to spare");
    }
}
