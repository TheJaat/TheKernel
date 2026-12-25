//! 64-bit atomics through locks, for a CPU that has none (K175,
//! k175-rv32-1: the user's decision "RV32 with locks").
//!
//! RV32's A extension has 32-bit `lr`/`sc` and AMOs only. The kernel and
//! the programs use `AtomicU64` in hundreds of places, so RV32's targets
//! say `max-atomic-width` 64 and LLVM turns each 64-bit atomic into a
//! call: `__atomic_load_8`, `__atomic_store_8`, `__atomic_exchange_8`,
//! `__atomic_compare_exchange_8`, `__atomic_fetch_{add,sub,and,or,xor,
//! nand}_8` (max and min become a loop of compare-exchange). Bare metal
//! has no library with them; each side defines them (the kernel in
//! arch/riscv64/atomic64.rs, the programs in user/'s library), and both
//! do the work here: a table of `LOCKS` spinlocks of 32 bits, a u64's
//! lock picked by its address, the u64 read and written under it.
//!
//! What a side adds is what keeps a lock holder from being stopped by
//! something that wants the same lock on the same CPU: the kernel takes
//! the lock with interrupts off; a program's thread can be preempted
//! (another thread then spins until it runs again - slow, never stuck)
//! but a signal handler that uses a 64-bit atomic while its thread holds
//! that lock would wait for ever, as with libatomic's locks.
//!
//! **Only for memory one side uses.** The kernel's locks and a program's
//! are different tables in different address spaces, so a u64 the
//! kernel writes and a program reads - the log and trace rings - is not
//! made atomic by this: those rings have layouts of their own on RV32
//! (log.rs, trace.rs).
//!
//! Every operation is sequentially consistent, whatever ordering was
//! asked for: a full fence on both sides of the locked part.

use core::sync::atomic::{fence, AtomicU32, Ordering};

/// How many locks: u64s at different addresses mostly take different
/// ones, so CPUs touching different counters rarely wait for each other.
pub const LOCKS: usize = 64;

/// The locks.
pub struct Table {
    locks: [AtomicU32; LOCKS],
}

impl Default for Table {
    fn default() -> Table {
        Table::new()
    }
}

/// The lock of the u64 at `address`: by its 8-byte word, so both halves
/// of one u64 (and any 4-byte-aligned u64) are under the same lock.
pub const fn lock_of(address: usize) -> usize {
    // Bits 3 and up, folded so that u64s a page apart spread too.
    let word = address >> 3;
    (word ^ (word >> 6) ^ (word >> 12)) % LOCKS
}

impl Table {
    pub const fn new() -> Table {
        Table { locks: [const { AtomicU32::new(0) }; LOCKS] }
    }

    /// Runs `f` on the u64 at `address` under its lock.
    ///
    /// # Safety
    /// `address` is valid for reads and writes of a u64, 4-byte aligned
    /// at least, and every atomic access to it goes through this table.
    #[inline]
    unsafe fn with<R>(&self, address: *mut u64, f: impl FnOnce(*mut u64) -> R) -> R {
        let lock = &self.locks[lock_of(address as usize)];
        while lock.compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while lock.load(Ordering::Relaxed) != 0 {
                core::hint::spin_loop();
            }
        }
        fence(Ordering::SeqCst);
        let result = f(address);
        fence(Ordering::SeqCst);
        lock.store(0, Ordering::Release);
        result
    }

    /// # Safety
    /// As for every operation: see `with`.
    pub unsafe fn load(&self, address: *mut u64) -> u64 {
        // SAFETY: the caller's promise; under the u64's lock.
        unsafe { self.with(address, |p| p.read_volatile()) }
    }

    /// # Safety
    /// See `with`.
    pub unsafe fn store(&self, address: *mut u64, value: u64) {
        // SAFETY: as `load`.
        unsafe { self.with(address, |p| p.write_volatile(value)) }
    }

    /// The old value; `value` stored.
    ///
    /// # Safety
    /// See `with`.
    pub unsafe fn exchange(&self, address: *mut u64, value: u64) -> u64 {
        // SAFETY: as `load`.
        unsafe { self.update(address, |_| value) }
    }

    /// `desired` stored if the u64 was `*expected`; else `*expected` is
    /// set to what it was. True if stored.
    ///
    /// # Safety
    /// See `with`; `expected` valid for a read and a write.
    pub unsafe fn compare_exchange(&self, address: *mut u64, expected: *mut u64, desired: u64) -> bool {
        // SAFETY: as `load`; `expected` is the caller's to give.
        unsafe {
            let want = expected.read();
            let found = self.with(address, |p| {
                let found = p.read_volatile();
                if found == want {
                    p.write_volatile(desired);
                }
                found
            });
            if found != want {
                expected.write(found);
            }
            found == want
        }
    }

    /// The old value; `f(old)` stored.
    ///
    /// # Safety
    /// See `with`.
    pub unsafe fn update(&self, address: *mut u64, f: impl FnOnce(u64) -> u64) -> u64 {
        // SAFETY: as `load`.
        unsafe {
            self.with(address, |p| {
                let old = p.read_volatile();
                p.write_volatile(f(old));
                old
            })
        }
    }
}

/// The libcalls LLVM makes, over a table and a guard: `$guard` is an
/// expression run before each operation whose value is dropped after it
/// (the kernel's: interrupts off, then as they were; a program's: `()`).
/// One use per program image (the symbols are global).
#[macro_export]
macro_rules! atomic64_libcalls {
    ($table:expr, $guard:expr) => {
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_load_8(address: *mut u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: LLVM's call for an atomic load of a valid u64.
            unsafe { $table.load(address) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_store_8(address: *mut u64, value: u64, _order: i32) {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.store(address, value) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_exchange_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.exchange(address, value) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_compare_exchange_8(address: *mut u64, expected: *mut u64, desired: u64, _success: i32, _failure: i32) -> bool {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.compare_exchange(address, expected, desired) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_add_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| old.wrapping_add(value)) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_sub_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| old.wrapping_sub(value)) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_and_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| old & value) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_or_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| old | value) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_xor_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| old ^ value) }
        }
        #[no_mangle]
        pub unsafe extern "C" fn __atomic_fetch_nand_8(address: *mut u64, value: u64, _order: i32) -> u64 {
            let _guard = $guard;
            // SAFETY: as above.
            unsafe { $table.update(address, |old| !(old & value)) }
        }
    };
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::sync::Arc;
    use std::vec::Vec;

    /// A u64 on the heap, shared by threads by its address.
    struct Cell(core::cell::UnsafeCell<u64>);
    // SAFETY: every access is through the table.
    unsafe impl Sync for Cell {}
    impl Cell {
        fn at(&self) -> *mut u64 {
            self.0.get()
        }
    }

    #[test]
    fn each_operation_does_what_its_name_says() {
        let table = Table::new();
        let cell = Cell(core::cell::UnsafeCell::new(0));
        let p = cell.at();
        // SAFETY: `cell` is valid and only reached through `table`.
        unsafe {
            table.store(p, 0x1_0000_0002);
            assert_eq!(table.load(p), 0x1_0000_0002);
            assert_eq!(table.exchange(p, 7), 0x1_0000_0002);
            assert_eq!(table.update(p, |v| v + 0xFFFF_FFFF), 7);
            assert_eq!(table.load(p), 0x1_0000_0006, "the carry into the high word");
            let mut expected = 5;
            assert!(!table.compare_exchange(p, &mut expected, 9));
            assert_eq!(expected, 0x1_0000_0006, "the value found, given back");
            assert!(table.compare_exchange(p, &mut expected, u64::MAX));
            assert_eq!(table.load(p), u64::MAX);
            assert_eq!(table.update(p, |v| v.wrapping_add(1)), u64::MAX);
            assert_eq!(table.load(p), 0, "wraps");
        }
        // No lock left held.
        assert!(table.locks.iter().all(|l| l.load(Ordering::Relaxed) == 0));
    }

    /// The libcalls themselves, as the kernel and the programs define
    /// them: the host's x86_64 never calls them (its u64 atomics are
    /// instructions), so defining them here takes nothing from it.
    mod libcalls {
        pub static LOCKS: super::Table = super::Table::new();
        crate::atomic64_libcalls!(LOCKS, ());
    }

    #[test]
    fn each_libcall_does_what_llvm_asks() {
        use libcalls::*;
        let cell = Cell(core::cell::UnsafeCell::new(0));
        let p = cell.at();
        const SEQ_CST: i32 = 5;
        // SAFETY: `cell` is valid and only reached through the calls.
        unsafe {
            __atomic_store_8(p, 0xF0F0_0000_FFFF_FFFF, SEQ_CST);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0xF0F0_0000_FFFF_FFFF);
            assert_eq!(__atomic_fetch_add_8(p, 1, SEQ_CST), 0xF0F0_0000_FFFF_FFFF);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0xF0F0_0001_0000_0000, "add, carried");
            assert_eq!(__atomic_fetch_sub_8(p, 1, SEQ_CST), 0xF0F0_0001_0000_0000);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0xF0F0_0000_FFFF_FFFF, "sub, borrowed");
            __atomic_fetch_and_8(p, 0xFF00_FF00_FF00_FF00, SEQ_CST);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0xF000_0000_FF00_FF00, "and");
            __atomic_fetch_or_8(p, 0x0000_0000_0000_00FF, SEQ_CST);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0xF000_0000_FF00_FFFF, "or");
            __atomic_fetch_xor_8(p, 0xFFFF_0000_0000_0000, SEQ_CST);
            assert_eq!(__atomic_load_8(p, SEQ_CST), 0x0FFF_0000_FF00_FFFF, "xor");
            __atomic_fetch_nand_8(p, 0x0F0F_0000_0000_0F0F, SEQ_CST);
            assert_eq!(__atomic_load_8(p, SEQ_CST), !(0x0FFF_0000_FF00_FFFFu64 & 0x0F0F_0000_0000_0F0F), "nand");
            assert_eq!(__atomic_exchange_8(p, 42, SEQ_CST), !(0x0FFF_0000_FF00_FFFFu64 & 0x0F0F_0000_0000_0F0F));
            let mut expected = 41;
            assert!(!__atomic_compare_exchange_8(p, &mut expected, 1, SEQ_CST, SEQ_CST));
            assert_eq!(expected, 42);
            assert!(__atomic_compare_exchange_8(p, &mut expected, 1 << 40, SEQ_CST, SEQ_CST));
            assert_eq!(__atomic_load_8(p, SEQ_CST), 1 << 40);
        }
        assert!(LOCKS.locks.iter().all(|l| l.load(Ordering::Relaxed) == 0));
    }

    #[test]
    fn both_halves_of_a_u64_share_a_lock_and_neighbours_do_not() {
        let base = 0x8040_1000usize;
        assert_eq!(lock_of(base), lock_of(base + 4), "the two halves");
        let distinct: std::collections::BTreeSet<_> = (0..LOCKS).map(|n| lock_of(base + 8 * n)).collect();
        assert_eq!(distinct.len(), LOCKS, "64 consecutive u64s, 64 locks");
        // A page apart: not all on one lock.
        let pages: std::collections::BTreeSet<_> = (0..16).map(|n| lock_of(base + 4096 * n)).collect();
        assert!(pages.len() > 8, "{pages:?}");
    }

    #[test]
    fn increments_from_many_threads_are_not_lost() {
        let table = Arc::new(Table::new());
        // Two counters on one lock, one on another, and the counters'
        // high words crossed (a torn update would show).
        let cells: Arc<Vec<Cell>> = Arc::new((0..3).map(|_| Cell(core::cell::UnsafeCell::new(0xFFFF_0000))).collect());
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let (table, cells) = (table.clone(), cells.clone());
                std::thread::spawn(move || {
                    for n in 0..50_000u64 {
                        let cell = &cells[(n as usize + t) % 3];
                        // SAFETY: the cells outlive the threads (Arc).
                        unsafe {
                            if n % 2 == 0 {
                                table.update(cell.at(), |v| v + 1);
                            } else {
                                let mut seen = table.load(cell.at());
                                while !table.compare_exchange(cell.at(), &mut seen, seen + 1) {}
                            }
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // SAFETY: the threads are gone.
        let total: u64 = cells.iter().map(|c| unsafe { table.load(c.at()) } - 0xFFFF_0000).sum();
        assert_eq!(total, 4 * 50_000);
    }

    #[test]
    fn a_reader_never_sees_half_a_store() {
        let table = Arc::new(Table::new());
        let cell = Arc::new(Cell(core::cell::UnsafeCell::new(0)));
        let writer = {
            let (table, cell) = (table.clone(), cell.clone());
            std::thread::spawn(move || {
                for n in 0..100_000u64 {
                    // Both halves the same: n, and n again.
                    // SAFETY: the cell outlives the thread.
                    unsafe { table.store(cell.at(), n << 32 | n) };
                }
            })
        };
        for _ in 0..100_000 {
            // SAFETY: as above.
            let v = unsafe { table.load(cell.at()) };
            assert_eq!(v >> 32, v & 0xFFFF_FFFF, "torn: {v:#x}");
        }
        writer.join().unwrap();
    }
}
