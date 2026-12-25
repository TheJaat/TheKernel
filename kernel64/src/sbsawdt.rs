//! ARM's SBSA generic watchdog (K223, k223-arm-1): the registers and the
//! arithmetic, host-tested; `arch/aarch64/watchdog.rs` drives it.
//!
//! Two 4 KiB frames (Arm's Server Base System Architecture, "Generic
//! Watchdog"; the device tree's `arm,sbsa-gwdt`, its `reg` the control
//! frame first, then the refresh frame - as Linux's `sbsa_gwdt` reads
//! it). It counts the system counter (CNTFRQ's rate):
//! - enabled (WCS.EN), the compare value WCV is set to now + WOR;
//! - when the counter passes WCV the first time, WS0 is raised (an
//!   interrupt, unused here) and WCV is set again to now + WOR;
//! - the second time, WS1: the machine is reset.
//!
//! So the machine resets 2 x WOR after the last refresh. A write to the
//! refresh frame's WRR, or to WOR, is a refresh: WS0 cleared, WCV set
//! again. Version 0 has a 32-bit WOR; version 1 (W_IIDR's architecture
//! field) 48 bits, its high part at WOR + 4.

/// The control frame.
pub mod control {
    /// WCS: bit 0 EN, bit 1 WS0, bit 2 WS1.
    pub const STATUS: usize = 0x000;
    /// WOR: the offset, in counter steps.
    pub const OFFSET: usize = 0x008;
    /// W_IIDR (both frames): bits 19:16, the architecture version.
    pub const IIDR: usize = 0xFCC;

    pub const ENABLE: u32 = 1;
}

/// The refresh frame.
pub mod refresh {
    /// WRR: any write refreshes.
    pub const REFRESH: usize = 0x000;
}

/// The architecture version from W_IIDR: 0 or 1 (or later, read as 1).
pub fn version(iidr: u32) -> u8 {
    ((iidr >> 16) & 0xF) as u8
}

/// The most WOR holds, by version.
pub fn offset_max(version: u8) -> u64 {
    if version == 0 { u64::from(u32::MAX) } else { (1 << 48) - 1 }
}

/// WOR for a reset `ms` after the last refresh at `hz`: half of it in
/// steps (the reset is the second timeout), at least 1, at most what
/// WOR holds. And the ms that WOR really gives, for the log.
pub fn offset_for(ms: u64, hz: u64, version: u8) -> (u64, u64) {
    let steps = u128::from(hz) * u128::from(ms) / 1000 / 2;
    let offset = u64::try_from(steps).unwrap_or(u64::MAX).clamp(1, offset_max(version));
    (offset, reset_ms(offset, hz))
}

/// The time from a refresh to the reset, ms: two offsets.
pub fn reset_ms(offset: u64, hz: u64) -> u64 {
    if hz == 0 { 0 } else { u64::try_from(2 * u128::from(offset) * 1000 / u128::from(hz)).unwrap_or(u64::MAX) }
}

/// WOR's two 32-bit words (the second written only from version 1).
pub fn offset_words(offset: u64) -> (u32, u32) {
    (offset as u32, (offset >> 32) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_w_iidrs_architecture_field() {
        assert_eq!(version(0x0000_043B), 0);
        assert_eq!(version(0x0001_043B), 1);
        assert_eq!(version(0x00F1_043B), 1, "only bits 19:16");
    }

    #[test]
    fn the_reset_comes_after_two_offsets_as_asked() {
        // QEMU's sbsa-ref clock (62.5 MHz), the kernel's 24 s.
        let (offset, ms) = offset_for(24_000, 62_500_000, 0);
        assert_eq!(offset, 750_000_000);
        assert_eq!(ms, 24_000);
        // A short one, for a reset soon.
        assert_eq!(offset_for(1_000, 62_500_000, 0), (31_250_000, 1_000));
        // Never 0 steps: that would reset at once.
        assert_eq!(offset_for(0, 62_500_000, 0).0, 1);
    }

    #[test]
    fn a_version_0_offset_is_cut_to_32_bits_and_says_so() {
        // 1 GHz, 24 s: 12e9 steps, past 32 bits.
        let (offset, ms) = offset_for(24_000, 1_000_000_000, 0);
        assert_eq!(offset, u64::from(u32::MAX));
        assert_eq!(ms, 8_589, "the time really given, not the time asked");
        // Version 1 holds it.
        assert_eq!(offset_for(24_000, 1_000_000_000, 1), (12_000_000_000, 24_000));
        assert_eq!(offset_words(12_000_000_000), (0xCB41_7800, 2));
        assert_eq!(offset_for(u64::MAX, u64::MAX, 1).0, (1 << 48) - 1);
    }
}
