//! Zicbom: making memory agree with a device that does not see the
//! CPUs' caches (K206, k206-1).
//!
//! AArch64 cleans and invalidates by address (`dc cvac`, `dc civac`);
//! RISC-V's base ISA has nothing of the kind, only `fence`, which orders
//! but writes nothing back. The Zicbom extension adds it, one cache
//! block at a time:
//!
//!   - `cbo.clean`: the block's dirty bytes written to memory, the copy
//!     kept - before a device reads what the CPU wrote;
//!   - `cbo.flush`: written to memory and the copy forgotten - around a
//!     device's writing, so that the CPU's next read comes from memory
//!     and no dirty line is later written back over the device's data.
//!
//! The block size is not fixed by the extension: the device tree gives
//! it (`riscv,cbom-block-size`, 64 on QEMU's `virt`). This module is the
//! part that needs no hart: which size is usable, the instructions'
//! encodings, and which block addresses cover a range. The arch code
//! (arch/riscv64's `dma_sync`) runs them.
//!
//! The firmware must let the supervisor use them (`menvcfg.CBCFE`, which
//! OpenSBI sets on a hart that has Zicbom since 1.2); a tree that says
//! Zicbom on firmware that does not would make the first one an illegal
//! instruction - as it would for Linux.

use core::sync::atomic::{AtomicU64, Ordering};

/// The block size, if `said` (the tree's `riscv,cbom-block-size`) is one
/// that can be used: a power of two from 16 bytes (no cache has smaller
/// lines) to 4096 (no block crosses a page). Anything else - absent, 0,
/// 48, 8192 - is no Zicbom.
pub fn block_size(said: Option<u32>) -> Option<u32> {
    said.filter(|&size| size.is_power_of_two() && (16..=4096).contains(&size))
}

/// The block size this kernel's harts use: 0 before boot sets it, or if
/// the first hart has no usable Zicbom (`dma_sync` then only fences).
static BLOCK: AtomicU64 = AtomicU64::new(0);

/// Once, at boot, from the tree (`devicetree::Riscv::cbom_block`): 0
/// for none. A size `block_size` would refuse is taken as none.
pub fn set_block(size: u32) {
    let size = block_size(Some(size)).unwrap_or(0);
    BLOCK.store(u64::from(size), Ordering::Relaxed);
}

/// The block size in use: 0 when this kernel cannot write the caches
/// back (no Zicbom).
pub fn block() -> u64 {
    BLOCK.load(Ordering::Relaxed)
}

/// The Zicbom instructions' operation numbers (the I-type immediate).
pub const INVALIDATE: u32 = 0;
pub const CLEAN: u32 = 1;
pub const FLUSH: u32 = 2;

/// The 32-bit encoding of `cbo.<operation>` on the address in register
/// `base` (x0-x31): MISC-MEM (0001111), funct3 010, rd 0, the operation
/// in the immediate. Written as words because an assembler without
/// Zicbom does not know the names.
pub const fn encode(operation: u32, base: u32) -> u32 {
    (operation << 20) | ((base & 31) << 15) | (0b010 << 12) | 0b000_1111
}

/// Register a0 (x10): where `dma_sync` puts each block's address.
pub const A0: u32 = 10;
/// `cbo.clean (a0)` and `cbo.flush (a0)`.
pub const CLEAN_A0: u32 = encode(CLEAN, A0);
pub const FLUSH_A0: u32 = encode(FLUSH, A0);

/// The address of each `block`-byte block that holds a byte of
/// `[start, start + length)`: from the block `start` is in to the one
/// the last byte is in. Nothing for a length of 0, or a block size that
/// is not a power of two. A range that would run past the top of the
/// address space ends there.
pub fn blocks(start: u64, length: u64, block: u64) -> impl Iterator<Item = u64> {
    let usable = block.is_power_of_two() && length > 0;
    let first = start & !block.wrapping_sub(1);
    let last = start.saturating_add(length - u64::from(length > 0)) & !block.wrapping_sub(1);
    let count = if usable { (last - first) / block + 1 } else { 0 };
    (0..count).map(move |n| first + n * block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn only_a_power_of_two_from_16_to_4096_is_a_block_size() {
        assert_eq!(block_size(Some(64)), Some(64), "QEMU's virt");
        assert_eq!(block_size(Some(16)), Some(16));
        assert_eq!(block_size(Some(4096)), Some(4096));
        for bad in [0, 1, 8, 48, 96, 8192, u32::MAX] {
            assert_eq!(block_size(Some(bad)), None, "{bad}");
        }
        assert_eq!(block_size(None), None, "a CPU said to have Zicbom, with no size");
    }

    #[test]
    fn set_block_keeps_only_a_usable_size() {
        set_block(64);
        assert_eq!(block(), 64);
        set_block(48);
        assert_eq!(block(), 0, "a size that is not a power of two is none");
        set_block(128);
        assert_eq!(block(), 128);
        set_block(0);
        assert_eq!(block(), 0);
    }

    /// The words Linux's assembler macros (`CBO_CLEAN`, `CBO_FLUSH` in
    /// arch/riscv/include/asm/insn-def.h) and binutils give for these
    /// instructions on a0.
    #[test]
    fn the_encodings_are_the_specifications() {
        assert_eq!(CLEAN_A0, 0x0015_200F, "cbo.clean (a0)");
        assert_eq!(FLUSH_A0, 0x0025_200F, "cbo.flush (a0)");
        assert_eq!(encode(INVALIDATE, A0), 0x0005_200F, "cbo.inval (a0)");
        assert_eq!(encode(FLUSH, 5), 0x0022_A00F, "cbo.flush (t0)");
        assert_eq!(encode(CLEAN, 31), 0x001F_A00F, "cbo.clean (t6)");
    }

    #[test]
    fn the_blocks_of_a_range_cover_its_first_and_last_byte() {
        let all = |start, length, block| blocks(start, length, block).collect::<Vec<u64>>();
        assert_eq!(all(0x1000, 64, 64), [0x1000], "one whole block");
        assert_eq!(all(0x1000, 65, 64), [0x1000, 0x1040], "one byte into the next");
        assert_eq!(all(0x103F, 2, 64), [0x1000, 0x1040], "two bytes across a boundary");
        assert_eq!(all(0x1010, 16, 64), [0x1000], "inside one block");
        assert_eq!(all(0x1000, 0x1000, 64).len(), 64, "a page of 64-byte blocks");
        assert_eq!(all(0x1001, 0x1000, 64).len(), 65, "a page, one byte late");
        assert_eq!(all(0x1000, 0, 64), [], "nothing for nothing");
        assert_eq!(all(0x1000, 64, 0), [], "no block size");
        assert_eq!(all(0x1000, 64, 48), [], "a block size that is not a power of two");
        assert_eq!(all(u64::MAX - 63, 1000, 64), [u64::MAX - 63], "the top of the address space");
    }
}
