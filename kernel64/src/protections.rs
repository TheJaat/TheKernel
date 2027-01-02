//! What a program may do with each page of one reservation: the record
//! MEMORY_PROTECT (mprotect) keeps.
//!
//! A reservation starts with one access for all of it - readable and
//! writable, or read-only - and mprotect changes parts of it: a guard
//! page with no access below a thread's stack, a JIT's code buffer made
//! read-only, an allocator's arena kept out of reach until it is used.
//! Most of a reservation stays as it began, so only what differs is
//! kept: a sorted list of ranges that do not overlap, each with an
//! access other than the reservation's own. Changing a range splits the
//! ranges it cuts, and ranges that end up with the same access as their
//! neighbour, or as the reservation, are merged or dropped - so the list
//! never grows from changing a range back.
//!
//! Code made at run time (jit-1, the user's option A): a page may become
//! read and execute (`Access::ReadExecute`) - for a program holding the
//! jit handle, checked by the caller - and then it is code for good. No
//! change takes a page out of ReadExecute: it is never writable again,
//! nor read-only (from which it could be made writable), nor out of
//! reach. Only unmapping the reservation ends it. And a page becomes
//! code only from an access that could read it: read, or read and
//! write. `check` is the rule; `set` only records.
//!
//! Frozen pages (webkit-1, `abi::access::FROZEN`) are one way too: a
//! page frozen read-only (`Access::FrozenRead`) or out of reach
//! (`Access::FrozenNone`) never gets more access again - only frozen
//! again with the same or less. Nothing else is taken for it: not the
//! same access unfrozen (from which it could be widened), not
//! read-write, not code. And a page that is code is never frozen. The
//! program's own image pages have no reservation: their frozen ranges
//! are kept apart (`FrozenImage`), by the same rule.
//!
//! The page tables say what the CPU allows for pages already touched;
//! this says it for every page, touched or not, and is what a fault on
//! an untouched page asks (process.rs). Kept apart from the kernel's
//! types, so it is tested on the host.

use alloc::vec::Vec;
use core::ops::Range;

use crate::paging::Flags;

/// What a page allows (abi::access's values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    Read,
    ReadWrite,
    /// Read and run, never written (jit-1): one way.
    ReadExecute,
    /// Out of reach for good (webkit-1): one way.
    FrozenNone,
    /// Read-only for good (webkit-1): one way; only FrozenNone after it.
    FrozenRead,
}

/// Why `set_within` changed nothing (map-limit-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
    /// More ranges than the room the caller gave.
    Records,
    /// No room in the heap for the new list.
    Heap,
}

/// Why a change of access is refused (jit-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A page in the range is code: it stays code (one way).
    CodeStaysCode,
    /// A page in the range has no access: code is made only from pages
    /// the program could read - what it wrote.
    NotReadable,
    /// A page in the range is frozen (webkit-1): only frozen again, with
    /// the same access or less.
    FrozenStaysFrozen,
}

impl Access {
    /// abi::access's number, or None for one that is not.
    pub fn from_abi(value: u64) -> Option<Access> {
        match value {
            abi::access::NONE => Some(Access::None),
            abi::access::READ => Some(Access::Read),
            abi::access::READ_WRITE => Some(Access::ReadWrite),
            abi::access::READ_EXECUTE => Some(Access::ReadExecute),
            v if v == abi::access::NONE | abi::access::FROZEN => Some(Access::FrozenNone),
            v if v == abi::access::READ | abi::access::FROZEN => Some(Access::FrozenRead),
            _ => None,
        }
    }

    /// Whether this is one of the frozen accesses (webkit-1).
    pub fn is_frozen(self) -> bool {
        matches!(self, Access::FrozenNone | Access::FrozenRead)
    }

    /// Whether a page frozen with `self` may be frozen with `to`: the
    /// same access or less. (Both frozen; anything else is refused by
    /// the callers.)
    fn freezes_to(self, to: Access) -> bool {
        self == to || (self == Access::FrozenRead && to == Access::FrozenNone)
    }

    /// The flags of a touched page with this access - `no_execute` is
    /// the CPU's NO_EXECUTE, or nothing on a PC without it. A page with
    /// no access keeps its frame, mapped for the kernel only: without
    /// USER the CPU refuses the program any access, and every system
    /// call refuses it too - and its bytes are still there when access
    /// comes back. Only ReadExecute leaves NO_EXECUTE off, and it is
    /// never WRITABLE (jit-1: never written and run at once).
    pub fn page_flags(self, no_execute: Flags) -> Flags {
        match self {
            Access::None | Access::FrozenNone => Flags::OWNED | no_execute,
            Access::Read | Access::FrozenRead => Flags::OWNED | Flags::USER | no_execute,
            Access::ReadWrite => Flags::OWNED | Flags::USER | Flags::WRITABLE | no_execute,
            Access::ReadExecute => Flags::OWNED | Flags::USER,
        }
    }

    /// Whether a read (or a write, if `write`) is allowed.
    pub fn allows(self, write: bool) -> bool {
        match self {
            Access::None | Access::FrozenNone => false,
            Access::Read | Access::ReadExecute | Access::FrozenRead => !write,
            Access::ReadWrite => true,
        }
    }
}

/// A range of pages and their access.
type Piece = (Range<u64>, Access);

/// Ranges a record holds in itself, before it takes memory of the
/// kernel's heap: a thread stack's guard page is one, a read-only mmap
/// one, a JIT buffer's code and the rest two or three.
const INLINE: usize = 3;

/// A short list of pieces, in place while it is short (mem-fast-2): a
/// reservation's first `mprotect` took an allocation for its record,
/// and every `mprotect` another for a moment, from the kernel's general
/// heap, with its lock and interrupts off. Longer, it is a Vec - kept,
/// once made, so that a list going up and down past INLINE does not
/// allocate each time. (`set`'s own list of what is kept is one too:
/// for a record already long, it still takes a Vec for a moment.)
enum Pieces {
    Inline { len: u8, items: [Piece; INLINE] },
    Spilled(Vec<Piece>),
}

impl Pieces {
    const EMPTY: Piece = (0..0, Access::None);

    const fn new() -> Pieces {
        Pieces::Inline { len: 0, items: [Self::EMPTY; INLINE] }
    }

    fn push(&mut self, piece: Piece) {
        match self {
            Pieces::Inline { len, items } if (*len as usize) < INLINE => {
                items[*len as usize] = piece;
                *len += 1;
            }
            Pieces::Inline { items, .. } => {
                let mut all = Vec::with_capacity(2 * INLINE);
                all.extend(items.iter_mut().map(|item| core::mem::replace(item, Self::EMPTY)));
                all.push(piece);
                *self = Pieces::Spilled(all);
            }
            Pieces::Spilled(all) => all.push(piece),
        }
    }

    fn clear(&mut self) {
        match self {
            Pieces::Inline { len, .. } => *len = 0,
            Pieces::Spilled(all) => all.clear(),
        }
    }

    /// `push`, if the heap has room when the list must grow
    /// (map-limit-1's `set_within`: a full heap is a refusal, not a
    /// panic). Nothing changes if not.
    fn try_push(&mut self, piece: Piece) -> Result<(), Full> {
        let room = match self {
            Pieces::Inline { len, .. } if (*len as usize) < INLINE => true,
            Pieces::Inline { .. } => {
                let mut all: Vec<Piece> = Vec::new();
                all.try_reserve_exact(2 * INLINE).map_err(|_| Full::Heap)?;
                if let Pieces::Inline { items, .. } = self {
                    all.extend(items.iter_mut().map(|item| core::mem::replace(item, Self::EMPTY)));
                }
                *self = Pieces::Spilled(all);
                true
            }
            Pieces::Spilled(all) => all.try_reserve(1).is_ok(),
        };
        if !room {
            return Err(Full::Heap);
        }
        self.push(piece);
        Ok(())
    }

    /// How many it holds without growing.
    fn capacity(&self) -> usize {
        match self {
            Pieces::Inline { .. } => INLINE,
            Pieces::Spilled(all) => all.capacity(),
        }
    }

    /// The first `n` kept, the rest dropped.
    fn truncate(&mut self, n: usize) {
        match self {
            Pieces::Inline { len, .. } => *len = (*len).min(n as u8),
            Pieces::Spilled(all) => all.truncate(n),
        }
    }
}

impl core::ops::Deref for Pieces {
    type Target = [Piece];

    fn deref(&self) -> &[Piece] {
        match self {
            Pieces::Inline { len, items } => &items[..*len as usize],
            Pieces::Spilled(all) => all,
        }
    }
}

impl core::ops::DerefMut for Pieces {
    fn deref_mut(&mut self) -> &mut [Piece] {
        match self {
            Pieces::Inline { len, items } => &mut items[..*len as usize],
            Pieces::Spilled(all) => all,
        }
    }
}

pub struct Protections {
    /// The access of every page not in `changed`.
    usual: Access,
    /// Sorted, not overlapping, not touching another of the same
    /// access, and never `usual`.
    changed: Pieces,
    /// The part of the reservation whose pages the kernel is changing
    /// right now - `mprotect` or `MADV_DONTNEED`, a chunk at a time with
    /// its locks let go between (K?-long-unmap) - if any. One at a time:
    /// another change of the same reservation, or its unmapping, waits.
    /// A fault in it waits too, and is tried again: the memory is still
    /// the program's, only not settled yet.
    walking: Option<Range<u64>>,
}

impl Protections {
    pub fn new(usual: Access) -> Protections {
        Protections { usual, changed: Pieces::new(), walking: None }
    }

    /// Marks `range` as being walked. False, and nothing marked, if a
    /// walk is already on: the caller waits for it to end.
    pub fn begin_walk(&mut self, range: Range<u64>) -> bool {
        if self.walking.is_some() {
            return false;
        }
        self.walking = Some(range);
        true
    }

    /// The walk is over: its pages are settled.
    pub fn end_walk(&mut self) {
        self.walking = None;
    }

    /// Whether a walk is on anywhere in the reservation.
    pub fn is_walked(&self) -> bool {
        self.walking.is_some()
    }

    /// Whether the page `address` is in the part being walked: a fault
    /// there waits.
    pub fn walked(&self, address: u64) -> bool {
        self.walking.as_ref().is_some_and(|range| range.contains(&address))
    }

    /// The access of the page `address` is in.
    pub fn at(&self, address: u64) -> Access {
        let n = self.changed.partition_point(|(range, _)| range.start <= address);
        match n.checked_sub(1).map(|n| &self.changed[n]) {
            Some((range, access)) if range.contains(&address) => *access,
            _ => self.usual,
        }
    }

    /// The access of every page of `range`, if they all have the same
    /// (K91: a 2 MiB page is filled only where they do).
    pub fn uniform(&self, range: Range<u64>) -> Option<Access> {
        for (piece, _) in self.changed.iter() {
            let overlaps = piece.start < range.end && range.start < piece.end;
            if overlaps && !(piece.start <= range.start && range.end <= piece.end) {
                return None; // a piece cut by the range: two accesses in it
            }
        }
        Some(self.at(range.start))
    }

    /// Whether any page of `range` has an access `which` says yes to.
    pub fn any_in(&self, range: Range<u64>, which: impl Fn(Access) -> bool) -> bool {
        if range.is_empty() {
            return false;
        }
        let mut at = range.start;
        for (piece, access) in self.changed.iter() {
            if piece.end <= range.start {
                continue;
            }
            if piece.start >= range.end {
                break;
            }
            // A gap before this piece: the reservation's own access.
            if piece.start > at && which(self.usual) {
                return true;
            }
            if which(*access) {
                return true;
            }
            at = piece.end;
        }
        at < range.end && which(self.usual)
    }

    /// Whether `range` may be given `access` (jit-1): never out of
    /// ReadExecute, and into it only from read or read and write. And
    /// (webkit-1) never out of a frozen access but into the same or
    /// less, and never from code into a frozen one.
    pub fn check(&self, range: Range<u64>, access: Access) -> Result<(), Refused> {
        if access.is_frozen() {
            if self.any_in(range.clone(), |a| a.is_frozen() && !a.freezes_to(access)) {
                return Err(Refused::FrozenStaysFrozen);
            }
        } else if self.any_in(range.clone(), Access::is_frozen) {
            return Err(Refused::FrozenStaysFrozen);
        }
        if access != Access::ReadExecute && self.any_in(range.clone(), |a| a == Access::ReadExecute) {
            return Err(Refused::CodeStaysCode);
        }
        if access == Access::ReadExecute && self.any_in(range, |a| a == Access::None) {
            return Err(Refused::NotReadable);
        }
        Ok(())
    }

    /// Gives `range` the access `access`. The caller has asked `check`.
    pub fn set(&mut self, range: Range<u64>, access: Access) {
        // No limit but the heap's, whose refusal is a panic here: for
        // the host's tests. The kernel asks `set_within`.
        self.set_within(range, access, usize::MAX).expect("the heap had room");
    }

    /// `set`, if the ranges kept after it are at most `room` more than
    /// now, and the heap has room for the new list (map-limit-1: they
    /// are records of the kernel's heap, counted with the process's
    /// regions against abi::MAPPINGS_MAX). If not, nothing changes. A
    /// change adds at most two: the one range cut in three.
    pub fn set_within(&mut self, range: Range<u64>, access: Access, room: usize) -> Result<(), Full> {
        if range.is_empty() {
            return Ok(());
        }
        // What lies outside `range` stays, cut where `range` cuts it. A
        // new list, the old kept until the new one is known to fit
        // (map-limit-1); in place while short (mem-fast-2), and a Vec
        // past that only if the heap has room for it (mak-hand-1 put the
        // two together: `try_push`).
        let mut kept = Pieces::new();
        for (piece, piece_access) in self.changed.iter() {
            let (piece, piece_access) = (piece.clone(), *piece_access);
            if piece.end <= range.start || piece.start >= range.end {
                kept.try_push((piece, piece_access))?;
                continue;
            }
            if piece.start < range.start {
                kept.try_push((piece.start..range.start, piece_access))?;
            }
            if piece.end > range.end {
                kept.try_push((range.end..piece.end, piece_access))?;
            }
        }
        if access != self.usual {
            kept.try_push((range, access))?;
        }
        // No two start at the same page (none overlap, none is empty):
        // the order is the same unstable - which sorts in place, with no
        // memory of the heap's.
        kept.sort_unstable_by_key(|(piece, _)| piece.start);
        // Neighbours with the same access become one - in place: the
        // list only shrinks.
        let mut joined: usize = 0;
        for n in 0..kept.len() {
            match joined.checked_sub(1).map(|last| (last, kept[last].0.end == kept[n].0.start && kept[last].1 == kept[n].1)) {
                Some((last, true)) => kept[last].0.end = kept[n].0.end,
                _ => {
                    kept.swap(joined, n);
                    joined += 1;
                }
            }
        }
        kept.truncate(joined);
        if kept.len() > self.changed.len().saturating_add(room) {
            return Err(Full::Records);
        }
        // Into the record's own list when it has the room (its Vec kept,
        // once made: mem-fast-2), else the new list in its place - never
        // an allocation that could fail after the check.
        if kept.len() <= self.changed.capacity() {
            self.changed.clear();
            for piece in kept.iter().cloned() {
                self.changed.push(piece);
            }
        } else {
            self.changed = kept;
        }
        Ok(())
    }

    /// How many ranges differ from the reservation's own access: what
    /// the record costs.
    pub fn changed(&self) -> usize {
        self.changed.len()
    }

    /// Whether any page of the reservation is frozen (webkit-1): then it
    /// is never unmapped nor its pages discarded.
    pub fn any_frozen(&self) -> bool {
        self.usual.is_frozen() || self.changed.iter().any(|(_, access)| access.is_frozen())
    }
}

/// The frozen ranges of a program's own image (webkit-1): whole pages
/// of its writable segments that MEMORY_PROTECT froze. Sorted, apart,
/// neighbours with the same access joined; at most
/// `abi::access::FROZEN_IMAGE_MAX`. Every path that gives such a page
/// access asks `at` first (process.rs).
#[derive(Default)]
pub struct FrozenImage {
    ranges: Vec<(Range<u64>, Access)>,
}

impl FrozenImage {
    pub const fn new() -> FrozenImage {
        FrozenImage { ranges: Vec::new() }
    }

    /// The frozen access of the page `address` is in, if it is frozen.
    pub fn at(&self, address: u64) -> Option<Access> {
        let n = self.ranges.partition_point(|(range, _)| range.start <= address).checked_sub(1)?;
        let (range, access) = &self.ranges[n];
        range.contains(&address).then_some(*access)
    }

    /// Freezes `range` with `access` (FrozenNone or FrozenRead): refused
    /// if a page of it is frozen already with less (FrozenStaysFrozen),
    /// or if the record would hold more than FROZEN_IMAGE_MAX ranges
    /// (TooMany) - nothing changed either way.
    pub fn freeze(&mut self, range: Range<u64>, access: Access) -> Result<(), FreezeRefused> {
        debug_assert!(access.is_frozen() && !range.is_empty());
        let overlaps = |piece: &Range<u64>| piece.start < range.end && range.start < piece.end;
        if self.ranges.iter().any(|(piece, was)| overlaps(piece) && !was.freezes_to(access)) {
            return Err(FreezeRefused::Widening);
        }
        // What is outside `range` stays, cut where it cuts it; then the
        // range; then neighbours of the same access joined.
        let mut kept: Vec<(Range<u64>, Access)> = Vec::with_capacity(self.ranges.len() + 2);
        for (piece, was) in &self.ranges {
            if !overlaps(piece) {
                kept.push((piece.clone(), *was));
                continue;
            }
            if piece.start < range.start {
                kept.push((piece.start..range.start, *was));
            }
            if piece.end > range.end {
                kept.push((range.end..piece.end, *was));
            }
        }
        kept.push((range, access));
        kept.sort_by_key(|(piece, _)| piece.start);
        let mut joined: Vec<(Range<u64>, Access)> = Vec::with_capacity(kept.len());
        for (piece, was) in kept {
            match joined.last_mut() {
                Some((last, last_access)) if last.end == piece.start && *last_access == was => last.end = piece.end,
                _ => joined.push((piece, was)),
            }
        }
        if joined.len() > abi::access::FROZEN_IMAGE_MAX {
            return Err(FreezeRefused::TooMany);
        }
        self.ranges = joined;
        Ok(())
    }

    /// How many ranges it holds.
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// Why `FrozenImage::freeze` refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeRefused {
    /// A page of the range is frozen with less access: AccessDenied.
    Widening,
    /// More ranges than FROZEN_IMAGE_MAX: OutOfMemory.
    TooMany,
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 4096;

    #[test]
    fn a_reservation_begins_with_one_access() {
        let p = Protections::new(Access::ReadWrite);
        assert_eq!(p.at(0), Access::ReadWrite);
        assert_eq!(p.at(1 << 40), Access::ReadWrite);
        assert_eq!(p.changed(), 0);
        assert_eq!(Protections::new(Access::Read).at(P), Access::Read);
    }

    #[test]
    fn a_guard_page_and_a_read_only_stretch() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(0..P, Access::None);
        p.set(4 * P..8 * P, Access::Read);
        assert_eq!(p.at(0), Access::None);
        assert_eq!(p.at(P - 1), Access::None);
        assert_eq!(p.at(P), Access::ReadWrite);
        assert_eq!(p.at(4 * P), Access::Read);
        assert_eq!(p.at(8 * P - 1), Access::Read);
        assert_eq!(p.at(8 * P), Access::ReadWrite);
        assert_eq!(p.changed(), 2);
    }

    #[test]
    fn changing_the_middle_of_a_range_splits_it() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(0..10 * P, Access::None);
        p.set(3 * P..5 * P, Access::Read);
        assert_eq!(p.at(2 * P), Access::None);
        assert_eq!(p.at(3 * P), Access::Read);
        assert_eq!(p.at(5 * P), Access::None);
        assert_eq!(p.changed(), 3);
        // And back: one range again.
        p.set(3 * P..5 * P, Access::None);
        assert_eq!(p.changed(), 1);
        assert_eq!(p.at(4 * P), Access::None);
    }

    #[test]
    fn changing_back_to_the_usual_access_leaves_nothing_behind() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(2 * P..6 * P, Access::None);
        p.set(0..8 * P, Access::ReadWrite);
        assert_eq!(p.changed(), 0);
        assert_eq!(p.at(3 * P), Access::ReadWrite);
    }

    #[test]
    fn a_range_over_several_others_replaces_them() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(P..2 * P, Access::None);
        p.set(3 * P..4 * P, Access::Read);
        p.set(5 * P..6 * P, Access::None);
        p.set(0..10 * P, Access::Read);
        assert_eq!(p.changed(), 1);
        assert_eq!(p.at(0), Access::Read);
        assert_eq!(p.at(9 * P), Access::Read);
        assert_eq!(p.at(10 * P), Access::ReadWrite);
    }

    /// map-limit-1: a change that would keep more ranges than the room
    /// given is refused, and nothing changes; one that keeps fewer, or
    /// as many, is made with no room at all.
    #[test]
    fn a_change_past_the_room_is_refused_and_changes_nothing() {
        let mut p = Protections::new(Access::ReadWrite);
        assert_eq!(p.set_within(0..10 * P, Access::None, 1), Ok(()));
        // The middle of it read-only: three ranges where there was one.
        assert_eq!(p.set_within(3 * P..5 * P, Access::Read, 1), Err(Full::Records), "two more, room for one");
        assert_eq!(p.changed(), 1, "nothing changed");
        assert_eq!(p.at(4 * P), Access::None);
        assert_eq!(p.set_within(3 * P..5 * P, Access::Read, 2), Ok(()));
        assert_eq!(p.changed(), 3);
        // Back: fewer ranges, allowed with no room.
        assert_eq!(p.set_within(3 * P..5 * P, Access::None, 0), Ok(()));
        assert_eq!(p.changed(), 1);
        // The same count (the range moved): allowed with no room.
        assert_eq!(p.set_within(0..10 * P, Access::Read, 0), Ok(()));
        assert_eq!(p.changed(), 1);
        assert_eq!(p.set_within(0..2 * P, Access::ReadWrite, 0), Ok(()), "a range cut short, not in two");
        assert_eq!((p.changed(), p.at(P), p.at(2 * P)), (1, Access::ReadWrite, Access::Read));
        // A page in the middle of every other: at most two more a change.
        let mut q = Protections::new(Access::ReadWrite);
        for n in 0..100 {
            let before = q.changed();
            q.set(2 * n * P..(2 * n + 1) * P, Access::None);
            assert!(q.changed() <= before + 2);
        }
        assert_eq!(q.changed(), 100, "a page apart: never joined");
    }

    #[test]
    fn neighbours_of_the_same_access_join() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(0..P, Access::None);
        p.set(2 * P..3 * P, Access::None);
        assert_eq!(p.changed(), 2);
        p.set(P..2 * P, Access::None);
        assert_eq!(p.changed(), 1);
        assert_eq!(p.at(P), Access::None);
    }

    #[test]
    fn access_numbers_and_what_they_allow() {
        assert_eq!(Access::from_abi(abi::access::NONE), Some(Access::None));
        assert_eq!(Access::from_abi(abi::access::READ), Some(Access::Read));
        assert_eq!(Access::from_abi(abi::access::READ_WRITE), Some(Access::ReadWrite));
        assert_eq!(Access::from_abi(abi::access::READ_EXECUTE), Some(Access::ReadExecute));
        assert_eq!(Access::from_abi(4), None);
        assert_eq!(Access::from_abi(abi::access::FROZEN), Some(Access::FrozenNone));
        assert_eq!(Access::from_abi(abi::access::READ | abi::access::FROZEN), Some(Access::FrozenRead));
        for refused in [abi::access::READ_WRITE | abi::access::FROZEN, abi::access::READ_EXECUTE | abi::access::FROZEN, 1 << 9, abi::access::FROZEN | 4] {
            assert_eq!(Access::from_abi(refused), None, "{refused:#x}");
        }
        assert!(Access::FrozenRead.allows(false) && !Access::FrozenRead.allows(true), "frozen read-only");
        assert!(!Access::FrozenNone.allows(false) && !Access::FrozenNone.allows(true), "frozen out of reach");
        assert!(Access::ReadExecute.allows(false) && !Access::ReadExecute.allows(true), "code is read, never written");
        assert!(!Access::None.allows(false) && !Access::None.allows(true));
        assert!(Access::Read.allows(false) && !Access::Read.allows(true));
        assert!(Access::ReadWrite.allows(false) && Access::ReadWrite.allows(true));
    }

    #[test]
    fn a_range_with_one_access_is_found() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(0x5000..0x7000, Access::Read);
        assert_eq!(p.uniform(0x0..0x5000), Some(Access::ReadWrite));
        assert_eq!(p.uniform(0x5000..0x7000), Some(Access::Read));
        assert_eq!(p.uniform(0x6000..0x7000), Some(Access::Read));
        assert_eq!(p.uniform(0x4000..0x6000), None, "half and half");
        assert_eq!(p.uniform(0x0..0x10000), None, "the changed piece inside");
        assert_eq!(p.uniform(0x7000..0x9000), Some(Access::ReadWrite));
    }

    /// K?-long-unmap: one walk at a time; only its own pages are marked,
    /// the rest of the reservation faults in as usual; marked again only
    /// once ended.
    #[test]
    fn a_walk_marks_only_its_part_and_one_at_a_time() {
        let mut p = Protections::new(Access::ReadWrite);
        assert!(!p.is_walked());
        assert!(p.begin_walk(10 * P..20 * P));
        assert!(p.is_walked());
        assert!(p.walked(10 * P) && p.walked(19 * P + 5));
        assert!(!p.walked(9 * P) && !p.walked(20 * P), "only the part walked");
        assert!(!p.begin_walk(30 * P..40 * P), "a second walk waits");
        assert!(!p.walked(30 * P), "and marked nothing");
        p.end_walk();
        assert!(!p.is_walked() && !p.walked(10 * P));
        assert!(p.begin_walk(30 * P..40 * P));
        // Changing access meanwhile leaves the mark alone.
        p.set(30 * P..32 * P, Access::None);
        assert!(p.walked(31 * P));
    }

    /// jit-1: code is made from what could be read - read-only pages or
    /// writable ones - and then stays code: nothing takes it back to
    /// writable, read-only or none, the pages around it unchanged.
    #[test]
    fn code_is_one_way() {
        let mut p = Protections::new(Access::ReadWrite);
        assert_eq!(p.check(0..4 * P, Access::ReadExecute), Ok(()), "from read and write");
        p.set(0..4 * P, Access::ReadExecute);
        p.set(4 * P..6 * P, Access::Read);
        assert_eq!(p.check(4 * P..6 * P, Access::ReadExecute), Ok(()), "from read-only");
        for to in [Access::ReadWrite, Access::Read, Access::None] {
            assert_eq!(p.check(0..4 * P, to), Err(Refused::CodeStaysCode), "code to {to:?}");
            assert_eq!(p.check(3 * P..4 * P, to), Err(Refused::CodeStaysCode), "one page of it to {to:?}");
            assert_eq!(p.check(3 * P..9 * P, to), Err(Refused::CodeStaysCode), "a range ending past it, to {to:?}");
        }
        assert_eq!(p.check(0..P, Access::ReadExecute), Ok(()), "code again: nothing changes");
        assert_eq!(p.check(4 * P..10 * P, Access::ReadWrite), Ok(()), "the pages after it are free");
        p.set(8 * P..9 * P, Access::None);
        assert_eq!(p.check(6 * P..10 * P, Access::ReadExecute), Err(Refused::NotReadable), "never from no access");
        assert_eq!(p.check(9 * P..10 * P, Access::ReadExecute), Ok(()));
    }

    /// jit-1: the flags of each access - only code may be run, and code
    /// is never writable; with NO_EXECUTE or (a PC without it) none.
    #[test]
    fn only_code_runs_and_code_is_never_written() {
        for nx in [Flags::NO_EXECUTE, Flags::NONE] {
            for access in [Access::None, Access::Read, Access::ReadWrite, Access::ReadExecute, Access::FrozenNone, Access::FrozenRead] {
                let flags = access.page_flags(nx);
                assert!(flags.contains(Flags::OWNED), "{access:?}: the process's own frame");
                assert_eq!(flags.contains(Flags::USER), !matches!(access, Access::None | Access::FrozenNone), "{access:?}: the program's");
                assert_eq!(flags.contains(Flags::WRITABLE), access == Access::ReadWrite, "{access:?}: writable");
                if nx == Flags::NO_EXECUTE {
                    assert_eq!(flags.contains(Flags::NO_EXECUTE), access != Access::ReadExecute, "{access:?}: run");
                }
            }
        }
    }

    /// mem-fast-2: random changes of random ranges, against a list of
    /// every page's access: `at`, `uniform` and `any_in` answer as it
    /// does, the record keeps its rules (sorted, apart, neighbours of the
    /// same access merged, never the usual one) - short in place, long
    /// in a Vec, and back.
    #[test]
    fn random_changes_match_a_page_by_page_record() {
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let all = [Access::None, Access::Read, Access::ReadWrite, Access::ReadExecute];
        const PAGES: u64 = 40;
        let (mut spilled, mut inline_again) = (false, false);
        for round in 0..200 {
            let usual = all[(round % 3) as usize];
            let mut p = Protections::new(usual);
            let mut model = [usual; PAGES as usize];
            let mut this_spilled = false;
            for _ in 0..60 {
                let a = next(PAGES + 1);
                let b = next(PAGES + 1);
                let range = a.min(b) * P..a.max(b) * P;
                let access = all[next(4) as usize];
                p.set(range.clone(), access);
                for page in a.min(b)..a.max(b) {
                    model[page as usize] = access;
                }
                // The record's rules.
                let pieces: &[Piece] = &p.changed;
                for (n, (piece, piece_access)) in pieces.iter().enumerate() {
                    assert!(piece.start < piece.end && *piece_access != usual, "round {round}: {pieces:?}");
                    if let Some((next_piece, next_access)) = pieces.get(n + 1) {
                        assert!(piece.end <= next_piece.start, "sorted and apart: {pieces:?}");
                        assert!(piece.end < next_piece.start || piece_access != next_access, "merged: {pieces:?}");
                    }
                }
                this_spilled |= matches!(p.changed, Pieces::Spilled(_));
                inline_again |= this_spilled && matches!(p.changed, Pieces::Inline { .. });
                spilled |= this_spilled;
                for page in 0..PAGES {
                    assert_eq!(p.at(page * P + next(P)), model[page as usize], "round {round}: page {page}");
                }
                let a = next(PAGES);
                let b = a + 1 + next(PAGES - a);
                let range = a * P..b * P;
                let same = model[a as usize..b as usize].iter().all(|&x| x == model[a as usize]);
                assert_eq!(p.uniform(range.clone()), same.then_some(model[a as usize]), "round {round}: {range:#x?}");
                for which in all {
                    let any = model[a as usize..b as usize].contains(&which);
                    assert_eq!(p.any_in(range.clone(), |x| x == which), any, "round {round}: {which:?} in {range:#x?}");
                }
            }
        }
        assert!(spilled, "a long record was made");
        assert!(!inline_again, "once spilled, the Vec is kept");
    }

    /// The short cases take no memory of the heap's: the record and the
    /// change's own list stay in place.
    #[test]
    fn short_records_stay_in_place() {
        let mut p = Protections::new(Access::ReadWrite);
        p.set(0..P, Access::None); // a stack's guard
        assert!(matches!(p.changed, Pieces::Inline { len: 1, .. }));
        p.set(4 * P..8 * P, Access::Read);
        p.set(5 * P..6 * P, Access::ReadWrite); // cut in two: three pieces
        assert!(matches!(p.changed, Pieces::Inline { len: 3, .. }));
        assert_eq!(p.at(5 * P), Access::ReadWrite);
        assert_eq!(p.at(6 * P), Access::Read);
        p.set(0..10 * P, Access::ReadWrite); // all back
        assert_eq!(p.changed(), 0);
        p.set(0..P, Access::None);
        p.set(2 * P..3 * P, Access::Read);
        p.set(4 * P..5 * P, Access::None);
        p.set(6 * P..7 * P, Access::Read);
        assert!(matches!(p.changed, Pieces::Spilled(_)), "a fourth: in a Vec");
        assert_eq!((p.at(0), p.at(P), p.at(2 * P), p.at(4 * P), p.at(6 * P), p.at(7 * P)),
                   (Access::None, Access::ReadWrite, Access::Read, Access::None, Access::Read, Access::ReadWrite));
    }

    /// `any_in` finds an access in the gaps between changed ranges (the
    /// reservation's own) as well as in them.
    #[test]
    fn any_in_sees_gaps_and_pieces() {
        let mut p = Protections::new(Access::Read);
        p.set(2 * P..3 * P, Access::ReadWrite);
        p.set(5 * P..6 * P, Access::ReadExecute);
        assert!(p.any_in(0..P, |a| a == Access::Read), "before every piece");
        assert!(!p.any_in(2 * P..3 * P, |a| a == Access::Read), "inside one piece only");
        assert!(p.any_in(2 * P..4 * P, |a| a == Access::Read), "the gap after it");
        assert!(p.any_in(0..3 * P, |a| a == Access::Read), "the gap before a piece the range ends with");
        assert!(p.any_in(2 * P..6 * P, |a| a == Access::Read), "the gap between two pieces");
        assert!(p.any_in(4 * P..5 * P + 1, |a| a == Access::ReadExecute), "the piece's first byte");
        assert!(!p.any_in(0..5 * P, |a| a == Access::ReadExecute), "ending where it starts");
        assert!(p.any_in(6 * P..7 * P, |a| a == Access::Read), "after every piece");
        assert!(!p.any_in(3 * P..3 * P, |_| true), "an empty range has nothing");
        let only = Protections::new(Access::ReadWrite);
        assert!(only.any_in(0..P, |a| a == Access::ReadWrite) && !only.any_in(0..P, |a| a == Access::Read));
    }

    /// webkit-1: a frozen page only ever freezes again to the same or
    /// less; everything that would widen it, or unfreeze it, is refused;
    /// code is never frozen; the pages around are free.
    #[test]
    fn frozen_is_one_way() {
        use Access::*;
        let mut p = Protections::new(ReadWrite);
        p.set(8 * P..9 * P, ReadExecute);
        assert_eq!(p.check(0..4 * P, FrozenRead), Ok(()), "from read and write");
        p.set(0..4 * P, FrozenRead);
        p.set(4 * P..6 * P, FrozenNone);
        assert!(p.any_frozen());
        for to in [None, Read, ReadWrite, ReadExecute] {
            assert_eq!(p.check(0..4 * P, to), Err(Refused::FrozenStaysFrozen), "frozen read to {to:?}");
            assert_eq!(p.check(5 * P..6 * P, to), Err(Refused::FrozenStaysFrozen), "frozen none to {to:?}");
            assert_eq!(p.check(3 * P..7 * P, to), Err(Refused::FrozenStaysFrozen), "a range over both and past, to {to:?}");
        }
        assert_eq!(p.check(0..4 * P, FrozenRead), Ok(()), "frozen again, the same");
        assert_eq!(p.check(0..P, FrozenNone), Ok(()), "frozen again, less");
        assert_eq!(p.check(4 * P..6 * P, FrozenNone), Ok(()), "out of reach again");
        assert_eq!(p.check(4 * P..6 * P, FrozenRead), Err(Refused::FrozenStaysFrozen), "never out of reach to read");
        assert_eq!(p.check(3 * P..5 * P, FrozenRead), Err(Refused::FrozenStaysFrozen), "nor partly");
        assert_eq!(p.check(8 * P..9 * P, FrozenRead), Err(Refused::CodeStaysCode), "code is not frozen");
        assert_eq!(p.check(7 * P..9 * P, FrozenNone), Err(Refused::CodeStaysCode), "nor a range ending in it");
        assert_eq!(p.check(6 * P..8 * P, ReadWrite), Ok(()), "the pages between are free");
        assert_eq!(p.check(6 * P..8 * P, FrozenNone), Ok(()));
        assert_eq!(p.at(2 * P), FrozenRead);
        assert_eq!(p.at(4 * P), FrozenNone);
        let plain = Protections::new(ReadWrite);
        assert!(!plain.any_frozen());
        assert!(Protections::new(FrozenRead).any_frozen(), "a reservation frozen whole");
    }

    /// webkit-1: the image's frozen ranges - found, joined, cut where
    /// frozen less, never widened, at most FROZEN_IMAGE_MAX.
    #[test]
    fn the_images_frozen_ranges() {
        use Access::{FrozenNone, FrozenRead};
        let mut f = FrozenImage::new();
        assert!(f.is_empty() && f.at(0).is_none());
        assert_eq!(f.freeze(4 * P..6 * P, FrozenRead), Ok(()));
        assert_eq!(f.freeze(6 * P..8 * P, FrozenRead), Ok(()));
        assert_eq!(f.len(), 1, "neighbours of the same access join");
        assert_eq!(f.at(4 * P), Some(FrozenRead));
        assert_eq!(f.at(8 * P - 1), Some(FrozenRead));
        assert_eq!(f.at(8 * P), None);
        assert_eq!(f.at(4 * P - 1), None);
        assert_eq!(f.freeze(5 * P..6 * P, FrozenNone), Ok(()), "less in the middle");
        assert_eq!(f.len(), 3);
        assert_eq!(f.at(5 * P), Some(FrozenNone));
        assert_eq!(f.at(6 * P), Some(FrozenRead));
        assert_eq!(f.freeze(5 * P..6 * P, FrozenRead), Err(FreezeRefused::Widening), "never back to read");
        assert_eq!(f.freeze(0..10 * P, FrozenRead), Err(FreezeRefused::Widening), "nor by a range over it");
        assert_eq!(f.at(5 * P), Some(FrozenNone), "nothing changed");
        assert_eq!(f.len(), 3);
        assert!(f.freeze(4 * P..8 * P, FrozenRead).is_err(), "over the page out of reach");
        assert_eq!(f.freeze(4 * P..8 * P, FrozenNone), Ok(()), "all of it out of reach");
        assert_eq!(f.len(), 1);
        // Apart ranges, up to the most.
        let mut g = FrozenImage::new();
        for n in 0..abi::access::FROZEN_IMAGE_MAX as u64 {
            assert_eq!(g.freeze(2 * n * P..(2 * n + 1) * P, FrozenRead), Ok(()), "{n}");
        }
        let past = 2 * abi::access::FROZEN_IMAGE_MAX as u64 * P;
        assert_eq!(g.freeze(past..past + P, FrozenRead), Err(FreezeRefused::TooMany));
        assert_eq!(g.at(past), None, "the refused range is not recorded");
        assert_eq!(g.freeze(P..2 * P, FrozenRead), Ok(()), "a gap filled joins two: fewer ranges");
        assert_eq!(g.len(), abi::access::FROZEN_IMAGE_MAX - 1);
        assert_eq!(g.freeze(P..2 * P, FrozenNone), Err(FreezeRefused::TooMany), "cutting one in three past the most");
        assert_eq!(g.at(P), Some(FrozenRead), "nothing changed");
        assert_eq!(g.freeze(0..P, FrozenNone), Ok(()), "cutting one in two: the most, not past it");
        assert_eq!(g.len(), abi::access::FROZEN_IMAGE_MAX);
    }
}
