//! Frames zeroed ahead of need by idle CPUs (spawn-6, K212 step 4).
//!
//! Every page a program writes first - its `.bss` (spawn-4), its stack,
//! its heap - needs a frame of zeros, and the page fault zeroed it there
//! and then: 4 KiB of stores on the path of the program that waits. A
//! CPU with nothing to run zeroes a few frames ahead instead, each into
//! its own small pool; a fault on that CPU takes one ready, and zeroes
//! only when the pool is empty.
//!
//! The rules it keeps (K212's, the user's): the zeroing is the idle
//! loop's, a frame at a time, with interrupts on and no lock held - so a
//! woken thread waits for one frame's zeroing at most, and the input and
//! display path is never held up; the pools are small and filled only
//! while the machine has plenty free, so they never take what a program
//! or the kernel needs.

/// How many frames a pool holds when zeroing ahead is on: 32, 128 KiB
/// with 4 KiB pages. A start of a small program touches about this many
/// new pages.
pub const CAPACITY: usize = 32;

/// Frames each CPU keeps zeroed: 0 - off - unless the kernel is built
/// with the `zero-ahead` feature (the coordinator, 2026-12-10). Measured
/// on the host, a fault saves about 0.4 us with it, under 0.2 % of a
/// small program's start, and the frame it gets is cold in the cache. So
/// it ships off, as code that costs nothing, and the night's `schedbench`
/// run with it on decides (journal NNN-spawn-6).
pub const AHEAD: usize = if cfg!(feature = "zero-ahead") { CAPACITY } else { 0 };

/// No zeroing ahead unless programs could still take this many frames
/// beyond the pool (8 MiB with 4 KiB pages): when memory is short, the
/// frames are left to whoever asks.
pub const MARGIN: usize = 2048;

/// One CPU's frames, zeroed, as physical addresses: at most N.
pub struct Ahead<const N: usize> {
    frames: [u64; N],
    count: usize,
}

impl<const N: usize> Ahead<N> {
    pub const fn new() -> Ahead<N> {
        Ahead { frames: [0; N], count: 0 }
    }

    /// A zeroed frame, if there is one.
    pub fn take(&mut self) -> Option<u64> {
        self.count = self.count.checked_sub(1)?;
        Some(self.frames[self.count])
    }

    /// Keeps a frame just zeroed; gives it back if the pool is full.
    pub fn put(&mut self, frame: u64) -> Result<(), u64> {
        if self.count == N {
            return Err(frame);
        }
        self.frames[self.count] = frame;
        self.count += 1;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_full(&self) -> bool {
        self.count == N
    }
}

impl<const N: usize> Default for Ahead<N> {
    fn default() -> Self {
        Ahead::new()
    }
}

/// Whether an idle CPU should zero one more frame ahead: its pool is not
/// full, and with one more frame taken programs could still take MARGIN
/// beyond the kernel's reserve (`free` and `reserve` as the frame
/// allocator has them).
pub fn worth_zeroing<const N: usize>(pool: &Ahead<N>, free: usize, reserve: usize) -> bool {
    !pool.is_full() && free > reserve.saturating_add(MARGIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_gives_back_what_it_was_given() {
        let mut pool = Ahead::<CAPACITY>::new();
        assert_eq!(pool.take(), None, "empty: the fault zeroes its own");
        for n in 0..CAPACITY as u64 {
            assert_eq!(pool.put(n * 4096), Ok(()));
        }
        assert!(pool.is_full());
        assert_eq!(pool.put(0x99000), Err(0x99000), "full: the frame goes back");
        let mut taken = 0;
        while let Some(frame) = pool.take() {
            assert!(frame < CAPACITY as u64 * 4096);
            taken += 1;
        }
        assert_eq!(taken, CAPACITY);
        assert!(pool.is_empty());
    }

    #[test]
    fn zeroing_ahead_stops_when_memory_is_short() {
        let mut pool = Ahead::<CAPACITY>::new();
        let reserve = 1000;
        assert!(worth_zeroing(&pool, reserve + MARGIN + 1, reserve));
        assert!(!worth_zeroing(&pool, reserve + MARGIN, reserve), "at the margin: left for programs");
        assert!(!worth_zeroing(&pool, 10, reserve), "below the reserve");
        assert!(!worth_zeroing(&pool, usize::MAX, usize::MAX), "no overflow");
        while pool.put(0).is_ok() {}
        assert!(!worth_zeroing(&pool, usize::MAX, 0), "full: nothing to do");
    }

    #[test]
    fn off_by_default() {
        // Built without `zero-ahead` (as every test and normal build is):
        // a pool of none, always full, so nothing is ever zeroed ahead.
        if !cfg!(feature = "zero-ahead") {
            assert_eq!(AHEAD, 0);
            let pool = Ahead::<AHEAD>::new();
            assert!(pool.is_full() && !worth_zeroing(&pool, usize::MAX, 0));
        }
    }
}
