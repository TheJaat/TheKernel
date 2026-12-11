//! RISC-V's Advanced Interrupt Architecture (K169, rv-aia-1): the
//! numbers the kernel needs to drive it, host-tested. The kernel's use
//! is in arch/riscv64/aia.rs.
//!
//! Two parts:
//! - **the IMSIC**, one "interrupt file" per hart and privilege mode: a
//!   page a device writes an identity (a number from 1) to, which makes
//!   that identity pending on that hart - an MSI. The hart reads which
//!   is highest through its `stopei` CSR, and enables, masks and clears
//!   identities through indirect CSRs (`siselect`/`sireg`).
//! - **the APLIC**, which takes the wired lines. In MSI mode (the only
//!   one this kernel uses) it turns each line it is told about into an
//!   MSI to one hart's IMSIC: a wired line becomes an identity too.

/// The CSRs, by number.
pub mod csr {
    /// Selects which indirect register `sireg` reads and writes.
    pub const SISELECT: u16 = 0x150;
    pub const SIREG: u16 = 0x151;
    /// The highest pending-and-enabled identity; written (any value) to
    /// claim it.
    pub const STOPEI: u16 = 0x15C;
}

/// The IMSIC's indirect registers (`siselect` values).
pub mod imsic {
    /// 1: the file delivers interrupts to the hart.
    pub const EIDELIVERY: u64 = 0x70;
    /// Identities at or above it (if not 0) are not delivered.
    pub const EITHRESHOLD: u64 = 0x72;
    /// The pending bits, 64 identities a register on RV64 (even numbers only).
    pub const EIP0: u64 = 0x80;
    /// The enable bits, as the pending ones.
    pub const EIE0: u64 = 0xC0;
    /// The most identities a file has (`riscv,num-ids` is at most this).
    pub const IDS_MAX: u32 = 2047;

    /// The register (an `siselect` value) and the bit within it of
    /// `identity`, among the registers starting at `first` (EIP0 or EIE0).
    pub const fn bit(first: u64, identity: u32) -> (u64, u64) {
        // RV64: one 64-bit register covers what two 32-bit ones would,
        // and only the even-numbered selections exist.
        (first + 2 * (identity as u64 / 64), 1 << (identity % 64))
    }

    /// The identity `stopei` gave (0: none).
    pub const fn topei_identity(topei: u64) -> u32 {
        ((topei >> 16) & 0x7FF) as u32
    }
}

/// An IMSIC as the tree gives it, and the address of one hart's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Files {
    /// The first file's address (the base of group 0).
    pub base: u64,
    /// `riscv,guest-index-bits`: guest files after each hart's own
    /// supervisor file - each hart's part is a page shifted by them.
    pub guest_bits: u32,
    /// `riscv,hart-index-bits`: of a file's index, the hart within its group.
    pub hart_bits: u32,
    /// `riscv,group-index-bits` and `riscv,group-index-shift`.
    pub group_bits: u32,
    pub group_shift: u32,
}

impl Files {
    const PAGE_SHIFT: u32 = 12;

    /// The address a device writes an identity to, to interrupt the hart
    /// whose file is the `index`th (its place in the IMSIC's
    /// `interrupts-extended`).
    pub const fn address(&self, index: u32) -> u64 {
        let (group, hart) = if self.group_bits == 0 {
            (0, index as u64)
        } else {
            ((index >> self.hart_bits) as u64, (index & ((1 << self.hart_bits) - 1)) as u64)
        };
        self.base + (group << self.group_shift) + (hart << (self.guest_bits + Files::PAGE_SHIFT))
    }

    /// The default `riscv,hart-index-bits`: enough for `harts` files.
    pub const fn default_hart_bits(harts: u32) -> u32 {
        if harts <= 1 {
            0
        } else {
            32 - (harts - 1).leading_zeros()
        }
    }
}

/// The APLIC's registers, by offset, and what is written to them.
pub mod aplic {
    pub const DOMAINCFG: u64 = 0x0000;
    /// domaincfg: interrupts enabled (IE), delivered as MSIs (DM).
    pub const DOMAIN_ENABLED: u32 = 1 << 8;
    pub const DOMAIN_MSI: u32 = 1 << 2;
    /// Turns a source on (`setienum`) or off (`clrienum`) by its number.
    pub const SETIENUM: u64 = 0x1EDC;
    pub const CLRIENUM: u64 = 0x1FDC;
    /// Sets a source pending by its number: for a level that is still
    /// raised, it comes again (the AIA specification's 4.9.2).
    pub const SETIPNUM_LE: u64 = 0x2000;
    /// The most sources an APLIC has.
    pub const SOURCES_MAX: u32 = 1023;

    /// sourcecfg's source modes.
    pub const INACTIVE: u32 = 0;
    pub const EDGE_RISING: u32 = 4;
    pub const LEVEL_HIGH: u32 = 6;

    pub const fn sourcecfg(source: u32) -> u64 {
        4 * source as u64
    }
    pub const fn target(source: u32) -> u64 {
        0x3000 + 4 * source as u64
    }
    /// target[source] in MSI mode: the hart's file index and the
    /// identity (EIID) the MSI carries; guest 0 (the supervisor's file).
    pub const fn msi_target(hart_index: u32, identity: u32) -> u32 {
        (hart_index & 0x3FFF) << 18 | (identity & 0x7FF)
    }
    /// The source mode for a line raised by an edge or held as a level.
    pub const fn mode(edge: bool) -> u32 {
        if edge {
            EDGE_RISING
        } else {
            LEVEL_HIGH
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_find_their_register_and_bit() {
        assert_eq!(imsic::bit(imsic::EIE0, 1), (0xC0, 1 << 1));
        assert_eq!(imsic::bit(imsic::EIE0, 63), (0xC0, 1 << 63));
        // 64 is in the next 64-bit register, which is selection 0xC2.
        assert_eq!(imsic::bit(imsic::EIE0, 64), (0xC2, 1));
        assert_eq!(imsic::bit(imsic::EIP0, 2047), (0x80 + 2 * 31, 1 << 63));
        // stopei: the identity in bits 26:16, its priority (the same
        // number) in 10:0.
        assert_eq!(imsic::topei_identity(5 << 16 | 5), 5);
        assert_eq!(imsic::topei_identity(0), 0);
    }

    #[test]
    fn a_harts_file_is_found_by_its_index() {
        // QEMU's `virt`: one group, no guest files - a page a hart.
        let virt = Files { base: 0x2800_0000, guest_bits: 0, hart_bits: 0, group_bits: 0, group_shift: 0 };
        assert_eq!(virt.address(0), 0x2800_0000);
        assert_eq!(virt.address(3), 0x2800_3000);
        // With guest files, each hart's part is bigger.
        let guests = Files { guest_bits: 2, ..virt };
        assert_eq!(guests.address(1), 0x2800_4000);
        // Two sockets: group 1's files at base + 1 << shift.
        let sockets = Files { base: 0x2800_0000, guest_bits: 0, hart_bits: 2, group_bits: 1, group_shift: 24 };
        assert_eq!(sockets.address(0b101), 0x2900_1000);
        assert_eq!(Files::default_hart_bits(1), 0);
        assert_eq!(Files::default_hart_bits(4), 2);
        assert_eq!(Files::default_hart_bits(5), 3);
    }

    #[test]
    fn the_aplic_registers_and_targets() {
        assert_eq!(aplic::sourcecfg(1), 0x4);
        assert_eq!(aplic::sourcecfg(10), 0x28);
        assert_eq!(aplic::target(1), 0x3004);
        assert_eq!(aplic::msi_target(2, 37), 2 << 18 | 37);
        assert_eq!(aplic::mode(true), 4);
        assert_eq!(aplic::mode(false), 6);
    }
}
