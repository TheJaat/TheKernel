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
use crate::process;
use crate::threads::{WaitQueue, Waited};

struct Waiter {
    pid: u64,
    /// Where it waits now: a requeue changes it, under both buckets'
    /// locks.
    address: AtomicU64,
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
    let expected = u32::try_from(expected).map_err(|_| Error::InvalidArgument)?;
    let pid = process::current().ok_or(Error::InvalidArgument)?.pid;
    let waiter = Arc::new(Waiter {
        pid,
        address: AtomicU64::new(address),
        woken: AtomicBool::new(false),
        queue: WaitQueue::new(),
    });
    {
        let mut waiters = BUCKET[bucket(pid, address)].lock();
        if process::read_user_word(address)? != expected {
            return Err(Error::Changed);
        }
        waiters.push_back(Arc::clone(&waiter));
    }

    let woken = || !waiter.woken.load(Ordering::Acquire);
    let how = match deadline {
        // A deadline gone answers at once (portwait-1): no timer set.
        Deadline::Tick(at) => crate::ipc::wait_until(&[&waiter.queue], (at != 0).then_some(at), woken),
        Deadline::Nanoseconds(at) => crate::ipc::wait_until_ns(&[&waiter.queue], (at != 0).then_some(at), woken),
    };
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
    let pid = process::current().ok_or(Error::InvalidArgument)?.pid;
    Ok(wake(pid, address, count))
}

/// Takes up to `count` of process `pid`'s waiters at `address` out of
/// `waiters` (their bucket), in order, marked woken.
fn choose(waiters: &mut VecDeque<Arc<Waiter>>, pid: u64, address: u64, count: u64) -> Vec<Arc<Waiter>> {
    let mut chosen = Vec::new();
    waiters.retain(|w| {
        let this = (chosen.len() as u64) < count && w.pid == pid && w.address.load(Ordering::Relaxed) == address;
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
        let this = (moved.len() as u64) < more && w.pid == pid && w.address.load(Ordering::Relaxed) == address;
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
