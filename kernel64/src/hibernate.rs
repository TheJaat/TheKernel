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
    let text = r.text_bytes & TEXT_BYTES | r.cpu_needs << NEEDS_SHIFT;
    [MAGIC, VERSION, frames, count, index, page, r.entry, r.entry_physical, r.cr3, r.text_hash, text, r.clock_ns, r.cpus, r.apic_ids]
}

/// Word 10 holds the text's length in its low 48 bits and `cpu_needs`
/// in its high 16 (K252): the resume words' count is sealed into the
/// image's file (devices' hibernate, `RESUME_WORDS`), and only the
/// kernel reads this one.
const NEEDS_SHIFT: u32 = 48;
const TEXT_BYTES: u64 = (1 << NEEDS_SHIFT) - 1;

/// What of the CPU the image's kernel turned on, which the CPU that
/// restores it must have (`Resume::cpu_needs`, K252): its CR4 bits are
/// put back at the resume.
pub mod cpu {
    /// FSGSBASE (CR4 bit 16; CPUID 7, EBX bit 0).
    pub const FSGSBASE: u64 = 1;
    /// PCIDs (CR4 bit 17; CPUID 1, ECX bit 17).
    pub const PCID: u64 = 2;
}

/// Of what an image needs, what this CPU lacks (`cpu::*` bits): 0 if it
/// may be restored here.
pub fn lacking(needs: u64, offers: u64) -> u64 {
    needs & !offers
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
    /// What of the CPU its kernel turned on (`cpu::*`, K252): a CPU
    /// without one of them does not restore it - setting the CR4 bit
    /// would fault, past the point where this boot could go on.
    pub cpu_needs: u64,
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
    let resume = Resume { entry: w[6], entry_physical: w[7], cr3: w[8], text_hash: w[9], text_bytes: w[10] & TEXT_BYTES, clock_ns: w[11], cpus: w[12], apic_ids: w[13], cpu_needs: w[10] >> NEEDS_SHIFT };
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

/// One page of the restore's list (hibernate-sim-1): the address of the
/// frame it goes to (`to`), the one the trampoline reads it from
/// (`from`), and - for a page of the image that lies in a frame some
/// page goes to - the frame it is copied from into `from` before the
/// trampoline runs (`aside`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub to: u64,
    pub from: u64,
    pub aside: Option<u64>,
}

/// The restore's pairs for an image whose page k is in the frame at
/// address `source(k)` and goes to frame `numbers[k]` (fs-cache-2's
/// rule): a source in a destination frame (`taken`) is copied aside
/// into a frame `take` gives - none a destination - and any other is
/// read where it is. None if `take` runs out. Every pair's `from` is
/// then a frame no page goes to, so the trampoline's copies, in any
/// order, never overwrite a page still to be read.
pub fn restore_pairs(numbers: &[u64], source: impl Fn(usize) -> u64, taken: &[u64], page: u64, mut take: impl FnMut() -> Option<u64>) -> Option<alloc::vec::Vec<Pair>> {
    let mut pairs = alloc::vec::Vec::with_capacity(numbers.len());
    for (k, &n) in numbers.iter().enumerate() {
        let from = source(k);
        let pair = if is_destination(taken, from / page) {
            Pair { to: n * page, from: take()?, aside: Some(from) }
        } else {
            // No page goes to this frame: read by the trampoline where
            // it is, untouched until then.
            Pair { to: n * page, from, aside: None }
        };
        pairs.push(pair);
    }
    Some(pairs)
}

/// List page `p`'s words for `pairs`, as the trampoline reads them: its
/// count, the next page's address (`next`, 0 for the last), then its
/// (destination, source) pairs - `pairs_per_list_page` at most.
pub fn list_page_words(pairs: &[Pair], p: usize, next: u64, page: u64) -> alloc::vec::Vec<u64> {
    let per = pairs_per_list_page(page) as usize;
    let chunk = pairs.get(p * per..pairs.len().min((p + 1) * per)).unwrap_or(&[]);
    let mut words = alloc::vec![chunk.len() as u64, next];
    for pair in chunk {
        words.extend_from_slice(&[pair.to, pair.from]);
    }
    words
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
    fn what_the_cpu_needs_rides_with_the_texts_length() {
        let resume = Resume { text_bytes: 0x1234_5678, cpu_needs: cpu::FSGSBASE | cpu::PCID, ..Resume::default() };
        let h = header(65_536, 10, index_pages(10, 4096), 4096, &resume);
        assert_eq!(h[10], 0x1234_5678 | 3 << 48);
        let back = read_header(&h, 100).unwrap().resume;
        assert_eq!((back.text_bytes, back.cpu_needs), (0x1234_5678, 3));
        // An image of a kernel that turned nothing on reads as before.
        let none = header(65_536, 10, index_pages(10, 4096), 4096, &Resume { text_bytes: 99, ..Resume::default() });
        assert_eq!((none[10], read_header(&none, 100).unwrap().resume.cpu_needs), (99, 0));
        assert_eq!(lacking(cpu::FSGSBASE | cpu::PCID, cpu::PCID), cpu::FSGSBASE);
        assert_eq!(lacking(cpu::FSGSBASE, cpu::FSGSBASE | cpu::PCID), 0);
        assert_eq!(lacking(0, 0), 0);
    }

    #[test]
    fn the_index_and_its_header() {
        assert_eq!(index_pages(0, 4096), 1);
        // 498 numbers fill the first page with the fourteen words.
        assert_eq!(index_pages(498, 4096), 1);
        assert_eq!(index_pages(499, 4096), 2);
        assert_eq!(pages_for(10_000, 4096, 256), 10_256 + index_pages(10_256, 4096));
        let resume = Resume { entry: 1, entry_physical: 2, cr3: 3, text_hash: 4, text_bytes: 5, clock_ns: 6, cpus: 2, apic_ids: 7, cpu_needs: 0 };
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

    /// xorshift64*: the simulation's numbers, the same every run.
    struct Seeded(u64);

    impl Seeded {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The model's page: 64 bytes (3 pairs a list page), so that small
    /// machines have lists of many pages.
    const PAGE: u64 = 64;
    const WORDS: usize = (PAGE / 8) as usize;

    /// What image page `k` holds, word `w`.
    fn image_word(k: usize, w: usize) -> u64 {
        0x1111_0000_0000_0000 | (k as u64) << 16 | w as u64
    }

    /// One restore on a machine of `frames` frames: the image's page k
    /// in frame `held[k]`, going to `numbers[k]`; free frames handed out
    /// as the restore's allocator does (those that are destinations
    /// passed over). `restore_pairs` and `list_page_words` build the
    /// list into the free frames as ipc.rs's `build` does; the aside
    /// copies are made; then the trampoline is run on the model's memory
    /// as its assembly reads it - list pages followed by their next
    /// word, each pair a page copy. Every destination must end with its
    /// image page, and the list must be read intact to its end.
    fn simulate(frames: u64, numbers: &[u64], held: &[u64], random: &mut Seeded) {
        let mut memory: alloc::vec::Vec<[u64; WORDS]> = (0..frames).map(|_| core::array::from_fn(|_| random.next())).collect();
        for (k, &f) in held.iter().enumerate() {
            memory[f as usize] = core::array::from_fn(|w| image_word(k, w));
        }
        let taken = destinations(numbers, frames);
        // The allocator's free frames, in a random order: from 1 MiB up
        // (it has none below, so no list page is at 0, the list's end),
        // neither held by the image's object nor a destination (those
        // are passed).
        let mut free: alloc::vec::Vec<u64> = (FIRST_FRAME..frames).filter(|f| !held.contains(f) && !is_destination(&taken, *f)).collect();
        for i in (1..free.len()).rev() {
            free.swap(i, random.below(i as u64 + 1) as usize);
        }
        let mut handed = free.into_iter();
        let pairs = restore_pairs(numbers, |k| held[k] * PAGE, &taken, PAGE, || handed.next().map(|f| f * PAGE)).expect("enough free frames");
        assert_eq!(pairs.len(), numbers.len());
        for (k, pair) in pairs.iter().enumerate() {
            assert_eq!(pair.to, numbers[k] * PAGE);
            assert!(!is_destination(&taken, pair.from / PAGE), "page {k} read from a destination: {pair:?}");
            assert_eq!(pair.aside.is_some(), is_destination(&taken, held[k]), "page {k}");
            assert_eq!(pair.aside.unwrap_or(pair.from), held[k] * PAGE);
        }
        let list: alloc::vec::Vec<u64> = (0..list_pages(numbers.len() as u64, PAGE)).map(|_| handed.next().expect("a list frame")).collect();
        for (p, &f) in list.iter().enumerate() {
            let next = list.get(p + 1).map_or(0, |n| n * PAGE);
            let words = list_page_words(&pairs, p, next, PAGE);
            assert!(words.len() <= WORDS);
            memory[f as usize] = [0; WORDS];
            memory[f as usize][..words.len()].copy_from_slice(&words);
        }
        for pair in pairs.iter().filter(|p| p.aside.is_some()) {
            memory[(pair.from / PAGE) as usize] = memory[(pair.aside.unwrap() / PAGE) as usize];
        }
        // The trampoline (hibernate.rs's assembly), page by page.
        let mut at = Some(list[0]);
        let mut copied = 0;
        while let Some(page) = at {
            let count = memory[page as usize][0];
            for i in 0..count as usize {
                let to = memory[page as usize][2 + 2 * i] / PAGE;
                let from = memory[page as usize][3 + 2 * i] / PAGE;
                memory[to as usize] = memory[from as usize];
                copied += 1;
            }
            let next = memory[page as usize][1];
            at = (next != 0).then_some(next / PAGE);
        }
        assert_eq!(copied, numbers.len(), "the list read to its end");
        for (k, &n) in numbers.iter().enumerate() {
            assert!(memory[n as usize].iter().enumerate().all(|(w, &v)| v == image_word(k, w)), "frame {n} does not hold image page {k}");
        }
    }

    /// The model's random layouts: destinations among a machine's frames
    /// from FIRST_FRAME, the image's object in frames that overlap them -
    /// each page's frame a destination (its own, another page's: chains
    /// and cycles) or a frame no page goes to.
    #[test]
    fn the_restore_puts_every_page_in_its_frame_whatever_the_layout() {
        let mut random = Seeded(0x5eed_4b1b_e7a7_e001);
        for round in 0..3000 {
            let frames = FIRST_FRAME + 16 + random.below(240);
            let mut free: alloc::vec::Vec<u64> = (FIRST_FRAME..frames).collect();
            let count = 1 + random.below((frames - FIRST_FRAME) / 3) as usize;
            let mut numbers: alloc::vec::Vec<u64> = (0..count).map(|_| free.swap_remove(random.below(free.len() as u64) as usize)).collect();
            numbers.sort_unstable();
            // How much of the object lies in destination frames: none,
            // some, or all.
            let overlap = random.below(3);
            let mut spare: alloc::vec::Vec<u64> = numbers.clone();
            let mut others: alloc::vec::Vec<u64> = (FIRST_FRAME..frames).filter(|f| numbers.binary_search(f).is_err()).collect();
            let held: alloc::vec::Vec<u64> = (0..count)
                .map(|_| {
                    let pick_destination = !spare.is_empty() && (overlap == 2 || (overlap == 1 && random.below(2) == 0));
                    let pool = if pick_destination || others.is_empty() { &mut spare } else { &mut others };
                    pool.swap_remove(random.below(pool.len() as u64) as usize)
                })
                .collect();
            simulate(frames, &numbers, &held, &mut random);
            let _ = round;
        }
    }

    /// The layouts a naive in-order copy gets wrong: a chain (page k in
    /// the frame page k + 1 goes to), its reverse, a cycle, every page
    /// in its own frame already, and pages swapped in pairs.
    #[test]
    fn chains_and_cycles_are_restored() {
        let mut random = Seeded(7);
        let numbers: alloc::vec::Vec<u64> = (FIRST_FRAME..FIRST_FRAME + 40).collect();
        let n = numbers.len();
        let frames = FIRST_FRAME + 100;
        let layouts: [alloc::vec::Vec<u64>; 5] = [
            (0..n).map(|k| if k + 1 < n { numbers[k + 1] } else { FIRST_FRAME + 60 }).collect(),
            (0..n).map(|k| if k > 0 { numbers[k - 1] } else { FIRST_FRAME + 60 }).collect(),
            (0..n).map(|k| numbers[(k + 1) % n]).collect(),
            numbers.clone(),
            (0..n).map(|k| numbers[k ^ 1]).collect(),
        ];
        for held in &layouts {
            simulate(frames, &numbers, held, &mut random);
        }
        // With no frame to copy aside into, there is no list.
        let taken = destinations(&numbers, frames);
        assert_eq!(restore_pairs(&numbers, |k| layouts[2][k] * PAGE, &taken, PAGE, || None), None);
        // Nothing needs one: every page read where it is.
        let pairs = restore_pairs(&numbers, |k| (FIRST_FRAME + 50 + k as u64) * PAGE, &taken, PAGE, || None).unwrap();
        assert!(pairs.iter().all(|p| p.aside.is_none()));
        // A list page past the pairs: empty, as the trampoline expects
        // of the one page an empty image still has.
        assert_eq!(list_page_words(&pairs, 99, 0, PAGE), [0, 0]);
        assert_eq!(list_page_words(&[], 0, 0, PAGE), [0, 0]);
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
