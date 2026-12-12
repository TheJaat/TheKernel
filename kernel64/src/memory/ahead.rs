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

/// Below this many free frames beyond the reserve, every pool's frames
/// go back to the allocator (`give_back`): half the margin, so a pool is
/// not filled and emptied by turns at one count.
pub const GIVE_BACK: usize = MARGIN / 2;

/// Whether the allocator is short enough that the pools must give their
/// frames back: what they hold is then wanted by programs and by the
/// kernel, which cannot take from them.
pub fn short_of_frames(free: usize, reserve: usize) -> bool {
    free < reserve.saturating_add(GIVE_BACK)
}

/// Every CPU's pool, as the frame paths reach it (mm's locks; a model in
/// the tests).
pub trait Pools {
    fn cpus(&self) -> usize;
    /// A frame of `cpu`'s pool, waiting for its lock.
    fn take(&self, cpu: usize) -> Option<u64>;
    /// A frame of `cpu`'s pool, None at once if its lock is held - by
    /// this CPU further up, perhaps (`zero_one_ahead` asks the allocator
    /// with its pool's lock held).
    fn try_take(&self, cpu: usize) -> Option<u64>;
}

/// A frame for a program's page: this CPU's pool's (zeroed), else the
/// allocator's (`fresh`: to be zeroed - the bool), else any other CPU's
/// pool's, so that no frame zeroed ahead is out of a program's reach
/// when the allocator has none left for programs.
pub fn program_frame(pools: &impl Pools, me: usize, fresh: impl FnOnce() -> Option<u64>) -> Option<(u64, bool)> {
    if let Some(frame) = pools.take(me) {
        return Some((frame, false));
    }
    if let Some(frame) = fresh() {
        return Some((frame, true));
    }
    let cpus = pools.cpus();
    (1..cpus).map(|n| (me + n) % cpus).find_map(|cpu| pools.take(cpu)).map(|frame| (frame, false))
}

/// Every pool's frames to `free` (the allocator), skipping a pool whose
/// lock is held; how many.
pub fn give_back(pools: &impl Pools, mut free: impl FnMut(u64)) -> usize {
    let mut given = 0;
    for cpu in 0..pools.cpus() {
        while let Some(frame) = pools.try_take(cpu) {
            free(frame);
            given += 1;
        }
    }
    given
}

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

    /// Pools behind locks, as the kernel's, and an allocator that keeps
    /// a reserve programs may not take.
    struct Model {
        pools: std::vec::Vec<core::cell::RefCell<Ahead<4>>>,
        busy: core::cell::Cell<Option<usize>>,
    }

    impl Pools for Model {
        fn cpus(&self) -> usize {
            self.pools.len()
        }
        fn take(&self, cpu: usize) -> Option<u64> {
            self.pools[cpu].borrow_mut().take()
        }
        fn try_take(&self, cpu: usize) -> Option<u64> {
            if self.busy.get() == Some(cpu) {
                return None;
            }
            self.take(cpu)
        }
    }

    fn filled(cpus: usize) -> Model {
        let model = Model { pools: (0..cpus).map(|_| core::cell::RefCell::new(Ahead::new())).collect(), busy: core::cell::Cell::new(None) };
        for (cpu, pool) in model.pools.iter().enumerate() {
            for n in 0..4 {
                pool.borrow_mut().put(0x10_0000 * (cpu as u64 + 1) + n * 4096).unwrap();
            }
        }
        model
    }

    #[test]
    fn every_pooled_frame_is_handed_out_when_memory_runs_out() {
        // Three CPUs' pools full (12 frames); the allocator down to its
        // reserve: nothing more for programs.
        let model = filled(3);
        let (mut free, reserve) = (5usize, 5usize);
        let mut allocate = || {
            (free > reserve).then(|| {
                free -= 1;
                0xdead_0000
            })
        };
        let mut seen = std::collections::BTreeSet::new();
        // CPU 1 asks every time: its own four, then CPU 2's and CPU 0's.
        while let Some((frame, to_zero)) = program_frame(&model, 1, &mut allocate) {
            assert!(!to_zero, "a pooled frame is zeroed already");
            assert!(seen.insert(frame), "no frame twice");
        }
        assert_eq!(seen.len(), 12, "every pooled frame reached");
        // A fresh frame is taken before another CPU's pool, and zeroed.
        let model = filled(2);
        while model.take(1).is_some() {}
        let mut more = Some(0xbeef_0000u64);
        assert_eq!(program_frame(&model, 1, || more.take()), Some((0xbeef_0000, true)));
        assert!(program_frame(&model, 1, || None).is_some_and(|(frame, _)| frame >> 20 == 1), "then CPU 0's");
    }

    #[test]
    fn short_of_frames_every_pool_goes_back() {
        let reserve = 1000;
        assert!(!short_of_frames(reserve + GIVE_BACK, reserve));
        assert!(short_of_frames(reserve + GIVE_BACK - 1, reserve));
        assert!(short_of_frames(0, usize::MAX), "no overflow");
        // Zeroing stops above the point where pools are given back.
        assert!(GIVE_BACK < MARGIN);
        let model = filled(3);
        let mut back = std::vec::Vec::new();
        // CPU 2's lock held (its idle loop asking the allocator): skipped,
        // not waited for.
        model.busy.set(Some(2));
        assert_eq!(give_back(&model, |frame| back.push(frame)), 8);
        model.busy.set(None);
        assert_eq!(give_back(&model, |frame| back.push(frame)), 4, "the rest at the next look");
        assert_eq!(back.len(), 12);
        assert!(model.pools.iter().all(|pool| pool.borrow().is_empty()));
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
