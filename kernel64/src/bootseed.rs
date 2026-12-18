//! Random bytes from the firmware for the kernel's generator (boot-rng-1).
//!
//! Where they come from:
//!   - the PC's UEFI loader asks the firmware's EFI_RNG_PROTOCOL for 32
//!     bytes and hands them on in its own buffer, named by the boot info
//!     (`BootInfo::rng_seed`);
//!   - on a device tree's machines, `/chosen` may hold `rng-seed` (QEMU
//!     puts one there when it starts a kernel itself; Linux's name),
//!     `kaslr-seed` (8 bytes, the older name), and `taaj,rng-seed` (the
//!     AArch64 UEFI loader's, from EFI_RNG_PROTOCOL).
//!
//! All of them go into one [`Seed`], which random.rs stirs into its key
//! with the boot's other samples. A seed only adds: the key is stirred
//! with it as with any sample (chacha's block over the key and the
//! sample), so an empty or a known seed leaves the key as unguessable as
//! the other samples made it - and with no seed at all, nothing is
//! stirred and the generator starts exactly as before.
//!
//! Once copied, the bytes are zeroed where the loader left them (the
//! boot info's buffer, the tree's properties) - as Linux does with the
//! tree's `rng-seed` - so the seed is nowhere but in the key.

use crate::devicetree::Tree;

/// The most bytes kept: longer sources are folded in (XOR), so none of
/// their bytes is lost, but the seed's size stays fixed.
pub const SEED_MAX: usize = 64;

/// `/chosen`'s properties that hold random bytes, in the order read.
pub const TREE_PROPERTIES: [&str; 3] = ["rng-seed", "kaslr-seed", "taaj,rng-seed"];

/// The firmware's random bytes, gathered from every source there was.
///
/// Neither `Copy` nor `Clone`, and zeroed when dropped (a review of
/// boot-rng-1): a `Copy` seed returned by value (`take_tree_seed`) or
/// passed on left whole copies in dead stack frames, so "nowhere but in
/// the key" was not quite true. Now the one value is moved, lent by
/// `&mut` to the generator, zeroed there (`forget`) and zeroed again
/// wherever it ends (`Drop`). A move may still be a memcpy that leaves
/// the old bytes behind (the compiler decides; with optimisation the
/// value is usually built in place) - that is not something Rust lets a
/// type forbid.
pub struct Seed {
    bytes: [u8; SEED_MAX],
    /// How many of `bytes` hold something: the most any source reached.
    used: usize,
    /// How many bytes came in, from how many sources (for the boot log).
    taken: usize,
    sources: usize,
}

impl Seed {
    pub const fn new() -> Seed {
        Seed { bytes: [0; SEED_MAX], used: 0, taken: 0, sources: 0 }
    }

    /// Adds `bytes` from one source. Past `SEED_MAX` they wrap round and
    /// are XORed onto the first ones; a source of no bytes counts for
    /// nothing.
    pub fn add(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        for (n, &byte) in bytes.iter().enumerate() {
            self.bytes[n % SEED_MAX] ^= byte;
        }
        self.used = self.used.max(bytes.len().min(SEED_MAX));
        self.taken += bytes.len();
        self.sources += 1;
    }

    /// The words to stir into the generator: one per 8 bytes used (the
    /// last one zero-padded). None when no source gave any.
    pub fn words(&self) -> impl Iterator<Item = u64> + '_ {
        self.bytes[..self.used].chunks(8).map(|chunk| {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            u64::from_le_bytes(word)
        })
    }

    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    /// Bytes taken in, and from how many sources.
    pub fn taken(&self) -> (usize, usize) {
        (self.taken, self.sources)
    }

    /// Zeroes the copy, once it is in the key.
    pub fn forget(&mut self) {
        for byte in self.bytes.iter_mut() {
            // SAFETY: a plain byte of our own; volatile so that the
            // zeroing of a value about to die is not left out.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        self.used = 0;
        // Not moved before or after by the compiler: the bytes are zero
        // by the time anything that follows runs.
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Seed {
    fn drop(&mut self) {
        self.forget();
    }
}

impl Default for Seed {
    fn default() -> Seed {
        Seed::new()
    }
}

/// Where in the tree's bytes each of `/chosen`'s seed properties is:
/// (offset from the start of the blob, length). Adds their bytes to
/// `seed` as it goes. The caller zeroes those ranges once the tree is
/// no longer read through the reference it was parsed from.
pub fn from_tree(tree: &Tree, blob: &[u8], seed: &mut Seed) -> [Option<(usize, usize)>; TREE_PROPERTIES.len()] {
    let mut places = [None; TREE_PROPERTIES.len()];
    let Some(chosen) = tree.find("/chosen") else { return places };
    let start = blob.as_ptr() as usize;
    for (place, name) in places.iter_mut().zip(TREE_PROPERTIES) {
        let Some(value) = chosen.property(name) else { continue };
        seed.add(value);
        let at = (value.as_ptr() as usize).wrapping_sub(start);
        // Only a range inside the blob is handed back to be zeroed.
        if at.checked_add(value.len()).is_some_and(|end| end <= blob.len()) && !value.is_empty() {
            *place = Some((at, value.len()));
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chacha::Generator;
    use crate::devicetree::tests::Builder;

    fn key_after(seed: &Seed, others: &[u64]) -> [u32; 8] {
        let mut generator = Generator::new();
        for &word in seed.words().collect::<alloc::vec::Vec<_>>().iter().chain(others) {
            generator.stir(word);
        }
        generator.split(0)
    }

    #[test]
    fn no_seed_stirs_nothing() {
        let seed = Seed::new();
        assert!(seed.is_empty());
        assert_eq!(seed.words().count(), 0);
        // So the key is exactly what the other samples alone make: the
        // generator starts as it did before boot-rng-1.
        let mut before = Generator::new();
        before.stir(7);
        before.stir(9);
        assert_eq!(key_after(&seed, &[7, 9]), before.split(0));
        let mut empty = Seed::new();
        empty.add(&[]);
        assert_eq!(empty.taken(), (0, 0));
        assert!(empty.is_empty());
    }

    #[test]
    fn a_seed_changes_the_key_and_every_byte_counts() {
        let mut seed = Seed::new();
        seed.add(&[0x11; 32]);
        assert_eq!(seed.words().count(), 4);
        assert_ne!(key_after(&seed, &[7, 9]), key_after(&Seed::new(), &[7, 9]));
        // One byte different: another key.
        let mut other = Seed::new();
        let mut bytes = [0x11u8; 32];
        bytes[31] ^= 1;
        other.add(&bytes);
        assert_ne!(key_after(&seed, &[7, 9]), key_after(&other, &[7, 9]));
        // A source longer than SEED_MAX is folded, not cut.
        let mut long = [0u8; SEED_MAX + 1];
        let mut folded = Seed::new();
        folded.add(&long);
        long[SEED_MAX] = 5;
        let mut folded5 = Seed::new();
        folded5.add(&long);
        assert_ne!(key_after(&folded, &[]), key_after(&folded5, &[]));
        assert_eq!(folded5.taken(), (SEED_MAX + 1, 1));
    }

    #[test]
    fn a_short_tail_is_padded_and_forget_zeroes() {
        let mut seed = Seed::new();
        seed.add(&[1, 2, 3, 4, 5, 6, 7, 8, 9]); // kaslr-seed-like plus one
        let words: alloc::vec::Vec<u64> = seed.words().collect();
        assert_eq!(words, [0x0807_0605_0403_0201, 0x09]);
        seed.forget();
        assert!(seed.is_empty());
        assert!(seed.bytes.iter().all(|&b| b == 0));
    }

    #[test]
    fn the_trees_seed_properties_are_found_and_placed() {
        let blob = Builder::new()
            .begin("")
            .begin("chosen")
            .bytes("rng-seed", &[0xA5; 64])
            .bytes("kaslr-seed", &[1, 2, 3, 4, 5, 6, 7, 8])
            .bytes("taaj,rng-seed", &[0x3C; 32])
            .end()
            .end()
            .blob();
        let tree = Tree::new(&blob).unwrap();
        let mut seed = Seed::new();
        let places = from_tree(&tree, &blob, &mut seed);
        assert_eq!(seed.taken(), (64 + 8 + 32, 3));
        for (place, (name, length)) in places.iter().zip([("rng-seed", 64), ("kaslr-seed", 8), ("taaj,rng-seed", 32)]) {
            let (at, len) = place.expect(name);
            assert_eq!(len, length, "{name}");
            assert_eq!(&blob[at..at + len], tree.find("/chosen").unwrap().property(name).unwrap(), "{name}: the range is its value");
        }
    }

    #[test]
    fn a_tree_without_them_gives_nothing() {
        let blob = Builder::new().begin("").begin("chosen").bytes("bootargs", b"quiet\0").end().end().blob();
        let tree = Tree::new(&blob).unwrap();
        let mut seed = Seed::new();
        assert_eq!(from_tree(&tree, &blob, &mut seed), [None; 3]);
        assert!(seed.is_empty());
        // No /chosen at all.
        let blob = Builder::new().begin("").end().blob();
        assert_eq!(from_tree(&Tree::new(&blob).unwrap(), &blob, &mut seed), [None; 3]);
    }

    /// A seed is zeroed when it is dropped (the review of boot-rng-1),
    /// not only when `forget` is called: whatever path drops it - an
    /// early return, a panic's unwinding in a host test - leaves no
    /// bytes behind in its last place.
    #[test]
    fn a_dropped_seed_is_zeroed() {
        let mut seed = core::mem::ManuallyDrop::new(Seed::new());
        seed.add(&[0xA5; 40]);
        assert!(seed.bytes.iter().any(|&b| b != 0));
        // SAFETY: dropped once, here; its fields are plain bytes and
        // numbers, still in `seed`'s memory, read below only to see them.
        unsafe { core::mem::ManuallyDrop::drop(&mut seed) };
        assert!(seed.bytes.iter().all(|&b| b == 0));
        assert_eq!(seed.used, 0);
    }
}
