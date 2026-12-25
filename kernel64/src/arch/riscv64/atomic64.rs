//! RV32's 64-bit atomics (K175, k175-rv32-1: the user's "RV32 with
//! locks"). The kernel's target says `max-atomic-width` 64, so each
//! `AtomicU64` operation is a call to one of LLVM's `__atomic_*_8`; they
//! are defined here, over abi::atomic64's table of spinlocks, with this
//! hart's interrupts off while a lock is held - so an interrupt handler
//! on the same hart never waits for a lock its own hart holds, and a
//! lock is held for a few instructions only.
//!
//! Nothing here may use a 64-bit atomic itself: it would call itself.

use abi::atomic64::Table;

static LOCKS: Table = Table::new();

/// Interrupts off while alive; back as they were when dropped.
struct Masked(bool);

impl Drop for Masked {
    fn drop(&mut self) {
        super::restore_interrupts(self.0);
    }
}

abi::atomic64_libcalls!(LOCKS, Masked(super::disable_interrupts()));
