//! SMBIOS (K227): what the firmware says the machine is - its maker
//! and product, the firmware's own vendor, version and date, and the
//! processor's speed and cores. Read-only, once, at boot.
//!
//! The firmware leaves an entry point that says where its table of
//! structures is: a PC's BIOS somewhere in 0xF0000-0xFFFFF on a 16-byte
//! boundary ("_SM_" for version 2, "_SM3_" for 3), UEFI firmware in its
//! configuration table, which the loader passes on (BootInfo's `smbios`).
//! Each structure is a formatted part - its type, its length, its
//! handle, then fields - followed by its strings, each ended by a zero,
//! the list ended by another; a field that names a string holds its
//! number, from 1 (0: none).
//!
//! The parsing here works on bytes and is tested on the host; the
//! kernel only finds the bytes (main.rs, `machine.rs`).

use alloc::string::String;

/// What the machine's table says; empty strings for what it does not.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Machine {
    /// "2.8", "3.0": the entry point's version.
    pub version: String,
    /// Type 0: the firmware's vendor, version and release date.
    pub firmware_vendor: String,
    pub firmware_version: String,
    pub firmware_date: String,
    /// Type 1: the system's maker and product.
    pub maker: String,
    pub product: String,
    /// Type 4, the first processor: its name as the firmware gives it,
    /// its top speed in MHz, and its cores and threads (0: not said).
    pub processor: String,
    pub max_mhz: u32,
    pub cores: u32,
    pub threads: u32,
}

/// Where an entry point says the table is: (address, length, version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    pub address: u64,
    pub length: u32,
    pub major: u8,
    pub minor: u8,
}

/// The longest table read: a PC's is a few KiB; a table past this is
/// not believed.
pub const TABLE_MAX: u32 = 64 * 1024;

fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) == 0
}

/// An entry point at the start of `bytes` (at least 32 bytes long, or
/// as much as there is): the table it names, if its signature and
/// checksum are right.
pub fn entry_point(bytes: &[u8]) -> Option<Table> {
    if bytes.len() >= 24 && &bytes[..5] == b"_SM3_" {
        let length = usize::from(bytes[6]);
        if !(24..=bytes.len()).contains(&length) || !checksum_ok(&bytes[..length]) {
            return None;
        }
        let max = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
        let address = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
        return Some(Table { address, length: max.min(TABLE_MAX), major: bytes[7], minor: bytes[8] });
    }
    if bytes.len() >= 31 && &bytes[..4] == b"_SM_" {
        let length = usize::from(bytes[5]);
        if !(31..=bytes.len()).contains(&length) || !checksum_ok(&bytes[..length]) {
            return None;
        }
        // The intermediate anchor, "_DMI_", has its own checksum.
        if &bytes[16..21] != b"_DMI_" || !checksum_ok(&bytes[16..31]) {
            return None;
        }
        let total = u16::from_le_bytes([bytes[22], bytes[23]]);
        let address = u32::from_le_bytes(bytes[24..28].try_into().ok()?);
        return Some(Table { address: u64::from(address), length: u32::from(total).min(TABLE_MAX), major: bytes[6], minor: bytes[7] });
    }
    None
}

/// Searches a PC's BIOS area (`area` is 0xF0000-0xFFFFF's bytes) for an
/// entry point, on 16-byte boundaries; a version 3 one is preferred.
pub fn find_in(area: &[u8]) -> Option<Table> {
    let mut found = None;
    for at in (0..area.len().saturating_sub(16)).step_by(16) {
        if let Some(table) = entry_point(&area[at..area.len().min(at + 32)]) {
            if table.major >= 3 {
                return Some(table);
            }
            found = found.or(Some(table));
        }
    }
    found
}

/// The `n`th string (from 1) after a structure's formatted part.
fn string(strings: &[u8], n: u8) -> String {
    if n == 0 {
        return String::new();
    }
    let text = strings.split(|b| *b == 0).nth(usize::from(n) - 1).unwrap_or(&[]);
    // Printable ASCII only: a firmware's strings are not trusted to be
    // anything else, and the result is shown on a terminal.
    text.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '?' }).collect::<String>().trim().into()
}

/// What `table` (the structures' bytes) says.
pub fn parse(table: &[u8], major: u8, minor: u8) -> Machine {
    let mut machine = Machine { version: alloc::format!("{major}.{minor}"), ..Machine::default() };
    let mut at = 0;
    let (mut seen_firmware, mut seen_system, mut seen_processor) = (false, false, false);
    while at + 4 <= table.len() {
        let kind = table[at];
        let length = usize::from(table[at + 1]);
        if length < 4 || at + length > table.len() {
            break;
        }
        let formatted = &table[at..at + length];
        // The strings: up to the two zeros that end them (a structure
        // with none has just the two).
        let mut end = at + length;
        while end + 1 < table.len() && !(table[end] == 0 && table[end + 1] == 0) {
            end += 1;
        }
        let strings = &table[at + length..end.min(table.len())];
        let byte = |offset: usize| formatted.get(offset).copied().unwrap_or(0);
        let word = |offset: usize| u16::from_le_bytes([byte(offset), byte(offset + 1)]);
        match kind {
            0 if !seen_firmware => {
                seen_firmware = true;
                machine.firmware_vendor = string(strings, byte(4));
                machine.firmware_version = string(strings, byte(5));
                machine.firmware_date = string(strings, byte(8));
            }
            1 if !seen_system => {
                seen_system = true;
                machine.maker = string(strings, byte(4));
                machine.product = string(strings, byte(5));
            }
            4 if !seen_processor => {
                seen_processor = true;
                machine.processor = string(strings, byte(0x10));
                machine.max_mhz = u32::from(word(0x14));
                if length > 0x25 {
                    machine.cores = u32::from(byte(0x23));
                    machine.threads = u32::from(byte(0x25));
                }
            }
            127 => break,
            _ => {}
        }
        at = end + 2;
    }
    machine
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn with_checksum(mut bytes: Vec<u8>, at: usize, from: usize, to: usize) -> Vec<u8> {
        bytes[at] = 0;
        let sum = bytes[from..to].iter().fold(0u8, |s, b| s.wrapping_add(*b));
        bytes[at] = 0u8.wrapping_sub(sum);
        bytes
    }

    fn structure(kind: u8, formatted: &[u8], strings: &[&str]) -> Vec<u8> {
        let mut out = alloc::vec![kind, (formatted.len() + 4) as u8, 0, 0];
        out.extend_from_slice(formatted);
        for s in strings {
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        if strings.is_empty() {
            out.push(0);
        }
        out.push(0);
        out
    }

    fn sample() -> Vec<u8> {
        let mut table = Vec::new();
        // Type 0: vendor 1, version 2, (segment), date 3.
        table.extend(structure(0, &[1, 2, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0], &["EDK II", "1.0", "02/06/2015"]));
        // Type 1: maker 1, product 2.
        table.extend(structure(1, &[1, 2, 0, 0], &["QEMU", "Standard PC (Q35 + ICH9, 2009)"]));
        // Type 4: the formatted part to 0x26 (0x23 cores, 0x25 threads).
        let mut processor = alloc::vec![0u8; 0x2A - 4];
        processor[0x10 - 4] = 1;
        processor[0x14 - 4..0x16 - 4].copy_from_slice(&2000u16.to_le_bytes());
        processor[0x23 - 4] = 2;
        processor[0x25 - 4] = 4;
        table.extend(structure(4, &processor, &["pc-q35 CPU"]));
        table.extend(structure(127, &[], &[]));
        table
    }

    #[test]
    fn reads_the_structures() {
        let m = parse(&sample(), 3, 0);
        assert_eq!(m.version, "3.0");
        assert_eq!(m.firmware_vendor, "EDK II");
        assert_eq!(m.firmware_version, "1.0");
        assert_eq!(m.firmware_date, "02/06/2015");
        assert_eq!(m.maker, "QEMU");
        assert_eq!(m.product, "Standard PC (Q35 + ICH9, 2009)");
        assert_eq!(m.processor, "pc-q35 CPU");
        assert_eq!((m.max_mhz, m.cores, m.threads), (2000, 2, 4));
    }

    #[test]
    fn a_cut_table_is_read_as_far_as_it_goes() {
        let table = sample();
        for cut in 0..table.len() {
            let _ = parse(&table[..cut], 2, 8);
        }
        let m = parse(&table[..40], 2, 8);
        assert_eq!(m.firmware_vendor, "EDK II");
        assert_eq!(m.maker, "");
    }

    #[test]
    fn strings_are_numbered_from_one_and_cleaned() {
        assert_eq!(string(b"a\0b\x01c\0", 2), "b?c");
        assert_eq!(string(b"a\0", 0), "");
        assert_eq!(string(b"a\0", 5), "");
    }

    #[test]
    fn entry_points_of_both_versions() {
        let mut three = alloc::vec![0u8; 24];
        three[..5].copy_from_slice(b"_SM3_");
        three[6] = 24;
        three[7] = 3;
        three[8] = 2;
        three[12..16].copy_from_slice(&0x1234u32.to_le_bytes());
        three[16..24].copy_from_slice(&0xBFF0_0000u64.to_le_bytes());
        let three = with_checksum(three, 5, 0, 24);
        assert_eq!(entry_point(&three), Some(Table { address: 0xBFF0_0000, length: 0x1234, major: 3, minor: 2 }));

        let mut two = alloc::vec![0u8; 31];
        two[..4].copy_from_slice(b"_SM_");
        two[5] = 31;
        two[6] = 2;
        two[7] = 8;
        two[16..21].copy_from_slice(b"_DMI_");
        two[22..24].copy_from_slice(&300u16.to_le_bytes());
        two[24..28].copy_from_slice(&0xF0100u32.to_le_bytes());
        let two = with_checksum(with_checksum(two, 21, 16, 31), 4, 0, 31);
        assert_eq!(entry_point(&two), Some(Table { address: 0xF0100, length: 300, major: 2, minor: 8 }));

        let mut broken = two.clone();
        broken[24] ^= 1;
        assert_eq!(entry_point(&broken), None);

        let mut area = alloc::vec![0u8; 256];
        area[64..95].copy_from_slice(&two);
        assert_eq!(find_in(&area).map(|t| t.address), Some(0xF0100));
        area[128..152].copy_from_slice(&three);
        assert_eq!(find_in(&area).map(|t| t.major), Some(3));
    }
}
