//! Hibernation's first step (K245): a consistent image of memory - the
//! layout of the snapshot the kernel hands to `hibernate`, which seals
//! it and writes it to the disk. No machine in it: tested on the host.
//!
//! The snapshot is a memory object: `index_pages(count)` pages of index
//! - the header's words, then each copied frame's number, in order -
//! then the copies, one page each, in the same order. Consistent: the
//! copies are made with interrupts off on the boot CPU, every other CPU
//! parked (k245-smp-1), so no program, driver or interrupt changes
//! memory while they are made.
//! What is copied: every frame the allocator says is used from 1 MiB up
//! (below: the firmware's and the real-mode loader's), except the
//! snapshot's own.

/// The header's first word: "TAAJSNAP".
pub const MAGIC: u64 = u64::from_le_bytes(*b"TAAJSNAP");
/// 3 (k245-smp-1): the CPUs' two words added to the resume words.
pub const VERSION: u64 = 3;
/// Words before the frame numbers: magic, version, the machine's
/// frames, the copies, the index's pages, the page size, then the eight
/// resume words.
pub const HEADER_WORDS: usize = 14;
/// Frames below this are not copied (1 MiB of 4 KiB pages; the page
/// size is 4 KiB on every machine with a snapshot - x86 only).
pub const FIRST_FRAME: u64 = 256;

/// Pages of index for `count` copies of `page` bytes.
pub fn index_pages(count: u64, page: u64) -> u64 {
    ((HEADER_WORDS as u64 + count) * 8).div_ceil(page)
}

/// How many pages a snapshot of `used` used frames needs, with room for
/// the frames that become used while it is made (the object's own list,
/// the heap): its copies, its index, and `slack`.
pub fn pages_for(used: u64, page: u64, slack: u64) -> u64 {
    let count = used + slack;
    count + index_pages(count, page)
}

/// The header's words (`index`: the index's pages as laid out), the
/// resume words after the first six.
pub fn header(frames: u64, count: u64, index: u64, page: u64, resume: &Resume) -> [u64; HEADER_WORDS] {
    let r = resume;
    [MAGIC, VERSION, frames, count, index, page, r.entry, r.entry_physical, r.cr3, r.text_hash, r.text_bytes, r.clock_ns, r.cpus, r.apic_ids]
}

/// What the kernel that made a snapshot needs of the one that restores
/// it (power-4): where to jump back in, and how to know it is itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Resume {
    /// `hibernate_resume`'s address in the kernel that made it, and the
    /// frame-and-offset it was in.
    pub entry: u64,
    pub entry_physical: u64,
    /// The page tables it ran on.
    pub cr3: u64,
    /// Its text (code), hashed (`fnv`), and how long: the kernel that
    /// restores restores only an image of itself.
    pub text_hash: u64,
    pub text_bytes: u64,
    /// The monotonic clock when it was made: the clock goes on from it.
    pub clock_ns: u64,
    /// How many CPUs ran, and their local APIC ids in the kernel's
    /// order, hashed (`apic_ids_hash`), k245-smp-1. The image's kernel
    /// starts its parked CPUs again by INIT-SIPI to the ids it knows,
    /// and goes on as the CPU it was made on: an image is restored only
    /// by a boot that runs the same CPUs, the same one first - another
    /// CPU count would leave threads queued on a CPU that never comes
    /// back, and a CPU numbered otherwise could be sent INIT by itself.
    pub cpus: u64,
    pub apic_ids: u64,
}

/// A header read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub frames: u64,
    pub count: u64,
    pub index: u64,
    pub page: u64,
    pub resume: Resume,
}

/// A header read back, if it is one and consistent with an object of
/// `pages` pages.
pub fn read_header(words: &[u64], pages: u64) -> Option<Header> {
    let w = words.get(..HEADER_WORDS)?;
    if w[0] != MAGIC || w[1] != VERSION || w[5] == 0 {
        return None;
    }
    let (frames, count, index, page) = (w[2], w[3], w[4], w[5]);
    let resume = Resume { entry: w[6], entry_physical: w[7], cr3: w[8], text_hash: w[9], text_bytes: w[10], clock_ns: w[11], cpus: w[12], apic_ids: w[13] };
    // The index may have room for more than were copied (it is laid
    // out before the copy, for the most there can be).
    (index >= index_pages(count, page) && index + count <= pages && count <= frames).then_some(Header { frames, count, index, page, resume })
}

/// The frames' numbers an image restores to: each at or above
/// FIRST_FRAME, below `frames`, and each above the one before (so no
/// frame twice). Anything else is not an image the kernel made.
pub fn index_valid(numbers: &[u64], frames: u64) -> bool {
    let mut last = None;
    numbers.iter().all(|&n| {
        let ok = n >= FIRST_FRAME && n < frames && last.is_none_or(|l| n > l);
        last = Some(n);
        ok
    })
}

/// The frames an image's pages go to, one bit a frame, for a machine of
/// `frames` frames (the restore's `taken`): numbers past the end are
/// left out (`index_valid` refuses them first).
pub fn destinations(numbers: &[u64], frames: u64) -> alloc::vec::Vec<u64> {
    let mut taken = alloc::vec![0u64; (frames as usize).div_ceil(64)];
    for &n in numbers.iter().filter(|&&n| n < frames) {
        taken[n as usize / 64] |= 1 << (n % 64);
    }
    taken
}

/// Whether frame `n` is one an image page goes to (`destinations`).
/// Only a page of the image that lies in such a frame is copied to a
/// frame of its own before the restore (fs-cache-2): any other is copied
/// from where it is, since nothing is written there.
pub fn is_destination(taken: &[u64], n: u64) -> bool {
    taken.get((n / 64) as usize).is_some_and(|w| w & (1 << (n % 64)) != 0)
}

/// (destination, source) pairs a page of the restore's list holds: the
/// page's first two words are its count and the next page.
pub fn pairs_per_list_page(page: u64) -> u64 {
    page / 16 - 1
}

/// Pages of list for `count` pairs (at least one: the trampoline reads
/// the first).
pub fn list_pages(count: u64, page: u64) -> u64 {
    count.div_ceil(pairs_per_list_page(page)).max(1)
}

/// The CPUs' local APIC ids, in the kernel's order, as one word
/// (`Resume::apic_ids`).
pub fn apic_ids_hash(ids: impl Iterator<Item = u32>) -> u64 {
    let mut bytes = alloc::vec::Vec::new();
    for id in ids {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    fnv(&bytes)
}

/// FNV-1a, 64 bits: not a secret's hash - the image is sealed - only
/// "is this the same kernel".
pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_and_its_header() {
        assert_eq!(index_pages(0, 4096), 1);
        // 498 numbers fill the first page with the fourteen words.
        assert_eq!(index_pages(498, 4096), 1);
        assert_eq!(index_pages(499, 4096), 2);
        assert_eq!(pages_for(10_000, 4096, 256), 10_256 + index_pages(10_256, 4096));
        let resume = Resume { entry: 1, entry_physical: 2, cr3: 3, text_hash: 4, text_bytes: 5, clock_ns: 6, cpus: 2, apic_ids: 7 };
        let h = header(65_536, 10_000, index_pages(10_000, 4096), 4096, &resume);
        assert_eq!(read_header(&h, 10_100), Some(Header { frames: 65_536, count: 10_000, index: 20, page: 4096, resume }));
        assert_eq!(read_header(&h, 10_019), None, "more than the object holds");
        let mut bad = h;
        bad[4] -= 1;
        assert_eq!(read_header(&bad, 20_000), None, "an index too small for its numbers");
        bad[4] += 2;
        assert!(read_header(&bad, 20_000).is_some(), "room for more is fine");
        bad = h;
        bad[0] ^= 1;
        assert_eq!(read_header(&bad, 20_000), None);
        assert_eq!(read_header(&h[..13], 20_000), None);
        // An image of the old layout (version 2, twelve words) is not one.
        bad = h;
        bad[1] = 2;
        assert_eq!(read_header(&bad, 20_000), None);
    }

    #[test]
    fn an_index_restores_each_frame_once_and_in_the_machine() {
        assert!(index_valid(&[256, 257, 1000], 1001));
        assert!(index_valid(&[], 10));
        assert!(!index_valid(&[255, 300], 1000), "below 1 MiB");
        assert!(!index_valid(&[300, 1000], 1000), "past the end");
        assert!(!index_valid(&[300, 300], 1000), "twice");
        assert!(!index_valid(&[301, 300], 1000), "out of order");
    }

    #[test]
    fn only_the_frames_an_image_goes_to_are_destinations() {
        let taken = destinations(&[256, 257, 319, 320, 999], 1000);
        assert_eq!(taken.len(), 16);
        for n in [256, 257, 319, 320, 999] {
            assert!(is_destination(&taken, n), "frame {n}");
        }
        for n in [0, 255, 258, 318, 321, 998, 1000, 1 << 40] {
            assert!(!is_destination(&taken, n), "frame {n}");
        }
        assert!(destinations(&[1000, 5000], 1000).iter().all(|&w| w == 0), "past the end: left out");
        assert!(!is_destination(&destinations(&[], 64), 0));
    }

    #[test]
    fn the_restore_list() {
        assert_eq!(pairs_per_list_page(4096), 255);
        assert_eq!(list_pages(0, 4096), 1);
        assert_eq!(list_pages(255, 4096), 1);
        assert_eq!(list_pages(256, 4096), 2);
        assert_eq!(fnv(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(apic_ids_hash([0u32, 1].into_iter()), fnv(&[0, 0, 0, 0, 1, 0, 0, 0]));
        assert_ne!(apic_ids_hash([0u32, 1].into_iter()), apic_ids_hash([1u32, 0].into_iter()), "the order counts: CPU 0 first");
        assert_ne!(apic_ids_hash([0u32].into_iter()), apic_ids_hash([0u32, 1].into_iter()));
    }
}
