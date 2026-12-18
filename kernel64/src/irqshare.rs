//! Who has heard an interrupt line's firing (irq-share-1).
//!
//! A wired PCI line (INTx, level-triggered) may be shared: two devices'
//! pins routed to one I/O APIC input (K14), each device with its own
//! driver, both holding the same `InterruptLine`. When the line fires,
//! the kernel cannot know which device asked - only each driver can, by
//! reading its own device's status. So every holder must hear of every
//! firing, and the line (switched off by the handler when it fired) may
//! be let through again only when every holder has come back to wait:
//! each has then looked at its device, and dealt with it if it was the
//! one. This is Linux's IRQF_SHARED with IRQF_ONESHOT and threaded
//! handlers.
//!
//! Before irq-share-1 the line kept one count, and `wait` swapped it to
//! 0: the first driver to wake took it, the other went back to sleep
//! without looking at its device, and the first driver's next wait let
//! the line through. If the second device's pin was the one raised, the
//! line fired again at once and the second driver heard it then - late,
//! at the cost of a second interrupt, and only if the first driver did
//! not take that one too: two drivers racing for one count, the second
//! could go on missing it while the first kept winning.
//!
//! The rule kept here, with atomics only (the handler calls `fire`):
//! - each holder has a slot of its own, with its own count; `fire` adds
//!   one to every held slot;
//! - a holder takes only its own count (`take`);
//! - the line may be let through only when no held slot has a count
//!   (`all_taken`) - a holder still to hear of a firing keeps it off;
//! - a holder that goes (its last handle closed, its driver ended)
//!   gives up its slot and its count: else a line whose driver died
//!   with a firing unheard would stay off for good;
//! - a firing with no holder at all is kept (`orphans`) and given to
//!   the first holder to come - as the one count did, so an interrupt
//!   that arrives before its driver asks for it is not lost.
//!
//! The trade-off, as Linux's: a holder that never comes back to wait
//! keeps a shared line off for every other holder. A driver that holds a
//! line must wait on it.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The most holders of one line. PCI's four pins per slot, and a few
/// devices behind one bridge share an input at most; eight is plenty,
/// and one word's bits.
pub const SHARERS: usize = 8;

pub struct Sharers {
    /// Which slots are held, one bit each.
    held: AtomicU32,
    /// Each slot's firings not yet taken.
    pending: [AtomicU64; SHARERS],
    /// Firings with no holder, for the first to come.
    orphans: AtomicU64,
}

impl Default for Sharers {
    fn default() -> Self {
        Self::new()
    }
}

impl Sharers {
    pub const fn new() -> Sharers {
        Sharers { held: AtomicU32::new(0), pending: [const { AtomicU64::new(0) }; SHARERS], orphans: AtomicU64::new(0) }
    }

    /// A slot for a new holder; None if every slot is held. The first
    /// holder of a line nobody held gets the firings that came meanwhile.
    pub fn join(&self) -> Option<usize> {
        let mut held = self.held.load(Ordering::Acquire);
        loop {
            let slot = (!held).trailing_zeros() as usize;
            if slot >= SHARERS {
                return None;
            }
            match self.held.compare_exchange_weak(held, held | 1 << slot, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let inherited = if held == 0 { self.orphans.swap(0, Ordering::AcqRel) } else { 0 };
                    // Added, not stored: a firing between the bit set
                    // above and here is this holder's too, and a store
                    // would lose it. What `leave` left is 0, or at worst
                    // one firing counted as it left - a wake for nothing,
                    // which a driver checking its device shrugs off,
                    // where a lost one would not be.
                    self.pending[slot].fetch_add(inherited, Ordering::AcqRel);
                    return Some(slot);
                }
                Err(now) => held = now,
            }
        }
    }

    /// Slot `slot`'s holder is gone: its slot and its count given up.
    /// True if no held slot has a count now - the line may be let
    /// through (the one who left may have been the last not to hear).
    pub fn leave(&self, slot: usize) -> bool {
        if slot < SHARERS {
            self.pending[slot].store(0, Ordering::Release);
            self.held.fetch_and(!(1 << slot), Ordering::AcqRel);
        }
        self.all_taken()
    }

    /// From the interrupt handler: one more firing for every holder.
    pub fn fire(&self) {
        let held = self.held.load(Ordering::Acquire);
        if held == 0 {
            self.orphans.fetch_add(1, Ordering::AcqRel);
            return;
        }
        for (slot, pending) in self.pending.iter().enumerate() {
            if held & 1 << slot != 0 {
                pending.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    /// Slot `slot`'s firings, taken: how many since it last took them.
    pub fn take(&self, slot: usize) -> u64 {
        self.pending.get(slot).map_or(0, |p| p.swap(0, Ordering::AcqRel))
    }

    /// Whether slot `slot` has a firing not yet taken.
    pub fn pending(&self, slot: usize) -> bool {
        self.pending.get(slot).is_some_and(|p| p.load(Ordering::Acquire) > 0)
    }

    /// Whether every holder has taken every firing: only then may a line
    /// switched off when it fired be let through again. With no holder,
    /// whether nothing is kept for the first to come.
    pub fn all_taken(&self) -> bool {
        let held = self.held.load(Ordering::Acquire);
        if held == 0 {
            return self.orphans.load(Ordering::Acquire) == 0;
        }
        self.pending.iter().enumerate().all(|(slot, p)| held & 1 << slot == 0 || p.load(Ordering::Acquire) == 0)
    }

    /// How many hold the line.
    pub fn holders(&self) -> u32 {
        self.held.load(Ordering::Acquire).count_ones()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_holder_of_a_shared_line_hears_each_firing() {
        let s = Sharers::new();
        let (a, b) = (s.join().unwrap(), s.join().unwrap());
        assert_ne!(a, b);
        s.fire();
        assert!(s.pending(a) && s.pending(b), "both woken");
        assert_eq!(s.take(a), 1);
        assert!(s.pending(b), "the first to take leaves the other's firing alone");
        assert!(!s.all_taken(), "the line stays off: b has not looked at its device");
        assert_eq!(s.take(b), 1);
        assert!(s.all_taken(), "both back to wait: the line may be let through");
    }

    #[test]
    fn a_holder_that_goes_no_longer_keeps_the_line_off() {
        let s = Sharers::new();
        let (a, b) = (s.join().unwrap(), s.join().unwrap());
        s.fire();
        assert_eq!(s.take(a), 1);
        assert!(!s.all_taken());
        assert!(s.leave(b), "b's driver ended with the firing unheard: the line may go on");
        s.fire();
        assert_eq!(s.take(a), 1, "only a hears now");
        assert_eq!(s.holders(), 1);
        let c = s.join().unwrap();
        assert_eq!(c, b, "the slot is given again");
        assert!(!s.pending(c), "a newcomer to a held line starts with nothing");
    }

    #[test]
    fn a_holder_that_never_takes_keeps_a_shared_line_off() {
        let s = Sharers::new();
        let (a, _b) = (s.join().unwrap(), s.join().unwrap());
        for _ in 0..3 {
            s.fire();
            s.take(a);
            assert!(!s.all_taken(), "the trade-off: b never comes back to wait");
        }
    }

    #[test]
    fn firings_before_any_holder_go_to_the_first() {
        let s = Sharers::new();
        assert!(s.all_taken());
        s.fire();
        s.fire();
        assert!(!s.all_taken(), "kept for whoever comes");
        let a = s.join().unwrap();
        assert_eq!(s.take(a), 2);
        let b = s.join().unwrap();
        assert!(!s.pending(b));
        assert!(s.all_taken());
    }

    #[test]
    fn one_holder_counts_as_the_single_count_did() {
        let s = Sharers::new();
        let a = s.join().unwrap();
        for _ in 0..5 {
            s.fire();
        }
        assert_eq!(s.take(a), 5);
        assert_eq!(s.take(a), 0);
        assert!(s.all_taken());
    }

    #[test]
    fn slots_run_out_at_sharers() {
        let s = Sharers::new();
        let slots: [Option<usize>; SHARERS] = core::array::from_fn(|_| s.join());
        assert!(slots.iter().all(Option::is_some));
        assert_eq!(s.join(), None);
        assert!(s.leave(3));
        assert_eq!(s.join(), Some(3));
        assert!(s.leave(SHARERS + 1), "a slot out of range changes nothing");
        assert_eq!(s.holders(), SHARERS as u32);
    }
}
