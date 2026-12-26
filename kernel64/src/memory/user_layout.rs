//! Where things go in a program's half of the address space, per CPU
//! (K25's areas; k169-sv39-1 for RISC-V's).
//!
//! The half itself - its end, and where the main stack ends - is the
//! ABI's (`abi::user_space`). Inside it the kernel chooses (process.rs):
//!
//! ```text
//!   4 MiB            a program linked at a fixed address (most C)
//!   program_area     a position-independent program, at a random place
//!   mapping_area     memory objects, reserved memory, late images;
//!                    searched from a random base in its first quarter
//!   ...
//!   stack_top        the main stack ends here, up to 64 MiB lower with
//!                    ASLR, and is at most abi::stack::MAX long
//!   end              the kernel's half (or nothing) above
//! ```
//!
//! Two shapes. `WIDE` is the 128 TiB half of four-level tables, on the
//! PC, AArch64 and LoongArch. `SV39` is the 256 GiB half every RISC-V 64
//! hart with an MMU has: the user's choice of 2026-12-24 (k169-2's
//! journal, option (a)) was one layout for every RISC-V 64 machine,
//! Sv39 or Sv48, so the areas shrink with the half. Both are defined on
//! every build, so the host tests check the RISC-V numbers too.

use core::ops::Range;

use abi::user_space::Shape;

/// One CPU's areas, inside its half.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserLayout {
    /// The half: its end and the main stack's top (the ABI's).
    pub space: Shape,
    /// Where a position-independent program is put (K25).
    pub program_area: Range<u64>,
    /// Where memory objects are mapped and reserved memory goes.
    pub mapping_area: Range<u64>,
}

/// How far below `stack_top` ASLR may move a stack's end (process.rs's
/// `randomized_layout`): 64 MiB.
pub const STACK_SLIDE: u64 = 64 << 20;

/// The PC's, AArch64's and LoongArch's: unchanged by k169-sv39-1.
pub const WIDE: UserLayout = UserLayout {
    space: abi::user_space::WIDE,
    // 1 TiB from 4 GiB: far from a fixed program's 4 MiB.
    program_area: 0x1_0000_0000..0x101_0000_0000,
    // 96 TiB from 16 TiB, ending 16 TiB below the stack.
    mapping_area: 0x0000_1000_0000_0000..0x0000_7000_0000_0000,
};

/// RISC-V 64's, Sv39 or Sv48 (k169-sv39-1): the same order in 256 GiB.
pub const SV39: UserLayout = UserLayout {
    space: abi::user_space::SV39,
    // 32 GiB from 4 GiB: 2^23 places for a program of 4 KiB alignment
    // (the PC has 2^28).
    program_area: 0x1_0000_0000..0x9_0000_0000,
    // 160 GiB from 64 GiB, ending 32 GiB below the stack: the most of
    // the half, with a gap on each side as wide as the PC's are in
    // proportion. Its first quarter, ASLR's bases, is 40 GiB: 2^23.3
    // page-aligned bases (the PC's 24 TiB, 2^32.6).
    mapping_area: 0x10_0000_0000..0x38_0000_0000,
};

/// The CPU this is built for.
pub const NATIVE: UserLayout = if cfg!(target_arch = "riscv64") { SV39 } else { WIDE };

impl UserLayout {
    /// Where ASLR may start the mapping area's search (process.rs's
    /// `randomized_layout`): its first quarter.
    pub const fn aslr_bases(&self) -> Range<u64> {
        let start = self.mapping_area.start;
        start..start + (self.mapping_area.end - start) / 4
    }

    /// The lowest a main stack can reach: its top moved down by ASLR as
    /// far as it goes, less the biggest stack a program may ask for and
    /// the unmapped page below it.
    pub const fn lowest_stack(&self, page: u64) -> u64 {
        self.space.stack_top - STACK_SLIDE - abi::stack::MAX - page
    }

    /// Whether the areas are in order inside the half, page-aligned, and
    /// big enough for what is put in them (the checks the tests make;
    /// a `const` assertion in process.rs makes them for the build's own).
    pub const fn is_consistent(&self, page: u64) -> bool {
        let p = &self.program_area;
        let m = &self.mapping_area;
        let aligned = p.start % page == 0 && p.end % page == 0 && m.start % page == 0 && m.end % page == 0;
        aligned
            // A fixed program's 4 MiB, and its 1 GiB at most, below the
            // program area.
            && p.start >= crate::elf::MEMORY_MAX + (4 << 20)
            // Room for the biggest program, more than once.
            && p.end - p.start >= 2 * crate::elf::MEMORY_MAX
            // The program area, then the mapping area, with a gap, then
            // the stack: a mapping never meets a program or a stack.
            && p.end < m.start
            && m.end < self.lowest_stack(page)
            && self.space.stack_top < self.space.end
            // ASLR's quarter has room to move, a page at a time.
            && (m.end - m.start) / 4 >= page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::addr::PAGE_SIZE;

    #[test]
    fn both_layouts_are_in_order_and_fit_their_half() {
        // With 4 KiB pages, and AArch64's 64 KiB (K205): aligned either way.
        for page in [PAGE_SIZE, 64 << 10] {
            assert!(WIDE.is_consistent(page));
            assert!(SV39.is_consistent(page));
        }
    }

    #[test]
    fn the_wide_layout_is_what_process_rs_always_had() {
        // k169-sv39-1 moved the numbers here; the PC's must not change.
        assert_eq!(WIDE.program_area, 0x1_0000_0000..0x101_0000_0000);
        assert_eq!(WIDE.mapping_area, 0x0000_1000_0000_0000..0x0000_7000_0000_0000);
        assert_eq!(WIDE.aslr_bases(), 0x0000_1000_0000_0000..0x0000_2800_0000_0000, "selftest/user.rs's old range");
        if !cfg!(target_arch = "riscv64") {
            assert_eq!(NATIVE, WIDE);
        }
    }

    #[test]
    fn every_riscv_area_is_in_sv39s_lower_half() {
        assert_eq!(SV39.space.end, 1 << 38);
        for address in [SV39.program_area.end, SV39.mapping_area.end, SV39.space.stack_top] {
            assert!(address < SV39.space.end && address >> 38 == 0, "{address:#x}");
        }
        assert_eq!(SV39.aslr_bases(), 0x10_0000_0000..0x1A_0000_0000);
        assert_eq!(SV39.mapping_area.end - SV39.mapping_area.start, 160 << 30, "the journal's 160 GiB");
    }

    #[test]
    fn a_layout_out_of_order_is_caught() {
        // Hand-made mistakes the consistency check must see.
        let mut overlapping = SV39;
        overlapping.mapping_area.start = SV39.program_area.end - PAGE_SIZE;
        assert!(!overlapping.is_consistent(PAGE_SIZE));
        let mut into_the_stack = SV39;
        into_the_stack.mapping_area.end = SV39.space.stack_top - (1 << 30);
        assert!(!into_the_stack.is_consistent(PAGE_SIZE));
        let mut wide_areas_in_a_small_half = WIDE;
        wide_areas_in_a_small_half.space = abi::user_space::SV39;
        assert!(!wide_areas_in_a_small_half.is_consistent(PAGE_SIZE), "the PC's areas do not fit 256 GiB");
        let mut unaligned = SV39;
        unaligned.program_area.end += 1;
        assert!(!unaligned.is_consistent(PAGE_SIZE));
    }
}
