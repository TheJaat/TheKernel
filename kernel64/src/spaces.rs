//! Tags for address spaces (K71): a switch between processes keeps what
//! the CPU remembers of each.
//!
//! A CPU remembers translations (its TLB) for the tables it runs. Until
//! K71 a switch to another process made it forget them all: on x86 a
//! write of CR3 does, and on AArch64 `activate` said `tlbi vmalle1`. A
//! process switched back to then paid a walk of its tables for every
//! page it touched again.
//!
//! Both CPUs can tag what they remember with a number for the address
//! space - a PCID on x86 (12 bits of CR3), an ASID on AArch64 (bits
//! 48-55 of TTBR1: TCR_EL1.A1 is 1, K94) - and keep the entries of several tags at once. A
//! switch then loads the new tables with their tag and forgets nothing.
//!
//! Each process gets a tag from a pool of 255 (1 to 255) while it lives,
//! and gives it back when it ends - 127 (1 to 127) on AArch64 with
//! separate tables (K94): each process's user side has the tag with bit
//! 7 set, and tags 128 to 255 are kept back (`keep_back_from`). Tag 0 is
//! the kernel's tables, and any process's past the last: those are
//! forgotten at every switch, as before.
//!
//! What must still be forgotten:
//!
//!   - a tag given to another process: its entries are the last owner's.
//!     Each CPU keeps, for each tag, which address space (a number never
//!     used twice, `Space::id`) it last ran with it, and at which
//!     generation. A switch to a tag whose record is not this space at
//!     its current generation forgets that tag's entries first.
//!   - on x86, a page taken out while a CPU was running another process:
//!     the shootdown (tlb.rs) only interrupts the CPUs running the tables
//!     now. So every shootdown moves the space to a new generation, and a
//!     CPU that ran it before forgets its tag when it next runs it. On
//!     AArch64 every page taken out is forgotten by every CPU at once, for
//!     every tag (`tlbi vaae1is`), so the generation does not move there.
//!
//! The ordering that makes the generation safe: a shootdown moves the
//! generation, then reads which CPUs run the tables (threads.rs, SeqCst
//! both); a switch writes that it runs them, then reads the generation.
//! Either the shootdown sees the CPU, and interrupts it, or the CPU sees
//! the new generation, and forgets.

use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use kernel64::smp::MAX_CPUS;

use crate::irqlock::IrqLock;

/// Tags 1 to TAGS are given to processes.
pub const TAGS: usize = 255;

/// An address space's tag and the facts the switch needs.
pub struct Space {
    /// Never the same for two spaces, so a record names one space even
    /// after its tag passed to another.
    id: u64,
    /// 0: none (the pool was empty, or given back by `release`);
    /// forgotten at every switch.
    tag: AtomicU16,
    /// Moved by every shootdown of its tables on x86 (above).
    generation: AtomicU64,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The free tags: bit n is tag n + 1.
static FREE: IrqLock<[u64; TAGS.div_ceil(64)]> = IrqLock::new(free_at_start());

const fn free_at_start() -> [u64; TAGS.div_ceil(64)] {
    let mut words = [u64::MAX; TAGS.div_ceil(64)];
    // The bits past the last tag are not tags.
    let spare = words.len() * 64 - TAGS;
    if spare > 0 {
        words[words.len() - 1] = u64::MAX >> spare;
    }
    words
}

/// What each CPU last ran with each tag: (space id, generation). 0 is
/// no space. A CPU's row is read and written by that CPU, in the switch;
/// the lock is for a thread moved between CPUs, which is only slower.
static RECORDS: [IrqLock<[(u64, u64); TAGS + 1]>; MAX_CPUS] = [const { IrqLock::new([(0, 0); TAGS + 1]) }; MAX_CPUS];

impl Space {
    /// A new space, with a tag if one is free.
    pub fn new() -> Space {
        let tag = {
            let mut free = FREE.lock();
            free.iter_mut().enumerate().find(|(_, word)| **word != 0).map_or(0, |(n, word)| {
                let bit = word.trailing_zeros() as usize;
                *word &= !(1 << bit);
                (n * 64 + bit + 1) as u16
            })
        };
        Space { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), tag: AtomicU16::new(tag), generation: AtomicU64::new(0) }
    }

    /// Gives its tag back now, not when the space goes (J57): for the
    /// record an exec replaced, once none of its threads is on any CPU -
    /// a stub may live long (a parent's handle), and tags are few. A
    /// space without a tag is still correct, only forgotten at every
    /// switch.
    pub fn release(&self) {
        let tag = self.tag.swap(0, Ordering::AcqRel);
        if tag != 0 {
            free_tag(tag);
        }
    }

    /// Its tag: 0 for none.
    pub fn tag(&self) -> u16 {
        // An atomic since J57 (j57-4): an exec's stub gives its tag back
        // early (`release`), and reads 0 from then on - a stub runs no
        // thread, so a shootdown under ASID 0 for it is enough.
        self.tag.load(Ordering::Acquire)
    }

    /// A shootdown of its tables (x86): the CPUs not running them now
    /// forget them when they next do.
    pub fn moved_on(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

impl Default for Space {
    fn default() -> Space {
        Space::new()
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        self.release();
    }
}

/// Tags from `first` up are never given (K94, AArch64): with separate
/// tables each process has two ASIDs, its tag for the kernel's side and
/// the tag with bit 7 set for the user side (arch/aarch64/split.rs), so
/// only tags 1 to 127 are processes'. Once, at boot, before the first
/// space: the bits are taken out of the pool as if given for good, so
/// `free_tags` counts the same before and after any processes.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub fn keep_back_from(first: u16) {
    let mut free = FREE.lock();
    for tag in usize::from(first)..=TAGS {
        let n = tag - 1;
        free[n / 64] &= !(1 << (n % 64));
    }
}

/// A tag given back: forgotten (on AArch64 by every CPU now; on x86 by
/// each CPU when its record says another space had the tag), and free.
fn free_tag(tag: u16) {
    crate::arch::mmu::forget_tag(tag);
    let n = usize::from(tag) - 1;
    FREE.lock()[n / 64] |= 1 << (n % 64);
}

/// This CPU is about to run `space` (its tables already marked as this
/// CPU's in threads.rs): its tag, and whether the CPU must first forget
/// what it holds under it.
pub fn enter(cpu: usize, space: &Space) -> (u16, bool) {
    let tag = space.tag.load(Ordering::Acquire);
    if tag == 0 {
        return (0, true);
    }
    let now = (space.id, space.generation.load(Ordering::SeqCst));
    let mut records = RECORDS[cpu].lock();
    let record = &mut records[usize::from(tag)];
    let forget = *record != now;
    *record = now;
    (tag, forget)
}

/// Counts for the boot's report: switches that kept the TLB, and those
/// that forgot - each CPU's own, on a line of its own (k252-wake-2): two
/// counts for all, every CPU's switch to another process took their
/// line from the CPU that switched last.
struct Counts {
    kept: AtomicU64,
    forgot: AtomicU64,
}
static COUNTS: [kernel64::smp::Padded<Counts>; MAX_CPUS] =
    [const { kernel64::smp::Padded::new(Counts { kept: AtomicU64::new(0), forgot: AtomicU64::new(0) }) }; MAX_CPUS];

/// A switch on `cpu` to a process's tables, which kept the TLB's
/// entries under its tag or forgot them.
pub fn count_switch(cpu: usize, forgot: bool) {
    if let Some(counts) = COUNTS.get(cpu) {
        let counter = if forgot { &counts.forgot } else { &counts.kept };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Switches that kept the TLB, on every CPU.
pub fn kept() -> u64 {
    COUNTS.iter().map(|counts| counts.kept.load(Ordering::Relaxed)).sum()
}

/// Switches that forgot it, on every CPU.
pub fn forgot() -> u64 {
    COUNTS.iter().map(|counts| counts.forgot.load(Ordering::Relaxed)).sum()
}

/// Tags not given to a space now: for the selftest's "nothing leaked".
pub fn free_tags() -> u32 {
    FREE.lock().iter().map(|word| word.count_ones()).sum()
}
