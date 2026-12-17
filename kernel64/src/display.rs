//! What display controller a PC has, and what its firmware left it
//! with (K217's first step): read and said, never written.
//!
//! TheTaaJ draws on the framebuffer the firmware set up (UEFI's GOP, or
//! the loader's VESA mode): no mode changes, no acceleration. Before a
//! real driver can change that, the kernel says at boot which card it
//! is - by its PCI ids - and what the firmware gave it: the BARs (the
//! registers, the aperture onto its memory) and, on Intel's built-in
//! graphics, the "stolen" memory the firmware took from RAM for it and
//! its GTT (the graphics page table), from the GMCH control register in
//! PCI configuration space. Only configuration reads: nothing a card
//! could misunderstand.
//!
//! The generations are by device-ID ranges - rough, enough to say what
//! the machine is; Linux's i915 has the exact tables. Host-tested.

/// Who made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maker {
    Intel,
    Amd,
    Nvidia,
    /// A virtual machine's: QEMU's, VMware's, VirtualBox's...
    Virtual,
    Other,
}

/// A display controller, as far as its ids say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub maker: Maker,
    /// Its family, for the log.
    pub family: &'static str,
    /// Intel's graphics generation (6 Sandy Bridge ... 12 Xe, 20 Xe2):
    /// what decides the registers' layout.
    pub generation: Option<u8>,
    /// Built into the processor (Intel's integrated graphics): it has
    /// stolen memory.
    pub integrated: bool,
    /// Its stolen memory and GTT are said by the GMCH control register
    /// as `intel_memory` reads it: Sandy Bridge to Raptor Lake. (Cherry
    /// View has a register of its own; Meteor Lake and later are read
    /// differently by Linux's newer `xe` code: not guessed at here.)
    pub gmch: bool,
}

pub const INTEL: u16 = 0x8086;
pub const AMD: u16 = 0x1002;
pub const NVIDIA: u16 = 0x10DE;

/// Which of the card's BARs is its video memory - pixels, to be mapped
/// for its driver as the firmware's framebuffer is (`Flags::WRITE_THROUGH`
/// alone: write-combining on the PC), not as registers (uncached, every
/// access on its own; K283). Uncached, every pixel is a bus write of its
/// own, and a screen drawn after a mode change is many times slower on a
/// real PC.
///
/// Named card by card, not guessed from the BAR's prefetchable bit: a
/// virtio GPU (a display controller too) has its registers in a
/// prefetchable BAR, and so do AMD's cards their doorbells (BAR 2) -
/// write-combined, a register write could be merged or held back. Only
/// the cards a driver of TheTaaJ's asks for the video memory of:
/// - QEMU's standard VGA and bochs-display: BAR 0 (QEMU's docs; BAR 2
///   is the DISPI registers). Its driver: `bochs`.
///
/// A modesetting driver for another card (K217) adds its card here
/// (Intel's aperture is BAR 2, a Radeon's VRAM BAR 0 - not its BAR 2).
pub const fn video_memory_bar(vendor: u16, device: u16) -> Option<usize> {
    match (vendor, device) {
        (0x1234, 0x1111) => Some(0),
        _ => None,
    }
}

/// The card for PCI ids `vendor`:`device`, if it is a display controller
/// this knows.
pub fn identify(vendor: u16, device: u16) -> Card {
    let card = |maker, family, generation, integrated| Card { maker, family, generation, integrated, gmch: false };
    match (vendor, device) {
        // Apollo Lake and Gemini Lake first: their high bytes are shared
        // with Cannon Lake's (0x5A) and others.
        (INTEL, 0x5A84 | 0x5A85 | 0x3184 | 0x3185) => Card { gmch: true, ..card(Maker::Intel, "Apollo Lake / Gemini Lake", Some(9), true) },
        (INTEL, _) => {
            let (family, generation, integrated) = match device >> 8 {
                0x01 if device >= 0x0150 => ("Ivy Bridge", 7, true),
                0x01 => ("Sandy Bridge", 6, true),
                0x04 | 0x0A | 0x0C | 0x0D => ("Haswell", 7, true),
                0x16 => ("Broadwell", 8, true),
                0x19 => ("Skylake", 9, true),
                0x59 | 0x87 => ("Kaby Lake", 9, true),
                0x3E => ("Coffee Lake", 9, true),
                0x9B => ("Comet Lake", 9, true),
                0x8A => ("Ice Lake", 11, true),
                0x4E => ("Jasper Lake", 11, true),
                0x9A => ("Tiger Lake", 12, true),
                0x4C => ("Rocket Lake", 12, true),
                0x46 => ("Alder Lake", 12, true),
                0xA7 => ("Raptor Lake", 12, true),
                0x7D => ("Meteor Lake / Arrow Lake", 12, true),
                0x64 => ("Lunar Lake", 20, true),
                0x56 => ("Arc (Alchemist)", 12, false),
                0xE2 => ("Arc (Battlemage)", 20, false),
                _ => return card(Maker::Intel, "graphics", None, false),
            };
            let gmch = integrated && generation <= 12 && device >> 8 != 0x7D;
            Card { gmch, ..card(Maker::Intel, family, Some(generation), integrated) }
        }
        (AMD, _) => card(Maker::Amd, "Radeon", None, false),
        (NVIDIA, _) => card(Maker::Nvidia, "GeForce / Quadro", None, false),
        (0x1234, 0x1111) => card(Maker::Virtual, "QEMU's standard VGA (Bochs display interface)", None, false),
        (0x1AF4, 0x1050) => card(Maker::Virtual, "virtio GPU", None, false),
        (0x1B36, 0x0100) => card(Maker::Virtual, "QXL (SPICE)", None, false),
        (0x15AD, 0x0405) => card(Maker::Virtual, "VMware SVGA II", None, false),
        (0x80EE, 0xBEEF) => card(Maker::Virtual, "VirtualBox VGA", None, false),
        (0x1013, 0x00B8) => card(Maker::Virtual, "Cirrus CLGD 5446", None, false),
        _ => card(Maker::Other, "display controller", None, false),
    }
}

/// Intel's GMCH graphics control register, in configuration space.
pub const GMCH_CONTROL: u8 = 0x50;
/// The base of stolen memory (BDSM): 32 bits at 0x5C before generation
/// 11, 64 at 0xC0 since.
pub const BDSM: u8 = 0x5C;
pub const BDSM_64: u8 = 0xC0;

/// The stolen memory's size and the GTT's, in bytes, from the GMCH
/// control register of an integrated Intel card of `generation` (Linux's
/// `intel_graphics_stolen`, `gen6_stolen_size`, `gen8_stolen_size`,
/// `gen9_stolen_size`).
pub fn intel_memory(generation: u8, gmch: u16) -> (u64, u64) {
    const MIB: u64 = 1 << 20;
    match generation {
        6 | 7 => {
            let stolen = u64::from((gmch >> 3) & 0x1F) * 32 * MIB;
            let gtt = u64::from((gmch >> 8) & 0x3) * MIB;
            (stolen, gtt)
        }
        _ => {
            let gms = u64::from(gmch >> 8);
            let stolen = if generation >= 9 && gms >= 0xF0 { (gms - 0xF0 + 1) * 4 * MIB } else { gms * 32 * MIB };
            let ggms = (gmch >> 6) & 0x3;
            let gtt = if ggms == 0 { 0 } else { (1u64 << ggms) * MIB };
            (stolen, gtt)
        }
    }
}

/// A size for the log: "256 MiB", "16 KiB".
pub struct Size(pub u64);

impl core::fmt::Display for Size {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self.0 {
            n if n >= 1 << 30 && n % (1 << 30) == 0 => write!(f, "{} GiB", n >> 30),
            n if n >= 1 << 20 => write!(f, "{} MiB", n >> 20),
            n => write!(f, "{} KiB", n >> 10),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_cards_have_video_memory_mapped_write_combining() {
        // QEMU's standard VGA: BAR 0, which bochs maps.
        assert_eq!(video_memory_bar(0x1234, 0x1111), Some(0));
        // Display controllers whose prefetchable BARs hold registers -
        // a virtio GPU's, a Radeon's doorbells - and every card no
        // driver asks for yet: uncached.
        for (vendor, device) in [(0x1AF4, 0x1050), (AMD, 0x73BF), (INTEL, 0x9A49), (NVIDIA, 0x2684), (0x1B36, 0x0100), (0x15AD, 0x0405)] {
            assert_eq!(video_memory_bar(vendor, device), None, "{vendor:04x}:{device:04x}");
        }
    }

    #[test]
    fn cards_are_known_by_their_ids() {
        let uhd630 = identify(INTEL, 0x3E9B);
        assert_eq!((uhd630.maker, uhd630.family, uhd630.generation, uhd630.integrated), (Maker::Intel, "Coffee Lake", Some(9), true));
        assert_eq!(identify(INTEL, 0x0166).family, "Ivy Bridge");
        assert_eq!(identify(INTEL, 0x0126).generation, Some(6));
        assert_eq!(identify(INTEL, 0x9A49).generation, Some(12));
        assert_eq!(identify(INTEL, 0x5690).integrated, false, "an Arc card is not built in");
        assert!(identify(INTEL, 0x3E9B).gmch && identify(INTEL, 0x5A85).gmch);
        assert!(!identify(INTEL, 0x7D55).gmch, "Meteor Lake: not read the old way");
        assert!(!identify(INTEL, 0x5690).gmch && !identify(INTEL, 0x6420).gmch);
        assert_eq!(identify(INTEL, 0x5A85).family, "Apollo Lake / Gemini Lake");
        assert_eq!(identify(INTEL, 0x1234).generation, None);
        assert_eq!(identify(AMD, 0x73BF).maker, Maker::Amd);
        assert_eq!(identify(NVIDIA, 0x2484).maker, Maker::Nvidia);
        assert_eq!(identify(0x1234, 0x1111).maker, Maker::Virtual);
        assert_eq!(identify(0x1AF4, 0x1050).family, "virtio GPU");
        assert_eq!(identify(0x5333, 0x8811).maker, Maker::Other);
    }

    #[test]
    fn the_gmch_register_gives_stolen_memory_and_the_gtt() {
        const MIB: u64 = 1 << 20;
        // Sandy Bridge, GMS 5 (160 MiB... as 5 x 32), GGMS 2.
        assert_eq!(intel_memory(6, 5 << 3 | 2 << 8), (160 * MIB, 2 * MIB));
        // Broadwell: GMS 2 = 64 MiB, GGMS 3 = 8 MiB.
        assert_eq!(intel_memory(8, 0x02 << 8 | 3 << 6), (64 * MIB, 8 * MIB));
        // Skylake and later: 0xF0 and up count 4 MiB steps.
        assert_eq!(intel_memory(9, 0xF0 << 8 | 3 << 6), (4 * MIB, 8 * MIB));
        assert_eq!(intel_memory(9, 0xF3 << 8 | 3 << 6), (16 * MIB, 8 * MIB));
        assert_eq!(intel_memory(12, 0x02 << 8 | 3 << 6), (64 * MIB, 8 * MIB));
        // Nothing stolen (a discrete card, or switched off in the setup).
        assert_eq!(intel_memory(9, 0), (0, 0));
    }

    #[test]
    fn sizes_are_said_plainly() {
        extern crate std;
        use std::string::ToString;
        assert_eq!(Size(256 << 20).to_string(), "256 MiB");
        assert_eq!(Size(16 << 10).to_string(), "16 KiB");
        assert_eq!(Size(4 << 30).to_string(), "4 GiB");
    }
}
