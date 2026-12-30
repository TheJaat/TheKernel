//! The programs built into the kernel, packed (boot-fast-2): unpacked
//! here when one is started.
//!
//! The loader reads the whole kernel from the boot medium before it
//! starts, and the PC's kernel is mostly its programs: 16 MiB of them,
//! read from a CD at about 18 MB a second. Packed at build time
//! (tools/lz4pack.c) they are about half that.
//!
//! A packed program is:
//!
//!   - the magic `TLZ4`;
//!   - its unpacked size, four bytes little-endian;
//!   - one LZ4 block: sequences, each a token byte (the count of literal
//!     bytes in its high four bits, the match's length less 4 in its low
//!     four), the count's extra bytes (while 255), the literals, the
//!     match's offset back (two bytes, little-endian, 1 to 65535) and the
//!     length's extra bytes. The last sequence is literals only.
//!
//! The bytes are the kernel's own, signed with it, but `unpack` is
//! written as if they were not: it never reads or writes past an end,
//! and refuses (Damaged) a block that does not make exactly the size its
//! header says.

use alloc::vec::Vec;

pub const MAGIC: &[u8; 4] = b"TLZ4";
const HEADER: usize = 8;
const MIN_MATCH: usize = 4;
/// Room past a program's end for the whole-word copies.
const SLACK: usize = 32;

/// Whether `bytes` are a packed program (by its magic).
pub fn is_packed(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER && bytes[..4] == MAGIC[..]
}

/// A length's extra bytes, read at `at`.
fn read_length(input: &[u8], at: &mut usize) -> Option<usize> {
    let mut length = 0usize;
    loop {
        let byte = *input.get(*at)?;
        *at += 1;
        length = length.checked_add(byte as usize)?;
        if byte != 255 {
            return Some(length);
        }
    }
}

/// Why a block was not unpacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not a packed program, or not one whole: cut short, a match out of
    /// what is already out, more or fewer bytes than its size.
    Damaged,
    /// No room for it in the heap.
    NoRoom,
}

/// The program `packed` holds.
pub fn unpack(packed: &[u8]) -> Result<Vec<u8>, Refused> {
    if !is_packed(packed) {
        return Err(Refused::Damaged);
    }
    unpack_block(packed).ok_or(Refused::Damaged)?
}

/// `unpack`'s work: None for a damaged block, Some(Err) for no room.
fn unpack_block(packed: &[u8]) -> Option<Result<Vec<u8>, Refused>> {
    let size = u32::from_le_bytes([packed[4], packed[5], packed[6], packed[7]]) as usize;
    let input = &packed[HEADER..];
    // No more room asked for than the block could make: a size that is
    // a lie costs nothing. SLACK more, for the whole-word copies (below),
    // cut off at the end.
    if size > input.len().saturating_mul(255) {
        return None;
    }
    let mut out: Vec<u8> = Vec::new();
    if out.try_reserve_exact(size + SLACK).is_err() {
        return Some(Err(Refused::NoRoom));
    }
    out.resize(size + SLACK, 0);
    // How far the program is made: `out[..made]`. Every copy is checked
    // to end within `size` first; a whole-word copy may write up to 15
    // bytes past its end, which the next copy overwrites, or the cut at
    // the end takes off. (Byte by byte, with Vec's checks, this was
    // about 170 MB a second in the kernel: 17 ms for the 2.7 MiB mnt.)
    let mut made = 0;
    let mut at = 0;
    loop {
        let token = *input.get(at)?;
        at += 1;
        let mut count = (token >> 4) as usize;
        if count == 15 {
            count = count.checked_add(read_length(input, &mut at)?)?;
        }
        let end = at.checked_add(count)?;
        if end > input.len() || count > size - made {
            return None;
        }
        if count <= 16 && at + 16 <= input.len() {
            // A short run, most of them: one whole 16 bytes.
            out[made..made + 16].copy_from_slice(&input[at..at + 16]);
        } else {
            out[made..made + count].copy_from_slice(&input[at..end]);
        }
        made += count;
        at = end;
        if at == input.len() {
            break;
        }
        let offset = u16::from_le_bytes([*input.get(at)?, *input.get(at + 1)?]) as usize;
        at += 2;
        if offset == 0 || offset > made {
            return None;
        }
        let mut length = (token & 15) as usize;
        if length == 15 {
            length = length.checked_add(read_length(input, &mut at)?)?;
        }
        length = length.checked_add(MIN_MATCH)?;
        if length > size - made {
            return None;
        }
        let from = made - offset;
        if offset >= 16 {
            // 16 bytes at a time: each copy's source ends before its
            // destination starts, so it copies bytes already made.
            let mut k = 0;
            while k < length {
                out.copy_within(from + k..from + k + 16, made + k);
                k += 16;
            }
        } else if offset >= 8 {
            let mut k = 0;
            while k < length {
                out.copy_within(from + k..from + k + 8, made + k);
                k += 8;
            }
        } else {
            // Closer than a word (an offset of 1 repeats the last byte):
            // byte by byte, each from what was just made.
            for k in 0..length {
                out[made + k] = out[from + k];
            }
        }
        made += length;
    }
    if made != size {
        return None;
    }
    out.truncate(size);
    Some(Ok(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A plain greedy packer, for the tests: one place remembered per
    /// four bytes (tools/lz4pack.c is TheTaaJ's other packer, which checks
    /// its blocks with a decoder of its own).
    fn pack(input: &[u8]) -> Vec<u8> {
        fn length(out: &mut Vec<u8>, mut n: usize) {
            while n >= 255 {
                out.push(255);
                n -= 255;
            }
            out.push(n as u8);
        }
        fn emit(out: &mut Vec<u8>, literals: &[u8], matched: Option<(usize, usize)>) {
            let extra = matched.map_or(0, |(_, l)| l - MIN_MATCH);
            out.push(((literals.len().min(15) as u8) << 4) | extra.min(15) as u8);
            if literals.len() >= 15 {
                length(out, literals.len() - 15);
            }
            out.extend_from_slice(literals);
            if let Some((offset, _)) = matched {
                out.extend_from_slice(&(offset as u16).to_le_bytes());
                if extra >= 15 {
                    length(out, extra - 15);
                }
            }
        }
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(input.len() as u32).to_le_bytes());
        let n = input.len();
        let mut anchor = 0;
        if n > 12 {
            let mut table = vec![usize::MAX; 4096];
            let (limit, end) = (n - 12, n - 5);
            let mut i = 0;
            while i < limit {
                let four = u32::from_le_bytes(input[i..i + 4].try_into().unwrap());
                let slot = (four.wrapping_mul(2_654_435_761) >> 20) as usize;
                let seen = table[slot];
                table[slot] = i;
                if seen != usize::MAX && i - seen <= 65535 && input[seen..seen + 4] == input[i..i + 4] {
                    let mut l = MIN_MATCH;
                    while i + l < end && input[seen + l] == input[i + l] {
                        l += 1;
                    }
                    emit(&mut out, &input[anchor..i], Some((i - seen, l)));
                    i += l;
                    anchor = i;
                    continue;
                }
                i += 1;
            }
        }
        emit(&mut out, &input[anchor..], None);
        out
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn sample(random: &mut Random, len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            match random.next() % 3 {
                0 => data.extend((0..random.next() % 40).map(|_| random.next() as u8)),
                1 => data.extend(core::iter::repeat_n(random.next() as u8, (random.next() % 300) as usize)),
                _ if !data.is_empty() => {
                    let from = (random.next() as usize) % data.len();
                    let n = ((random.next() % 200) as usize).min(data.len() - from);
                    let copy = data[from..from + n].to_vec();
                    data.extend_from_slice(&copy);
                }
                _ => {}
            }
        }
        data.truncate(len);
        data
    }

    #[test]
    fn every_size_and_kind_unpacks() {
        let mut random = Random(0x2545_F491_4F6C_DD1D);
        for len in (0..80).chain([255, 256, 4096, 65_535, 65_536, 70_000, 300_000]) {
            let data = sample(&mut random, len);
            let packed = pack(&data);
            assert!(is_packed(&packed));
            assert_eq!(unpack(&packed).as_deref(), Ok(&data[..]), "length {len}");
        }
    }

    #[test]
    fn overlapping_matches_repeat() {
        // "ab" then a match of 30 at offset 2; "x" then 40 at offset 1;
        // then the five last literals.
        let mut block = MAGIC.to_vec();
        block.extend_from_slice(&(2 + 30 + 1 + 40 + 5u32).to_le_bytes());
        block.extend_from_slice(&[0x2F, b'a', b'b', 2, 0, 30 - 4 - 15]);
        block.extend_from_slice(&[0x1F, b'x', 1, 0, 40 - 4 - 15]);
        block.extend_from_slice(&[0x50, b'1', b'2', b'3', b'4', b'5']);
        let mut want = b"ab".repeat(16);
        want.extend_from_slice(&[b'x'; 41]);
        want.extend_from_slice(b"12345");
        assert_eq!(unpack(&block), Ok(want));
    }

    #[test]
    fn damaged_blocks_are_refused_never_overrun() {
        let mut random = Random(99);
        let data = sample(&mut random, 20_000);
        let packed = pack(&data);
        // Every cut short, and the size said wrong either way.
        for cut in [HEADER, HEADER + 1, packed.len() / 2, packed.len() - 1] {
            assert_eq!(unpack(&packed[..cut]), Err(Refused::Damaged), "cut at {cut}");
        }
        for size in [0u32, 19_999, 20_001, u32::MAX] {
            let mut lied = packed.clone();
            lied[4..8].copy_from_slice(&size.to_le_bytes());
            assert_eq!(unpack(&lied), Err(Refused::Damaged), "size {size}");
        }
        // Not packed at all: an ELF file.
        assert_eq!(unpack(b"\x7fELF\x02\x01\x01\0\0\0"), Err(Refused::Damaged));
        // An offset of 0, and one past the start.
        let mut zero = MAGIC.to_vec();
        zero.extend_from_slice(&20u32.to_le_bytes());
        zero.extend_from_slice(&[0x10, b'a', 0, 0]);
        assert_eq!(unpack(&zero), Err(Refused::Damaged));
        let mut far = MAGIC.to_vec();
        far.extend_from_slice(&20u32.to_le_bytes());
        far.extend_from_slice(&[0x10, b'a', 2, 0]);
        assert_eq!(unpack(&far), Err(Refused::Damaged));
        // Every byte flipped in turn: refused or some other bytes, but
        // never a panic.
        for at in HEADER..packed.len().min(HEADER + 400) {
            let mut flipped = packed.clone();
            flipped[at] ^= 0xA5;
            let _ = unpack(&flipped);
        }
    }
}
