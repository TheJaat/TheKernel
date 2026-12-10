//! The last boot's crash record as UEFI keeps it (TheTaaJ K224): a
//! firmware variable that survives power-off, where K188's record in
//! memory (`crashrecord`) survives only a warm reset.
//!
//! The kernel writes it when it stops (through the firmware's
//! SetVariable, `efi::set_variable` on a PC); the next boot's loader
//! reads it, checks it, deletes it and hands its bytes over - in the
//! boot info on a PC, as `/chosen`'s `taaj,crash-record` on AArch64.
//! The same checks as the loader's (`bootloader/src/boot/uefi/crashrec.h`),
//! made again here: the kernel believes no bytes it has not checked.
//!
//! The variable: `TaajCrash`, vendor `GUID`, attributes `ATTRIBUTES`.
//! Its body, little-endian, packed:
//!
//! | Offset | Size | What |
//! |---|---|---|
//! | 0 | 4 | `MAGIC`, the bytes "TJCR" |
//! | 4 | 2 | `VERSION` |
//! | 6 | 2 | the text's length, at most `TEXT_MAX` |
//! | 8 | 8 | the boot's generation |
//! | 16 | n | the text: the last bytes the console showed |
//! | 16+n | 4 | CRC32 (IEEE, zlib's) of everything before it |
//!
//! Pure bytes, no firmware: host-tested.

/// "TJCR", read as a little-endian u32.
pub const MAGIC: u32 = u32::from_le_bytes(*b"TJCR");
pub const VERSION: u16 = 1;
pub const TEXT_MAX: usize = 1024;
pub const HEADER: usize = 16;
/// The largest record: header, text, CRC.
pub const MAX: usize = HEADER + TEXT_MAX + 4;

/// The variable's name, UTF-16 and NUL-ended, as SetVariable takes it.
pub const NAME: [u16; 10] = {
    let ascii = *b"TaajCrash\0";
    let mut name = [0u16; 10];
    let mut i = 0;
    while i < ascii.len() {
        name[i] = ascii[i] as u16;
        i += 1;
    }
    name
};
/// 83d82157-5b8a-4eda-9c6d-ae5e827113c0, as UEFI lays a GUID out in
/// memory (the first three fields little-endian).
pub const GUID: [u8; 16] = [
    0x57, 0x21, 0xd8, 0x83, 0x8a, 0x5b, 0xda, 0x4e, 0x9c, 0x6d, 0xae, 0x5e, 0x82, 0x71, 0x13, 0xc0,
];
/// Non-volatile, boot service, runtime.
pub const ATTRIBUTES: u32 = 0x7;

/// CRC32 as zlib computes it: IEEE 802.3's polynomial, reflected,
/// starting from all ones, inverted at the end.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// Why some bytes are not a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bad {
    TooShort,
    Magic,
    Version,
    Length,
    Crc,
}

/// A checked record: the boot it came from, and its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    pub generation: u64,
    pub text: &'a [u8],
}

/// Checks `body` - all of it: a record with bytes after its CRC is
/// not believed, nor a cut one.
pub fn check(body: &[u8]) -> Result<Record<'_>, Bad> {
    if body.len() < HEADER + 4 {
        return Err(Bad::TooShort);
    }
    if u32::from_le_bytes(body[0..4].try_into().unwrap()) != MAGIC {
        return Err(Bad::Magic);
    }
    if u16::from_le_bytes(body[4..6].try_into().unwrap()) != VERSION {
        return Err(Bad::Version);
    }
    let length = usize::from(u16::from_le_bytes(body[6..8].try_into().unwrap()));
    if length > TEXT_MAX || body.len() != HEADER + length + 4 {
        return Err(Bad::Length);
    }
    let end = HEADER + length;
    if crc32(&body[..end]) != u32::from_le_bytes(body[end..end + 4].try_into().unwrap()) {
        return Err(Bad::Crc);
    }
    Ok(Record { generation: u64::from_le_bytes(body[8..16].try_into().unwrap()), text: &body[HEADER..end] })
}

/// Writes a record of `text` - its last `TEXT_MAX` bytes, if longer:
/// the end of a console is what says why it stopped - for boot
/// `generation` into `out`; returns its size.
pub fn make(out: &mut [u8; MAX], text: &[u8], generation: u64) -> usize {
    let text = &text[text.len().saturating_sub(TEXT_MAX)..];
    out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[6..8].copy_from_slice(&(text.len() as u16).to_le_bytes());
    out[8..16].copy_from_slice(&generation.to_le_bytes());
    let end = HEADER + text.len();
    out[HEADER..end].copy_from_slice(text);
    let crc = crc32(&out[..end]);
    out[end..end + 4].copy_from_slice(&crc.to_le_bytes());
    end + 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_is_zlib_s() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn the_guid_is_the_agreed_one() {
        // 83d82157-5b8a-4eda-9c6d-ae5e827113c0, fields as UEFI stores them.
        assert_eq!(u32::from_le_bytes(GUID[0..4].try_into().unwrap()), 0x83d8_2157);
        assert_eq!(u16::from_le_bytes(GUID[4..6].try_into().unwrap()), 0x5b8a);
        assert_eq!(u16::from_le_bytes(GUID[6..8].try_into().unwrap()), 0x4eda);
        assert_eq!(GUID[8..], [0x9c, 0x6d, 0xae, 0x5e, 0x82, 0x71, 0x13, 0xc0]);
        assert_eq!(&NAME[..9], "TaajCrash".encode_utf16().collect::<std::vec::Vec<_>>().as_slice());
        assert_eq!(NAME[9], 0);
    }

    #[test]
    fn a_record_reads_back() {
        let mut body = [0; MAX];
        let size = make(&mut body, b"KERNEL PANIC: a test", 0x0102_0304_0506_0708);
        assert_eq!(size, 16 + 20 + 4);
        assert_eq!(&body[0..4], b"TJCR");
        assert_eq!(body[4..8], [1, 0, 20, 0]);
        let record = check(&body[..size]).unwrap();
        assert_eq!(record.generation, 0x0102_0304_0506_0708);
        assert_eq!(record.text, b"KERNEL PANIC: a test");
    }

    #[test]
    fn every_changed_byte_and_every_cut_is_caught() {
        let mut body = [0; MAX];
        let size = make(&mut body, b"some last words", 9);
        for i in 0..size {
            body[i] ^= 0x40;
            assert!(check(&body[..size]).is_err(), "byte {i} changed, still taken");
            body[i] ^= 0x40;
        }
        for cut in 0..size {
            assert!(check(&body[..cut]).is_err(), "cut to {cut}, still taken");
        }
        assert_eq!(check(&body[..size + 1]), Err(Bad::Length));
    }

    #[test]
    fn a_long_text_keeps_its_end() {
        let text: std::vec::Vec<u8> = (0..TEXT_MAX + 100).map(|i| b'a' + (i % 26) as u8).collect();
        let mut body = [0; MAX];
        let size = make(&mut body, &text, 1);
        assert_eq!(size, MAX);
        assert_eq!(check(&body).unwrap().text, &text[100..]);
        body[6..8].copy_from_slice(&1025u16.to_le_bytes());
        assert_eq!(check(&body), Err(Bad::Length));
    }

    #[test]
    fn the_wrong_version_or_magic_is_not_a_record() {
        let mut body = [0; MAX];
        let size = make(&mut body, b"", 0);
        assert_eq!(size, 20);
        assert!(check(&body[..size]).is_ok());
        body[4] = 2;
        assert_eq!(check(&body[..size]), Err(Bad::Version));
        body[4] = 1;
        body[0] = b'X';
        assert_eq!(check(&body[..size]), Err(Bad::Magic));
    }
}
