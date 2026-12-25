//! Capabilities: a process's handle table.
//!
//! In a capability system, holding a handle *is* the permission. There is
//! no global namespace to look things up in and no access-control list to
//! consult: if a process has a handle to a channel with the SEND right,
//! it may send on it; if it has no handle, the channel does not exist as
//! far as it is concerned. Authority flows only along handles, so who can
//! do what is visible in who holds what.
//!
//! A handle is a number naming a slot in the holding process's own
//! table. Three properties make that safe:
//!
//!   - unforgeable: the number means something only in this table, and
//!     is checked on every use. Guessing a number gets InvalidHandle, or
//!     at worst one of the process's own handles - never someone else's.
//!   - no reuse confusion: each slot has a generation, bumped when the
//!     slot is freed, and the handle includes it. A closed handle stays
//!     invalid even after its slot is reused for something new - the
//!     "use after close" bug becomes an error, not a silent wrong object.
//!   - rights only shrink: duplicating can drop rights, never add them,
//!     so a process can hand out a weaker version of what it holds.
//!
//! The table is generic over the object type, so its rules are tested
//! here with plain values; the kernel stores its real objects in it.

use alloc::vec::Vec;

use abi::Error;

/// A handle value, as a process sees it: generation << 32 | (slot + 1).
/// Zero is never a handle, so zeroed memory is not mistaken for one.
pub type Handle = u64;

/// A set of `abi::rights` bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rights(pub u32);

impl Rights {
    pub const ALL: Rights = Rights(abi::rights::ALL);

    pub fn contains(self, other: Rights) -> bool {
        self.0 & other.0 == other.0
    }

    /// The rights of a memory object composed of others (MEMORY_COMPOSE,
    /// spawn-5), whose handles carry `sources`: only what every source
    /// handle carries - a handle without DUPLICATE or TRANSFER gives a
    /// composed object that cannot be duplicated or passed on either -
    /// and never WRITE: the composed object is sealed. None if a source
    /// lacks READ, which composing needs (nothing is read through a
    /// handle without it).
    pub fn composed(sources: impl IntoIterator<Item = Rights>) -> Option<Rights> {
        let mut rights = Rights::ALL;
        for source in sources {
            if !source.contains(Rights(abi::rights::READ)) {
                return None;
            }
            rights = Rights(rights.0 & source.0);
        }
        Some(Rights(rights.0 & !abi::rights::WRITE))
    }
}

struct Slot<T> {
    generation: u32,
    entry: Option<(T, Rights)>,
}

/// A slot's generation once it is retired (k249-lifetime-1): never
/// handed out, never freed again. The generation is 32 bits, so after
/// 2^32 closes of one slot a number held since the first would name the
/// slot's object of the day again - a handle back from the dead, the
/// "use after close" the generation is there to stop. A slot whose next
/// generation would be this one is retired instead: one slot lost in
/// four billion closes of it, never a stale number made good.
const RETIRED: u32 = u32::MAX;

impl<T> Slot<T> {
    /// Empties the slot (its entry already taken) for its next use: true
    /// if it may be used again, false if it is retired.
    fn freed(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.generation != RETIRED
    }
}

pub struct CapTable<T> {
    slots: Vec<Slot<T>>,
    /// Free slot numbers, reused most recently freed first.
    free: Vec<u32>,
    used: usize,
    limit: usize,
}

impl<T> CapTable<T> {
    pub fn new(limit: usize) -> CapTable<T> {
        assert!(limit < u32::MAX as usize);
        CapTable { slots: Vec::new(), free: Vec::new(), used: 0, limit }
    }

    pub fn len(&self) -> usize {
        self.used
    }

    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    /// How many more handles fit.
    pub fn room(&self) -> usize {
        self.limit - self.used
    }

    fn encode(slot: u32, generation: u32) -> Handle {
        (u64::from(generation) << 32) | (u64::from(slot) + 1)
    }

    /// The slot a handle names, if its generation is current and the slot
    /// is in use.
    ///
    /// The slot's number is the program's, and the slot holds a pointer
    /// the kernel follows: the classic bounds-check-bypass gadget
    /// (K278, Spectre v1). The index is masked after its check
    /// (`nospec`), so a wrong guess of the bound reads slot 0, never
    /// memory past the table.
    fn slot(&self, handle: Handle) -> Option<usize> {
        let index = (handle as u32).checked_sub(1)? as usize;
        let index = if index < self.slots.len() { crate::nospec::index(index, self.slots.len()) } else { return None };
        let slot = &self.slots[index];
        (slot.generation == (handle >> 32) as u32 && slot.entry.is_some()).then_some(index)
    }

    /// Stores `object`; returns its new handle.
    pub fn insert(&mut self, object: T, rights: Rights) -> Result<Handle, Error> {
        if self.used == self.limit {
            return Err(Error::TooManyHandles);
        }
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                self.slots.push(Slot { generation: 0, entry: None });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.entry = Some((object, rights));
        self.used += 1;
        Ok(Self::encode(index, slot.generation))
    }

    /// The object behind `handle`, if the handle has every right in
    /// `needed`.
    pub fn get(&self, handle: Handle, needed: Rights) -> Result<&T, Error> {
        let index = self.slot(handle).ok_or(Error::InvalidHandle)?;
        let (object, rights) = self.slots[index].entry.as_ref().expect("checked");
        if !rights.contains(needed) {
            return Err(Error::AccessDenied);
        }
        Ok(object)
    }

    /// The rights `handle` carries.
    pub fn rights(&self, handle: Handle) -> Result<Rights, Error> {
        let index = self.slot(handle).ok_or(Error::InvalidHandle)?;
        Ok(self.slots[index].entry.as_ref().expect("checked").1)
    }

    /// Removes `handle` from the table, returning what it held. The
    /// handle - and any copy of its number - is dead from now on.
    pub fn remove(&mut self, handle: Handle) -> Result<(T, Rights), Error> {
        let index = self.slot(handle).ok_or(Error::InvalidHandle)?;
        let slot = &mut self.slots[index];
        let entry = slot.entry.take().expect("checked");
        if slot.freed() {
            self.free.push(index as u32);
        }
        self.used -= 1;
        Ok(entry)
    }

    /// Removes several handles at once - all of them, or none if any
    /// fails a check. Each needs `needed`, may appear only once, and must
    /// pass `allowed`. This is what sending handles in a message uses: a
    /// half-moved set of handles would be lost or duplicated authority.
    pub fn remove_all(
        &mut self,
        handles: &[Handle],
        needed: Rights,
        allowed: impl Fn(&T) -> bool,
    ) -> Result<Vec<(T, Rights)>, Error> {
        self.check_all(handles, needed, allowed)?;
        Ok(handles.iter().map(|&h| self.remove(h).expect("checked")).collect())
    }

    /// `remove_all`'s checks, and nothing removed: Ok if `remove_all`
    /// with the same arguments would remove them all now (K251: a
    /// message's handles checked before its bytes are copied straight to
    /// its receiver).
    pub fn check_all(&self, handles: &[Handle], needed: Rights, allowed: impl Fn(&T) -> bool) -> Result<(), Error> {
        for (n, &handle) in handles.iter().enumerate() {
            if !allowed(self.get(handle, needed)?) {
                return Err(Error::InvalidArgument);
            }
            if handles[..n].contains(&handle) {
                return Err(Error::InvalidArgument);
            }
        }
        Ok(())
    }

    /// Whether any handle's object and rights pass `test` - the debugger's
    /// "do I still hold one with DEBUG" (debug.rs's detaching).
    pub fn any(&self, test: impl Fn(&T, Rights) -> bool) -> bool {
        self.slots.iter().filter_map(|slot| slot.entry.as_ref()).any(|(object, rights)| test(object, *rights))
    }

    /// Takes every object out - for a process that is ending.
    pub fn take_all(&mut self) -> Vec<T> {
        self.take_all_with_rights().into_iter().map(|(object, _)| object).collect()
    }

    /// The same, each with the rights its handle had.
    pub fn take_all_with_rights(&mut self) -> Vec<(T, Rights)> {
        let objects = self
            .slots
            .iter_mut()
            .filter_map(|slot| {
                let entry = slot.entry.take()?;
                slot.freed();
                Some(entry)
            })
            .collect();
        // Every slot but the retired ones (`RETIRED`).
        self.free = (0..self.slots.len() as u32).rev().filter(|&index| self.slots[index as usize].generation != RETIRED).collect();
        self.used = 0;
        objects
    }
}

impl<T: Clone> CapTable<T> {
    /// A second handle to the same object, with `rights`. The original
    /// needs DUPLICATE, and `rights` must be a subset of its rights.
    pub fn duplicate(&mut self, handle: Handle, rights: Rights) -> Result<Handle, Error> {
        let index = self.slot(handle).ok_or(Error::InvalidHandle)?;
        let (object, held) = self.slots[index].entry.as_ref().expect("checked");
        if !held.contains(Rights(abi::rights::DUPLICATE)) || !held.contains(rights) {
            return Err(Error::AccessDenied);
        }
        let object = object.clone();
        self.insert(object, rights)
    }

    /// `duplicate`, with the same checks, but the new handle holds what
    /// `held_as` makes of the object for the rights it will carry - the
    /// object itself, or less (swap-restart-1: a swap object's handle
    /// without READ, its pager's, holds it weakly).
    pub fn duplicate_as(&mut self, handle: Handle, rights: Rights, held_as: impl FnOnce(&T, Rights) -> T) -> Result<Handle, Error> {
        let index = self.slot(handle).ok_or(Error::InvalidHandle)?;
        let (object, held) = self.slots[index].entry.as_ref().expect("checked");
        if !held.contains(Rights(abi::rights::DUPLICATE)) || !held.contains(rights) {
            return Err(Error::AccessDenied);
        }
        let object = held_as(object, rights);
        self.insert(object, rights)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_composed_object_has_no_right_a_source_lacks_and_never_write() {
        use abi::rights::*;
        let all = Rights(ALL);
        // Every right but WRITE, from handles with all of them.
        assert_eq!(Rights::composed([all, all]), Some(Rights(ALL & !WRITE)));
        // One source without TRANSFER: the result cannot be passed on.
        let kept = Rights(READ | DUPLICATE);
        assert_eq!(Rights::composed([all, kept]), Some(Rights(READ | DUPLICATE)));
        // READ is all a start needs; a source with only it gives only it.
        assert_eq!(Rights::composed([Rights(READ | WRITE), Rights(READ)]), Some(Rights(READ)));
        // A source without READ: refused.
        assert_eq!(Rights::composed([all, Rights(WRITE | DUPLICATE | TRANSFER)]), None);
    }

    use super::*;
    use abi::rights::*;

    fn table() -> CapTable<&'static str> {
        CapTable::new(8)
    }

    /// K278: a handle whose slot is out of range is always no handle,
    /// with the masked index - never slot 0's object.
    #[test]
    fn a_handle_past_the_table_is_no_handle_even_masked() {
        let mut t = table();
        let first = t.insert("first", Rights(READ)).unwrap();
        assert_eq!(first & 0xFFFF_FFFF, 1, "slot 0, which a masked index would read");
        for slot in [2u64, 3, 8, 1000, u32::MAX as u64] {
            for generation in [0u64, 1] {
                let handle = (generation << 32) | slot;
                assert_eq!(t.get(handle, Rights(0)).err(), Some(Error::InvalidHandle), "handle {handle:#x}");
                assert_eq!(t.rights(handle).err(), Some(Error::InvalidHandle));
            }
        }
        assert_eq!(t.get(0, Rights(0)).err(), Some(Error::InvalidHandle), "0 is never a handle");
        assert_eq!(*t.get(first, Rights(READ)).unwrap(), "first");
    }

    #[test]
    fn a_handle_gives_back_its_object() {
        let mut t = table();
        let a = t.insert("a", Rights::ALL).unwrap();
        let b = t.insert("b", Rights::ALL).unwrap();
        assert_ne!(a, b);
        assert_eq!(t.get(a, Rights(SEND)), Ok(&"a"));
        assert_eq!(t.get(b, Rights::ALL), Ok(&"b"));
        assert_eq!(t.len(), 2);
    }

    /// The ABI promises startup handles are 1, 2, ... n: a fresh table
    /// must number its first entries that way.
    #[test]
    fn a_fresh_table_numbers_handles_from_one() {
        let mut t = table();
        let handles: Vec<_> = ["a", "b", "c"].iter().map(|&o| t.insert(o, Rights::ALL).unwrap()).collect();
        assert_eq!(handles, vec![1, 2, 3]);
        assert_eq!(t.rights(2), Ok(Rights::ALL));
    }

    /// The power right (K157, K256): left out of ALL, so a handle made
    /// with every right has not got it, and no copy can add it - only
    /// a handle given it from the start (init's system handle, when
    /// idle-states-1 gives it one) passes it on.
    #[test]
    fn the_power_right_is_not_in_all_and_no_copy_adds_it() {
        let mut t = table();
        let system = t.insert("system", Rights::ALL).unwrap();
        assert_eq!(t.get(system, Rights(POWER)), Err(Error::AccessDenied), "ALL carries POWER");
        assert_eq!(t.duplicate(system, Rights(POWER)), Err(Error::AccessDenied), "a copy added POWER");
        assert_eq!(t.duplicate(system, Rights(KNOWN)), Err(Error::AccessDenied));
        let powered = t.insert("system", Rights(ALL | POWER)).unwrap();
        assert_eq!(t.get(powered, Rights(POWER)), Ok(&"system"));
        // Its holder may pass it on, or a copy without it.
        let passed = t.duplicate(powered, Rights(ALL | POWER)).unwrap();
        assert_eq!(t.get(passed, Rights(POWER)), Ok(&"system"));
        let narrowed = t.duplicate(powered, Rights(ALL)).unwrap();
        assert_eq!(t.get(narrowed, Rights(POWER)), Err(Error::AccessDenied));
    }

    #[test]
    fn the_pager_right_is_not_in_all_and_a_mapping_handle_never_gets_it() {
        // j79-shared-1: a FILE object's maker holds ALL | PAGER; the
        // handles it hands to programs that map the file are copies
        // without PAGER, and nothing they do makes one with it.
        let mut t = table();
        assert_eq!(ALL & PAGER, 0);
        assert_eq!(KNOWN & PAGER, PAGER, "a duplicate may keep it");
        let maker = t.insert("file object", Rights(ALL | PAGER)).unwrap();
        let pager = t.duplicate(maker, Rights(WRITE | PAGER)).unwrap();
        assert_eq!(t.get(pager, Rights(WRITE | PAGER)), Ok(&"file object"));
        let mapping = t.duplicate(maker, Rights(READ | WRITE | DUPLICATE | TRANSFER)).unwrap();
        assert_eq!(t.get(mapping, Rights(PAGER)), Err(Error::AccessDenied));
        for asked in [PAGER, READ | PAGER, KNOWN, ALL | PAGER] {
            assert_eq!(t.duplicate(mapping, Rights(asked)), Err(Error::AccessDenied), "{asked:#x}");
        }
        let all = t.insert("file object", Rights::ALL).unwrap();
        assert_eq!(t.get(all, Rights(PAGER)), Err(Error::AccessDenied), "ALL carries PAGER");
    }

    #[test]
    fn made_up_numbers_are_not_handles() {
        let mut t = table();
        let a = t.insert("a", Rights::ALL).unwrap();
        for forged in [0, a + 1, a | 0xFF << 32, u64::MAX, 1 << 40] {
            assert_eq!(t.get(forged, Rights(0)), Err(Error::InvalidHandle), "{forged:#x}");
        }
    }

    #[test]
    fn a_closed_handle_stays_dead_when_its_slot_is_reused() {
        let mut t = table();
        let old = t.insert("old", Rights::ALL).unwrap();
        t.remove(old).unwrap();
        let new = t.insert("new", Rights::ALL).unwrap();
        assert_eq!(old as u32, new as u32, "same slot");
        assert_ne!(old, new, "different generation");
        assert_eq!(t.get(old, Rights(0)), Err(Error::InvalidHandle));
        assert_eq!(t.remove(old), Err(Error::InvalidHandle));
        assert_eq!(t.get(new, Rights(0)), Ok(&"new"));
    }

    #[test]
    fn rights_are_checked_and_only_ever_narrow() {
        let mut t = table();
        let full = t.insert("chan", Rights::ALL).unwrap();
        let receive_only = t.duplicate(full, Rights(RECEIVE)).unwrap();
        assert_eq!(t.get(receive_only, Rights(RECEIVE)), Ok(&"chan"));
        assert_eq!(t.get(receive_only, Rights(SEND)), Err(Error::AccessDenied));
        // No DUPLICATE right: cannot copy, let alone widen.
        assert_eq!(t.duplicate(receive_only, Rights(RECEIVE)), Err(Error::AccessDenied));
        // With DUPLICATE, still no widening beyond what is held.
        let dup_receive = t.duplicate(full, Rights(DUPLICATE | RECEIVE)).unwrap();
        assert_eq!(t.duplicate(dup_receive, Rights(SEND)), Err(Error::AccessDenied));
        assert!(t.duplicate(dup_receive, Rights(RECEIVE)).is_ok());
    }

    /// swap-restart-1: `duplicate_as` checks as `duplicate` does, and the
    /// copy holds what `held_as` makes for its rights - here, as ipc.rs
    /// does for a swap object, a weak hold without READ. The object goes
    /// with its last strong handle, whatever weak ones are left; those
    /// then find nothing.
    #[test]
    fn a_copy_without_read_can_hold_its_object_weakly() {
        use alloc::sync::{Arc, Weak};
        #[derive(Clone)]
        enum Held {
            Strong(Arc<u32>),
            Weak(Weak<u32>),
        }
        let held_as = |object: &Held, rights: Rights| match object {
            Held::Strong(arc) if !rights.contains(Rights(READ)) => Held::Weak(Arc::downgrade(arc)),
            other => other.clone(),
        };
        let mut t: CapTable<Held> = CapTable::new(8);
        let memory = Arc::new(7u32);
        let probe = Arc::downgrade(&memory);
        let own = t.insert(Held::Strong(memory), Rights::ALL).unwrap();
        let pagers = t.duplicate_as(own, Rights(WRITE | TRANSFER), held_as).unwrap();
        let reader = t.duplicate_as(own, Rights(READ | WRITE), held_as).unwrap();
        assert!(matches!(t.get(pagers, Rights(WRITE)), Ok(Held::Weak(_))));
        assert!(matches!(t.get(reader, Rights(READ)), Ok(Held::Strong(_))));
        // The checks are duplicate's: no widening, and DUPLICATE needed.
        assert_eq!(t.duplicate_as(pagers, Rights(WRITE), held_as).err(), Some(Error::AccessDenied));
        assert_eq!(t.duplicate_as(reader, Rights(READ | WRITE | SEND), held_as).err(), Some(Error::AccessDenied));
        // The reader keeps it; with the last strong handle gone, it goes,
        // though the pager's handle is still in the table.
        drop(t.remove(own).unwrap());
        assert!(probe.upgrade().is_some(), "a handle with READ no longer kept the object");
        drop(t.remove(reader).unwrap());
        assert!(probe.upgrade().is_none(), "the pager's handle kept the object alive");
        match t.get(pagers, Rights(WRITE)) {
            Ok(Held::Weak(weak)) => assert!(weak.upgrade().is_none()),
            _ => panic!("the pager's handle was lost"),
        }
    }

    #[test]
    fn the_table_has_a_limit() {
        let mut t = table();
        let handles: Vec<_> = (0..8).map(|_| t.insert("x", Rights::ALL).unwrap()).collect();
        assert_eq!(t.insert("one too many", Rights::ALL), Err(Error::TooManyHandles));
        assert_eq!(t.duplicate(handles[0], Rights::ALL), Err(Error::TooManyHandles));
        t.remove(handles[3]).unwrap();
        assert_eq!(t.room(), 1);
        assert!(t.insert("fits again", Rights::ALL).is_ok());
    }

    #[test]
    fn moving_several_handles_is_all_or_nothing() {
        let mut t = table();
        let a = t.insert("a", Rights::ALL).unwrap();
        let b = t.insert("b", Rights::ALL).unwrap();
        let weak = t.insert("weak", Rights(SEND)).unwrap();
        let transfer = Rights(TRANSFER);

        // One bad handle, one without TRANSFER, a duplicate, a refused
        // object: each fails, and every handle is still there after.
        assert_eq!(t.remove_all(&[a, 12345], transfer, |_| true), Err(Error::InvalidHandle));
        assert_eq!(t.remove_all(&[a, weak], transfer, |_| true), Err(Error::AccessDenied));
        assert_eq!(t.remove_all(&[a, a], transfer, |_| true), Err(Error::InvalidArgument));
        assert_eq!(t.remove_all(&[a, b], transfer, |o| *o != "b"), Err(Error::InvalidArgument));
        assert_eq!(t.len(), 3);

        let moved = t.remove_all(&[b, a], transfer, |_| true).unwrap();
        assert_eq!(moved, vec![("b", Rights::ALL), ("a", Rights::ALL)]);
        assert_eq!(t.len(), 1);
        assert_eq!(t.get(a, Rights(0)), Err(Error::InvalidHandle));
    }

    #[test]
    fn checking_several_handles_says_what_moving_them_would_and_moves_none() {
        let mut t = table();
        let a = t.insert("a", Rights::ALL).unwrap();
        let b = t.insert("b", Rights::ALL).unwrap();
        let weak = t.insert("weak", Rights(SEND)).unwrap();
        let transfer = Rights(TRANSFER);
        for (handles, refused) in [
            (&[a, 12345][..], Some(Error::InvalidHandle)),
            (&[a, weak][..], Some(Error::AccessDenied)),
            (&[a, a][..], Some(Error::InvalidArgument)),
            (&[b, a][..], None),
            (&[][..], None),
        ] {
            assert_eq!(t.check_all(handles, transfer, |_| true).err(), refused, "{handles:?}");
            assert_eq!(t.len(), 3, "nothing moved by a check");
        }
        assert_eq!(t.check_all(&[a, b], transfer, |o| *o != "b"), Err(Error::InvalidArgument));
        assert!(t.remove_all(&[b, a], transfer, |_| true).is_ok(), "what the check passed moves");
    }

    #[test]
    fn any_sees_only_the_handles_still_held_and_their_rights() {
        let mut t = table();
        let a = t.insert("a", Rights(DEBUG)).unwrap();
        let b = t.insert("b", Rights(SEND)).unwrap();
        assert!(t.any(|o, r| *o == "a" && r.contains(Rights(DEBUG))));
        assert!(!t.any(|o, r| *o == "b" && r.contains(Rights(DEBUG))));
        t.remove(a).unwrap();
        assert!(!t.any(|o, _| *o == "a"));
        assert!(t.any(|o, _| *o == "b"));
        t.remove(b).unwrap();
        assert!(!t.any(|_, _| true));
    }

    #[test]
    fn a_slot_is_retired_before_its_generation_wraps() {
        // k249-lifetime-1: a handle kept from the slot's first use must
        // never name a later object, even after 2^32 closes.
        let mut t = table();
        let first = t.insert("first", Rights::ALL).unwrap();
        t.remove(first).unwrap();
        // Fast-forward the slot to its last usable generation.
        t.slots[0].generation = RETIRED - 1;
        let last = t.insert("last", Rights::ALL).unwrap();
        assert_eq!(last >> 32, u64::from(RETIRED - 1));
        t.remove(last).unwrap();
        // Retired: not reused, so the next insert takes a new slot.
        let next = t.insert("next", Rights::ALL).unwrap();
        assert_eq!(next as u32, 2, "a new slot, not the retired one");
        assert_eq!(t.get(last, Rights(0)), Err(Error::InvalidHandle));
        assert_eq!(t.get(first, Rights(0)), Err(Error::InvalidHandle));
        assert_eq!(t.get(next, Rights(0)), Ok(&"next"));
        // Nor after a process's end empties the table.
        t.take_all();
        assert!(!t.free.contains(&0), "the retired slot is never free again");
        let again = t.insert("again", Rights::ALL).unwrap();
        assert_ne!(again as u32, 1);
        // A retired slot's generation is never in a handle: a made-up
        // number with it names nothing.
        assert_eq!(t.get((u64::from(RETIRED) << 32) | 1, Rights(0)), Err(Error::InvalidHandle));
    }

    #[test]
    fn take_all_empties_the_table_and_kills_every_handle() {
        let mut t = table();
        let handles: Vec<_> = ["a", "b", "c"].iter().map(|&o| t.insert(o, Rights::ALL).unwrap()).collect();
        t.remove(handles[1]).unwrap();
        let mut taken = t.take_all();
        taken.sort();
        assert_eq!(taken, vec!["a", "c"]);
        assert!(t.is_empty());
        assert_eq!(t.room(), 8);
        for h in handles {
            assert_eq!(t.get(h, Rights(0)), Err(Error::InvalidHandle));
        }
        let fresh: Vec<_> = (0..8).map(|_| t.insert("y", Rights::ALL).unwrap()).collect();
        assert_eq!(fresh.len(), 8);
    }
}
