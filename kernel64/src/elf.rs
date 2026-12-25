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
    /// Whether a read so far could not be had, and was zeros instead (J29
    /// part 2: a page of a paged file its pager could not give): the
    /// loader then refuses the program, with this error. Never, for a
    /// source in memory.
    fn failed(&self) -> Option<abi::Error> {
        None
    }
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
    /// Read-only once its relocations are written (PT_GNU_RELRO,
    /// shlib-5): the GOT, `.data.rel.ro`, the constructor arrays - data
    /// a program never writes, but which the loader must. Whole pages
    /// only, rounded inward: a page that is partly something else stays
    /// as its segment says. Moved with the image. Each object of an
    /// image imaged linked has its own (one per object).
    pub relro: Vec<core::ops::Range<u64>>,
    /// A late image's relocations of the other kind (shlib-8): "the
    /// base of the process's image k, plus this", written once `resolve`
    /// knows the bases. Always empty in a program to start.
    pub foreign: Vec<Foreign>,
}

/// One "base of image k" relocation (R_TAAJ_IMAGE_BASE, shlib-8): 8
/// bytes at `address` (in this image, moved with it) become the load
/// bias of the process's image `image` plus `addend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Foreign {
    pub address: u64,
    pub addend: u64,
    pub image: u32,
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
        for range in &mut self.relro {
            *range = range.start.wrapping_add(delta)..range.end.wrapping_add(delta);
        }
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
        // Where they are written moves; what is written does not.
        for r in &mut self.foreign {
            r.address = r.address.wrapping_add(delta);
        }
        Ok(())
    }

    /// A late image's "base of image k" relocations made ordinary ones,
    /// now that `biases` - the process's images' load biases, image 0
    /// first - are known (shlib-8). `parse_late` checked each k against
    /// the count it was given; one past `biases` now is refused all the
    /// same, and nothing changes.
    pub fn resolve(&mut self, biases: &[u64]) -> Result<(), ElfError> {
        if self.foreign.iter().any(|r| r.image as usize >= biases.len()) {
            return Err(ElfError::BadRelocations);
        }
        for r in self.foreign.drain(..) {
            self.relocations.push(Relocation { address: r.address, value: biases[r.image as usize].wrapping_add(r.addend) });
        }
        self.relocations.sort_unstable();
        Ok(())
    }

    /// The relocations that land in the page at `page`.
    pub fn relocations_in(&self, page: u64) -> &[Relocation] {
        let first = self.relocations.partition_point(|r| r.address < page);
        let past = self.relocations.partition_point(|r| r.address < page + PAGE);
        &self.relocations[first..past]
    }

    /// Whether page `page` (page-aligned) is read-only once its
    /// relocations are written (PT_GNU_RELRO, shlib-5).
    pub fn read_only_after_relocation(&self, page: u64) -> bool {
        self.relro.iter().any(|range| range.start <= page && page + PAGE <= range.end)
    }

    /// How the loader fills page `page` (page-aligned) of `segment`: the
    /// one place that decides, for process.rs and the host tests.
    pub fn page(&self, segment: &Segment, page: u64) -> Page {
        let start = segment.virtual_range.start;
        let length = segment.file_range.len() as u64;
        // The part of the file that lands in this page, and where.
        let from = page.max(start);
        let to = (page + PAGE).min(start + length);
        let bytes = to.saturating_sub(from) as usize;
        let offset = segment.file_range.start as u64 + (from - start);
        let fixes = !self.relocations_in(page).is_empty();
        // Nothing of the file in it, nothing to write in it, and
        // writable: .bss. It gets a frame when first written, zeroed
        // (the shared zero page when read first), as the stack does -
        // not at every start (spawn-4).
        if bytes == 0 && !fixes && segment.writable {
            return Page::Zero;
        }
        let at = (from - page) as usize;
        // Nothing zeroed past the file's part, nothing written over it:
        // the file's page, as it is - with, in a segment's first page,
        // the file's bytes before it (as the loader always shared them).
        let whole = (page + PAGE).min(segment.virtual_range.end) <= start + length;
        if whole && !fixes {
            if let Some(page_offset) = offset.checked_sub(at as u64) {
                return Page::File { page_offset, at, from: offset, bytes };
            }
        }
        // (Nothing of the file in it: nothing to read, from nowhere.)
        Page::Copy { at, from: if bytes == 0 { 0 } else { offset }, bytes }
    }
}

impl Image {
    /// How many of its pages are left for the first touch (`Page::Zero`).
    pub fn later_pages(&self) -> u64 {
        let mut count = 0;
        for segment in &self.segments {
            let first = segment.virtual_range.start & !(PAGE - 1);
            for page in (first..segment.virtual_range.end).step_by(PAGE as usize) {
                if self.page(segment, page) == Page::Zero {
                    count += 1;
                }
            }
        }
        count
    }

    /// Charges `account` now for the pages left for the first touch
    /// (spawn-4): a program over its limit is refused at load, as when
    /// every page was filled then, never ended by a touch of its .bss.
    /// False, and nothing charged, if they do not fit.
    pub fn charge_later(&self, account: &crate::account::Account) -> bool {
        account.charge(self.later_pages())
    }
}

/// How one page of a program is filled (`Image::page`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The file's page from `page_offset`, as it is: a sealed object's
    /// own frame is mapped, shared, if `page_offset` is on a page of it
    /// (J29; a writable one copied when first written, K87). Otherwise
    /// it is filled as `Copy` with the same `at`, `from`, `bytes`.
    File { page_offset: u64, at: usize, from: u64, bytes: usize },
    /// A frame of its own, zeroed, with `bytes` of the file from `from`
    /// written at `at` - then the page's relocations over them.
    Copy { at: usize, from: u64, bytes: usize },
    /// Nothing yet: writable memory past the file's bytes (.bss), filled
    /// with zeroes when first touched.
    Zero,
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
    /// A late image (shlib-8) that is not position-independent: it
    /// could only go where it was linked, which may be taken.
    NotMovable,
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
/// "The base of the process's image k, plus the addend" (shlib-8): k
/// in the symbol field. TheTaaJ's own, the same on every machine, and
/// only in a late image (`parse_late`) - imaged writes it where a
/// library loaded later points into the program or an earlier library.
pub const R_TAAJ_IMAGE_BASE: u32 = abi::image::R_TAAJ_IMAGE_BASE;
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
const PT_GNU_RELRO: u32 = 0x6474_e552;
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
    parse_with(source, user_end, machine, None)
}

/// A late image (shlib-8: PROCESS_MAP_IMAGE, a library loaded after the
/// start), for a process that has `images` images already. As `parse`,
/// and stricter about what the kernel will write:
///   - it must be position-independent: it goes wherever there is room;
///   - its relocations may also be "the base of image k, plus this"
///     (R_TAAJ_IMAGE_BASE), with k below `images`;
///   - every relocation, of either kind, is 8 aligned bytes inside a
///     writable segment of this image - never code, never constants,
///     never anything outside it;
///   - it needs no entry point (a library has none to run).
/// All of it is checked here, before anything is mapped: one bad
/// relocation refuses the whole image.
pub fn parse_late(source: &(impl Source + ?Sized), user_end: u64, images: usize) -> Result<Image, ElfError> {
    parse_with(source, user_end, NATIVE_MACHINE, Some(images))
}

fn parse_with(source: &(impl Source + ?Sized), user_end: u64, machine: u16, late: Option<usize>) -> Result<Image, ElfError> {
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
    if late.is_some() && !movable {
        return Err(ElfError::NotMovable);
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
    let mut relro = Vec::new();
    for h in headers.as_chunks::<56>().0 {
        if u32_at(h, 0) == PT_INTERP {
            return Err(ElfError::NeedsDynamicLinking);
        }
        if u32_at(h, 0) == PT_DYNAMIC {
            dynamic = Some((u64_at(h, 8), u64_at(h, 32)));
            continue;
        }
        if u32_at(h, 0) == PT_GNU_RELRO {
            relro.extend(relro_pages(u64_at(h, 16), u64_at(h, 40))?);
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
    if late.is_none() && !segments.iter().any(|s| s.executable && s.virtual_range.contains(&entry)) {
        return Err(ElfError::EntryNotExecutable);
    }
    // A fixed program's .dynamic, if it has one, is not the kernel's
    // business: it runs where it was linked.
    let (relocations, foreign) = match dynamic {
        Some((offset, size)) if movable => relocations(source, length, offset, size, &segments, late)?,
        _ => (Vec::new(), Vec::new()),
    };
    Ok(Image { entry, segments, stack, headers, movable, relocations, align, relro, foreign })
}

/// The whole pages of a PT_GNU_RELRO at `address`, `size` bytes: rounded
/// inward (shlib-5). None if no page is wholly inside it.
fn relro_pages(address: u64, size: u64) -> Result<Option<core::ops::Range<u64>>, ElfError> {
    let start = address.checked_next_multiple_of(PAGE).ok_or(ElfError::SegmentOutsideUserSpace)?;
    let end = address.checked_add(size).ok_or(ElfError::SegmentOutsideUserSpace)? & !(PAGE - 1);
    Ok((start < end).then_some(start..end))
}

/// The RELATIVE relocations of a movable program, sorted, from its
/// .dynamic at `offset` (`size` bytes) in the file - and, in a late
/// image (`late`: the process's image count), its "base of image k"
/// ones (`parse_late`).
fn relocations(
    source: &(impl Source + ?Sized),
    length: u64,
    offset: u64,
    size: u64,
    segments: &[Segment],
    late: Option<usize>,
) -> Result<(Vec<Relocation>, Vec<Foreign>), ElfError> {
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
    let Some(table) = table else { return Ok((Vec::new(), Vec::new())) };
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
    let mut foreign = Vec::new();
    for r in bytes.as_chunks::<24>().0 {
        let (address, info, addend) = (u64_at(r, 0), u64_at(r, 8), u64_at(r, 16));
        // Of another image (shlib-8): only in a late image, and only of
        // one the process has.
        let image = match (info as u32, late) {
            (0, _) => continue, // R_*_NONE
            (R_RELATIVE, _) => None,
            (R_TAAJ_IMAGE_BASE, Some(images)) if ((info >> 32) as usize) < images => Some((info >> 32) as u32),
            _ => return Err(ElfError::BadRelocations),
        };
        // Whole, and inside a segment: 8 bytes the loader fills, never
        // across a page, never outside what it maps. In a late image,
        // only in a writable segment: what a library loaded later has
        // written in it is data, never its code or constants.
        if !address.is_multiple_of(8)
            || !segments.iter().any(|s| {
                (late.is_none() || s.writable)
                    && s.virtual_range.start <= address
                    && address.checked_add(8).is_some_and(|end| end <= s.virtual_range.end)
            })
        {
            return Err(ElfError::BadRelocations);
        }
        match image {
            None => found.push(Relocation { address, value: addend }),
            Some(image) => foreign.push(Foreign { address, addend, image }),
        }
    }
    found.sort_unstable();
    Ok((found, foreign))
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
        let relocations: Vec<(u64, u64, u64)> = relocations.iter().map(|&(at, kind, addend)| (at, kind as u64, addend)).collect();
        pie_info(&relocations, more)
    }

    /// `pie`, each relocation's whole info word given (its symbol field
    /// too: a late image's "base of image k" has k there).
    fn pie_info(relocations: &[(u64, u64, u64)], more: &[(u64, u64)]) -> Vec<u8> {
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
            r[8..16].copy_from_slice(&kind.to_le_bytes());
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

    /// "The base of image k" (shlib-8), as imaged writes it.
    fn base_of(k: u64) -> u64 {
        k << 32 | R_TAAJ_IMAGE_BASE as u64
    }

    #[test]
    fn a_late_image_points_into_the_images_before_it() {
        // In the data (0x2000..0x4000, writable): its own pointer, and
        // one into image 1 - the program is 0, an earlier library 1.
        let f = pie_info(&[(0x2008, R_RELATIVE as u64, 0x2010), (0x2010, base_of(1), 0x30), (0x2018, base_of(0), 0x40)], &[]);
        let mut image = parse_late(&*f, END, 2).unwrap();
        assert_eq!(image.relocations, [Relocation { address: 0x2008, value: 0x2010 }]);
        assert_eq!(image.foreign, [Foreign { address: 0x2010, addend: 0x30, image: 1 }, Foreign { address: 0x2018, addend: 0x40, image: 0 }]);
        let base = 0x20_0000_0000;
        image.place(base, END).unwrap();
        // Only where it is written moves with it: what is written is
        // the other image's base, known only now.
        assert_eq!(image.foreign[0].address, base + 0x2010);
        let biases = [0x1_0000_0000, 0x18_0000_0000];
        image.resolve(&biases).unwrap();
        assert!(image.foreign.is_empty());
        assert_eq!(
            image.relocations_in(base + 0x2000),
            [
                Relocation { address: base + 0x2008, value: base + 0x2010 },
                Relocation { address: base + 0x2010, value: biases[1] + 0x30 },
                Relocation { address: base + 0x2018, value: biases[0] + 0x40 },
            ]
        );
    }

    #[test]
    fn a_late_images_relocations_are_all_checked_before_anything() {
        let late = |relocations: &[(u64, u64, u64)], images| parse_late(&*pie_info(relocations, &[]), END, images);
        let fine = (0x2008, R_RELATIVE as u64, 0);
        // k at or past the images the process has; none at all.
        assert_eq!(late(&[fine, (0x2010, base_of(2), 0)], 2), Err(ElfError::BadRelocations));
        assert_eq!(late(&[(0x2010, base_of(0), 0)], 0), Err(ElfError::BadRelocations));
        assert_eq!(late(&[(0x2010, base_of(u32::MAX as u64), 0)], 32), Err(ElfError::BadRelocations));
        // Not 8 aligned bytes in a writable segment of this image: in
        // its constants (0x1000..0x1400) or code, across a line, past
        // its end - of either kind. One bad one refuses the image.
        for at in [0x1300, 0x10, 0x2004, 0x3ffc, 0x5000, u64::MAX - 3] {
            assert_eq!(late(&[fine, (at, base_of(0), 0)], 1), Err(ElfError::BadRelocations), "base of 0 at {at:#x}");
            assert_eq!(late(&[(at, R_RELATIVE as u64, 0), fine], 1), Err(ElfError::BadRelocations), "relative at {at:#x}");
        }
        // A start may have RELATIVE ones in its constants (the kernel
        // writes them before it runs); a late image may not.
        assert!(parse(&*pie(&[(0x1300, R_RELATIVE, 0)], &[]), END).is_ok());
        // Never in a program to start: it has no images before it.
        assert_eq!(parse(&*pie_info(&[(0x2010, base_of(0), 0)], &[]), END), Err(ElfError::BadRelocations));
        // Placed only: fixed late images could collide with anything.
        let mut f = pie_info(&[fine], &[]);
        f[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        assert_eq!(parse_late(&*f, END, 1), Err(ElfError::NotMovable));
        // A library has no entry point to check.
        let mut f = pie_info(&[fine], &[]);
        f[24..32].copy_from_slice(&0x3000u64.to_le_bytes());
        assert_eq!(parse(&*f, END), Err(ElfError::EntryNotExecutable));
        assert!(parse_late(&*f, END, 1).is_ok());
        // And W^X, as at a start.
        let mut f = pie_info(&[fine], &[]);
        f[64 + 4..][..4].copy_from_slice(&(PF_W | PF_X).to_le_bytes());
        assert_eq!(parse_late(&*f, END, 1), Err(ElfError::WritableAndExecutable));
    }

    #[test]
    fn resolving_with_fewer_images_changes_nothing() {
        let f = pie_info(&[(0x2008, base_of(1), 0)], &[]);
        let mut image = parse_late(&*f, END, 2).unwrap();
        let before = image.clone();
        assert_eq!(image.resolve(&[0x1000_0000]), Err(ElfError::BadRelocations));
        assert_eq!(image, before);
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

    /// An image of one segment, for `Image::page`.
    fn one(segment: Segment, relocations: Vec<Relocation>) -> Image {
        Image { entry: 0, segments: vec![segment], stack: STACK_DEFAULT, headers: Vec::new(), movable: true, relocations, align: PAGE, relro: Vec::new(), foreign: Vec::new() }
    }

    #[test]
    fn relro_is_read_only_in_whole_pages_and_moves_with_the_image() {
        // RELRO from 0x2f90 for 0x3070 bytes (libc.so's size, on x86_64):
        // 0x2000 holds other data before it, so only 0x3000 to 0x6000 -
        // and nothing at all of a RELRO inside one page, nor of one that
        // overflows.
        assert_eq!(relro_pages(0x2f90, 0x3070).unwrap(), Some(0x3000..0x6000));
        assert_eq!(relro_pages(0x2f90, 0x3000).unwrap(), Some(0x3000..0x5000));
        assert_eq!(relro_pages(0x2010, 0x800).unwrap(), None);
        assert!(relro_pages(u64::MAX - 0x10, 0x100).is_err());
        let data = Segment { virtual_range: 0x2000..0x8000, file_range: 0x2000..0x8000, writable: true, executable: false };
        let mut image = Image { relro: vec![0x3000..0x6000], ..one(data, Vec::new()) };
        let read_only: Vec<u64> = (0x2000..0x8000).step_by(PAGE as usize).filter(|&p| image.read_only_after_relocation(p)).collect();
        assert_eq!(read_only, [0x3000, 0x4000, 0x5000]);
        image.place(0x7_0000_0000, 0x7_8000_0000).unwrap();
        assert!(image.read_only_after_relocation(0x7_0000_1000 + 0x2000), "moved with the image");
        assert!(!image.read_only_after_relocation(0x3000));
    }

    #[test]
    fn code_is_the_files_own_pages() {
        // Read-only, executable, two and a half pages of file at 0x10000,
        // from file offset 0x3000: the last page is partly past the file.
        let code = Segment { virtual_range: 0x10000..0x12800, file_range: 0x3000..0x5800, writable: false, executable: true };
        let image = one(code.clone(), Vec::new());
        assert_eq!(image.page(&code, 0x10000), Page::File { page_offset: 0x3000, at: 0, from: 0x3000, bytes: 0x1000 });
        assert_eq!(image.page(&code, 0x11000), Page::File { page_offset: 0x4000, at: 0, from: 0x4000, bytes: 0x1000 });
        // The segment's end, inside a page, past which nothing is: still
        // the file's page (the loader shares it if the file has it whole).
        assert_eq!(image.page(&code, 0x12000), Page::File { page_offset: 0x5000, at: 0, from: 0x5000, bytes: 0x800 });
    }

    #[test]
    fn a_segment_starting_inside_a_page_shares_the_files_page() {
        // As lld writes them: the address and the offset agree within a
        // page. The first page holds the file's bytes before it too.
        let rodata = Segment { virtual_range: 0x20bc0..0x22000, file_range: 0x4bc0..0x6000, writable: false, executable: false };
        let image = one(rodata.clone(), Vec::new());
        assert_eq!(image.page(&rodata, 0x20000), Page::File { page_offset: 0x4000, at: 0xbc0, from: 0x4bc0, bytes: 0x440 });
        // Not agreeing: the page would start before the file - a copy.
        let odd = Segment { virtual_range: 0x20bc0..0x21000, file_range: 0x100..0x540, writable: false, executable: false };
        assert_eq!(one(odd.clone(), Vec::new()).page(&odd, 0x20000), Page::Copy { at: 0xbc0, from: 0x100, bytes: 0x440 });
    }

    #[test]
    fn bss_is_left_for_the_first_touch() {
        // Data: one and a half pages of file, then .bss to 0x35000.
        let data = Segment { virtual_range: 0x30000..0x35000, file_range: 0x8000..0x9800, writable: true, executable: false };
        let image = one(data.clone(), Vec::new());
        assert_eq!(image.page(&data, 0x30000), Page::File { page_offset: 0x8000, at: 0, from: 0x8000, bytes: 0x1000 });
        // Half file, half .bss: its own frame, the rest zeroed.
        assert_eq!(image.page(&data, 0x31000), Page::Copy { at: 0, from: 0x9000, bytes: 0x800 });
        for page in [0x32000, 0x33000, 0x34000] {
            assert_eq!(image.page(&data, page), Page::Zero, "{page:#x}");
        }
    }

    #[test]
    fn a_page_with_relocations_is_a_copy() {
        let data = Segment { virtual_range: 0x30000..0x33000, file_range: 0x8000..0x9000, writable: true, executable: false };
        // One in the file's page, one (a hostile file's) in .bss.
        let fixes = vec![Relocation { address: 0x30010, value: 1 }, Relocation { address: 0x32008, value: 2 }];
        let image = one(data.clone(), fixes);
        assert_eq!(image.page(&data, 0x30000), Page::Copy { at: 0, from: 0x8000, bytes: 0x1000 });
        assert_eq!(image.page(&data, 0x31000), Page::Zero);
        // .bss with something to write in it is filled now, not later.
        assert_eq!(image.page(&data, 0x32000), Page::Copy { at: 0, from: 0, bytes: 0 });
    }

    #[test]
    fn read_only_memory_past_the_file_is_never_left_for_later() {
        // Nothing can write it, so nothing would fill it: zeroed now.
        let rodata = Segment { virtual_range: 0x40000..0x42000, file_range: 0x2000..0x2800, writable: false, executable: false };
        let image = one(rodata.clone(), Vec::new());
        assert_eq!(image.page(&rodata, 0x41000), Page::Copy { at: 0, from: 0, bytes: 0 });
    }

    /// What starting each program would cost the kernel, page by page,
    /// for the programs named in TAAJ_ELF_FILES (spaces between): the
    /// journal's numbers (spawn-4). Run by hand:
    ///   TAAJ_ELF_FILES="build/c/chello ..." cargo test --lib --target x86_64-unknown-linux-gnu \
    ///       elf::tests::start_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn start_cost() {
        extern crate std;
        use std::{eprintln, string::String};
        let names = std::env::var("TAAJ_ELF_FILES").unwrap_or_default();
        for name in names.split_whitespace() {
            let file = std::fs::read(name).unwrap();
            let machine = u16::from_le_bytes([file[18], file[19]]);
            let mut image = match parse_for(&*file, END, machine) {
                Ok(image) => image,
                Err(error) => {
                    eprintln!("{name}: {error}");
                    continue;
                }
            };
            if image.movable {
                let base = 0x1_0000_0000 + image.span().start % PAGE;
                image.place(base, END).unwrap();
            }
            // (shared, copied, zeroed whole, left for later) pages, and
            // bytes copied from the file.
            let (mut shared, mut copied, mut zeroed, mut later, mut bytes_copied) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for segment in &image.segments {
                let first = segment.virtual_range.start & !(PAGE - 1);
                for page in (first..segment.virtual_range.end).step_by(PAGE as usize) {
                    match image.page(segment, page) {
                        Page::File { page_offset, .. } if page_offset % PAGE == 0 && page_offset + PAGE <= file.len() as u64 => shared += 1,
                        Page::File { bytes, .. } | Page::Copy { bytes, .. } if bytes > 0 => {
                            copied += 1;
                            bytes_copied += bytes as u64;
                        }
                        Page::Zero => later += 1,
                        _ => zeroed += 1,
                    }
                }
            }
            let mut what = String::new();
            for (count, kind) in [(shared, "shared"), (copied, "copied"), (zeroed, "zeroed now"), (later, ".bss for later")] {
                what.push_str(&alloc::format!("{count} {kind}, "));
            }
            eprintln!(
                "{name}: {what}{bytes_copied} bytes copied, {} relocations; a start before spawn-4 zeroed {} pages, now {}",
                image.relocations.len(),
                copied + zeroed + later,
                copied + zeroed
            );
        }
    }

    #[test]
    fn bss_over_the_limit_is_refused_at_load() {
        use crate::account::Account;
        // Code, then data: half a page of file and seven pages of .bss.
        let code = Segment { virtual_range: 0x10000..0x11000, file_range: 0x1000..0x2000, writable: false, executable: true };
        let data = Segment { virtual_range: 0x20000..0x28000, file_range: 0x2000..0x2800, writable: true, executable: false };
        let image = Image { segments: vec![code, data], ..one(Segment { virtual_range: 0..0, file_range: 0..0, writable: false, executable: false }, Vec::new()) };
        assert_eq!(image.later_pages(), 7);
        // Room for the two pages filled at load and the seven left: taken.
        let enough = Account::new(9);
        assert!(enough.charge(2) && image.charge_later(&enough));
        assert_eq!(enough.used(), 9);
        // One page short: refused, and nothing charged for the .bss.
        let short = Account::new(8);
        assert!(short.charge(2));
        assert!(!image.charge_later(&short));
        assert_eq!(short.used(), 2);
    }
}

