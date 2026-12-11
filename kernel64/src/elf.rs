//! Reading user programs: ELF64 executables, at a fixed address or
//! position-independent.
//!
//! A program file is untrusted input, possibly broken, possibly hostile,
//! so every number in it is checked before it is used: offsets stay
//! inside the file, segments stay inside user space and do not overlap,
//! sizes do not overflow. A bad file is an error, never a kernel crash.
//!
//! Two rules go beyond the format:
//!   - W^X: no segment may be both writable and executable. Memory that
//!     can be written and then run is how injected code runs; refusing
//!     it at load time closes that door for every program.
//!   - nothing below 64 KiB: page 0 stays unmapped so null pointers
//!     fault, with a margin for null + small offsets.
//!   - at most MEMORY_MAX in all: a few bytes of file can ask for
//!     gigabytes of zeroed memory, and loading it would take every frame
//!     the machine has before failing.
//!
//! A program may say how big a stack it wants: the size of its
//! PT_GNU_STACK header, which `ld.lld -z stack-size=N` writes. Between
//! STACK_MIN and STACK_MAX, in whole pages; a program that says nothing
//! gets STACK_DEFAULT. The stack is reserved, not taken: a page of it
//! gets memory when first touched (process.rs), so a big one costs
//! only what is used.
//!
//! A position-independent program (ET_DYN, built as a static PIE: K25)
//! may be put anywhere: `Image::place` moves it, and the loader writes
//! its RELATIVE relocations - each "the image's address plus this" -
//! into the pages as it fills them, so the program starts with every
//! pointer right and needs no code of its own to fix them. Only those:
//! a program that needs a dynamic linker (PT_INTERP, DT_NEEDED) or
//! symbols looked up (any other relocation) is refused - TheTaaJ has
//! no shared libraries. As the kernel writes them, even pointers in a
//! read-only segment (`.init_array`, vtables) are fixed and stay
//! read-only.
//!
//! This only parses and validates; the kernel does the copying and
//! mapping (process.rs). The file is read through `Source`, so that it
//! need not be one slice in memory: a big program is read straight out
//! of the pages of the memory object it came in.

use alloc::vec::Vec;
use core::fmt;
use core::ops::Range;

pub const PAGE: u64 = crate::memory::addr::PAGE_SIZE;
/// The lowest address a segment may use.
pub const LOWEST_ADDRESS: u64 = 0x1_0000;
/// The most memory one program's segments may take, in whole pages: 1
/// GiB. The program's memory limit (account.rs) is checked too, before
/// a page is loaded; this only refuses nonsense early.
pub const MEMORY_MAX: u64 = 1 << 30;
/// The stack sizes, from abi::stack (libc reads them there too).
pub const STACK_MIN: u64 = abi::stack::MIN;
pub const STACK_DEFAULT: u64 = abi::stack::DEFAULT;
pub const STACK_MAX: u64 = abi::stack::MAX;
/// The most program headers a file may have. Real programs have fewer
/// than a dozen; the limit keeps a hostile file from making the kernel
/// read megabytes of them.
pub const HEADERS_MAX: u64 = 128;
/// The most relocations a position-independent program may have: each
/// is kept (16 bytes) while it loads. A big Rust program has tens of
/// thousands.
pub const RELOCATIONS_MAX: u64 = 1 << 20;
/// The most a segment may ask to be aligned to: a 2 MiB page.
pub const ALIGN_MAX: u64 = 2 << 20;

/// Where a program file's bytes are read from: a slice, or the pages
/// of a memory object.
pub trait Source {
    /// How many bytes the file has.
    fn file_size(&self) -> u64;
    /// Fills `out` with the bytes from `offset` on. The caller keeps
    /// `offset + out.len()` within `file_size()`.
    fn read(&self, offset: u64, out: &mut [u8]);
}

impl Source for [u8] {
    fn file_size(&self) -> u64 {
        self.len() as u64
    }
    fn read(&self, offset: u64, out: &mut [u8]) {
        out.copy_from_slice(&self[offset as usize..][..out.len()]);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub virtual_range: Range<u64>,
    /// The bytes to copy from the file; the rest of the range is zeroed.
    pub file_range: Range<usize>,
    pub writable: bool,
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub entry: u64,
    pub segments: Vec<Segment>,
    /// The stack's size in bytes: a whole number of pages.
    pub stack: u64,
    /// The program headers, as in the file (56 bytes each): the program
    /// may ask for them (PROGRAM_HEADERS), to find its thread-local
    /// storage template (PT_TLS) and to answer dl_iterate_phdr. Once
    /// placed, their addresses are where things are, not where they
    /// were linked - so libc needs no load address (dl_iterate_phdr's
    /// `dlpi_addr` stays 0) and crash reports name the real ranges.
    pub headers: Vec<u8>,
    /// Position-independent (ET_DYN): `place` may move it.
    pub movable: bool,
    /// What to write before it runs, sorted by address: 8 bytes of
    /// `value` at `address` (its RELATIVE relocations; once placed, both
    /// moved by as much as the image).
    pub relocations: Vec<Relocation>,
    /// What its loaded segments must be aligned to: a page, or more if
    /// one asks (p_align), up to ALIGN_MAX.
    pub align: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Relocation {
    pub address: u64,
    pub value: u64,
}

impl Image {
    /// The pages it covers, as it is now.
    pub fn span(&self) -> Range<u64> {
        let start = self.segments.iter().map(|s| s.virtual_range.start).min().unwrap_or(0) & !(PAGE - 1);
        let end = self.segments.iter().map(|s| s.virtual_range.end).max().unwrap_or(0);
        start..end.next_multiple_of(PAGE)
    }

    /// Moves a position-independent image so that its first page is at
    /// `base`: its segments, entry, headers and relocations. The result
    /// must lie in `LOWEST_ADDRESS..user_end`.
    pub fn place(&mut self, base: u64, user_end: u64) -> Result<(), ElfError> {
        debug_assert!(self.movable && base.is_multiple_of(self.align));
        let span = self.span();
        if base < LOWEST_ADDRESS || base.checked_add(span.end - span.start).is_none_or(|end| end > user_end) {
            return Err(ElfError::SegmentOutsideUserSpace);
        }
        let delta = base.wrapping_sub(span.start);
        for segment in &mut self.segments {
            segment.virtual_range = segment.virtual_range.start + delta..segment.virtual_range.end + delta;
        }
        self.entry = self.entry.wrapping_add(delta);
        for h in self.headers.as_chunks_mut::<56>().0 {
            // All but the stack's, whose "address" is none.
            if u32_at(h, 0) != PT_GNU_STACK {
                for at in [16, 24] {
                    let moved = u64_at(h, at).wrapping_add(delta);
                    h[at..at + 8].copy_from_slice(&moved.to_le_bytes());
                }
            }
        }
        for r in &mut self.relocations {
            r.address = r.address.wrapping_add(delta);
            r.value = r.value.wrapping_add(delta);
        }
        Ok(())
    }

    /// The relocations that land in the page at `page`.
    pub fn relocations_in(&self, page: u64) -> &[Relocation] {
        let first = self.relocations.partition_point(|r| r.address < page);
        let past = self.relocations.partition_point(|r| r.address < page + PAGE);
        &self.relocations[first..past]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    TooShort,
    NotElf,
    Not64BitLittleEndian,
    NotExecutable,
    WrongMachine,
    BadProgramHeaders,
    SegmentOutsideFile,
    SegmentOutsideUserSpace,
    SegmentsOverlap,
    WritableAndExecutable,
    NothingToLoad,
    EntryNotExecutable,
    TooBig,
    /// It asks for a dynamic linker or shared libraries.
    NeedsDynamicLinking,
    /// A relocation the kernel does not do, or one outside the image.
    BadRelocations,
    /// A segment asks for an alignment that is no power of two, or more
    /// than ALIGN_MAX.
    BadAlignment,
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_RELSZ: u64 = 18;
const DT_RELRSZ: u64 = 35;
/// The most .dynamic a program may have: real ones have a few dozen
/// entries of 16 bytes.
const DYNAMIC_MAX: u64 = 64 << 10;
/// "Write the image's address plus the addend": the one relocation a
/// static PIE needs.
#[cfg(target_arch = "aarch64")]
const R_RELATIVE: u32 = 1027;
/// RISC-V's (K169): R_RISCV_RELATIVE.
#[cfg(target_arch = "riscv64")]
const R_RELATIVE: u32 = 3;
#[cfg(target_arch = "x86_64")]
const R_RELATIVE: u32 = 8;
/// LoongArch's (K170): R_LARCH_RELATIVE.
#[cfg(target_arch = "loongarch64")]
const R_RELATIVE: u32 = 3;
const PT_GNU_STACK: u32 = 0x6474_e551;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
/// The "machine" numbers of the CPUs the kernel runs on: which
/// instructions the file holds.
pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;
pub const EM_RISCV: u16 = 243;
pub const EM_LOONGARCH: u16 = 258;
/// RISC-V's e_flags say the float ABI the file was built for (bits 1-2)
/// and whether it is RV64E, with 16 registers (bit 3). TheTaaJ's
/// programs are lp64d (hardfloat-1, K169): doubles passed in the FP
/// registers. A soft-float or single-float program would read its
/// arguments where none were put, and an RV64E one assumes a register
/// file the others do not: both refused, as a program for another CPU.
const EF_RISCV_FLOAT_ABI: u32 = 0x6;
const EF_RISCV_FLOAT_ABI_DOUBLE: u32 = 0x4;
const EF_RISCV_RVE: u32 = 0x8;

/// The machine this kernel was built for. A program for the other one
/// is a perfectly good ELF file whose first instruction would be
/// nonsense here, so the loader refuses it by this number.
#[cfg(target_arch = "aarch64")]
pub const NATIVE_MACHINE: u16 = EM_AARCH64;
#[cfg(target_arch = "riscv64")]
pub const NATIVE_MACHINE: u16 = EM_RISCV;
#[cfg(target_arch = "x86_64")]
pub const NATIVE_MACHINE: u16 = EM_X86_64;
#[cfg(target_arch = "loongarch64")]
pub const NATIVE_MACHINE: u16 = EM_LOONGARCH;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Checks `file` and describes what to load where. Segments must end at
/// or below `user_end`. The program must be for this kernel's CPU.
pub fn parse(file: &(impl Source + ?Sized), user_end: u64) -> Result<Image, ElfError> {
    parse_for(file, user_end, NATIVE_MACHINE)
}

/// `parse`, for a program that must be for `machine`.
pub fn parse_for(source: &(impl Source + ?Sized), user_end: u64, machine: u16) -> Result<Image, ElfError> {
    let length = source.file_size();
    if length < 64 {
        return Err(ElfError::TooShort);
    }
    // Only the headers are read here, each once, into the kernel's own
    // memory: what is checked is then what is used.
    let mut file = [0u8; 64];
    source.read(0, &mut file);
    if &file[0..4] != b"\x7FELF" {
        return Err(ElfError::NotElf);
    }
    if file[4] != 2 || file[5] != 1 {
        return Err(ElfError::Not64BitLittleEndian);
    }
    let movable = match u16_at(&file, 16) {
        ET_EXEC => false,
        ET_DYN => true,
        _ => return Err(ElfError::NotExecutable),
    };
    if u16_at(&file, 18) != machine {
        return Err(ElfError::WrongMachine);
    }
    let flags = u32_at(&file, 48);
    if machine == EM_RISCV && (flags & EF_RISCV_FLOAT_ABI != EF_RISCV_FLOAT_ABI_DOUBLE || flags & EF_RISCV_RVE != 0) {
        return Err(ElfError::WrongMachine);
    }
    let entry = u64_at(&file, 24);
    let header_offset = u64_at(&file, 32);
    let header_size = u16_at(&file, 54) as u64;
    let header_count = u16_at(&file, 56) as u64;
    if header_size != 56
        || header_count > HEADERS_MAX
        || header_offset.checked_add(header_size * header_count).is_none_or(|end| end > length)
    {
        return Err(ElfError::BadProgramHeaders);
    }
    let mut headers = alloc::vec![0u8; (header_size * header_count) as usize];
    source.read(header_offset, &mut headers);

    let mut segments: Vec<Segment> = Vec::new();
    let mut memory = 0;
    let mut stack = STACK_DEFAULT;
    let mut align = PAGE;
    // PT_DYNAMIC's place in the file, read once the segments are known.
    let mut dynamic = None;
    for h in headers.as_chunks::<56>().0 {
        if u32_at(h, 0) == PT_INTERP {
            return Err(ElfError::NeedsDynamicLinking);
        }
        if u32_at(h, 0) == PT_DYNAMIC {
            dynamic = Some((u64_at(h, 8), u64_at(h, 32)));
            continue;
        }
        if u32_at(h, 0) == PT_GNU_STACK {
            // Its size, if it has one, is the stack the program wants.
            // abi rounds it to 4 KiB; the kernel maps whole pages of
            // its own size (16 or 64 KiB on some AArch64 builds: K205).
            stack = abi::stack::size(u64_at(h, 40)).ok_or(ElfError::TooBig)?.next_multiple_of(PAGE);
            continue;
        }
        if u32_at(h, 0) != PT_LOAD {
            continue;
        }
        let flags = u32_at(h, 4);
        let offset = u64_at(h, 8);
        let address = u64_at(h, 16);
        let file_size = u64_at(h, 32);
        let memory_size = u64_at(h, 40);
        if memory_size == 0 {
            continue;
        }
        if file_size > memory_size
            || offset.checked_add(file_size).is_none_or(|end| end > length)
        {
            return Err(ElfError::SegmentOutsideFile);
        }
        let end = address.checked_add(memory_size).ok_or(ElfError::SegmentOutsideUserSpace)?;
        // A movable one is checked where it is put (`place`); as linked,
        // it is usually at 0.
        if (!movable && address < LOWEST_ADDRESS) || end > user_end {
            return Err(ElfError::SegmentOutsideUserSpace);
        }
        let segment_align = u64_at(h, 48).max(1);
        if !segment_align.is_power_of_two() || segment_align > ALIGN_MAX {
            return Err(ElfError::BadAlignment);
        }
        align = align.max(segment_align);
        let (writable, executable) = (flags & PF_W != 0, flags & PF_X != 0);
        if writable && executable {
            return Err(ElfError::WritableAndExecutable);
        }
        // Permissions are per page, so two segments sharing a page would
        // need two permissions at once. Compare whole pages.
        let pages = address & !(PAGE - 1)..(end + PAGE - 1) & !(PAGE - 1);
        for other in &segments {
            let other_pages =
                other.virtual_range.start & !(PAGE - 1)..(other.virtual_range.end + PAGE - 1) & !(PAGE - 1);
            if pages.start < other_pages.end && other_pages.start < pages.end {
                return Err(ElfError::SegmentsOverlap);
            }
        }
        memory += pages.end - pages.start;
        if memory > MEMORY_MAX {
            return Err(ElfError::TooBig);
        }
        segments.push(Segment {
            virtual_range: address..end,
            file_range: offset as usize..(offset + file_size) as usize,
            writable,
            executable,
        });
    }

    if segments.is_empty() {
        return Err(ElfError::NothingToLoad);
    }
    if !segments.iter().any(|s| s.executable && s.virtual_range.contains(&entry)) {
        return Err(ElfError::EntryNotExecutable);
    }
    // A fixed program's .dynamic, if it has one, is not the kernel's
    // business: it runs where it was linked.
    let relocations = match dynamic {
        Some((offset, size)) if movable => relocations(source, length, offset, size, &segments)?,
        _ => Vec::new(),
    };
    Ok(Image { entry, segments, stack, headers, movable, relocations, align })
}

/// The RELATIVE relocations of a movable program, sorted, from its
/// .dynamic at `offset` (`size` bytes) in the file.
fn relocations(
    source: &(impl Source + ?Sized),
    length: u64,
    offset: u64,
    size: u64,
    segments: &[Segment],
) -> Result<Vec<Relocation>, ElfError> {
    if size > DYNAMIC_MAX || offset.checked_add(size).is_none_or(|end| end > length) {
        return Err(ElfError::BadRelocations);
    }
    let mut dynamic = alloc::vec![0u8; size as usize];
    source.read(offset, &mut dynamic);
    let (mut table, mut table_size, mut entry_size) = (None, 0, 24);
    for d in dynamic.as_chunks::<16>().0 {
        let (tag, value) = (u64_at(d, 0), u64_at(d, 8));
        match tag {
            DT_NULL => break,
            DT_NEEDED => return Err(ElfError::NeedsDynamicLinking),
            DT_RELA => table = Some(value),
            DT_RELASZ => table_size = value,
            DT_RELAENT => entry_size = value,
            // Relocations of the other forms (REL, RELR, the PLT's):
            // a static PIE linked by lld has only RELA. Refused rather
            // than left undone.
            DT_RELSZ | DT_RELRSZ | DT_PLTRELSZ if value != 0 => return Err(ElfError::BadRelocations),
            _ => {}
        }
    }
    let Some(table) = table else { return Ok(Vec::new()) };
    let count = table_size / 24;
    if entry_size != 24 || table_size % 24 != 0 || count > RELOCATIONS_MAX {
        return Err(ElfError::BadRelocations);
    }
    // The table is named by its address: find it in the file.
    let at = segments
        .iter()
        .find(|s| {
            s.virtual_range.start <= table
                && table.checked_add(table_size).is_some_and(|end| end <= s.virtual_range.start + s.file_range.len() as u64)
        })
        .map(|s| s.file_range.start as u64 + (table - s.virtual_range.start))
        .ok_or(ElfError::BadRelocations)?;
    let mut bytes = alloc::vec![0u8; table_size as usize];
    source.read(at, &mut bytes);
    let mut found = Vec::with_capacity(count as usize);
    for r in bytes.as_chunks::<24>().0 {
        let (address, info, addend) = (u64_at(r, 0), u64_at(r, 8), u64_at(r, 16));
        match info as u32 {
            0 => continue, // R_*_NONE
            R_RELATIVE => {}
            _ => return Err(ElfError::BadRelocations),
        }
        // Whole, and inside a segment: 8 bytes the loader fills, never
        // across a page, never outside what it maps.
        if !address.is_multiple_of(8)
            || !segments.iter().any(|s| {
                s.virtual_range.start <= address && address.checked_add(8).is_some_and(|end| end <= s.virtual_range.end)
            })
        {
            return Err(ElfError::BadRelocations);
        }
        found.push(Relocation { address, value: addend });
    }
    found.sort_unstable();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: u64 = 0x0000_8000_0000_0000;

    /// (flags, file offset, address, file size, memory size)
    type Header = (u32, u64, u64, u64, u64);

    /// A minimal executable: the ELF header, program headers, and
    /// `body` bytes of contents starting at offset 0x1000.
    fn elf(entry: u64, headers: &[Header], body: usize) -> Vec<u8> {
        let mut f = vec![0u8; 0x1000 + body];
        f[0..4].copy_from_slice(b"\x7FELF");
        f[4] = 2; // 64-bit
        f[5] = 1; // little-endian
        f[6] = 1;
        f[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        f[18..20].copy_from_slice(&NATIVE_MACHINE.to_le_bytes());
        f[24..32].copy_from_slice(&entry.to_le_bytes());
        f[32..40].copy_from_slice(&64u64.to_le_bytes());
        f[54..56].copy_from_slice(&56u16.to_le_bytes());
        f[56..58].copy_from_slice(&(headers.len() as u16).to_le_bytes());
        for (n, &(flags, offset, address, file_size, memory_size)) in headers.iter().enumerate() {
            let h = &mut f[64 + 56 * n..][..56];
            h[0..4].copy_from_slice(&PT_LOAD.to_le_bytes());
            h[4..8].copy_from_slice(&flags.to_le_bytes());
            h[8..16].copy_from_slice(&offset.to_le_bytes());
            h[16..24].copy_from_slice(&address.to_le_bytes());
            h[32..40].copy_from_slice(&file_size.to_le_bytes());
            h[40..48].copy_from_slice(&memory_size.to_le_bytes());
        }
        f
    }

    const RX: u32 = 5;
    const R: u32 = 4;
    const RW: u32 = 6;

    fn typical() -> Vec<u8> {
        elf(
            0x40_0010,
            &[
                (RX, 0x1000, 0x40_0000, 0x100, 0x100),
                (R, 0x1100, 0x40_1000, 0x80, 0x80),
                (RW, 0x1180, 0x40_2000, 0x40, 0x2000), // .data + .bss
            ],
            0x200,
        )
    }

    #[test]
    fn accepts_a_typical_program() {
        let image = parse(&*typical(), END).unwrap();
        assert_eq!(image.entry, 0x40_0010);
        assert_eq!(image.segments.len(), 3);
        let data = &image.segments[2];
        assert_eq!(data.virtual_range, 0x40_2000..0x40_4000);
        assert_eq!(data.file_range, 0x1180..0x11C0);
        assert!(data.writable && !data.executable);
    }

    #[test]
    fn rejects_damaged_headers() {
        assert_eq!(parse(&[0u8; 10][..], END), Err(ElfError::TooShort));
        let mut f = typical();
        f[0] = 0;
        assert_eq!(parse(&*f, END), Err(ElfError::NotElf));
        let mut f = typical();
        f[4] = 1;
        assert_eq!(parse(&*f, END), Err(ElfError::Not64BitLittleEndian));
        let mut f = typical();
        f[18] = 0xB7; // AArch64
        assert_eq!(parse(&*f, END), Err(ElfError::WrongMachine));
        let mut f = typical();
        f[56..58].copy_from_slice(&0xFFFFu16.to_le_bytes()); // headers past the end
        assert_eq!(parse(&*f, END), Err(ElfError::BadProgramHeaders));
    }

    #[test]
    fn rejects_segments_pointing_outside_the_file() {
        let f = elf(0x40_0000, &[(RX, 0x1000, 0x40_0000, 0x10_0000, 0x10_0000)], 0x100);
        assert_eq!(parse(&*f, END), Err(ElfError::SegmentOutsideFile));
        let f = elf(0x40_0000, &[(RX, u64::MAX, 0x40_0000, 2, 2)], 0x100);
        assert_eq!(parse(&*f, END), Err(ElfError::SegmentOutsideFile));
    }

    #[test]
    fn keeps_programs_in_user_space_and_off_the_null_page() {
        for (address, size) in [(0, 0x100), (0x1000, 0x100), (0xFFFF_FFFF_8000_0000, 0x100), (END - 0x10, 0x100)]
        {
            let f = elf(address, &[(RX, 0x1000, address, 0x10, size)], 0x100);
            assert_eq!(parse(&*f, END), Err(ElfError::SegmentOutsideUserSpace), "{address:#x}");
        }
        let f = elf(0x40_0000, &[(RX, 0x1000, u64::MAX - 0x10, 0x10, 0x100)], 0x100);
        assert_eq!(parse(&*f, END), Err(ElfError::SegmentOutsideUserSpace), "wraps around");
    }

    #[test]
    fn enforces_w_xor_x() {
        let f = elf(0x40_0000, &[(7, 0x1000, 0x40_0000, 0x10, 0x10)], 0x100);
        assert_eq!(parse(&*f, END), Err(ElfError::WritableAndExecutable));
    }

    #[test]
    fn rejects_segments_sharing_a_page() {
        // Code ends at 0x400100; data starts in the same page.
        let f = elf(
            0x40_0000,
            &[(RX, 0x1000, 0x40_0000, 0x100, 0x100), (RW, 0x1100, 0x40_0800, 0x10, 0x10)],
            0x200,
        );
        assert_eq!(parse(&*f, END), Err(ElfError::SegmentsOverlap));
    }

    #[test]
    fn limits_the_memory_a_program_may_ask_for() {
        // 16 bytes of file, MEMORY_MAX and a page of zeros: refused.
        let f = elf(0x40_0000, &[(RX, 0x1000, 0x40_0000, 0x10, 0x10), (RW, 0x1010, 0x80_0000, 0x10, MEMORY_MAX)], 0x100);
        assert_eq!(parse(&*f, END), Err(ElfError::TooBig));
        // The limit is on the total, so many medium segments do not get around it.
        let many: Vec<Header> = (0..5).map(|n| (RW, 0x1000, 0x1000_0000 * (n + 1), 0x10, MEMORY_MAX / 4)).collect();
        assert_eq!(parse(&*elf(0x1000_0000, &many, 0x100), END), Err(ElfError::TooBig));
        let f = elf(0x40_0000, &[(RX, 0x1000, 0x40_0000, 0x10, 0x10), (RW, 0x1010, 0x80_0000, 0x10, MEMORY_MAX - 0x1000)], 0x100);
        assert!(parse(&*f, END).is_ok(), "exactly the limit is fine");
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn no_damaged_file_panics() {
        // Every truncation of a good file, and every single byte of its
        // headers flipped: an error or a (still valid) image, never a
        // panic - this runs in the kernel, on files from the disk.
        let good = typical();
        for length in 0..good.len() {
            let _ = parse(&good[..length], END);
        }
        for position in 0..64 + 3 * 56 {
            for flip in [0x01, 0x80, 0xFF] {
                let mut f = good.clone();
                f[position] ^= flip;
                if let Ok(image) = parse(&*f, END) {
                    for s in &image.segments {
                        assert!(s.file_range.end <= f.len() && s.file_range.len() as u64 <= s.virtual_range.end - s.virtual_range.start);
                        assert!(s.virtual_range.start >= LOWEST_ADDRESS && s.virtual_range.end <= END);
                    }
                }
            }
        }
    }

    /// `typical()` with a PT_GNU_STACK header asking for `size` bytes.
    fn asking_for_a_stack(size: u64) -> Vec<u8> {
        let mut f = elf(
            0x40_0010,
            &[(RX, 0x1000, 0x40_0000, 0x100, 0x100), (RW, 0, 0, 0, size)],
            0x200,
        );
        f[64 + 56..][..4].copy_from_slice(&PT_GNU_STACK.to_le_bytes());
        f
    }

    #[test]
    fn a_program_gets_the_stack_it_asks_for() {
        assert_eq!(parse(&*typical(), END).unwrap().stack, STACK_DEFAULT, "not asked: the default");
        assert_eq!(parse(&*asking_for_a_stack(0), END).unwrap().stack, STACK_DEFAULT, "a header without a size");
        assert_eq!(parse(&*asking_for_a_stack(64 << 20), END).unwrap().stack, 64 << 20, "more than the default");
        assert_eq!(parse(&*asking_for_a_stack(1 << 20), END).unwrap().stack, 1 << 20);
        assert_eq!(parse(&*asking_for_a_stack(1000), END).unwrap().stack, STACK_MIN, "never less than the least");
        assert_eq!(parse(&*asking_for_a_stack(STACK_MIN + 1), END).unwrap().stack, STACK_MIN + PAGE, "whole pages");
        assert_eq!(parse(&*asking_for_a_stack(STACK_MAX), END).unwrap().stack, STACK_MAX);
        assert_eq!(parse(&*asking_for_a_stack(STACK_MAX + 1), END), Err(ElfError::TooBig));
    }

    #[test]
    fn limits_how_many_headers_are_read() {
        let headers: Vec<Header> = (0..HEADERS_MAX + 1).map(|_| (R, 0, 0, 0, 0)).collect();
        let mut f = elf(0x40_0000, &headers, 0x2000);
        assert_eq!(parse(&*f, END), Err(ElfError::BadProgramHeaders));
        f[56..58].copy_from_slice(&(HEADERS_MAX as u16).to_le_bytes());
        assert_eq!(parse(&*f, END), Err(ElfError::NothingToLoad), "the limit itself is read");
    }

    #[test]
    fn the_entry_point_must_be_executable() {
        let f = elf(0x40_2000, &[(RX, 0x1000, 0x40_0000, 0x100, 0x100), (RW, 0x1100, 0x40_2000, 0x10, 0x10)], 0x200);
        assert_eq!(parse(&*f, END), Err(ElfError::EntryNotExecutable));
        let f = elf(0x40_0000, &[], 0);
        assert_eq!(parse(&*f, END), Err(ElfError::NothingToLoad));
    }

    #[test]
    fn a_program_is_only_for_the_machine_asked_for() {
        // The same file, said to be for each CPU in turn: each kernel
        // takes its own and refuses the other's.
        for (written, asked, good) in [
            (EM_X86_64, EM_X86_64, true),
            (EM_AARCH64, EM_AARCH64, true),
            (EM_X86_64, EM_AARCH64, false),
            (EM_AARCH64, EM_X86_64, false),
            (3, EM_X86_64, false), // a 32-bit PC
            (EM_RISCV, EM_RISCV, true),
            (EM_RISCV, EM_AARCH64, false),
            (EM_X86_64, EM_RISCV, false),
        ] {
            let mut f = typical();
            f[18..20].copy_from_slice(&written.to_le_bytes());
            // RISC-V's: built for lp64d, with compressed instructions.
            if written == EM_RISCV {
                f[48..52].copy_from_slice(&0x5u32.to_le_bytes());
            }
            let result = parse_for(&*f, END, asked);
            if good {
                assert!(result.is_ok(), "{written} for {asked}");
            } else {
                assert_eq!(result, Err(ElfError::WrongMachine), "{written} for {asked}");
            }
        }
        assert_eq!(EM_AARCH64, 0xB7);
    }

    #[test]
    fn a_risc_v_program_must_pass_doubles_in_the_fp_registers() {
        // e_flags: RVC (1), the float ABI (bits 1-2: 0 soft, 2 single,
        // 4 double, 6 quad), RVE (8).
        for (flags, good) in [(0x5, true), (0x4, true), (0x1, false), (0x0, false), (0x3, false), (0x7, false), (0xD, false)] {
            let mut f = typical();
            f[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
            f[48..52].copy_from_slice(&(flags as u32).to_le_bytes());
            let result = parse_for(&*f, END, EM_RISCV);
            if good {
                assert!(result.is_ok(), "{flags:#x}");
            } else {
                assert_eq!(result, Err(ElfError::WrongMachine), "{flags:#x}");
            }
        }
        // The other CPUs' files say nothing there that is checked.
        let mut f = typical();
        f[48..52].copy_from_slice(&0xFFu32.to_le_bytes());
        assert!(parse_for(&*f, END, NATIVE_MACHINE).is_ok() || NATIVE_MACHINE == EM_RISCV);
    }

    /// A position-independent program (K25), linked at 0: code, then
    /// constants holding its relocations at 0x1000 and its .dynamic at
    /// 0x1200, then data. `relocations` are (address, type, addend);
    /// `more` goes in .dynamic before its end.
    fn pie(relocations: &[(u64, u32, u64)], more: &[(u64, u64)]) -> Vec<u8> {
        let mut f = elf(0x10, &[(RX, 0x1000, 0, 0x100, 0x100), (R, 0x2000, 0x1000, 0x400, 0x400), (RW, 0x3000, 0x2000, 0x40, 0x2000)], 0x2100);
        f[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        f[56..58].copy_from_slice(&4u16.to_le_bytes());
        let h = &mut f[64 + 56 * 3..][..56];
        h[0..4].copy_from_slice(&PT_DYNAMIC.to_le_bytes());
        h[8..16].copy_from_slice(&0x2200u64.to_le_bytes());
        h[16..24].copy_from_slice(&0x1200u64.to_le_bytes());
        h[32..40].copy_from_slice(&0x100u64.to_le_bytes());
        h[40..48].copy_from_slice(&0x100u64.to_le_bytes());
        for (n, &(address, kind, addend)) in relocations.iter().enumerate() {
            let r = &mut f[0x2000 + 24 * n..][..24];
            r[0..8].copy_from_slice(&address.to_le_bytes());
            r[8..16].copy_from_slice(&(kind as u64).to_le_bytes());
            r[16..24].copy_from_slice(&addend.to_le_bytes());
        }
        let size = 24 * relocations.len() as u64;
        let mut dynamic = vec![(DT_RELA, 0x1000), (DT_RELASZ, size), (DT_RELAENT, 24)];
        dynamic.extend_from_slice(more);
        dynamic.push((DT_NULL, 0));
        for (n, (tag, value)) in dynamic.into_iter().enumerate() {
            f[0x2200 + 16 * n..][..8].copy_from_slice(&tag.to_le_bytes());
            f[0x2208 + 16 * n..][..8].copy_from_slice(&value.to_le_bytes());
        }
        f
    }

    #[test]
    fn a_movable_program_is_placed_and_its_pointers_fixed() {
        // A pointer to data in the data, and one to code in the constants
        // (as .init_array's are) - given out of order.
        let f = pie(&[(0x2008, R_RELATIVE, 0x2010), (0x1300, R_RELATIVE, 0x40)], &[]);
        let mut image = parse(&*f, END).unwrap();
        assert!(image.movable);
        assert_eq!(image.span(), 0..0x4000);
        assert_eq!(
            image.relocations,
            [Relocation { address: 0x1300, value: 0x40 }, Relocation { address: 0x2008, value: 0x2010 }]
        );
        let base = 0x7_0000_0000;
        image.place(base, END).unwrap();
        assert_eq!(image.entry, base + 0x10);
        assert_eq!(image.span(), base..base + 0x4000);
        assert_eq!(image.segments[2].virtual_range, base + 0x2000..base + 0x4000);
        // Where things are now, for the program and its crash reports.
        for (n, linked) in [(0, 0), (1, 0x1000), (2, 0x2000), (3, 0x1200)] {
            assert_eq!(u64_at(&image.headers[56 * n..], 16), base + linked, "header {n}");
        }
        assert_eq!(image.relocations_in(base + 0x2000), [Relocation { address: base + 0x2008, value: base + 0x2010 }]);
        assert_eq!(image.relocations_in(base + 0x1000), [Relocation { address: base + 0x1300, value: base + 0x40 }]);
        assert!(image.relocations_in(base).is_empty());
        // Not on page 0, not past the end.
        let mut image = parse(&*f, END).unwrap();
        assert_eq!(image.place(0, END), Err(ElfError::SegmentOutsideUserSpace));
        assert_eq!(image.place(END - 0x3000, END), Err(ElfError::SegmentOutsideUserSpace));
    }

    #[test]
    fn a_movable_program_needs_only_what_the_kernel_does() {
        let refused = |f: Vec<u8>, error| assert_eq!(parse(&*f, END), Err(error));
        // Another kind of relocation: a symbol to look up.
        refused(pie(&[(0x2008, 1, 0)], &[]), ElfError::BadRelocations);
        // Across 8-byte lines, or outside every segment.
        refused(pie(&[(0x2004, R_RELATIVE, 0)], &[]), ElfError::BadRelocations);
        refused(pie(&[(0x5000, R_RELATIVE, 0)], &[]), ElfError::BadRelocations);
        refused(pie(&[(0x3ffc, R_RELATIVE, 0)], &[]), ElfError::BadRelocations);
        // A shared library, or relocations of a form not read.
        refused(pie(&[], &[(DT_NEEDED, 1)]), ElfError::NeedsDynamicLinking);
        refused(pie(&[], &[(DT_RELRSZ, 8)]), ElfError::BadRelocations);
        // A table outside the file's part of the segments.
        refused(pie(&[(0x2008, R_RELATIVE, 0)], &[(DT_RELA, 0x3000)]), ElfError::BadRelocations);
        refused(pie(&[(0x2008, R_RELATIVE, 0)], &[(DT_RELASZ, 25)]), ElfError::BadRelocations);
        // An interpreter: a dynamic linker.
        let mut f = pie(&[], &[]);
        f[64 + 56 * 3..][..4].copy_from_slice(&PT_INTERP.to_le_bytes());
        refused(f, ElfError::NeedsDynamicLinking);
        // Empty relocations, and a NONE among them, are fine.
        assert!(parse(&*pie(&[], &[]), END).unwrap().relocations.is_empty());
        assert_eq!(parse(&*pie(&[(0, 0, 0), (0x2008, R_RELATIVE, 1)], &[]), END).unwrap().relocations.len(), 1);
    }

    #[test]
    fn segments_say_how_they_must_be_aligned() {
        let with = |align: u64| {
            let mut f = pie(&[], &[]);
            f[64 + 48..][..8].copy_from_slice(&align.to_le_bytes());
            parse(&*f, END).map(|image| image.align)
        };
        assert_eq!(with(0), Ok(PAGE));
        assert_eq!(with(16), Ok(PAGE));
        assert_eq!(with(2 << 20), Ok(2 << 20));
        assert_eq!(with(3), Err(ElfError::BadAlignment));
        assert_eq!(with(4 << 20), Err(ElfError::BadAlignment));
    }

    #[test]
    fn a_fixed_program_is_not_movable() {
        // The same file, said to be for a fixed address: at 0, under the
        // lowest address a program may use.
        let mut f = pie(&[], &[]);
        f[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        assert_eq!(parse(&*f, END), Err(ElfError::SegmentOutsideUserSpace));
        let image = parse(&*typical(), END).unwrap();
        assert!(!image.movable && image.relocations.is_empty());
    }
}
