//! Robust mutexes between programs (K211): what the kernel does with a
//! thread's list of the robust mutexes it holds when the thread ends -
//! by exit, kill or fault - or its program is replaced by an exec.
//!
//! A robust mutex's owner may die holding it. Inside one program the C
//! library marks such a mutex itself, as its thread exits (J59); but a
//! program that is killed, or faults, runs none of its own code again,
//! and a mutex in memory it shares with other programs would stay
//! locked for them for ever. So each thread tells the kernel where its
//! list is (call::ROBUST_LIST_SET, as Linux's `set_robust_list`), and the
//! kernel walks it at the end, while the thread's memory is still there:
//! every mutex the thread still owns is marked "owner died"
//! (abi::robust::OWNER_DIED), and one waiter woken to take it.
//!
//! The list is the program's own memory, and nothing in it is trusted:
//! - the walk stops after abi::robust::LIMIT entries (Linux's 2048), at
//!   an entry met twice (a loop), and at the first read or write that
//!   fails (a bad pointer) - having done what it could before;
//! - a word is marked only if its owner is the dying thread: a list
//!   naming another thread's lock, or anything else, changes nothing;
//! - a word is changed with one atomic compare-and-swap, so a waiter
//!   setting WAITING at the same moment is never lost.
//!
//! The layout is Linux's but for one thing: an entry names its mutex's
//! word (abi::robust) instead of lying inside the mutex, so the C
//! library keeps `pthread_mutex_t` as it is, and its entries apart.
//!
//! The slot "pending" names a lock being taken or let go at that moment
//! (Linux's `list_op_pending`): taken, it may be owned and not yet on the
//! list; let go, it may be free with a waiter not yet woken. It is
//! handled after the list, as Linux does: marked if the thread owns it,
//! a waiter woken if it is free.
//!
//! This module is the walk alone, over `Memory` - the kernel's user
//! copies at run time, a model in the host tests.

use alloc::collections::BTreeSet;

use abi::robust::{owner_of, LIMIT, OWNER, OWNER_DIED, WAITING};

/// What the walk needs of the dying thread's memory.
pub trait Memory {
    /// The u64 at `at`; None if it cannot be read (not mapped, not
    /// aligned).
    fn read(&mut self, at: u64) -> Option<u64>;
    /// The u32 at `at` changed atomically by `change` (None: left as it
    /// is); the value it had, or None if it cannot be reached.
    fn update(&mut self, at: u64, change: &mut dyn FnMut(u32) -> Option<u32>) -> Option<u32>;
    /// Wakes one thread waiting on the u32 at `at`.
    fn wake_one(&mut self, at: u64);
}

/// How a walk ended - for the host tests, and the kernel's log of a
/// list that was not well formed.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Back at the head: the whole list was walked.
    Done,
    /// An entry met twice.
    Loop,
    /// LIMIT entries walked, and the list goes on.
    TooLong,
    /// A read or a word that could not be reached.
    BadPointer,
}

/// What a walk did.
#[derive(Debug, PartialEq, Eq)]
pub struct Walked {
    /// The words marked "owner died".
    pub marked: usize,
    pub ended: Ended,
}

/// Walks the list at `head` (abi::robust's layout) of thread `thread`,
/// marking each word it owns; then the pending slot. Never fails: what
/// the list allows is done, the rest left.
pub fn release(memory: &mut dyn Memory, head: u64, thread: u64) -> Walked {
    let mut walked = Walked { marked: 0, ended: Ended::Done };
    let thread = owner_of(thread);
    let (Some(first), Some(pending)) = (memory.read(head), memory.read(head.wrapping_add(8))) else {
        walked.ended = Ended::BadPointer;
        return walked;
    };
    let mut seen = BTreeSet::new();
    let mut entry = first;
    let mut count = 0;
    while entry != head {
        if count == LIMIT {
            walked.ended = Ended::TooLong;
            break;
        }
        if !seen.insert(entry) {
            walked.ended = Ended::Loop;
            break;
        }
        count += 1;
        // Both read before the word is marked: marking may let another
        // thread take the lock at once.
        let (Some(next), Some(word)) = (memory.read(entry), memory.read(entry.wrapping_add(8))) else {
            walked.ended = Ended::BadPointer;
            break;
        };
        if word != pending {
            match mark(memory, word, thread) {
                Some(true) => walked.marked += 1,
                Some(false) => {}
                None => {
                    walked.ended = Ended::BadPointer;
                    break;
                }
            }
        }
        entry = next;
    }
    // The pending slot, whatever became of the list (Linux does it last
    // too): 0 is none.
    if pending != 0 {
        let mut free = false;
        let changed = memory.update(pending, &mut |value| {
            free = value == 0;
            owned(value, thread)
        });
        match changed {
            Some(value) if value & OWNER == thread => {
                walked.marked += 1;
                if value & WAITING != 0 {
                    memory.wake_one(pending);
                }
            }
            // Let go, and the thread ended before waking anyone: a
            // waiter may sleep on it with nobody left to wake it.
            Some(_) if free => memory.wake_one(pending),
            Some(_) => {}
            None => walked.ended = Ended::BadPointer,
        }
    }
    walked
}

/// The word's new value if `thread` owns it: nobody, owner died, and
/// whoever waited still marked so (Linux's rule).
fn owned(value: u32, thread: u32) -> Option<u32> {
    (value & OWNER == thread).then_some((value & WAITING) | OWNER_DIED)
}

/// Marks the word at `word` if `thread` owns it, and wakes one waiter
/// if any; Some(whether marked), None if it cannot be reached.
fn mark(memory: &mut dyn Memory, word: u64, thread: u32) -> Option<bool> {
    let value = memory.update(word, &mut |value| owned(value, thread))?;
    if value & OWNER != thread {
        return Some(false);
    }
    if value & WAITING != 0 {
        memory.wake_one(word);
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;

    /// A program's memory: u64s and u32s at addresses, the rest not
    /// mapped; the wakes it was asked for.
    #[derive(Default)]
    struct Model {
        longs: BTreeMap<u64, u64>,
        words: BTreeMap<u64, u32>,
        woken: Vec<u64>,
        reads: usize,
    }

    impl Memory for Model {
        fn read(&mut self, at: u64) -> Option<u64> {
            self.reads += 1;
            if !at.is_multiple_of(8) {
                return None;
            }
            self.longs.get(&at).copied()
        }

        fn update(&mut self, at: u64, change: &mut dyn FnMut(u32) -> Option<u32>) -> Option<u32> {
            if !at.is_multiple_of(4) {
                return None;
            }
            let word = self.words.get_mut(&at)?;
            let old = *word;
            if let Some(new) = change(old) {
                *word = new;
            }
            Some(old)
        }

        fn wake_one(&mut self, at: u64) {
            self.woken.push(at);
        }
    }

    const HEAD: u64 = 0x1000;
    const ME: u64 = 42;

    /// A word's address for the entry at `at`: in a mutex elsewhere.
    const fn word(at: u64) -> u64 {
        at + 0x8_0000
    }

    /// A list of mutexes, an entry at each `at` naming its word, which
    /// holds `value`; the pending slot `pending` (a word's address).
    fn list(entries: &[(u64, u32)], pending: u64) -> Model {
        let mut m = Model::default();
        let first = entries.first().map_or(HEAD, |&(at, _)| at);
        m.longs.insert(HEAD, first);
        m.longs.insert(HEAD + 8, pending);
        for (i, &(at, value)) in entries.iter().enumerate() {
            let next = entries.get(i + 1).map_or(HEAD, |&(next, _)| next);
            m.longs.insert(at, next);
            m.longs.insert(at + 8, word(at));
            m.words.insert(word(at), value);
        }
        m
    }

    #[test]
    fn the_mutexes_a_dying_thread_owns_are_marked_and_a_waiter_woken() {
        let me = ME as u32;
        let mut m = list(&[(0x2000, me), (0x3000, me | WAITING), (0x4000, 0)], 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 2, ended: Ended::Done });
        assert_eq!(m.words[&word(0x2000)], OWNER_DIED);
        assert_eq!(m.words[&word(0x3000)], OWNER_DIED | WAITING, "whoever waited is still marked");
        assert_eq!(m.words[&word(0x4000)], 0, "a free one is left");
        assert_eq!(m.woken, [word(0x3000)], "one wake, only where someone waited");
    }

    #[test]
    fn a_word_owned_by_someone_else_is_never_touched() {
        let me = ME as u32;
        let other = me + 1;
        // Another thread's lock on the list, one marked waited for, an
        // "owner died" one, and an inconsistent one of another's.
        let mut m = list(&[(0x2000, other), (0x3000, other | WAITING), (0x4000, OWNER_DIED | WAITING), (0x5000, me), (0x6000, other | 1 << 29)], 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::Done });
        assert_eq!(m.words[&word(0x2000)], other);
        assert_eq!(m.words[&word(0x3000)], other | WAITING);
        assert_eq!(m.words[&word(0x4000)], OWNER_DIED | WAITING);
        assert_eq!(m.words[&word(0x5000)], OWNER_DIED);
        assert_eq!(m.words[&word(0x6000)], other | 1 << 29);
        assert!(m.woken.is_empty());
        // A word naming a thread 2^28 numbers away is not this one's, nor
        // is a free word (owner 0) ever the dying thread's.
        let mut m = list(&[(0x2000, 0), (0x3000, me)], 0);
        assert_eq!(release(&mut m, HEAD, ME + (1 << 29)).marked, 1, "the same low bits: owner_of's reuse");
        let mut m = list(&[(0x2000, 0), (0x3000, me)], 0);
        assert_eq!(release(&mut m, HEAD, ME + 1).marked, 0);
        assert_eq!(m.words[&word(0x2000)], 0);
        // Thread 2^28 owns as OWNER, never as 0.
        assert_eq!(owner_of(1 << 28), OWNER);
        let mut m = list(&[(0x2000, 0)], 0);
        assert_eq!(release(&mut m, HEAD, 1 << 28).marked, 0, "a free word is nobody's");
    }

    #[test]
    fn a_loop_in_the_list_ends_the_walk() {
        let me = ME as u32;
        let mut m = list(&[(0x2000, me), (0x3000, me)], 0);
        m.longs.insert(0x3000, 0x2000); // back to the first, never the head
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 2, ended: Ended::Loop });
        // An entry pointing at itself.
        let mut m = list(&[(0x2000, me)], 0);
        m.longs.insert(0x2000, 0x2000);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::Loop });
        // Two entries naming one word: marked once, the second finds it
        // no longer owned.
        let mut m = list(&[(0x2000, me), (0x3000, 0)], 0);
        m.longs.insert(0x3008, word(0x2000));
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::Done });
    }

    #[test]
    fn an_over_long_list_is_walked_to_the_limit_only() {
        let me = ME as u32;
        let entries: Vec<(u64, u32)> = (0..LIMIT as u64 + 10).map(|i| (0x10_0000 + i * 16, me)).collect();
        let mut m = list(&entries, 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: LIMIT, ended: Ended::TooLong });
        assert_eq!(m.words[&word(entries[LIMIT - 1].0)], OWNER_DIED);
        assert_eq!(m.words[&word(entries[LIMIT].0)], me, "past the limit: untouched");
        assert!(m.reads <= 2 * LIMIT + 2, "{} reads", m.reads);
        // Exactly LIMIT entries is a whole list.
        let mut m = list(&entries[..LIMIT], 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: LIMIT, ended: Ended::Done });
    }

    #[test]
    fn a_bad_pointer_stops_the_walk_after_what_came_before() {
        let me = ME as u32;
        // An entry that is not mapped.
        let mut m = list(&[(0x2000, me), (0x3000, me)], 0);
        m.longs.insert(0x2000, 0xDEAD_0000);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::BadPointer });
        assert_eq!(m.words[&word(0x3000)], me, "after the bad pointer: untouched");
        // One not aligned.
        let mut m = list(&[(0x2000, me), (0x3000, me)], 0);
        m.longs.insert(0x2000, 0x3003);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::BadPointer });
        // A word that is not mapped, and one not aligned.
        let mut m = list(&[(0x2000, me), (0x3000, me)], 0);
        m.longs.insert(0x2008, 0xDEAD_0000);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 0, ended: Ended::BadPointer });
        assert_eq!(m.words[&word(0x3000)], me);
        let mut m = list(&[(0x2000, me)], 0);
        m.longs.insert(0x2008, word(0x2000) + 2);
        assert_eq!(release(&mut m, HEAD, ME).ended, Ended::BadPointer);
        // An entry whose second half is not mapped.
        let mut m = list(&[(0x2000, me)], 0);
        m.longs.remove(&0x2008);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 0, ended: Ended::BadPointer });
        // The head itself, or its second half.
        let mut m = Model::default();
        assert_eq!(release(&mut m, 0xBAD0, ME), Walked { marked: 0, ended: Ended::BadPointer });
        let mut m = list(&[(0x2000, me)], 0);
        m.longs.remove(&(HEAD + 8));
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 0, ended: Ended::BadPointer });
        assert_eq!(m.words[&word(0x2000)], me, "nothing done on a head half read");
    }

    #[test]
    fn the_pending_slot_is_marked_if_owned_and_woken_if_let_go() {
        let me = ME as u32;
        let pending = 0x9_0000;
        // Being taken: owned, not on the list yet.
        let mut m = list(&[(0x2000, me)], pending);
        m.words.insert(pending, me | WAITING);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 2, ended: Ended::Done });
        assert_eq!(m.words[&pending], OWNER_DIED | WAITING);
        assert_eq!(m.woken, [pending]);
        // Being let go: free, its waiter not yet woken - woken now.
        let mut m = list(&[], pending);
        m.words.insert(pending, 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 0, ended: Ended::Done });
        assert_eq!(m.words[&pending], 0);
        assert_eq!(m.woken, [pending]);
        // Taken by another already: left alone.
        let mut m = list(&[], pending);
        m.words.insert(pending, me + 1);
        assert_eq!(release(&mut m, HEAD, ME).marked, 0);
        assert_eq!(m.words[&pending], me + 1);
        assert!(m.woken.is_empty());
        // Pending and on the list (being let go): done once, as pending.
        let mut m = list(&[(0x2000, me | WAITING)], word(0x2000));
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::Done });
        assert_eq!(m.woken, [word(0x2000)]);
        // Done even when the list was bad.
        let mut m = list(&[(0x2000, me)], pending);
        m.longs.insert(0x2000, 0xDEAD_0000);
        m.words.insert(pending, me);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 2, ended: Ended::BadPointer });
        // A pending word that cannot be reached.
        let mut m = list(&[(0x2000, me)], 0xDEAD_0000);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 1, ended: Ended::BadPointer });
    }

    #[test]
    fn an_empty_list_changes_nothing() {
        let mut m = list(&[], 0);
        assert_eq!(release(&mut m, HEAD, ME), Walked { marked: 0, ended: Ended::Done });
        assert!(m.woken.is_empty());
    }
}
