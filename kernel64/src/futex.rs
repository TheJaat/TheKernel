//! Futexes: a thread sleeps on an address of its process's memory until
//! another thread of the process wakes that address (FUTEX_WAIT and
//! FUTEX_WAKE). The C library builds its mutexes, condition variables
//! and `pthread_join` on these calls, and does everything else in user
//! mode with atomic instructions: a lock nobody else wants is taken and
//! given back without the kernel at all.
//!
//! The kernel keeps no object per address. A waiter is a record - its
//! process, its address, a flag a wake sets, and a wait queue of its
//! own - in one of 64 buckets, chosen by process and address, each with
//! its own lock (K70, journal entry 253). Until K70 there was one list
//! under one lock for every process, and a wake woke a whole shared
//! queue: everyone in it looked at their own flag, and those not chosen
//! went back to sleep. Now a wake takes only its bucket's lock and wakes
//! only the waiters it chose, each through its own queue.
//!
//! Shared futexes (K211): a word in a memory object several programs
//! map - or one program maps twice - is met by the object and the
//! offset in it, not by a process and an address. Its waiters are kept
//! in the same buckets, under a key whose "space" is the object (its
//! address in the kernel's memory, which no process number reaches)
//! where a private futex's is the process's number; each such waiter
//! holds a reference to the object, so that neither it nor its frames
//! go while it waits, and the key cannot be taken by another object.
//!
//! FUTEX_REQUEUE moves waiters from one address to another without
//! waking them: a condition variable's broadcast wakes one, and moves
//! the rest to the mutex, where each unlock wakes the next.
//!
//! The one thing that must hold: a wake that comes after the value
//! changed is never missed. A waiter reads the value and joins its
//! bucket as one step, under the bucket's lock; a waker changes the
//! value (in user mode) first and then takes the same lock to wake. So
//! either the waiter read the new value and did not wait, or it was in
//! the bucket before the waker looked. A requeue moves a waiter under
//! both buckets' locks, so it is always in exactly one.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use abi::Error;

use crate::irqlock::IrqLock;
use crate::memory_object::MemoryObject;
use crate::process;
use crate::threads::{self, WaitQueue, Waited};

struct Waiter {
    /// The process's number, or a shared word's object (`Key`).
    space: u64,
    /// Where it waits now - an address, or an offset in the object: a
    /// requeue changes it, under both buckets' locks.
    address: AtomicU64,
    /// A shared word's object, held while it waits (K211).
    #[allow(dead_code)]
    object: Option<Arc<MemoryObject>>,
    /// Set by the wake that chose this waiter: it is no longer in a
    /// bucket, and should return 0.
    woken: AtomicBool,
    /// Its own: whoever wakes this waiter wakes it alone.
    queue: WaitQueue,
}

const BUCKETS: usize = 64;

/// Everyone waiting, in the order they began to, in the bucket their
/// process and address pick.
static BUCKET: [IrqLock<VecDeque<Arc<Waiter>>>; BUCKETS] = [const { IrqLock::new(VecDeque::new()) }; BUCKETS];

/// Where waiters meet (K211): a process's own address, or a shared
/// word's object and offset.
struct Key {
    space: u64,
    at: u64,
    object: Option<Arc<MemoryObject>>,
}

/// The current process's own `address`.
fn private_key(address: u64) -> Result<Key, Error> {
    // The number by a borrow, not a clone of the process's `Arc` - whose
    // count every thread's CPU writes (k252-wake-2).
    let pid = crate::threads::with_current_process(|process| process.map(|process| process.pid)).ok_or(Error::InvalidArgument)?;
    Ok(Key { space: pid, at: address, object: None })
}

/// `address`'s object and offset if it is in one mapped shared, else
/// the process's own address, as Linux's shared futexes fall back.
fn shared_key(address: u64) -> Result<Key, Error> {
    match process::shared_word(address)? {
        // The object's address in the kernel's half: above any process
        // number, so the two kinds of key never meet.
        Some((object, offset)) => Ok(Key { space: Arc::as_ptr(&object) as u64, at: offset, object: Some(object) }),
        None => private_key(address),
    }
}

fn bucket(pid: u64, address: u64) -> usize {
    // Futex words are at least 4 bytes apart; neighbouring words of one
    // process land in different buckets.
    ((address >> 2) ^ pid.wrapping_mul(0x9E37_79B9)) as usize % BUCKETS
}

/// When a wait gives up; 0 in either is "never".
pub enum Deadline {
    /// FUTEX_WAIT's: a tick.
    Tick(u64),
    /// FUTEX_WAIT_NS's (K191): the monotonic clock in nanoseconds.
    Nanoseconds(u64),
}

/// FUTEX_WAIT and FUTEX_WAIT_NS: sleeps while the u32 at `address`
/// holds `expected`.
pub fn wait(address: u64, expected: u64, deadline: Deadline) -> Result<u64, Error> {
    wait_at(private_key(address)?, address, expected, deadline)
}

/// FUTEX_WAIT_SHARED (K211): `wait` met by `shared_key`.
pub fn wait_shared(address: u64, expected: u64, deadline: u64) -> Result<u64, Error> {
    if !address.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    wait_at(shared_key(address)?, address, expected, Deadline::Nanoseconds(deadline))
}

/// Sleeps on `key` while the u32 at `address`, this process's, holds
/// `expected`.
fn wait_at(key: Key, address: u64, expected: u64, deadline: Deadline) -> Result<u64, Error> {
    let expected = u32::try_from(expected).map_err(|_| Error::InvalidArgument)?;
    let pid = key.space;
    let waiter = Arc::new(Waiter {
        space: key.space,
        address: AtomicU64::new(key.at),
        object: key.object,
        woken: AtomicBool::new(false),
        queue: WaitQueue::new(),
    });
    {
        let mut waiters = BUCKET[bucket(pid, key.at)].lock();
        if process::read_user_word(address)? != expected {
            return Err(Error::Changed);
        }
        waiters.push_back(Arc::clone(&waiter));
    }

    let woken = || !waiter.woken.load(Ordering::Acquire);
    // What this waits on, for the dump (cmake-hang-1): the word, by the
    // program's address. Nothing the note names is the kernel's.
    let noted = crate::threads::note_wait(kernel64::waitnote::Note::new(kernel64::waitnote::Call::Futex).at(address, u64::from(expected)));
    let how = match deadline {
        // A deadline gone answers at once (portwait-1): no timer set.
        Deadline::Tick(at) => crate::ipc::wait_until(&[&waiter.queue], (at != 0).then_some(at), woken),
        Deadline::Nanoseconds(at) => crate::ipc::wait_until_ns(&[&waiter.queue], (at != 0).then_some(at), woken),
    };
    drop(noted);
    if how == Waited::Done {
        return Ok(0);
    }
    // Timed out or killed: leave the bucket - unless a wake chose this
    // waiter meanwhile. Then the wake counted it, and it must not be
    // lost: it is reported as one. A requeue may move it while this
    // looks: the bucket is found again until the address holds still.
    loop {
        let at = waiter.address.load(Ordering::Acquire);
        let mut waiters = BUCKET[bucket(pid, at)].lock();
        if waiter.woken.load(Ordering::Acquire) {
            return Ok(0);
        }
        if waiter.address.load(Ordering::Acquire) != at {
            continue; // moved meanwhile
        }
        waiters.retain(|w| !Arc::ptr_eq(w, &waiter));
        return Err(if how == Waited::TimedOut { Error::TimedOut } else { Error::Interrupted });
    }
}

/// FUTEX_WAKE: wakes up to `count` threads waiting at `address` in the
/// current process; how many.
pub fn wake_here(address: u64, count: u64) -> Result<u64, Error> {
    if !address.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    let pid = crate::threads::with_current_process(|process| process.map(|process| process.pid)).ok_or(Error::InvalidArgument)?;
    Ok(wake(pid, address, count))
}

/// FUTEX_WAKE_SHARED (K211): `wake` met by `shared_key`.
pub fn wake_shared(address: u64, count: u64) -> Result<u64, Error> {
    if !address.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    let key = shared_key(address)?;
    Ok(wake(key.space, key.at, count))
}

/// Takes up to `count` of process `pid`'s waiters at `address` out of
/// `waiters` (their bucket), in order, marked woken.
fn choose(waiters: &mut VecDeque<Arc<Waiter>>, pid: u64, address: u64, count: u64) -> Vec<Arc<Waiter>> {
    let mut chosen = Vec::new();
    waiters.retain(|w| {
        let this = (chosen.len() as u64) < count && w.space == pid && w.address.load(Ordering::Relaxed) == address;
        if this {
            w.woken.store(true, Ordering::Release);
            chosen.push(Arc::clone(w));
        }
        !this
    });
    chosen
}

/// Wakes up to `count` threads of process `pid` waiting at `address`.
pub fn wake(pid: u64, address: u64, count: u64) -> u64 {
    let chosen = choose(&mut BUCKET[bucket(pid, address)].lock(), pid, address, count);
    // Woken outside the bucket's lock: each through its own queue.
    for waiter in &chosen {
        waiter.queue.wake_all();
    }
    chosen.len() as u64
}

/// FUTEX_REQUEUE (K70): see `abi::call::FUTEX_REQUEUE`.
pub fn requeue_here(address: u64, wake: u64, more: u64, to: u64, expected: u64) -> Result<u64, Error> {
    if !address.is_multiple_of(4) || !to.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    let expected = u32::try_from(expected).map_err(|_| Error::InvalidArgument)?;
    let pid = process::current().ok_or(Error::InvalidArgument)?.pid;
    let (from_bucket, to_bucket) = (bucket(pid, address), bucket(pid, to));
    // Both locks, the lower-numbered first: two requeues the other way
    // round must not each hold one and wait for the other.
    let (first, second) = (from_bucket.min(to_bucket), from_bucket.max(to_bucket));
    let mut a = BUCKET[first].lock();
    let mut b = (second != first).then(|| BUCKET[second].lock());
    // The value read under the source's lock, as a waiter reads it: a
    // waiter that saw the old value is in the bucket now.
    if process::read_user_word(address)? != expected {
        return Err(Error::Changed);
    }
    let (from, mut into) = match &mut b {
        None => (&mut *a, None),
        Some(b) if first == from_bucket => (&mut *a, Some(&mut **b)),
        Some(b) => (&mut **b, Some(&mut *a)),
    };
    let woken = choose(from, pid, address, wake);
    let mut moved = Vec::new();
    from.retain(|w| {
        let this = (moved.len() as u64) < more && w.space == pid && w.address.load(Ordering::Relaxed) == address;
        if this {
            moved.push(Arc::clone(w));
        }
        !this
    });
    let count = (woken.len() + moved.len()) as u64;
    for waiter in moved {
        waiter.address.store(to, Ordering::Release);
        match into {
            Some(ref mut into) => into.push_back(waiter),
            None => from.push_back(waiter),
        }
    }
    drop(b);
    drop(a);
    for waiter in &woken {
        waiter.queue.wake_all();
    }
    Ok(count)
}

/// call::ROBUST_LIST_SET (K211): where the running thread's robust list
/// is, or none (`head` 0). Its head must be abi::robust::HEAD_BYTES of
/// the program's memory, 8-byte aligned; it is read only when the
/// thread ends, as anything else in the list.
pub fn robust_list_set(head: u64, length: u64) -> Result<u64, Error> {
    if length != abi::robust::HEAD_BYTES || !head.is_multiple_of(8) {
        return Err(Error::InvalidArgument);
    }
    if head.checked_add(length).is_none_or(|end| end > abi::USER_END) {
        return Err(Error::BadAddress);
    }
    threads::set_robust_list(head);
    Ok(0)
}

/// The running thread's memory, for `kernel64::robust`'s walk: the
/// program's own, through the user copies - never trusted.
struct ProgramMemory;

impl kernel64::robust::Memory for ProgramMemory {
    fn read(&mut self, at: u64) -> Option<u64> {
        if !at.is_multiple_of(8) {
            return None;
        }
        let bytes = process::copy_from_user(at, 8).ok()?;
        Some(u64::from_ne_bytes(bytes.try_into().ok()?))
    }

    fn update(&mut self, at: u64, change: &mut dyn FnMut(u32) -> Option<u32>) -> Option<u32> {
        process::update_user_word(at, change).ok()
    }

    fn wake_one(&mut self, at: u64) {
        // Met as the C library's shared mutexes wait: the object and
        // offset if shared, else this process's own address.
        let _ = wake_shared(at, 1);
    }
}

/// The running thread is ending (exit, kill, fault - process.rs) or its
/// program is being replaced (exec): its robust mutexes still held are
/// marked "owner died" and a waiter of each woken (`kernel64::robust`).
/// Once: the list is taken. Its address space must still be there.
pub fn release_robust() {
    let head = threads::take_robust_list();
    if head == 0 {
        return;
    }
    let walked = kernel64::robust::release(&mut ProgramMemory, head, threads::current());
    if walked.ended != kernel64::robust::Ended::Done {
        let pid = process::current().map_or(0, |p| p.pid);
        kprintln!("[futex] {pid}: thread {}'s robust list ended {:?} ({} marked)", threads::current(), walked.ended, walked.marked);
    }
}
