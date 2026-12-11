//! Address-space tags on RISC-V (rv-asid-1): ASIDs, and what a
//! shootdown asks of which harts, in what order. The arithmetic, here
//! to be tested on the host; arch/riscv64/mmu.rs does each step.
//!
//! A hart tags what it remembers (its TLB) with `satp`'s ASID, so a
//! switch to another process need not forget anything (K71, spaces.rs).
//! How many ASID bits a hart has is found by writing all ones to the
//! field and reading back what stuck (the privileged specification,
//! "satp": "the number of ASID bits ... may be determined by writing
//! one to every bit position in the ASID field, then reading back").
//! The kernel's pool is 255 tags (spaces::TAGS), so fewer than 8 bits -
//! none, on many cores - and every switch forgets everything, as before.
//!
//! RISC-V has no broadcast invalidation: `sfence.vma` reaches its own
//! hart. A page taken out of a process's map must be forgotten by every
//! hart that may hold it, before its frame is reused:
//!
//!   - the harts running the process's tables now: asked through the
//!     firmware (the SBI's RFENCE, `remote_sfence_vma_asid`, which
//!     returns once they have done it), for those pages under its ASID;
//!     this hart does its own part itself;
//!   - the harts that ran it before and run something else now: they
//!     hold its entries under its tag, but do not use them until they
//!     run it again. The process moves to a new generation first
//!     (spaces.rs, as x86's shootdown does), and such a hart forgets the
//!     whole tag when it next runs it.
//!
//! The order is what makes the second half safe (spaces.rs): the
//! generation moves, then the running harts are read; a switch marks
//! itself running, then reads the generation. Either the shootdown sees
//! the hart, and asks it, or the hart sees the new generation, and
//! forgets.
//!
//! A hart switched off (sched-25's `Off`) answers nobody, and starts
//! again with an empty TLB: it is never asked (`off`), as `to_ask`
//! leaves it out.
//!
//! A tag given back is not forgotten everywhere at once (AArch64's way,
//! a broadcast): each hart's record of who last ran the tag (spaces.rs)
//! makes it forget the tag before it runs the next owner - every hart
//! flushes the tag before it reuses it, at no cost to harts that never
//! do.

use crate::smp::CpuSet;

/// The ASID bits that stuck when all ones were written to `satp`'s
/// field (bits 44-59), read back as `satp`.
pub const fn bits(read_back: u64) -> u32 {
    ((read_back >> super::satp::ASID_SHIFT) & 0xFFFF).count_ones()
}

/// The fewest bits that hold the kernel's 255 tags (1 to 255).
pub const BITS_NEEDED: u32 = 8;

/// Whether `bits` ASID bits hold the kernel's tags.
pub const fn usable(bits: u32) -> bool {
    bits >= BITS_NEEDED
}

/// Whether switches use tags, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Tags: a switch keeps what the hart remembers of each program.
    Tags,
    /// Fewer than BITS_NEEDED bits: every switch forgets everything.
    TooFewBits,
    /// The firmware has no RFENCE extension (the SBI's "RFNC"), so no
    /// hart can make another forget pages under one ASID - and a hart
    /// that keeps a program's entries after switching away must be
    /// reachable when they are taken out. Every switch forgets
    /// everything instead, as before ASIDs (rv-asid-1).
    NoRemoteFence,
}

/// The decision, from the fewest ASID bits any hart has and whether
/// the firmware has RFENCE (its base extension's probe).
pub const fn decide(bits: u32, remote_fence: bool) -> Decision {
    if !usable(bits) {
        Decision::TooFewBits
    } else if !remote_fence {
        Decision::NoRemoteFence
    } else {
        Decision::Tags
    }
}

/// What a shootdown needs from the kernel, one call per step; the
/// kernel's is in tlb.rs, the tests' records the calls.
pub trait Harts {
    /// The process to a new generation (spaces.rs): a hart that ran it
    /// before forgets its tag when it next runs it.
    fn new_generation(&mut self);
    /// The harts whose `satp` holds the process's tables now. Read only
    /// after the generation moved (SeqCst both).
    fn running(&mut self) -> CpuSet;
    /// Every hart started.
    fn started(&mut self) -> CpuSet;
    /// The harts switched off (sched-25's `Off`): they answer nobody.
    fn off(&mut self) -> CpuSet;
    /// The firmware makes `harts` forget the pages, under `asid` or
    /// under every ASID (None); returns once they all have.
    fn ask(&mut self, harts: CpuSet, asid: Option<u16>);
    /// This hart forgets them itself, the same way.
    fn forget_here(&mut self, asid: Option<u16>);
}

/// The harts to ask: `candidates`, less this one (it does its part
/// itself) and those switched off.
pub fn to_ask(candidates: CpuSet, off: CpuSet, me: usize) -> CpuSet {
    let mut harts = candidates.without(me);
    for hart in off.iter() {
        harts.remove(hart);
    }
    harts
}

/// Every hart that may use what it remembers of pages just taken out of
/// a process's map (tagged `tag`) forgets them; returns when they have,
/// after which - only - the frames may be reused. `me` is this hart.
///
/// With tags (`tags_on`): the generation moves first, then the harts
/// running the tables are read and asked, under the tag. Without: as
/// before ASIDs, every other started hart, under every ASID - each
/// forgets everything at a switch, so only those running the tables can
/// hold the pages, but the firmware's call costs the same either way.
pub fn shootdown(tags_on: bool, tag: u16, me: usize, harts: &mut impl Harts) {
    if tags_on {
        harts.new_generation();
        let running = harts.running();
        let off = harts.off();
        let asked = to_ask(running, off, me);
        if !asked.is_empty() {
            harts.ask(asked, Some(tag));
        }
        harts.forget_here(Some(tag));
    } else {
        let started = harts.started();
        let off = harts.off();
        let asked = to_ask(started, off, me);
        if !asked.is_empty() {
            harts.ask(asked, None);
        }
        harts.forget_here(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(harts: &[usize]) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for &hart in harts {
            set.insert(hart);
        }
        set
    }

    #[test]
    fn asid_bits_are_the_ones_that_stuck() {
        use crate::riscv64::satp;
        // QEMU's harts: all 16.
        assert_eq!(bits(satp::sv48(0x8040_0000, 0xFFFF)), 16);
        // A core with none: nothing sticks - the full flush, as before.
        assert_eq!(bits(satp::sv48(0x8040_0000, 0)), 0);
        assert!(!usable(0));
        // Seven bits hold 127 tags, not the kernel's 255.
        assert_eq!(bits(satp::sv48(0x8040_0000, 0x7F)), 7);
        assert!(!usable(7));
        assert!(usable(8) && usable(16));
        // The root's bits are not counted.
        assert_eq!(bits(satp::sv48(0xFFFF_FFFF_F000, 0x00FF)), 8);
    }

    /// Records what was asked, in order.
    #[derive(Default)]
    struct Fake {
        running: CpuSet,
        started: CpuSet,
        off: CpuSet,
        calls: std::vec::Vec<Call>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        NewGeneration,
        Running,
        Started,
        Off,
        Ask(CpuSet, Option<u16>),
        Here(Option<u16>),
    }

    impl Harts for Fake {
        fn new_generation(&mut self) {
            self.calls.push(Call::NewGeneration);
        }
        fn running(&mut self) -> CpuSet {
            self.calls.push(Call::Running);
            self.running
        }
        fn started(&mut self) -> CpuSet {
            self.calls.push(Call::Started);
            self.started
        }
        fn off(&mut self) -> CpuSet {
            self.calls.push(Call::Off);
            self.off
        }
        fn ask(&mut self, harts: CpuSet, asid: Option<u16>) {
            self.calls.push(Call::Ask(harts, asid));
        }
        fn forget_here(&mut self, asid: Option<u16>) {
            self.calls.push(Call::Here(asid));
        }
    }

    fn fake(running: &[usize], off: &[usize]) -> Fake {
        Fake { running: set(running), started: CpuSet::first(8), off: set(off), ..Fake::default() }
    }

    #[test]
    fn tags_only_with_enough_bits_and_the_firmwares_remote_fence() {
        assert_eq!(decide(16, true), Decision::Tags, "QEMU with OpenSBI");
        assert_eq!(decide(8, true), Decision::Tags);
        assert_eq!(decide(16, false), Decision::NoRemoteFence, "no RFENCE: the full flush at every switch");
        assert_eq!(decide(0, true), Decision::TooFewBits);
        assert_eq!(decide(7, false), Decision::TooFewBits, "too few bits says so first");
    }

    #[test]
    fn with_tags_the_generation_moves_before_the_harts_are_read_and_every_answer_comes_before_the_return() {
        let mut harts = fake(&[0, 2, 3], &[]);
        shootdown(true, 7, 0, &mut harts);
        assert_eq!(
            harts.calls,
            [Call::NewGeneration, Call::Running, Call::Off, Call::Ask(set(&[2, 3]), Some(7)), Call::Here(Some(7))],
            "the frames are freed by the caller after the return: after the firmware said every hart had forgotten"
        );
    }

    #[test]
    fn only_harts_running_the_tables_are_asked_never_this_one_or_one_switched_off() {
        let asked = |running: &[usize], off: &[usize], me: usize| {
            let mut harts = fake(running, off);
            shootdown(true, 3, me, &mut harts);
            harts.calls.iter().find_map(|call| match call {
                Call::Ask(set, asid) => {
                    assert_eq!(*asid, Some(3), "under the process's tag only");
                    Some(*set)
                }
                _ => None,
            })
        };
        assert_eq!(asked(&[1, 4, 6], &[], 0), Some(set(&[1, 4, 6])));
        assert_eq!(asked(&[0, 1, 4], &[], 0), Some(set(&[1, 4])), "this hart does its own part");
        assert_eq!(asked(&[1, 4, 6], &[4], 0), Some(set(&[1, 6])), "a hart switched off answers nobody");
        // Nobody else to ask: no call to the firmware at all.
        assert_eq!(asked(&[2], &[], 2), None);
        assert_eq!(asked(&[5], &[5], 0), None);
        // Harts that ran it before are not asked: by the generation, they
        // forget its tag at their next switch to it (spaces.rs).
        assert_eq!(asked(&[], &[], 0), None);
    }

    #[test]
    fn without_tags_every_other_started_hart_forgets_under_every_asid_and_no_generation_moves() {
        let mut harts = fake(&[1], &[3]);
        harts.started = CpuSet::first(4);
        shootdown(false, 0, 0, &mut harts);
        assert_eq!(harts.calls, [Call::Started, Call::Off, Call::Ask(set(&[1, 2]), None), Call::Here(None)]);
    }
}
