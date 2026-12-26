//! A port's keys (K?-port, reply-match-1): which are bound, which armed,
//! which queued, and the hand-out of one - the bookkeeping of
//! `ipc::Port`, pure, for the host's tests. The kernel keeps it under the
//! port's lock and asks the channels (whether an end is ready) between
//! the steps, with that lock let go: a key is popped (`pop`), its end
//! asked, then handed out (`claim`).
//!
//! A key, once handed out, sleeps until it is armed again (one-shot), so
//! that one channel is served by one thread at a time. Between the pop
//! and the claim the key is armed and in no queue: a post then (the
//! binder arming it again, a message arriving) queues it a second time,
//! and another waiter can pop it too. The claim is what keeps the
//! hand-out one: it is refused for a key no longer armed (another waiter
//! claimed it first), and a claim that succeeds takes back any copy
//! queued meanwhile - the hand-out answers for it. Before reply-match-1
//! the claim only disarmed: two threads of one pool were handed one
//! client's key at once (ipcbench's pool under emulation, 1 round in
//! some hundreds).
//!
//! A hand-out that cannot reach its waiter (the keys' words not
//! writable after all) is given back (`give_back`, tick-window-2): the key
//! armed again as it was, if that hand-out is still the key's last -
//! otherwise it would be lost, disarmed with nobody holding it, until
//! bound again. The claim returns a `Handout` that names it, so that a
//! give-back after the binder armed the key again and another waiter
//! claimed it does not arm it under that waiter: two holders.
//!
//! `B` is what the kernel keeps of a binding (its end, what it waits
//! for, the handle it was bound with).

use alloc::collections::{BTreeMap, VecDeque};

struct Slot<B> {
    binding: B,
    /// Handed out only while armed: binding again arms it.
    armed: bool,
    /// In `queued` now.
    queued: bool,
    /// The last hand-out's number (`Handout`), 0 for none since bound.
    handout: u64,
}

/// One hand-out of a key, named for `Keys::give_back`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handout(u64);

/// A port's keys.
pub struct Keys<B> {
    bindings: BTreeMap<u64, Slot<B>>,
    /// Keys told ready, in order, each at most once.
    queued: VecDeque<u64>,
    /// The last hand-out's number, of any key: each is new.
    handouts: u64,
}

impl<B> Default for Keys<B> {
    fn default() -> Self {
        Keys::new()
    }
}

impl<B> Keys<B> {
    pub const fn new() -> Self {
        Keys { bindings: BTreeMap::new(), queued: VecDeque::new(), handouts: 0 }
    }

    /// How many keys are bound.
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub fn contains(&self, key: u64) -> bool {
        self.bindings.contains_key(&key)
    }

    pub fn get(&self, key: u64) -> Option<&B> {
        self.bindings.get(&key).map(|slot| &slot.binding)
    }

    /// `key` bound to `binding`, armed - in the queue still if it was
    /// (port_bind again). The binding it had, if any.
    pub fn bind(&mut self, key: u64, binding: B) -> Option<B> {
        let queued = self.bindings.get(&key).is_some_and(|slot| slot.queued);
        self.bindings.insert(key, Slot { binding, armed: true, queued, handout: 0 }).map(|slot| slot.binding)
    }

    /// `key` unbound. A copy of it in the queue is passed over at its pop.
    pub fn remove(&mut self, key: u64) -> Option<B> {
        self.bindings.remove(&key).map(|slot| slot.binding)
    }

    /// Every binding, taken out (the port closed).
    pub fn take_all(&mut self) -> impl Iterator<Item = B> {
        self.queued.clear();
        core::mem::take(&mut self.bindings).into_values().map(|slot| slot.binding)
    }

    /// `key` armed, if it is bound and `still` says its binding is the one
    /// meant. Whether it was.
    pub fn arm(&mut self, key: u64, still: impl FnOnce(&B) -> bool) -> bool {
        match self.bindings.get_mut(&key) {
            Some(slot) if still(&slot.binding) => {
                slot.armed = true;
                true
            }
            _ => false,
        }
    }

    /// `key`'s channel is ready: queued, if armed and not queued yet.
    /// Whether it was (then the port's waiters are to be woken).
    pub fn post(&mut self, key: u64) -> bool {
        let Some(slot) = self.bindings.get_mut(&key) else { return false };
        if !slot.armed || slot.queued {
            return false;
        }
        slot.queued = true;
        self.queued.push_back(key);
        true
    }

    pub fn has_pending(&self) -> bool {
        !self.queued.is_empty()
    }

    /// The next queued key that is bound and armed, out of the queue (and
    /// still armed: its end is to be asked, then `claim`). Keys unbound
    /// or disarmed since they were queued are passed over.
    pub fn pop(&mut self) -> Option<u64> {
        while let Some(key) = self.queued.pop_front() {
            let Some(slot) = self.bindings.get_mut(&key) else { continue };
            slot.queued = false;
            if slot.armed {
                return Some(key);
            }
        }
        None
    }

    /// `key` handed out, its end found ready: disarmed - only if it is
    /// still armed (no other waiter claimed it since the pop) and `still`
    /// says its binding is the one asked. A copy queued since the pop is
    /// taken back. The hand-out, if it is this caller's.
    pub fn claim(&mut self, key: u64, still: impl FnOnce(&B) -> bool) -> Option<Handout> {
        let slot = self.bindings.get_mut(&key)?;
        if !slot.armed || !still(&slot.binding) {
            return None;
        }
        slot.armed = false;
        self.handouts += 1;
        slot.handout = self.handouts;
        if slot.queued {
            slot.queued = false;
            self.queued.retain(|&queued| queued != key);
        }
        Some(Handout(self.handouts))
    }

    /// `handout` of `key` given back, its holder unable to take it on
    /// (its words not writable after all): the key armed again - only if
    /// it is still bound as it was handed out, not armed since, and not
    /// handed out since. Whether it was (then it is to be queued if its
    /// end is ready, as `arm`'s caller does).
    pub fn give_back(&mut self, key: u64, handout: Handout) -> bool {
        match self.bindings.get_mut(&key) {
            Some(slot) if !slot.armed && slot.handout == handout.0 => {
                slot.armed = true;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn bound() -> Keys<u32> {
        let mut keys = Keys::new();
        keys.bind(7, 70);
        keys
    }

    #[test]
    fn a_post_queues_an_armed_key_once() {
        let mut keys = bound();
        assert!(keys.post(7));
        assert!(!keys.post(7), "queued already");
        assert_eq!(keys.pop(), Some(7));
        assert!(keys.claim(7, |_| true).is_some());
        assert!(!keys.post(7), "handed out: asleep until armed again");
        assert_eq!(keys.pop(), None);
        assert!(!keys.arm(7, |&b| b == 71), "bound otherwise since: not armed");
        assert!(!keys.post(7));
        assert!(!keys.arm(8, |_| true), "not bound");
        assert!(keys.arm(7, |&b| b == 70));
        assert!(keys.post(7));
        assert_eq!(keys.pop(), Some(7));
    }

    #[test]
    fn a_key_posted_again_between_pop_and_claim_is_handed_out_once() {
        // The ipcbench pool's case: a waiter pops the key; the binder's
        // arming (or a message) posts it again before the claim.
        let mut keys = bound();
        keys.post(7);
        assert_eq!(keys.pop(), Some(7));
        assert!(keys.post(7), "armed and in no queue: queued again");
        assert!(keys.claim(7, |_| true).is_some());
        assert!(!keys.has_pending(), "the copy queued meanwhile was handed out with the claim: no waiter woken for it");
        assert_eq!(keys.pop(), None);
        // Armed again: queued afresh, once.
        assert!(keys.arm(7, |_| true) && keys.post(7));
        assert_eq!(keys.pop(), Some(7));
        assert_eq!(keys.pop(), None);
    }

    #[test]
    fn of_two_waiters_that_popped_one_key_only_one_claims_it() {
        let mut keys = bound();
        keys.post(7);
        assert_eq!(keys.pop(), Some(7)); // waiter A
        keys.post(7);
        assert_eq!(keys.pop(), Some(7)); // waiter B
        assert!(keys.claim(7, |_| true).is_some(), "B first");
        assert!(keys.claim(7, |_| true).is_none(), "A: claimed already");
    }

    #[test]
    fn a_claim_for_a_binding_changed_since_the_pop_is_refused() {
        let mut keys = bound();
        keys.post(7);
        assert_eq!(keys.pop(), Some(7));
        keys.bind(7, 71);
        assert!(keys.claim(7, |&b| b == 70).is_none());
        assert!(keys.claim(7, |&b| b == 71).is_some());
        assert!(keys.claim(8, |_| true).is_none(), "not bound");
    }

    #[test]
    fn unbound_and_disarmed_keys_are_passed_over() {
        let mut keys = bound();
        keys.bind(8, 80);
        keys.post(7);
        keys.post(8);
        keys.remove(7);
        assert_eq!(keys.pop(), Some(8));
        assert_eq!(keys.pop(), None);
        // A key bound again while queued keeps its place.
        keys.bind(7, 70);
        keys.post(7);
        keys.bind(7, 72);
        assert!(!keys.post(7));
        assert_eq!(keys.pop(), Some(7));
        assert_eq!(keys.get(7), Some(&72));
        assert_eq!(keys.take_all().collect::<Vec<_>>(), [72, 80]);
        assert!(keys.is_empty() && !keys.has_pending());
    }

    #[test]
    fn a_hand_out_given_back_is_armed_again_and_queued_afresh() {
        // port_wait's copy of the keys fails after the take: the key is
        // armed again, and a post (its end ready) queues it for another
        // waiter - before tick-window-2 it stayed disarmed, nobody's.
        let mut keys = bound();
        keys.post(7);
        assert_eq!(keys.pop(), Some(7));
        let handout = keys.claim(7, |_| true).expect("claimed");
        assert!(!keys.post(7), "handed out");
        assert!(keys.give_back(7, handout));
        assert!(keys.post(7), "armed again: queued");
        assert_eq!(keys.pop(), Some(7));
        assert!(keys.claim(7, |_| true).is_some(), "another waiter has it");
        assert!(!keys.give_back(7, handout), "an old hand-out, given back twice");
    }

    #[test]
    fn a_give_back_never_makes_a_second_holder() {
        // Armed again by its binder and claimed by another waiter before
        // the give-back: that waiter holds it, and it stays disarmed.
        let mut keys = bound();
        keys.post(7);
        keys.pop();
        let first = keys.claim(7, |_| true).unwrap();
        assert!(keys.arm(7, |_| true) && keys.post(7));
        assert_eq!(keys.pop(), Some(7));
        let second = keys.claim(7, |_| true).unwrap();
        assert_ne!(first, second);
        assert!(!keys.give_back(7, first));
        assert!(!keys.post(7), "still the second waiter's");
        assert!(keys.give_back(7, second));
        // Armed again by its binder, not claimed since: armed already.
        keys.post(7);
        keys.pop();
        let third = keys.claim(7, |_| true).unwrap();
        assert!(keys.arm(7, |_| true));
        assert!(!keys.give_back(7, third), "armed already: nothing to give back");
        // Bound again, or unbound: the new binding is armed by its bind.
        keys.post(7);
        keys.pop();
        let fourth = keys.claim(7, |_| true).unwrap();
        keys.bind(7, 71);
        assert!(!keys.give_back(7, fourth));
        keys.post(7);
        keys.pop();
        let fifth = keys.claim(7, |_| true).unwrap();
        keys.remove(7);
        assert!(!keys.give_back(7, fifth));
        // Another key's hand-out names no hand-out of this one.
        let mut keys = bound();
        keys.bind(8, 80);
        keys.post(7);
        keys.post(8);
        keys.pop();
        keys.pop();
        let seven = keys.claim(7, |_| true).unwrap();
        let eight = keys.claim(8, |_| true).unwrap();
        assert!(!keys.give_back(7, eight) && !keys.give_back(8, seven));
        assert!(keys.give_back(7, seven) && keys.give_back(8, eight));
    }

    /// One step of a run: waiter 0 or 1 popping, or claiming what it
    /// popped; or the binder's post.
    #[derive(Clone, Copy)]
    enum Step {
        Pop(usize),
        Claim(usize),
        Post,
    }

    /// Every order of two waiters' pop-then-claim and one post, after the
    /// key's first post: the key is handed out once, and nothing of it is
    /// left queued after the hand-out (a waiter that then popped it would
    /// be a second server).
    #[test]
    fn every_order_hands_the_key_out_exactly_once() {
        let steps = [Step::Pop(0), Step::Claim(0), Step::Pop(1), Step::Claim(1), Step::Post];
        let mut orders = 0;
        let mut order = [0usize; 5];
        // Permutations of five steps, keeping each waiter's pop before its
        // claim.
        let mut used = [false; 5];
        fn each(depth: usize, order: &mut [usize; 5], used: &mut [bool; 5], visit: &mut dyn FnMut(&[usize; 5])) {
            if depth == 5 {
                visit(order);
                return;
            }
            for n in 0..5 {
                if !used[n] {
                    used[n] = true;
                    order[depth] = n;
                    each(depth + 1, order, used, visit);
                    used[n] = false;
                }
            }
        }
        each(0, &mut order, &mut used, &mut |order| {
            let position = |n: usize| order.iter().position(|&s| s == n).unwrap_or(0);
            if position(0) > position(1) || position(2) > position(3) {
                return;
            }
            orders += 1;
            let mut keys = bound();
            keys.post(7);
            let mut popped = [false; 2];
            let mut handed = 0;
            for &n in order {
                match steps[n] {
                    Step::Pop(w) => popped[w] = keys.pop() == Some(7),
                    Step::Claim(w) => {
                        if popped[w] && keys.claim(7, |_| true).is_some() {
                            handed += 1;
                        }
                    }
                    Step::Post => {
                        keys.post(7);
                    }
                }
            }
            assert_eq!(handed, 1, "handed out {handed} times");
            assert_eq!(keys.pop(), None, "a copy left queued after the hand-out");
        });
        assert_eq!(orders, 30);
    }
}
