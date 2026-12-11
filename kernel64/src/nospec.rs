//! Indexes that speculation cannot carry out of bounds (K278, Spectre
//! variant 1).
//!
//! A bounds check is a branch, and a CPU guesses branches: given a
//! number from a program, the kernel may run on speculatively past
//! `if n < len` with `n` far out of range, load `table[n]` - anywhere in
//! memory - and then load something whose address depends on what it
//! read. The guess is undone, but not the second load's trace in the
//! cache, which the program can time: one byte of the kernel's memory,
//! read out ("bounds check bypass"). Each place a program's number
//! picks an entry from a table, and the entry is then followed (a
//! handle's slot, a call number's jump), is such a gadget.
//!
//! The cure, as Linux's `array_index_nospec`: after the bounds check,
//! the index is ANDed with a mask that is all ones when it is in range
//! and zero when not - computed with no branch, from the carry flag, so
//! there is nothing to guess. A speculative run past the check then
//! reads entry 0, which is the program's own business, never memory
//! beyond the table.
//!
//! Use: `let i = nospec::index(i, table.len());` right before the load,
//! after the check that refuses an index out of range (the mask is not
//! a check: out of range, it gives 0).

/// All ones if `index < len`, else zero - with no branch for the CPU to
/// guess, and on AArch64 a CSDB, so that no speculation uses the mask
/// before it is known.
#[inline(always)]
pub fn mask(index: usize, len: usize) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let mask: usize;
        // SAFETY: two instructions on registers: cmp sets CF when
        // index < len (unsigned), and sbb of a register from itself
        // leaves -CF - all ones, or zero.
        unsafe {
            core::arch::asm!(
                "cmp {index}, {len}",
                "sbb {mask}, {mask}",
                index = in(reg) index,
                len = in(reg) len,
                mask = out(reg) mask,
                options(pure, nomem, nostack),
            );
        }
        mask
    }
    #[cfg(target_arch = "aarch64")]
    {
        let mask: usize;
        // SAFETY: registers only: cmp clears C when index < len (a
        // borrow), ngc then gives 0 - 0 - !C: all ones, or zero; csdb
        // (hint #20) keeps speculation from using the mask before the
        // comparison is resolved.
        unsafe {
            core::arch::asm!(
                "cmp {index}, {len}",
                "ngc {mask}, xzr",
                "hint #20",
                index = in(reg) index,
                len = in(reg) len,
                mask = out(reg) mask,
                options(pure, nomem, nostack),
            );
        }
        mask
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        // Elsewhere (host tools only): the same value, without the
        // guarantee - the compiler may branch.
        0usize.wrapping_sub(usize::from(index < len))
    }
}

/// `index` if it is below `len`, else 0 - and never, even speculatively,
/// anything at or above `len`. Call it after the bounds check, on the
/// value that is then used.
#[inline(always)]
pub fn index(index: usize, len: usize) -> usize {
    index & mask(index, len)
}

/// The same for a u64, as system calls pass numbers.
#[inline(always)]
pub fn index_u64(index: u64, len: u64) -> u64 {
    // usize is 64 bits on both of the kernel's CPUs.
    self::index(index as usize, len as usize) as u64
}

/// `slice.get(i)`, with the index masked after the check: None if `i`
/// is out of range, as `get` - and no entry past the end even when the
/// CPU guesses the check wrong.
#[inline(always)]
pub fn get<T>(slice: &[T], i: usize) -> Option<&T> {
    let len = slice.len();
    if i < len {
        slice.get(index(i, len))
    } else {
        None
    }
}

/// `slice.get_mut(i)`, the same way.
#[inline(always)]
pub fn get_mut<T>(slice: &mut [T], i: usize) -> Option<&mut T> {
    let len = slice.len();
    if i < len {
        slice.get_mut(index(i, len))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_in_range_is_kept_and_one_out_of_range_is_zero() {
        for len in [1usize, 2, 7, 64, 1 << 20, usize::MAX] {
            for i in [0usize, 1, len.saturating_sub(1), len, len.saturating_add(1), usize::MAX / 2, usize::MAX] {
                let expected = if i < len { i } else { 0 };
                assert_eq!(index(i, len), expected, "index({i}, {len})");
                assert_eq!(mask(i, len), if i < len { usize::MAX } else { 0 }, "mask({i}, {len})");
            }
        }
        assert_eq!(index(5, 0), 0, "nothing is in range of an empty table");
        assert_eq!(index_u64(127, 128), 127);
        assert_eq!(index_u64(128, 128), 0);
        assert_eq!(index_u64(u64::MAX, 128), 0);
    }

    #[test]
    fn get_is_slices_get() {
        let mut table = [10, 20, 30];
        for i in [0usize, 1, 2, 3, 4, usize::MAX] {
            assert_eq!(get(&table, i), table.get(i));
        }
        *get_mut(&mut table, 1).unwrap() = 21;
        assert_eq!(table, [10, 21, 30]);
        assert!(get_mut(&mut table, 3).is_none());
        assert!(get::<u8>(&[], 0).is_none());
    }
}
