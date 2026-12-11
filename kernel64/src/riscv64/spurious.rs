//! A page fault for a page that is mapped (rv-fill-fence-1).
//!
//! A hart may remember that an address had no mapping (the privileged
//! specification lets it). Until this branch, every page a program was
//! given made every hart forget everything: `commit_mappings`, an SBI
//! remote fence, a trap to the firmware and an interrupt to each hart.
//! Now a page added for a program is fenced only on the hart that added
//! it, for that page. Another hart that remembered it as missing takes
//! one fault, finds the page mapped, forgets the address itself, and
//! runs the instruction again. This is what Linux does on RISC-V
//! (its `flush_tlb_fix_spurious_fault`, and no fence after a PTE goes
//! from invalid to valid).
//!
//! Three rules, each tested below:
//!
//!   1. Only a page now mapped with the rights the access needs is a
//!      spurious fault. A write to a read-only page, or a fetch from one
//!      that may not be run, is a real fault: it goes to `fault_in` (a
//!      copy on write, the zero page written) or becomes a signal.
//!   2. A fault that comes back right after the local fence - the same
//!      instruction, the same page, on the same hart, with no other
//!      fault between - is real, never retried again: no loop.
//!   3. Only adding a mapping is fenced locally. A change that removes
//!      or narrows one, or puts another frame under it, keeps the
//!      remote fence to every hart that may hold the old one (tlb.rs).

/// What the faulting access wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Fetch,
}

impl Access {
    /// From `scause`'s page-fault causes; None for any other.
    pub const fn from_cause(scause: u64) -> Option<Access> {
        match scause {
            super::cause::LOAD_PAGE_FAULT => Some(Access::Read),
            super::cause::STORE_PAGE_FAULT => Some(Access::Write),
            super::cause::INSTRUCTION_PAGE_FAULT => Some(Access::Fetch),
            _ => None,
        }
    }
}

/// What the program's tables say about the page now: its leaf's rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapped {
    pub user: bool,
    pub writable: bool,
    pub executable: bool,
}

impl Mapped {
    /// Whether a user-mode `access` is allowed by these rights (a user
    /// page is always readable: RISC-V has no write-only leaf).
    pub const fn allows(&self, access: Access) -> bool {
        self.user
            && match access {
                Access::Read => true,
                Access::Write => self.writable,
                Access::Fetch => self.executable,
            }
    }
}

/// The fault that was last taken as spurious on a hart: the
/// instruction's address and the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub pc: u64,
    pub page: u64,
}

/// What to do with a fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Mapped with the rights: forget the address on this hart, and run
    /// the instruction again. Remember it as `Seen`.
    Spurious,
    /// The same fault right after the fence: real. No retry.
    Recurred,
    /// Not mapped, or not with these rights: the ordinary path
    /// (`fault_in`, then a signal).
    Ordinary,
}

/// The verdict for a fault at `pc` on `page`, with `access`, the page's
/// leaf now `mapped` (None if there is none), and `last` the fault this
/// hart last took as spurious, if no other fault came after it.
pub fn judge(access: Access, mapped: Option<Mapped>, pc: u64, page: u64, last: Option<Seen>) -> Verdict {
    match mapped {
        Some(rights) if rights.allows(access) => {
            if last == Some(Seen { pc, page }) {
                Verdict::Recurred
            } else {
                Verdict::Spurious
            }
        }
        _ => Verdict::Ordinary,
    }
}

/// A change to a program's mapping, as process.rs makes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// A page where there was none.
    Added,
    /// Taken out.
    Removed,
    /// Fewer rights (writable to read-only, runnable to not).
    Narrowed,
    /// Another frame under the same address (a copy on write, the zero
    /// page written).
    Replaced,
}

/// Whether the change must reach every hart that may hold the old
/// entry (true), or only this hart's own view of it (false).
pub const fn remote_fence(change: Change) -> bool {
    !matches!(change, Change::Added)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RW: Mapped = Mapped { user: true, writable: true, executable: false };
    const RO: Mapped = Mapped { user: true, writable: false, executable: false };
    const RX: Mapped = Mapped { user: true, writable: false, executable: true };
    const KERNEL: Mapped = Mapped { user: false, writable: true, executable: true };

    #[test]
    fn only_a_page_mapped_with_the_rights_the_access_needs_is_spurious() {
        assert_eq!(judge(Access::Read, Some(RW), 0x1000, 0x4000, None), Verdict::Spurious);
        assert_eq!(judge(Access::Write, Some(RW), 0x1000, 0x4000, None), Verdict::Spurious);
        assert_eq!(judge(Access::Read, Some(RO), 0x1000, 0x4000, None), Verdict::Spurious);
        assert_eq!(judge(Access::Fetch, Some(RX), 0x1000, 0x4000, None), Verdict::Spurious);
        // A write to a read-only page is real: a copy on write, or a signal.
        assert_eq!(judge(Access::Write, Some(RO), 0x1000, 0x4000, None), Verdict::Ordinary);
        assert_eq!(judge(Access::Write, Some(RX), 0x1000, 0x4000, None), Verdict::Ordinary);
        // Running a page that may not be run is real.
        assert_eq!(judge(Access::Fetch, Some(RW), 0x1000, 0x4000, None), Verdict::Ordinary);
        // The kernel's pages are never a program's.
        assert_eq!(judge(Access::Read, Some(KERNEL), 0x1000, 0x4000, None), Verdict::Ordinary);
        // Nothing mapped: the ordinary path fills it.
        assert_eq!(judge(Access::Read, None, 0x1000, 0x4000, None), Verdict::Ordinary);
    }

    #[test]
    fn a_fault_back_right_after_the_fence_is_real_and_never_retried_again() {
        let first = judge(Access::Read, Some(RW), 0x1000, 0x4000, None);
        assert_eq!(first, Verdict::Spurious);
        let seen = Some(Seen { pc: 0x1000, page: 0x4000 });
        assert_eq!(judge(Access::Read, Some(RW), 0x1000, 0x4000, seen), Verdict::Recurred);
        // Another instruction, or another page, is a fault of its own.
        assert_eq!(judge(Access::Read, Some(RW), 0x1004, 0x4000, seen), Verdict::Spurious);
        assert_eq!(judge(Access::Read, Some(RW), 0x1000, 0x5000, seen), Verdict::Spurious);
        // An ordinary fault in between clears `last` (the caller's part:
        // traps.rs), so the same one later is spurious again.
        assert_eq!(judge(Access::Read, Some(RW), 0x1000, 0x4000, None), Verdict::Spurious);
    }

    #[test]
    fn only_adding_a_mapping_is_fenced_locally() {
        assert!(!remote_fence(Change::Added));
        assert!(remote_fence(Change::Removed));
        assert!(remote_fence(Change::Narrowed));
        assert!(remote_fence(Change::Replaced));
    }

    #[test]
    fn causes() {
        use super::super::cause;
        assert_eq!(Access::from_cause(cause::LOAD_PAGE_FAULT), Some(Access::Read));
        assert_eq!(Access::from_cause(cause::STORE_PAGE_FAULT), Some(Access::Write));
        assert_eq!(Access::from_cause(cause::INSTRUCTION_PAGE_FAULT), Some(Access::Fetch));
        assert_eq!(Access::from_cause(cause::BREAKPOINT), None);
    }
}
