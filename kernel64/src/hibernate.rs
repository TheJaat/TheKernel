//! Hibernation's first step (K245): a consistent image of memory - the
//! layout of the snapshot the kernel hands to `hibernate`, which seals
//! it and writes it to the disk. No machine in it: tested on the host.
//!
//! The snapshot is a memory object: `index_pages(count)` pages of index
//! - the header's words, then each copied frame's number, in order -
//! then the copies, one page each, in the same order. Consistent: the
//! copies are made with interrupts off on the only CPU running, so no
//! program, driver or interrupt changes memory while they are made.
//! What is copied: every frame the allocator says is used from 1 MiB up
//! (below: the firmware's and the real-mode loader's), except the
//! snapshot's own.

/// The header's first word: "TAAJSNAP".
pub const MAGIC: u64 = u64::from_le_bytes(*b"TAAJSNAP");
pub const VERSION: u64 = 1;
/// Words before the frame numbers: magic, version, the machine's
/// frames, the copies, the index's pages, the page size.
pub const HEADER_WORDS: usize = 6;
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

/// The header's words (`index`: the index's pages as laid out).
pub fn header(frames: u64, count: u64, index: u64, page: u64) -> [u64; HEADER_WORDS] {
    [MAGIC, VERSION, frames, count, index, page]
}

/// A header read back: (frames, copies, index pages, page size), if it
/// is one and consistent with an object of `pages` pages.
pub fn read_header(words: &[u64], pages: u64) -> Option<(u64, u64, u64, u64)> {
    let w = words.get(..HEADER_WORDS)?;
    if w[0] != MAGIC || w[1] != VERSION || w[5] == 0 {
        return None;
    }
    let (frames, count, index, page) = (w[2], w[3], w[4], w[5]);
    // The index may have room for more than were copied (it is laid
    // out before the copy, for the most there can be).
    (index >= index_pages(count, page) && index + count <= pages && count <= frames).then_some((frames, count, index, page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_and_its_header() {
        assert_eq!(index_pages(0, 4096), 1);
        // 506 numbers fill the first page with the six words.
        assert_eq!(index_pages(506, 4096), 1);
        assert_eq!(index_pages(507, 4096), 2);
        assert_eq!(pages_for(10_000, 4096, 256), 10_256 + index_pages(10_256, 4096));
        let h = header(65_536, 10_000, index_pages(10_000, 4096), 4096);
        assert_eq!(read_header(&h, 10_100), Some((65_536, 10_000, 20, 4096)));
        assert_eq!(read_header(&h, 10_019), None, "more than the object holds");
        let mut bad = h;
        bad[4] -= 1;
        assert_eq!(read_header(&bad, 20_000), None, "an index too small for its numbers");
        bad[4] += 2;
        assert!(read_header(&bad, 20_000).is_some(), "room for more is fine");
        bad = h;
        bad[0] ^= 1;
        assert_eq!(read_header(&bad, 20_000), None);
        assert_eq!(read_header(&h[..5], 20_000), None);
    }
}
