//! Reading user programs: ELF64 executables (and ELF32 ones for i686,
//! k175-3), at a fixed address or position-independent.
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
//! The file is read in its own byte order (EI_DATA), which must be its
//! machine's: s390x and SPARC V9 are big-endian, the others
//! little-endian (K172, K173). Each machine is described once
//! (`Machine`): its byte order and how its relocations are written -
//! RELA with one RELATIVE type, or MIPS64's REL (the addend in the
//! word) with its local GOT. The machine asked for is a parameter
//! (`parse_for`); a kernel asks for its own (NATIVE_MACHINE), so it
//! refuses another CPU's program, whatever its byte order.
//!
//! A machine also has its class (EI_CLASS): ELF64 for the 64-bit CPUs,
//! ELF32 for i686 (K175, k175-3). The two share the format and differ
//! in where the header's fields are and how wide an address is: a
//! 52-byte file header, 32-byte program headers, 8-byte .dynamic
//! entries, and i386's REL relocations - 8-byte entries, one RELATIVE
//! type (8), the addend in the 4-byte word written over. Everything
//! read is widened to u64 and checked as before; a 32-bit program must
//! also end at or below 4 GiB, and its relocations write 4 bytes. A
//! 32-bit relocation type has 8 bits, so R_TAAJ_IMAGE_BASE has no
//! ELF32 form: a late image (shlib-8) is 64-bit only for now.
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
    /// The program headers, as in the file (56 bytes each; 32 in an ELF32
    /// file): the program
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
    /// The file's byte order, its machine's: how the headers above are
    /// read and moved, and how a relocation's bytes are written
    /// (`ByteOrder::put`).
    pub byte_order: ByteOrder,
    /// The file's class, its machine's (k175-3): how wide an address is,
    /// so how many bytes a relocation writes (`ByteOrder::put`), and how
    /// the headers above are laid out.
    pub class: Class,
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
        let user_end = user_end.min(self.class.address_end());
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
        let (order, class) = (self.byte_order, self.class);
        let layout = class.layout();
        for h in self.headers.chunks_exact_mut(layout.program_header) {
            // All but the stack's, whose "address" is none: p_vaddr and
            // p_paddr.
            if order.u32(h, 0) != PT_GNU_STACK {
                for at in [layout.p_vaddr, layout.p_paddr] {
                    let moved = order.word(class, h, at).wrapping_add(delta);
                    order.put(class, &mut h[at..], moved);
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
    /// Not its machine's class (EI_CLASS: ELF64, or ELF32 for i686,
    /// k175-3), or a class or byte order that is neither (EI_CLASS,
    /// EI_DATA). Was Not64Bit, when every machine was ELF64.
    WrongClass,
    /// Little- or big-endian, but not the order of its machine (K172):
    /// a file for a little-endian CPU said to be big-endian, or the
    /// other way round.
    WrongByteOrder,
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
const DT_PLTGOT: u64 = 3;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_REL: u64 = 17;
const DT_RELSZ: u64 = 18;
const DT_RELENT: u64 = 19;
const DT_RELRSZ: u64 = 35;
/// MIPS's: how many GOT entries are local (the module's own addresses,
/// moved with it, with no relocation of their own), the first GOT
/// entry that is a symbol's, and how many symbols the table has.
const DT_MIPS_LOCAL_GOTNO: u64 = 0x7000_000a;
const DT_MIPS_SYMTABNO: u64 = 0x7000_0011;
const DT_MIPS_GOTSYM: u64 = 0x7000_0013;
/// The MIPS GOT's first two entries are the lazy resolver's and the
/// module pointer: never addresses of the program's own.
const MIPS_GOT_RESERVED: u64 = 2;
/// The most .dynamic a program may have: real ones have a few dozen
/// entries of 16 bytes.
const DYNAMIC_MAX: u64 = 64 << 10;
/// "The base of the process's image k, plus the addend" (shlib-8): k
/// in the symbol field. TheTaaJ's own, the same on every machine, and
/// only in a late image (`parse_late`) - imaged writes it where a
/// library loaded later points into the program or an earlier library.
pub const R_TAAJ_IMAGE_BASE: u32 = abi::image::R_TAAJ_IMAGE_BASE;
/// MIPS64's three types in one entry (n64): REL32 then 64, then none -
/// "add the load bias to the 64-bit word" - in the entry's last three
/// bytes, r_type first (byte 15).
const R_MIPS_NONE: u8 = 0;
const R_MIPS_REL32: u8 = 3;
const R_MIPS_64: u8 = 18;
/// "Write the image's address plus the addend": the one relocation a
/// static PIE needs, this kernel's.
#[cfg(test)]
const R_RELATIVE: u32 = match Machine::of(NATIVE_MACHINE) {
    Some(Machine { relocations: Relocations::Rela { relative }, .. }) => relative,
    _ => 0,
};
const PT_GNU_STACK: u32 = 0x6474_e551;
const PT_GNU_RELRO: u32 = 0x6474_e552;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
/// The "machine" numbers of the CPUs the kernel runs on, or whose
/// programs it can read (K172, K173): which instructions the file
/// holds.
pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;
pub const EM_RISCV: u16 = 243;
pub const EM_LOONGARCH: u16 = 258;
pub const EM_S390: u16 = 22;
pub const EM_MIPS: u16 = 8;
pub const EM_SPARCV9: u16 = 43;
/// PowerPC64 (K171): little-endian here (its byte order in the file).
pub const EM_PPC64: u16 = 21;
/// i686 (K175): an ELF32 file.
pub const EM_386: u16 = 3;
/// ARMv7-A (K175, k175-armv7-1): an ELF32 file too.
pub const EM_ARM: u16 = 40;
/// RV32's programs (K175, k175-rv32-1): not an ELF number but the
/// kernel's name for an ELF32 file of EM_RISCV - RISC-V's two widths
/// share the one number, and the class says which. What a loader asks
/// for; the file says EM_RISCV (`file_machine`).
pub const EM_RISCV32: u16 = 0x8000 | EM_RISCV;

/// The number a file for `machine` has in its header.
const fn file_machine(machine: u16) -> u16 {
    if machine == EM_RISCV32 { EM_RISCV } else { machine }
}
/// RISC-V's e_flags say the float ABI the file was built for (bits 1-2)
/// and whether it is RV64E, with 16 registers (bit 3). TheTaaJ's
/// programs are lp64d (hardfloat-1, K169): doubles passed in the FP
/// registers. A soft-float or single-float program would read its
/// arguments where none were put, and an RV64E one assumes a register
/// file the others do not: both refused, as a program for another CPU.
const EF_RISCV_FLOAT_ABI: u32 = 0x6;
const EF_RISCV_FLOAT_ABI_DOUBLE: u32 = 0x4;
const EF_RISCV_RVE: u32 = 0x8;
/// MIPS's e_flags say the ABI: n64 is an ELF64 file with neither
/// EF_MIPS_ABI2 (n32) nor an EF_MIPS_ABI value (o32, o64, the EABIs).
/// TheTaaJ's MIPS programs are n64 (K173); the others pass arguments
/// and keep pointers differently: refused, as a program for another CPU.
const EF_MIPS_ABI2: u32 = 0x20;
const EF_MIPS_ABI: u32 = 0xF000;
/// PowerPC64's e_flags say the ABI version in bits 0-1: 2 is ELFv2,
/// every little-endian program's (and TheTaaJ's, k171-1) - functions
/// entered at their global entry with r12 their address, no function
/// descriptors. ELFv1 (1, or 0 for "unspecified": old big-endian files)
/// calls through descriptors: refused, as a program for another CPU.
const EF_PPC64_ABI: u32 = 0x3;
const EF_PPC64_ABI_V2: u32 = 0x2;
/// ARM's e_flags say the EABI version (bits 24-31) and the float ABI
/// (bit 9 soft, bit 10 hard). TheTaaJ's ARMv7 programs are EABI 5, hard
/// float (armv7a-none-eabihf, K166): a soft-float program passes
/// doubles in r0-r3 where the C library reads d0, so it is refused, as
/// a program for another CPU; so is an older EABI's.
const EF_ARM_EABI_MASK: u32 = 0xFF00_0000;
const EF_ARM_EABI_VER5: u32 = 0x0500_0000;
const EF_ARM_ABI_FLOAT_SOFT: u32 = 0x200;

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
#[cfg(target_arch = "s390x")]
pub const NATIVE_MACHINE: u16 = EM_S390;
#[cfg(target_arch = "mips64")]
pub const NATIVE_MACHINE: u16 = EM_MIPS;
#[cfg(target_arch = "sparc64")]
pub const NATIVE_MACHINE: u16 = EM_SPARCV9;
#[cfg(target_arch = "powerpc64")]
pub const NATIVE_MACHINE: u16 = EM_PPC64;
#[cfg(target_arch = "x86")]
pub const NATIVE_MACHINE: u16 = EM_386;
#[cfg(target_arch = "arm")]
pub const NATIVE_MACHINE: u16 = EM_ARM;
#[cfg(target_arch = "riscv32")]
pub const NATIVE_MACHINE: u16 = EM_RISCV32;
/// The size of one program header as the kernel keeps a program's
/// (`Image::headers`, the file's own): ELF64's 56 bytes, or ELF32's 32
/// on a 32-bit kernel (K175: its one machine is EM_386).
#[cfg(target_pointer_width = "64")]
pub const NATIVE_PROGRAM_HEADER: usize = 56;
#[cfg(target_pointer_width = "32")]
pub const NATIVE_PROGRAM_HEADER: usize = 32;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;

/// The order of a file's numbers (EI_DATA: 1 little-endian, 2 big).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    fn u16(self, b: &[u8], o: usize) -> u16 {
        let bytes = [b[o], b[o + 1]];
        match self {
            ByteOrder::Little => u16::from_le_bytes(bytes),
            ByteOrder::Big => u16::from_be_bytes(bytes),
        }
    }
    fn u32(self, b: &[u8], o: usize) -> u32 {
        let bytes = b[o..o + 4].try_into().unwrap();
        match self {
            ByteOrder::Little => u32::from_le_bytes(bytes),
            ByteOrder::Big => u32::from_be_bytes(bytes),
        }
    }
    fn u64(self, b: &[u8], o: usize) -> u64 {
        let bytes = b[o..o + 8].try_into().unwrap();
        match self {
            ByteOrder::Little => u64::from_le_bytes(bytes),
            ByteOrder::Big => u64::from_be_bytes(bytes),
        }
    }
    /// `value` as a 64-bit program reads it: 8 bytes.
    pub fn bytes(self, value: u64) -> [u8; 8] {
        match self {
            ByteOrder::Little => value.to_le_bytes(),
            ByteOrder::Big => value.to_be_bytes(),
        }
    }
    /// An address-wide field at `o`: 4 bytes in an ELF32 file, widened,
    /// or 8.
    fn word(self, class: Class, b: &[u8], o: usize) -> u64 {
        match class {
            Class::Elf32 => u64::from(self.u32(b, o)),
            Class::Elf64 => self.u64(b, o),
        }
    }
    /// Writes `value` as a program of `class` reads an address: into the
    /// first 4 bytes of `out` (the low 32 bits: an ELF32 address is
    /// counted modulo 4 GiB, as its CPU adds) or the first 8. What a
    /// relocation writes, and `place` into the headers.
    pub fn put(self, class: Class, out: &mut [u8], value: u64) {
        match class {
            Class::Elf32 => {
                let value = value as u32;
                out[..4].copy_from_slice(&match self {
                    ByteOrder::Little => value.to_le_bytes(),
                    ByteOrder::Big => value.to_be_bytes(),
                });
            }
            Class::Elf64 => out[..8].copy_from_slice(&self.bytes(value)),
        }
    }
}

/// A file's class (EI_CLASS: 1 ELF32, 2 ELF64): its machine's, as its
/// byte order is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Elf32,
    Elf64,
}

/// Where a class's fields are: the file header's, a program header's,
/// and the sizes of a program header and a .dynamic entry.
struct Layout {
    /// The file header's least size.
    header: u64,
    entry: usize,
    program_headers_at: usize,
    flags: usize,
    program_header_size: usize,
    program_header_count: usize,
    program_header: usize,
    p_flags: usize,
    p_offset: usize,
    p_vaddr: usize,
    p_paddr: usize,
    p_filesz: usize,
    p_memsz: usize,
    p_align: usize,
    dynamic_entry: usize,
}

impl Class {
    /// How many bytes an address takes: 4 or 8.
    pub const fn word(self) -> u64 {
        match self {
            Class::Elf32 => 4,
            Class::Elf64 => 8,
        }
    }
    /// The end of what a program of this class can address: 4 GiB, or
    /// all of u64 (the caller's user end is the real limit).
    pub const fn address_end(self) -> u64 {
        match self {
            Class::Elf32 => 1 << 32,
            Class::Elf64 => u64::MAX,
        }
    }
    const fn layout(self) -> Layout {
        match self {
            Class::Elf32 => Layout {
                header: 52,
                entry: 24,
                program_headers_at: 28,
                flags: 36,
                program_header_size: 42,
                program_header_count: 44,
                program_header: 32,
                p_offset: 4,
                p_vaddr: 8,
                p_paddr: 12,
                p_filesz: 16,
                p_memsz: 20,
                p_flags: 24,
                p_align: 28,
                dynamic_entry: 8,
            },
            Class::Elf64 => Layout {
                header: 64,
                entry: 24,
                program_headers_at: 32,
                flags: 48,
                program_header_size: 54,
                program_header_count: 56,
                program_header: 56,
                p_flags: 4,
                p_offset: 8,
                p_vaddr: 16,
                p_paddr: 24,
                p_filesz: 32,
                p_memsz: 40,
                p_align: 48,
                dynamic_entry: 16,
            },
        }
    }
}

/// What the loader must know of a machine's programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Machine {
    order: ByteOrder,
    class: Class,
    relocations: Relocations,
}

/// How a machine's static PIEs say what to move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relocations {
    /// DT_RELA, 24-byte entries: RELATIVE ones of this type, the addend
    /// in the entry. Every CPU's but MIPS's.
    Rela { relative: u32 },
    /// MIPS64's (K173): DT_REL, 16-byte entries of REL32/64/NONE, the
    /// addend in the word itself; and the local GOT, which has no
    /// relocations, moved all the same.
    MipsRel,
    /// DT_REL, entries of two words: RELATIVE ones of this type, the
    /// addend in the word written over. i386's (k175-3): 8-byte entries,
    /// r_info's low 8 bits the type and the rest the symbol (none).
    Rel { relative: u32 },
}

impl Machine {
    const fn of(number: u16) -> Option<Machine> {
        let (order, relocations) = match number {
            // R_386_RELATIVE (k175-3); the one ELF32 machine.
            EM_386 => return Some(Machine { order: ByteOrder::Little, class: Class::Elf32, relocations: Relocations::Rel { relative: 8 } }),
            // R_ARM_RELATIVE (k175-armv7-1): REL entries as i386's.
            EM_ARM => return Some(Machine { order: ByteOrder::Little, class: Class::Elf32, relocations: Relocations::Rel { relative: 23 } }),
            // RV32 (k175-rv32-1): RELA as RV64's, 12-byte entries, r_info's
            // low 8 bits the type - R_RISCV_RELATIVE 3, symbol 0.
            EM_RISCV32 => return Some(Machine { order: ByteOrder::Little, class: Class::Elf32, relocations: Relocations::Rela { relative: 3 } }),
            EM_X86_64 => (ByteOrder::Little, Relocations::Rela { relative: 8 }),
            EM_AARCH64 => (ByteOrder::Little, Relocations::Rela { relative: 1027 }),
            // R_RISCV_RELATIVE (K169), R_LARCH_RELATIVE (K170).
            EM_RISCV | EM_LOONGARCH => (ByteOrder::Little, Relocations::Rela { relative: 3 }),
            // R_390_RELATIVE (K172).
            EM_S390 => (ByteOrder::Big, Relocations::Rela { relative: 12 }),
            // R_SPARC_RELATIVE (K173). lld writes none: its SPARC
            // programs are fixed-address, with nothing to relocate.
            EM_SPARCV9 => (ByteOrder::Big, Relocations::Rela { relative: 22 }),
            // mips64el's (K173). A big-endian MIPS64 has the same number
            // and is refused for its byte order.
            EM_MIPS => (ByteOrder::Little, Relocations::MipsRel),
            // R_PPC64_RELATIVE (K171). A big-endian PowerPC64 file has
            // the same number and is refused for its byte order.
            EM_PPC64 => (ByteOrder::Little, Relocations::Rela { relative: 22 }),
            _ => return None,
        };
        Some(Machine { order, class: Class::Elf64, relocations })
    }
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
    // An ELF32 file header's 52 bytes, at least; an ELF64 one's 64.
    if length < Class::Elf32.layout().header {
        return Err(ElfError::TooShort);
    }
    // Only the headers are read here, each once, into the kernel's own
    // memory: what is checked is then what is used.
    let mut file = [0u8; 64];
    source.read(0, &mut file[..length.min(64) as usize]);
    if &file[0..4] != b"\x7FELF" {
        return Err(ElfError::NotElf);
    }
    let class = match file[4] {
        1 => Class::Elf32,
        2 => Class::Elf64,
        _ => return Err(ElfError::WrongClass),
    };
    let order = match file[5] {
        1 => ByteOrder::Little,
        2 => ByteOrder::Big,
        _ => return Err(ElfError::WrongClass),
    };
    let layout = class.layout();
    if length < layout.header {
        return Err(ElfError::TooShort);
    }
    let movable = match order.u16(&file, 16) {
        ET_EXEC => false,
        ET_DYN => true,
        _ => return Err(ElfError::NotExecutable),
    };
    // The machine asked for, which this file must be for, in that
    // machine's byte order.
    let described = Machine::of(machine);
    let Some(described) = described.filter(|_| order.u16(&file, 18) == file_machine(machine)) else {
        return Err(ElfError::WrongMachine);
    };
    if class != described.class {
        return Err(ElfError::WrongClass);
    }
    if order != described.order {
        return Err(ElfError::WrongByteOrder);
    }
    // Nothing of a 32-bit program past 4 GiB, whatever the caller's end.
    let user_end = user_end.min(class.address_end());
    let flags = order.u32(&file, layout.flags);
    // RV32's programs are ilp32d (K166's target): the same bits.
    if file_machine(machine) == EM_RISCV && (flags & EF_RISCV_FLOAT_ABI != EF_RISCV_FLOAT_ABI_DOUBLE || flags & EF_RISCV_RVE != 0) {
        return Err(ElfError::WrongMachine);
    }
    if machine == EM_MIPS && flags & (EF_MIPS_ABI2 | EF_MIPS_ABI) != 0 {
        return Err(ElfError::WrongMachine);
    }
    if machine == EM_PPC64 && flags & EF_PPC64_ABI != EF_PPC64_ABI_V2 {
        return Err(ElfError::WrongMachine);
    }
    if machine == EM_ARM && (flags & EF_ARM_EABI_MASK != EF_ARM_EABI_VER5 || flags & EF_ARM_ABI_FLOAT_SOFT != 0) {
        return Err(ElfError::WrongMachine);
    }
    if late.is_some() && !movable {
        return Err(ElfError::NotMovable);
    }
    let entry = order.word(class, &file, layout.entry);
    let header_offset = order.word(class, &file, layout.program_headers_at);
    let header_size = order.u16(&file, layout.program_header_size) as u64;
    let header_count = order.u16(&file, layout.program_header_count) as u64;
    if header_size != layout.program_header as u64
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
    let field = |h: &[u8], at: usize| order.word(class, h, at);
    for h in headers.chunks_exact(layout.program_header) {
        let kind = order.u32(h, 0);
        if kind == PT_INTERP {
            return Err(ElfError::NeedsDynamicLinking);
        }
        if kind == PT_DYNAMIC {
            dynamic = Some((field(h, layout.p_offset), field(h, layout.p_filesz)));
            continue;
        }
        if kind == PT_GNU_RELRO {
            relro.extend(relro_pages(field(h, layout.p_vaddr), field(h, layout.p_memsz))?);
            continue;
        }
        if kind == PT_GNU_STACK {
            // Its size, if it has one, is the stack the program wants.
            // abi rounds it to 4 KiB; the kernel maps whole pages of
            // its own size (16 or 64 KiB on some AArch64 builds: K205).
            stack = abi::stack::size(field(h, layout.p_memsz)).ok_or(ElfError::TooBig)?.next_multiple_of(PAGE);
            continue;
        }
        if kind != PT_LOAD {
            continue;
        }
        let flags = order.u32(h, layout.p_flags);
        let offset = field(h, layout.p_offset);
        let address = field(h, layout.p_vaddr);
        let file_size = field(h, layout.p_filesz);
        let memory_size = field(h, layout.p_memsz);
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
        let segment_align = field(h, layout.p_align).max(1);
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
        Some((offset, size)) if movable => {
            let file = File { source, length, segments: &segments, order, class };
            relocations(&file, offset, size, late, described.relocations)?
        }
        _ => (Vec::new(), Vec::new()),
    };
    Ok(Image { entry, segments, stack, headers, movable, relocations, align, relro, foreign, byte_order: order, class })
}

/// The whole pages of a PT_GNU_RELRO at `address`, `size` bytes: rounded
/// inward (shlib-5). None if no page is wholly inside it.
fn relro_pages(address: u64, size: u64) -> Result<Option<core::ops::Range<u64>>, ElfError> {
    let start = address.checked_next_multiple_of(PAGE).ok_or(ElfError::SegmentOutsideUserSpace)?;
    let end = address.checked_add(size).ok_or(ElfError::SegmentOutsideUserSpace)? & !(PAGE - 1);
    Ok((start < end).then_some(start..end))
}

/// A program file being read, its segments known: what reading its
/// relocations needs.
struct File<'a, S: Source + ?Sized> {
    source: &'a S,
    length: u64,
    segments: &'a [Segment],
    order: ByteOrder,
    class: Class,
}

impl<S: Source + ?Sized> File<'_, S> {
    /// Where `size` bytes at `address` are in the file: wholly inside the
    /// file's part of one segment, or None.
    fn offset_of(&self, address: u64, size: u64) -> Option<u64> {
        self.segments
            .iter()
            .find(|s| {
                s.virtual_range.start <= address
                    && address.checked_add(size).is_some_and(|end| end <= s.virtual_range.start + s.file_range.len() as u64)
            })
            .map(|s| s.file_range.start as u64 + (address - s.virtual_range.start))
    }

    /// The address-wide word at `address` (8 bytes, or 4 in an ELF32
    /// file), as the file has it - REL addends, MIPS's GOT entries: None
    /// if the file has no such bytes.
    fn word(&self, address: u64) -> Option<u64> {
        let size = self.class.word();
        let at = self.offset_of(address, size)?;
        let mut bytes = [0u8; 8];
        self.source.read(at, &mut bytes[..size as usize]);
        Some(self.order.word(self.class, &bytes, 0))
    }

    /// Whether the loader may write a word (8 bytes, or 4 in an ELF32
    /// file) at `address`: aligned, and
    /// inside a segment, so never across a page and never outside what
    /// it maps. In a late image, only in a writable segment: what a
    /// library loaded later has written in it is data, never its code
    /// or constants.
    fn may_write(&self, address: u64, late: bool) -> bool {
        let size = self.class.word();
        address.is_multiple_of(size)
            && self.segments.iter().any(|s| {
                (!late || s.writable)
                    && s.virtual_range.start <= address
                    && address.checked_add(size).is_some_and(|end| end <= s.virtual_range.end)
            })
    }
}

/// The RELATIVE relocations of a movable program, sorted, from its
/// .dynamic at `offset` (`size` bytes) in the file - and, in a late
/// image (`late`: the process's image count), its "base of image k"
/// ones (`parse_late`). On MIPS, its local GOT entries too, each made
/// a RELATIVE relocation of the value the file has there.
fn relocations<S: Source + ?Sized>(
    file: &File<'_, S>,
    offset: u64,
    size: u64,
    late: Option<usize>,
    kind: Relocations,
) -> Result<(Vec<Relocation>, Vec<Foreign>), ElfError> {
    let (order, class) = (file.order, file.class);
    if size > DYNAMIC_MAX || offset.checked_add(size).is_none_or(|end| end > file.length) {
        return Err(ElfError::BadRelocations);
    }
    let mut dynamic = alloc::vec![0u8; size as usize];
    file.source.read(offset, &mut dynamic);
    let mips = kind == Relocations::MipsRel;
    // REL (the addend in the word) or RELA (in the entry).
    let rel = !matches!(kind, Relocations::Rela { .. });
    // The table this machine's programs use, and the size of its entries.
    let entry_wanted = match kind {
        Relocations::Rela { .. } => 3 * class.word(),
        Relocations::MipsRel => 16,
        Relocations::Rel { .. } => 2 * class.word(),
    };
    let (mut table, mut table_size, mut entry_size) = (None, 0, entry_wanted);
    // MIPS's GOT: its address, its local entries, and its symbols.
    let (mut got, mut local_got, mut got_symbol, mut symbols) = (None, 0, 0, 0);
    let word = class.word() as usize;
    for d in dynamic.chunks_exact(class.layout().dynamic_entry) {
        let (tag, value) = (order.word(class, d, 0), order.word(class, d, word));
        match tag {
            DT_NULL => break,
            DT_NEEDED => return Err(ElfError::NeedsDynamicLinking),
            DT_RELA if !rel => table = Some(value),
            DT_RELASZ if !rel => table_size = value,
            DT_RELAENT if !rel => entry_size = value,
            DT_REL if rel => table = Some(value),
            DT_RELSZ if rel => table_size = value,
            DT_RELENT if rel => entry_size = value,
            DT_PLTGOT if mips => got = Some(value),
            DT_MIPS_LOCAL_GOTNO if mips => local_got = value,
            DT_MIPS_GOTSYM if mips => got_symbol = value,
            DT_MIPS_SYMTABNO if mips => symbols = value,
            // Relocations of the other forms (REL or RELA, whichever
            // the machine does not use; RELR, the PLT's): a static PIE
            // linked by lld has none. Refused rather than left undone.
            DT_RELASZ | DT_RELSZ | DT_RELRSZ | DT_PLTRELSZ if value != 0 => return Err(ElfError::BadRelocations),
            _ => {}
        }
    }
    let mut found = Vec::new();
    let mut foreign = Vec::new();
    if let Some(table) = table {
        let count = table_size / entry_wanted;
        if entry_size != entry_wanted || table_size % entry_wanted != 0 || count > RELOCATIONS_MAX {
            return Err(ElfError::BadRelocations);
        }
        // The table is named by its address: find it in the file.
        let at = file.offset_of(table, table_size).ok_or(ElfError::BadRelocations)?;
        let mut bytes = alloc::vec![0u8; table_size as usize];
        file.source.read(at, &mut bytes);
        found.reserve_exact(count as usize);
        for r in bytes.chunks_exact(entry_wanted as usize) {
            let address = order.word(class, r, 0);
            // What is written, and of which image (shlib-8: another
            // image's only in a late image, and only of one the process
            // has).
            let (value, image) = match kind {
                Relocations::Rela { relative } => {
                    let (info, addend) = (order.word(class, r, word), order.word(class, r, 2 * word));
                    let image = match (info as u32, late) {
                        (0, _) => continue, // R_*_NONE
                        (kind, _) if kind == relative => None,
                        (R_TAAJ_IMAGE_BASE, Some(images)) if ((info >> 32) as usize) < images => Some((info >> 32) as u32),
                        _ => return Err(ElfError::BadRelocations),
                    };
                    (addend, image)
                }
                Relocations::MipsRel => {
                    // r_sym (4 bytes, the file's order), r_ssym, then
                    // r_type3, r_type2, r_type: one byte each.
                    let (symbol, special, types) = (order.u32(r, 8), r[12], [r[13], r[14], r[15]]);
                    match (symbol, special, types) {
                        (0, 0, [R_MIPS_NONE, R_MIPS_NONE, R_MIPS_NONE]) => continue,
                        (0, 0, [R_MIPS_NONE, R_MIPS_64, R_MIPS_REL32]) => {}
                        _ => return Err(ElfError::BadRelocations),
                    }
                    // The addend is the word itself: the address as
                    // linked, which the file must hold.
                    (file.word(address).ok_or(ElfError::BadRelocations)?, None)
                }
                Relocations::Rel { relative } => {
                    // r_info: the type in its low 8 bits (ELF32) or 32
                    // (ELF64), the symbol above - none for RELATIVE.
                    let info = order.word(class, r, word);
                    let (kind, symbol) = match class {
                        Class::Elf32 => (info & 0xFF, info >> 8),
                        Class::Elf64 => (info & 0xFFFF_FFFF, info >> 32),
                    };
                    match (kind, symbol) {
                        (0, _) => continue, // R_*_NONE
                        (kind, 0) if kind == u64::from(relative) => {}
                        _ => return Err(ElfError::BadRelocations),
                    }
                    // The addend is the word itself, as linked.
                    (file.word(address).ok_or(ElfError::BadRelocations)?, None)
                }
            };
            if !file.may_write(address, late.is_some()) {
                return Err(ElfError::BadRelocations);
            }
            match image {
                None => found.push(Relocation { address, value }),
                Some(image) => foreign.push(Foreign { address, addend: value, image }),
            }
        }
    }
    if mips {
        // Global GOT entries are symbols' values, looked up: none in a
        // static PIE (lld: GOTSYM = SYMTABNO).
        if symbols > got_symbol {
            return Err(ElfError::BadRelocations);
        }
        if local_got > MIPS_GOT_RESERVED {
            let got = got.ok_or(ElfError::BadRelocations)?;
            if (found.len() as u64).saturating_add(local_got - MIPS_GOT_RESERVED) > RELOCATIONS_MAX {
                return Err(ElfError::BadRelocations);
            }
            for n in MIPS_GOT_RESERVED..local_got {
                let address = got.checked_add(class.word() * n).ok_or(ElfError::BadRelocations)?;
                let value = file.word(address).ok_or(ElfError::BadRelocations)?;
                if !file.may_write(address, late.is_some()) {
                    return Err(ElfError::BadRelocations);
                }
                found.push(Relocation { address, value });
            }
        }
    }
    found.sort_unstable();
    // One word moved twice (a REL entry on a local GOT entry) would be
    // moved by twice the bias: refused.
    if mips && found.windows(2).any(|pair| pair[0].address == pair[1].address) {
        return Err(ElfError::BadRelocations);
    }
    Ok((found, foreign))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u64_at(b: &[u8], o: usize) -> u64 {
        ByteOrder::Little.u64(b, o)
    }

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
        assert_eq!(parse(&*f, END), Err(ElfError::WrongClass));
        let mut f = typical();
        f[5] = 3; // neither byte order
        assert_eq!(parse(&*f, END), Err(ElfError::WrongClass));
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
        Image { entry: 0, segments: vec![segment], stack: STACK_DEFAULT, headers: Vec::new(), movable: true, relocations, align: PAGE, relro: Vec::new(), foreign: Vec::new(), byte_order: ByteOrder::Little, class: Class::Elf64 }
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
            let order = if file[5] == 2 { ByteOrder::Big } else { ByteOrder::Little };
            let machine = order.u16(&file, 18);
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

    // Real programs for the CPUs whose kernels do not exist yet (K172,
    // K173): `hello`, built by `make user-s390x`, `user-mips64el` and
    // `user-sparc64` (k173-2), stripped. Each is linked at 4 MiB.
    const S390X: &[u8] = include_bytes!("testdata/hello-s390x");
    const MIPS64EL: &[u8] = include_bytes!("testdata/hello-mips64el");
    const SPARC64: &[u8] = include_bytes!("testdata/hello-sparc64");
    // PowerPC64 little-endian's (K171): `make user-ppc64le` (k171-1),
    // stripped.
    const PPC64LE: &[u8] = include_bytes!("testdata/hello-ppc64le");
    const PROGRAMS: [(&[u8], u16); 4] = [(S390X, EM_S390), (MIPS64EL, EM_MIPS), (SPARC64, EM_SPARCV9), (PPC64LE, EM_PPC64)];
    // i686's (k175-3): a freestanding static PIE from the pinned clang
    // and ld.lld (`-m elf_i386 -static -pie -z separate-code -z relro -z
    // now --image-base=0x400000`), stripped: a table of pointers in .data
    // and one in .data.rel.ro, so six R_386_RELATIVE entries. Its source
    // is in the journal (k175-3). TheTaaJ's own i686 programs link from
    // k175-6 on.
    const I686: &[u8] = include_bytes!("testdata/hello-i686");
    /// Where its .rel.dyn and .dynamic are in the file (llvm-readelf).
    const I686_REL: usize = 0x170;
    const I686_DYNAMIC: core::ops::Range<usize> = 0x2008..0x2008 + 0x70;
    /// Where the tests put it: below 4 GiB.
    const BASE32: u64 = 0x1000_0000;
    const DELTA32: u64 = BASE32 - 0x40_0000;
    /// Where the tests below put a movable program.
    const BASE: u64 = 0x7_0000_0000;
    const DT_DEBUG: u64 = 21;
    const DELTA: u64 = BASE - 0x40_0000;

    /// The image's pages filled as process.rs fills them - the file's
    /// bytes, then the relocations in the image's byte order - into one
    /// buffer from its first page.
    fn load(image: &Image, file: &[u8]) -> Vec<u8> {
        let span = image.span();
        let mut memory = vec![0u8; (span.end - span.start) as usize];
        for segment in &image.segments {
            let first = segment.virtual_range.start & !(PAGE - 1);
            for page in (first..segment.virtual_range.end).step_by(PAGE as usize) {
                let contents = &mut memory[(page - span.start) as usize..][..PAGE as usize];
                match image.page(segment, page) {
                    Page::File { at, from, bytes, .. } | Page::Copy { at, from, bytes } => {
                        contents[at..at + bytes].copy_from_slice(&file[from as usize..][..bytes]);
                    }
                    Page::Zero => {}
                }
                for fix in image.relocations_in(page) {
                    let at = (fix.address - page) as usize;
                    image.byte_order.put(image.class, &mut contents[at..], fix.value);
                }
            }
        }
        memory
    }

    /// The word at `address` of a loaded image (`load`), in its order.
    fn word(image: &Image, memory: &[u8], address: u64) -> u64 {
        image.byte_order.word(image.class, memory, (address - image.span().start) as usize)
    }

    /// The word at `address` as the file has it, before any loading.
    fn file_word(image: &Image, file: &[u8], address: u64) -> u64 {
        let s = image.segments.iter().find(|s| s.virtual_range.contains(&address)).unwrap();
        image.byte_order.word(image.class, file, s.file_range.start + (address - s.virtual_range.start) as usize)
    }

    #[test]
    fn the_new_cpus_programs_parse() {
        let ranges = |image: &Image| -> Vec<(Range<u64>, bool, bool)> {
            image.segments.iter().map(|s| (s.virtual_range.clone(), s.writable, s.executable)).collect()
        };
        // s390x: big-endian, a static PIE (llvm-readelf -l).
        let image = parse_for(S390X, END, EM_S390).unwrap();
        assert_eq!((image.entry, image.byte_order, image.movable), (0x40_0386, ByteOrder::Big, true));
        assert_eq!(
            ranges(&image),
            [(0x40_0000..0x40_22fa, false, true), (0x41_0300..0x41_0908, false, false), (0x42_0908..0x42_0b41, true, false)]
        );
        assert_eq!(image.segments[2].file_range, 0x3908..0x3b30);
        assert_eq!(image.relocations.len(), 15);
        // MIPS64 little-endian: a static PIE, REL and a local GOT.
        let image = parse_for(MIPS64EL, END, EM_MIPS).unwrap();
        assert_eq!((image.entry, image.byte_order, image.movable), (0x40_0468, ByteOrder::Little, true));
        assert_eq!(
            ranges(&image),
            [(0x40_0000..0x40_3230, false, true), (0x41_0230..0x41_06a9, false, false), (0x42_06b0..0x42_0af1, true, false)]
        );
        // 15 REL entries, and GOT entries 2 to 13.
        assert_eq!(image.relocations.len(), 15 + 12);
        // SPARC V9: big-endian, fixed at 4 MiB, nothing to relocate; its
        // .bss has no bytes in the file.
        let image = parse_for(SPARC64, END, EM_SPARCV9).unwrap();
        assert_eq!((image.entry, image.byte_order, image.movable), (0x40_0668, ByteOrder::Big, false));
        assert_eq!(
            ranges(&image),
            [(0x40_0000..0x40_2b68, false, true), (0x41_0b68..0x41_1050, false, false), (0x42_0050..0x42_0061, true, false)]
        );
        assert!(image.relocations.is_empty() && image.segments[2].file_range.is_empty());
        // PowerPC64 little-endian: a static PIE, 42 RELATIVE entries.
        let image = parse_for(PPC64LE, END, EM_PPC64).unwrap();
        assert_eq!((image.entry, image.byte_order, image.movable), (0x40_0404, ByteOrder::Little, true));
        assert_eq!(
            ranges(&image),
            [(0x40_0000..0x40_4fdc, false, true), (0x41_0fdc..0x41_1418, false, false), (0x42_0418..0x42_1120, true, false)]
        );
        assert_eq!(image.segments[2].file_range, 0x6418..0x7058);
        assert_eq!(image.relocations.len(), 42);
        // The program headers, as the program reads them: in its order,
        // and moved with it.
        let mut image = parse_for(S390X, END, EM_S390).unwrap();
        assert_eq!(ByteOrder::Big.u64(&image.headers, 16), 0x40_0000);
        image.place(BASE, END).unwrap();
        assert_eq!(ByteOrder::Big.u64(&image.headers, 16), BASE);
        assert_eq!(ByteOrder::Big.u64(&image.headers, 56 + 16), BASE + 0x1_0300);
    }

    #[test]
    fn an_s390x_program_is_moved_by_its_rela() {
        // The first R_390_RELATIVE (llvm-readelf -r): 0x420920, 0x4003a2.
        // The file has 0 there; the loader writes the addend, plus the
        // bias once moved, big-endian.
        let mut image = parse_for(S390X, END, EM_S390).unwrap();
        assert_eq!(image.relocations[0], Relocation { address: 0x42_0920, value: 0x40_03a2 });
        assert_eq!(file_word(&image, S390X, 0x42_0920), 0);
        assert_eq!(word(&image, &load(&image, S390X), 0x42_0920), 0x40_03a2, "where it was linked");
        image.place(BASE, END).unwrap();
        let memory = load(&image, S390X);
        assert_eq!(word(&image, &memory, BASE + 0x2_0920), 0x40_03a2 + DELTA);
        assert_eq!(&memory[0x2_0920..0x2_0928], &(0x40_03a2 + DELTA).to_be_bytes());
        assert_eq!(word(&image, &memory, BASE + 0x2_0950), 0x41_0388 + DELTA);
        assert_eq!(image.entry, BASE + 0x386);
    }

    #[test]
    fn a_mips_program_moves_its_rel_words_and_its_local_got() {
        // .got at 0x4206b0: entries 0 and 1 reserved (0 and the module
        // pointer, 1 << 63), 2 to 13 local - 0x410000 first. The first
        // REL entry: 0x420738, whose word is 0x4004b0.
        let mut image = parse_for(MIPS64EL, END, EM_MIPS).unwrap();
        for (address, linked) in [(0x42_06b0, 0), (0x42_06b8, 1 << 63), (0x42_06c0, 0x41_0000), (0x42_0718, 0x40_30d8), (0x42_0738, 0x40_04b0)] {
            assert_eq!(file_word(&image, MIPS64EL, address), linked, "{address:#x} in the file");
        }
        let memory = load(&image, MIPS64EL);
        assert_eq!(word(&image, &memory, 0x42_06c0), 0x41_0000, "where it was linked: as the file has it");
        image.place(BASE, END).unwrap();
        let memory = load(&image, MIPS64EL);
        let at = |linked: u64| word(&image, &memory, linked + DELTA);
        assert_eq!(at(0x42_06b0), 0, "reserved: not moved");
        assert_eq!(at(0x42_06b8), 1 << 63, "reserved: not moved");
        assert_eq!(at(0x42_06c0), 0x41_0000 + DELTA, "the first local GOT entry");
        assert_eq!(at(0x42_0718), 0x40_30d8 + DELTA, "the last local GOT entry");
        assert_eq!(at(0x42_0720), file_word(&parse_for(MIPS64EL, END, EM_MIPS).unwrap(), MIPS64EL, 0x42_0720), "past the GOT, no REL: not moved");
        assert_eq!(at(0x42_0738), 0x40_04b0 + DELTA, "a REL word");
        assert_eq!(&memory[0x2_0738..0x2_0740], &(0x40_04b0 + DELTA).to_le_bytes());
    }

    #[test]
    fn a_sparc_program_runs_where_it_was_linked() {
        let image = parse_for(SPARC64, END, EM_SPARCV9).unwrap();
        // Its empty .dynamic (at 0, no size) is not read: a fixed program.
        let memory = load(&image, SPARC64);
        assert_eq!(word(&image, &memory, 0x40_0000), file_word(&image, SPARC64, 0x40_0000));
        assert_eq!(&memory[0x1_0b68..0x1_0b70], &SPARC64[0x3b68..0x3b70]);
    }

    #[test]
    fn another_cpus_program_is_refused() {
        for (file, machine) in PROGRAMS {
            for asked in [EM_X86_64, EM_AARCH64, EM_RISCV, EM_LOONGARCH, EM_S390, EM_MIPS, EM_SPARCV9, EM_386, EM_PPC64, EM_ARM] {
                let result = parse_for(file, END, asked);
                if asked == machine {
                    assert!(result.is_ok(), "{machine} for {asked}");
                } else {
                    assert_eq!(result, Err(ElfError::WrongMachine), "{machine} for {asked}");
                }
            }
            // This kernel's own: x86_64's (or AArch64's...) refuses them.
            assert_eq!(parse(file, END), Err(ElfError::WrongMachine));
            assert_eq!(parse_late(file, END, 1), Err(ElfError::WrongMachine));
        }
        // The right machine in the wrong byte order: each header field
        // swapped to match, so only EI_DATA is wrong.
        let swapped = |file: &[u8], data: u8| {
            let mut f = file.to_vec();
            f[5] = data;
            f.swap(16, 17);
            f.swap(18, 19);
            f
        };
        assert_eq!(parse_for(&*swapped(MIPS64EL, 2), END, EM_MIPS), Err(ElfError::WrongByteOrder));
        assert_eq!(parse_for(&*swapped(S390X, 1), END, EM_S390), Err(ElfError::WrongByteOrder));
        assert_eq!(parse_for(&*swapped(SPARC64, 1), END, EM_SPARCV9), Err(ElfError::WrongByteOrder));
        assert_eq!(parse_for(&*swapped(PPC64LE, 2), END, EM_PPC64), Err(ElfError::WrongByteOrder));
        // PowerPC64's ELFv1 (and "unspecified"): function descriptors,
        // another ABI - refused as another CPU's.
        for abi in [0u8, 1, 3] {
            let mut f = PPC64LE.to_vec();
            f[48] = (f[48] & !3) | abi;
            assert_eq!(parse_for(&*f, END, EM_PPC64), Err(ElfError::WrongMachine), "ABI {abi}");
        }
        let mut f = typical();
        f[5] = 2;
        f.swap(16, 17);
        f.swap(18, 19);
        assert_eq!(parse_for(&*f, END, EM_X86_64), Err(ElfError::WrongByteOrder));
        // Only EI_DATA changed: its type reads as nonsense.
        let mut f = S390X.to_vec();
        f[5] = 1;
        assert_eq!(parse_for(&*f, END, EM_S390), Err(ElfError::NotExecutable));
    }

    #[test]
    fn a_mips_program_must_be_n64() {
        // e_flags: noreorder, pic, cpic, mips64r2 (0x80000007), with n32's
        // ABI2 bit, or o32's, o64's or an EABI's ABI field.
        for (flags, good) in [(0x8000_0007u32, true), (0x8000_0027, false), (0x8000_1007, false), (0x8000_2007, false), (0x8000_3007, false), (0x8000_4007, false)] {
            let mut f = MIPS64EL.to_vec();
            f[48..52].copy_from_slice(&flags.to_le_bytes());
            let result = parse_for(&*f, END, EM_MIPS);
            if good {
                assert!(result.is_ok(), "{flags:#x}");
            } else {
                assert_eq!(result, Err(ElfError::WrongMachine), "{flags:#x}");
            }
        }
    }

    /// Where `file`'s .dynamic is, and its byte order.
    fn dynamic_of(file: &[u8]) -> (usize, usize, ByteOrder) {
        let order = if file[5] == 2 { ByteOrder::Big } else { ByteOrder::Little };
        let count = order.u16(file, 56) as usize;
        let h = (0..count).map(|n| &file[64 + 56 * n..][..56]).find(|h| order.u32(h, 0) == PT_DYNAMIC).unwrap();
        (order.u64(h, 8) as usize, order.u64(h, 32) as usize, order)
    }

    /// `file` with its .dynamic entry `tag` made `(new_tag, value)`.
    fn with_dynamic(file: &[u8], tag: u64, new_tag: u64, value: u64) -> Vec<u8> {
        let (offset, size, order) = dynamic_of(file);
        let mut f = file.to_vec();
        let at = (offset..offset + size).step_by(16).find(|&at| order.u64(&f, at) == tag).unwrap();
        f[at..at + 8].copy_from_slice(&order.bytes(new_tag));
        f[at + 8..at + 16].copy_from_slice(&order.bytes(value));
        f
    }

    /// `file` with its first relocation's bytes 8.. (info, and a RELA's
    /// addend) replaced.
    fn with_first_relocation(file: &[u8], table_offset: usize, at: u64, info: [u8; 8]) -> Vec<u8> {
        let mut f = file.to_vec();
        let order = if file[5] == 2 { ByteOrder::Big } else { ByteOrder::Little };
        f[table_offset..table_offset + 8].copy_from_slice(&order.bytes(at));
        f[table_offset + 8..table_offset + 16].copy_from_slice(&info);
        f
    }

    #[test]
    fn a_mips_program_needs_only_what_the_kernel_does() {
        let refused = |f: Vec<u8>, why: &str| assert_eq!(parse_for(&*f, END, EM_MIPS), Err(ElfError::BadRelocations), "{why}");
        const REL_TABLE: usize = 0x49f0; // .rel.dyn's offset in the file
        // A global GOT entry: a symbol to look up.
        refused(with_dynamic(MIPS64EL, DT_MIPS_SYMTABNO, DT_MIPS_SYMTABNO, 2), "SYMTABNO > GOTSYM");
        // More local entries than the file has, or than the limit.
        refused(with_dynamic(MIPS64EL, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, 0x100), "local GOT past the file");
        refused(with_dynamic(MIPS64EL, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, u64::MAX / 4), "local GOT wraps");
        refused(with_dynamic(MIPS64EL, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, RELOCATIONS_MAX + 1), "over the limit");
        // The GOT not where the file is, not aligned, or not named.
        refused(with_dynamic(MIPS64EL, DT_PLTGOT, DT_PLTGOT, 0x50_0000), "GOT outside");
        refused(with_dynamic(MIPS64EL, DT_PLTGOT, DT_PLTGOT, 0x42_06b4), "GOT across lines");
        refused(with_dynamic(MIPS64EL, DT_PLTGOT, DT_DEBUG, 0), "no GOT address");
        // In the code: a start may have its words written there, as the
        // other CPUs' RELATIVE ones in constants (a late image may not).
        assert!(parse_for(&*with_dynamic(MIPS64EL, DT_PLTGOT, DT_PLTGOT, 0x40_0000), END, EM_MIPS).is_ok());
        // RELA instead of REL, RELR, the PLT's.
        refused(with_dynamic(MIPS64EL, DT_DEBUG, DT_RELASZ, 24), "RELA");
        refused(with_dynamic(MIPS64EL, DT_DEBUG, DT_RELRSZ, 8), "RELR");
        refused(with_dynamic(MIPS64EL, DT_RELENT, DT_RELENT, 24), "RELA-sized entries");
        refused(with_dynamic(MIPS64EL, DT_RELSZ, DT_RELSZ, 241), "a partial entry");
        refused(with_dynamic(MIPS64EL, DT_REL, DT_REL, 0x42_0a00), "the table past the file");
        // Entries of another kind: a symbol, REL32 alone, 64 alone, the
        // special symbol byte, a type3.
        for (info, why) in [
            ([1, 0, 0, 0, 0, 0, 0x12, 3], "a symbol"),
            ([0, 0, 0, 0, 0, 0, 0, 3], "REL32 alone"),
            ([0, 0, 0, 0, 0, 0, 0x12, 0], "64 alone"),
            ([0, 0, 0, 0, 1, 0, 0x12, 3], "r_ssym"),
            ([0, 0, 0, 0, 0, 1, 0x12, 3], "a type3"),
            ([0, 0, 0, 0, 0, 0, 3, 0x12], "the types the other way round"),
        ] {
            refused(with_first_relocation(MIPS64EL, REL_TABLE, 0x42_0738, info), why);
        }
        // A REL word the file does not have (in .bss), across lines,
        // outside every segment; one on a local GOT entry (moved twice).
        let rel = rel_entry();
        for (at, why) in [(0x42_0ae8, "in .bss"), (0x42_073c, "across lines"), (0x60_0000, "outside"), (0x42_06c0, "on the GOT")] {
            refused(with_first_relocation(MIPS64EL, REL_TABLE, at, rel), why);
        }
        // A local GOT entry in .bss: the file has no word to move.
        let f = with_dynamic(MIPS64EL, DT_PLTGOT, DT_PLTGOT, 0x42_0ad0);
        refused(with_dynamic(&f, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, 3), "GOT entry in .bss");
        // A REL word half in the file's bytes: the data segment's file
        // part cut to end at 0x420adc (and the table's last entry, which
        // was there, dropped).
        let mut f = with_dynamic(MIPS64EL, DT_RELSZ, DT_RELSZ, 224);
        f[64 + 56 * 2 + 32..][..8].copy_from_slice(&0x42cu64.to_le_bytes());
        assert!(parse_for(&*with_first_relocation(&f, REL_TABLE, 0x42_0ad0, rel_entry()), END, EM_MIPS).is_ok(), "whole: taken");
        refused(with_first_relocation(&f, REL_TABLE, 0x42_0ad8, rel_entry()), "half in the file");
        // A NONE entry is fine, and skipped.
        let image = parse_for(&*with_first_relocation(MIPS64EL, REL_TABLE, 0, [0; 8]), END, EM_MIPS).unwrap();
        assert_eq!(image.relocations.len(), 14 + 12);
        // No local entries past the reserved ones: none moved.
        let image = parse_for(&*with_dynamic(MIPS64EL, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, 2), END, EM_MIPS).unwrap();
        assert_eq!(image.relocations.len(), 15);
        let image = parse_for(&*with_dynamic(MIPS64EL, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, 3), END, EM_MIPS).unwrap();
        assert_eq!(image.relocations.len(), 16);
    }

    /// A MIPS REL entry's info bytes: symbol 0, REL32/64/NONE.
    fn rel_entry() -> [u8; 8] {
        [0, 0, 0, 0, 0, 0, R_MIPS_64, R_MIPS_REL32]
    }

    #[test]
    fn a_mips_got_needs_its_address() {
        // `pie`'s program, linked at 0, said to be MIPS's (n64 flags: 0),
        // with no relocations and four local GOT entries: the GOT's
        // address must be given - at 0 its entries would be code.
        let mips = |more: &[(u64, u64)]| {
            let mut f = pie(&[], more);
            f[18..20].copy_from_slice(&EM_MIPS.to_le_bytes());
            f[0x3010..0x3018].copy_from_slice(&0x2040u64.to_le_bytes());
            parse_for(&*f, END, EM_MIPS)
        };
        assert_eq!(mips(&[(DT_MIPS_LOCAL_GOTNO, 4)]), Err(ElfError::BadRelocations));
        // At the data (0x2000): entries 2 and 3, the words the file has.
        let image = mips(&[(DT_MIPS_LOCAL_GOTNO, 4), (DT_PLTGOT, 0x2000)]).unwrap();
        assert_eq!(image.relocations, [Relocation { address: 0x2010, value: 0x2040 }, Relocation { address: 0x2018, value: 0 }]);
    }

    /// A file as big as `size` says, its bytes past `bytes` zero: a big
    /// program without the memory it would take.
    struct Padded<'a> {
        bytes: &'a [u8],
        size: u64,
    }

    impl Source for Padded<'_> {
        fn file_size(&self) -> u64 {
            self.size
        }
        fn read(&self, offset: u64, out: &mut [u8]) {
            for (n, byte) in out.iter_mut().enumerate() {
                *byte = self.bytes.get(offset as usize + n).copied().unwrap_or(0);
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "a million GOT entries: minutes under Miri")]
    fn a_mips_got_counts_towards_the_relocation_limit() {
        // The data segment grown to 9 MiB of file, the GOT moved past the
        // REL table: room for RELOCATIONS_MAX entries. With the 15 REL
        // entries, exactly the limit is taken; one more is refused.
        let mut f = with_dynamic(MIPS64EL, DT_PLTGOT, DT_PLTGOT, 0x42_0ae0);
        for field in [32, 40] {
            f[64 + 56 * 2 + field..][..8].copy_from_slice(&(9u64 << 20).to_le_bytes());
        }
        let local = |count: u64| {
            let f = with_dynamic(&f, DT_MIPS_LOCAL_GOTNO, DT_MIPS_LOCAL_GOTNO, MIPS_GOT_RESERVED + count);
            parse_for(&Padded { bytes: &f, size: 16 << 20 }, END, EM_MIPS).map(|image| image.relocations.len() as u64)
        };
        assert_eq!(local(RELOCATIONS_MAX - 15), Ok(RELOCATIONS_MAX));
        assert_eq!(local(RELOCATIONS_MAX - 14), Err(ElfError::BadRelocations));
    }

    #[test]
    fn an_s390x_program_needs_only_what_the_kernel_does() {
        let refused = |f: Vec<u8>, why: &str| assert_eq!(parse_for(&*f, END, EM_S390), Err(ElfError::BadRelocations), "{why}");
        const RELA_TABLE: usize = 0x37a0;
        // R_390_64 (22): a symbol's address. And x86_64's RELATIVE (8),
        // which is not s390x's.
        refused(with_first_relocation(S390X, RELA_TABLE, 0x42_0920, 22u64.to_be_bytes()), "R_390_64");
        refused(with_first_relocation(S390X, RELA_TABLE, 0x42_0920, 8u64.to_be_bytes()), "type 8");
        refused(with_first_relocation(S390X, RELA_TABLE, 0x42_0924, 12u64.to_be_bytes()), "across lines");
        refused(with_dynamic(S390X, DT_DEBUG, DT_RELSZ, 16), "REL");
        refused(with_dynamic(S390X, DT_RELAENT, DT_RELAENT, 16), "REL-sized entries");
        // MIPS's tags mean nothing here.
        assert!(parse_for(&*with_dynamic(S390X, DT_DEBUG, DT_MIPS_SYMTABNO, 5), END, EM_S390).is_ok());
    }

    #[test]
    #[cfg_attr(miri, ignore = "every truncation of three real programs: minutes under Miri, and no unsafe here")]
    fn no_damaged_new_cpu_program_panics() {
        // Every truncation, and bytes flipped in the headers, in .dynamic
        // and in the relocations and the GOT: an error or a sound image.
        let check = |f: &[u8], machine: u16| {
            if let Ok(mut image) = parse_for(f, END, machine) {
                for s in &image.segments {
                    assert!(s.file_range.end <= f.len() && s.file_range.len() as u64 <= s.virtual_range.end - s.virtual_range.start);
                }
                for r in &image.relocations {
                    assert!(r.address.is_multiple_of(8));
                    assert!(image.segments.iter().any(|s| s.virtual_range.start <= r.address && r.address + 8 <= s.virtual_range.end));
                }
                // (Loaded only if small: a damaged one may span terabytes.)
                if image.movable && image.place(BASE, END).is_ok() && image.span().end - image.span().start <= 16 << 20 {
                    let _ = load(&image, f);
                }
            }
        };
        for (file, machine) in PROGRAMS {
            for length in 0..file.len() {
                check(&file[..length], machine);
            }
            let (dynamic, size, _) = dynamic_of(file);
            let tables: &[core::ops::Range<usize>] = match machine {
                EM_S390 => &[0x37a0..0x37a0 + 360],
                EM_MIPS => &[0x46b0..0x46b0 + 0x70, 0x49f0..0x49f0 + 240],
                EM_PPC64 => &[0x6028..0x6028 + 0x3f0],
                _ => &[],
            };
            let places = (0..64 + 8 * 56).chain(dynamic..dynamic + size).chain(tables.iter().flat_map(|r| r.clone()));
            for position in places {
                for flip in [0x01, 0x80, 0xFF] {
                    let mut f = file.to_vec();
                    f[position] ^= flip;
                    check(&f, machine);
                }
            }
        }
    }
    /// i686's `file` with its .dynamic entry `tag` made `(new_tag,
    /// value)`: 8-byte entries.
    fn with_dynamic32(file: &[u8], tag: u32, new_tag: u32, value: u32) -> Vec<u8> {
        let mut f = file.to_vec();
        let at = I686_DYNAMIC.step_by(8).find(|&at| ByteOrder::Little.u32(&f, at) == tag).unwrap();
        f[at..at + 4].copy_from_slice(&new_tag.to_le_bytes());
        f[at + 4..at + 8].copy_from_slice(&value.to_le_bytes());
        f
    }

    /// i686's `file` with REL entry `n` made `(offset, info)`.
    fn with_rel32(file: &[u8], n: usize, offset: u32, info: u32) -> Vec<u8> {
        let mut f = file.to_vec();
        let at = I686_REL + 8 * n;
        f[at..at + 4].copy_from_slice(&offset.to_le_bytes());
        f[at + 4..at + 8].copy_from_slice(&info.to_le_bytes());
        f
    }

    /// i686's `file` with program header `n`'s field at `at` (in the
    /// 32-byte header) made `value`.
    fn with_header32(file: &[u8], n: usize, at: usize, value: u32) -> Vec<u8> {
        let mut f = file.to_vec();
        let o = 52 + 32 * n + at;
        f[o..o + 4].copy_from_slice(&value.to_le_bytes());
        f
    }

    #[test]
    fn an_i686_program_parses() {
        let image = parse_for(I686, END, EM_386).unwrap();
        assert_eq!((image.entry, image.byte_order, image.class, image.movable), (0x40_1000, ByteOrder::Little, Class::Elf32, true));
        let ranges: Vec<_> = image.segments.iter().map(|s| (s.virtual_range.clone(), s.file_range.clone(), s.writable, s.executable)).collect();
        assert_eq!(
            ranges,
            [
                (0x40_0000..0x40_01bf, 0..0x1bf, false, false),
                (0x40_1000..0x40_1066, 0x1000..0x1066, false, true),
                (0x40_2000..0x40_3000, 0x2000..0x2084, true, false),
                (0x40_3084..0x40_3098, 0x2084..0x2094, true, false),
            ]
        );
        assert_eq!((image.stack, image.align), (STACK_DEFAULT, PAGE));
        assert_eq!(image.relro, [0x40_2000..0x40_3000]);
        // The six R_386_RELATIVE (llvm-readelf -r): each the word the
        // file has there - .data.rel.ro's two, .data's four (the last
        // `counted`, into .bss).
        let words = [(0x40_2000, 0x40_01b0), (0x40_2004, 0x40_01a0), (0x40_3084, 0x40_01a0), (0x40_3088, 0x40_01b0), (0x40_308c, 0x40_01a6), (0x40_3090, 0x40_3094)];
        let wanted: Vec<_> = words.iter().map(|&(address, value)| Relocation { address, value }).collect();
        assert_eq!(image.relocations, wanted);
        for (address, value) in words {
            assert_eq!(file_word(&image, I686, address), value, "{address:#x} as linked");
        }
        // The program headers as the program reads them: 32 bytes each.
        assert_eq!(image.headers.len(), 8 * 32);
        assert_eq!(&image.headers[..], &I686[52..52 + 8 * 32]);
    }

    #[test]
    fn an_i686_program_is_moved_by_its_rel_words() {
        let mut image = parse_for(I686, END, EM_386).unwrap();
        let memory = load(&image, I686);
        assert_eq!(word(&image, &memory, 0x40_3084), 0x40_01a0, "where it was linked: as the file has it");
        image.place(BASE32, END).unwrap();
        assert_eq!(image.entry, BASE32 + 0x1000);
        assert_eq!(image.relro, [BASE32 + 0x2000..BASE32 + 0x3000]);
        let memory = load(&image, I686);
        // Each word moved, 4 bytes little-endian, and nothing beside it:
        // .data is four words in a row, then .bss.
        let data = 0x3084;
        let moved: Vec<u8> = [0x40_01a0u32, 0x40_01b0, 0x40_01a6, 0x40_3094].iter().flat_map(|w| (w + DELTA32 as u32).to_le_bytes()).collect();
        assert_eq!(&memory[data..data + 16], &moved[..]);
        assert_eq!(&memory[data + 16..data + 20], &[0; 4], ".bss untouched");
        assert_eq!(&memory[0x2000..0x2008], &[(0x40_01b0 + DELTA32 as u32).to_le_bytes(), (0x40_01a0 + DELTA32 as u32).to_le_bytes()].concat()[..]);
        assert_eq!(&memory[0x2008..0x2010], &I686[0x2008..0x2010], ".dynamic after .data.rel.ro: not written");
        // The headers moved too, p_vaddr and p_paddr in 4 bytes each; the
        // stack's (GNU_STACK, the last) stays at 0.
        let h = |n: usize, at: usize| ByteOrder::Little.u32(&image.headers, 32 * n + at);
        assert_eq!((h(1, 8), h(1, 12)), (BASE32 as u32, BASE32 as u32), "the first LOAD");
        assert_eq!(h(1, 16), 0x1bf, "its size: not moved");
        assert_eq!((h(7, 8), h(7, 12)), (0, 0), "GNU_STACK");
    }

    #[test]
    fn an_i686_program_stays_below_4_gib() {
        // Placed so that its end passes 4 GiB, whatever the caller's end.
        let mut image = parse_for(I686, END, EM_386).unwrap();
        let span = image.span().end - image.span().start;
        assert_eq!(image.place((1 << 32) - span + PAGE, END), Err(ElfError::SegmentOutsideUserSpace));
        let mut image = parse_for(I686, END, EM_386).unwrap();
        assert_eq!(image.place((1 << 32) - span, END), Ok(()), "ending at 4 GiB exactly");
        // A segment whose end passes 4 GiB (address and size are 32-bit
        // each, their sum is not).
        let f = with_header32(I686, 4, 8, 0xFFFF_FFF0);
        assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::SegmentOutsideUserSpace));
        // The caller's end still counts below 4 GiB.
        assert_eq!(parse_for(I686, 0x40_3000, EM_386), Err(ElfError::SegmentOutsideUserSpace));
        assert!(parse_for(I686, 0x40_3098, EM_386).is_ok());
    }

    /// i686's program made an ARMv7 one (k175-armv7-1): the same ELF32
    /// layout and REL table, e_machine EM_ARM, e_flags EABI 5 hard float
    /// (what lld writes for armv7a-none-eabihf), and each R_386_RELATIVE
    /// (8) made R_ARM_RELATIVE (23).
    fn as_arm(file: &[u8]) -> Vec<u8> {
        let mut f = file.to_vec();
        f[18..20].copy_from_slice(&EM_ARM.to_le_bytes());
        f[36..40].copy_from_slice(&0x0500_0400u32.to_le_bytes());
        for n in 0..6 {
            let at = I686_REL + 8 * n + 4;
            if f[at] == 8 {
                f[at] = 23;
            }
        }
        f
    }

    #[test]
    fn an_arm_program_parses_with_arms_numbers() {
        let arm = as_arm(I686);
        let image = parse_for(&*arm, END, EM_ARM).unwrap();
        let i686 = parse_for(I686, END, EM_386).unwrap();
        assert_eq!((image.entry, image.class, image.movable), (i686.entry, Class::Elf32, true));
        assert_eq!(image.segments.len(), i686.segments.len());
        assert_eq!(image.relocations, i686.relocations, "R_ARM_RELATIVE read as i386's RELATIVE is");
        assert_eq!(image.headers.len(), 8 * 32);
        // An ARM program is not an i686 one, nor the other way round.
        assert_eq!(parse_for(&*arm, END, EM_386), Err(ElfError::WrongMachine));
        assert_eq!(parse_for(I686, END, EM_ARM), Err(ElfError::WrongMachine));
        // i386's RELATIVE number is not ARM's (8 is R_ARM_ABS8).
        let refused = |f: Vec<u8>, why: &str| assert_eq!(parse_for(&*f, END, EM_ARM), Err(ElfError::BadRelocations), "{why}");
        let mut f = arm.clone();
        f[I686_REL + 4] = 8;
        refused(f, "type 8");
        // R_ARM_ABS32 (2) of symbol 1.
        let mut f = arm.clone();
        f[I686_REL + 4..I686_REL + 8].copy_from_slice(&(1u32 << 8 | 2).to_le_bytes());
        refused(f, "R_ARM_ABS32");
        // The flags: EABI 5 and not soft float.
        let flagged = |flags: u32| {
            let mut f = arm.clone();
            f[36..40].copy_from_slice(&flags.to_le_bytes());
            parse_for(&*f, END, EM_ARM).map(|_| ())
        };
        assert_eq!(flagged(0x0500_0400), Ok(()));
        assert_eq!(flagged(0x0500_0000), Ok(()), "no float ABI said: an integer-only program");
        assert_eq!(flagged(0x0500_0200), Err(ElfError::WrongMachine), "soft float");
        assert_eq!(flagged(0x0400_0400), Err(ElfError::WrongMachine), "EABI 4");
        assert_eq!(flagged(0), Err(ElfError::WrongMachine), "no EABI");
        // An ELF64 file saying EM_ARM.
        let mut f = MIPS64EL.to_vec();
        f[18..20].copy_from_slice(&EM_ARM.to_le_bytes());
        assert_eq!(parse_for(&*f, END, EM_ARM), Err(ElfError::WrongClass));
    }

    // RV32's (k175-rv32-1): TheTaaJ's own `hello`, built by `make
    // user-riscv32` (targets/riscv32gc-unknown-none-elf.json: ilp32d,
    // a static PIE linked at 4 MiB with user.ld), stripped as built. Its
    // .rela.dyn is 42 R_RISCV_RELATIVE entries of 12 bytes.
    const RV32: &[u8] = include_bytes!("testdata/hello-riscv32");
    const RV32_RELA: usize = 0x660c;

    #[test]
    fn an_rv32_program_parses_with_rv32s_numbers() {
        let image = parse_for(RV32, END, EM_RISCV32).unwrap();
        assert_eq!((image.entry, image.byte_order, image.class, image.movable), (0x40_0330, ByteOrder::Little, Class::Elf32, true));
        let ranges: Vec<_> = image.segments.iter().map(|s| (s.virtual_range.clone(), s.writable, s.executable)).collect();
        assert_eq!(
            ranges,
            [(0x40_0000..0x40_411e, false, true), (0x40_5000..0x40_5804, false, false), (0x40_6000..0x40_656c, true, false)]
        );
        // The 42 RELATIVE words (llvm-readelf -r), the first two as the
        // file has them; each an addend, not the word in the file (RELA).
        assert_eq!(image.relocations.len(), 42);
        assert_eq!(image.relocations[..2], [Relocation { address: 0x40_6000, value: 0x40_52c5 }, Relocation { address: 0x40_6010, value: 0x40_517a }]);
        assert_eq!(image.headers.len(), 7 * 32);
        // What the file says is EM_RISCV: the pseudo number is the
        // kernel's own, for "RISC-V, ELF32".
        assert_eq!(u16::from_le_bytes([RV32[18], RV32[19]]), EM_RISCV);
        assert_eq!(file_machine(EM_RISCV32), EM_RISCV);
        assert_eq!(file_machine(EM_RISCV), EM_RISCV);
        assert_eq!(file_machine(EM_386), EM_386);
    }

    #[test]
    fn an_rv32_program_is_moved_by_its_addends() {
        let mut image = parse_for(RV32, END, EM_RISCV32).unwrap();
        image.place(BASE32, END).unwrap();
        assert_eq!(image.entry, BASE32 + 0x330);
        let memory = load(&image, RV32);
        assert_eq!(word(&image, &memory, BASE32 + 0x6000), 0x40_52c5 + DELTA32, "4 bytes, little-endian, moved");
        assert_eq!(word(&image, &memory, BASE32 + 0x6010), 0x40_517a + DELTA32);
    }

    #[test]
    fn an_rv32_program_is_not_an_rv64_one_nor_another_cpus() {
        // An RV64 kernel's machine wants ELF64; RV32's ELF32.
        assert_eq!(parse_for(RV32, END, EM_RISCV), Err(ElfError::WrongClass));
        assert_eq!(parse_for(I686, END, EM_RISCV32), Err(ElfError::WrongMachine));
        let mut f = MIPS64EL.to_vec();
        f[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
        assert_eq!(parse_for(&*f, END, EM_RISCV32), Err(ElfError::WrongClass));
        // The float ABI: double (with or without RVC), as RV64's; no RVE.
        let flagged = |flags: u32| {
            let mut f = RV32.to_vec();
            f[36..40].copy_from_slice(&flags.to_le_bytes());
            parse_for(&*f, END, EM_RISCV32).map(|_| ())
        };
        assert_eq!(flagged(0x5), Ok(()));
        assert_eq!(flagged(0x4), Ok(()));
        for soft in [0x0, 0x1, 0x3, 0x7, 0xD] {
            assert_eq!(flagged(soft), Err(ElfError::WrongMachine), "{soft:#x}");
        }
        // Only RELATIVE (3): R_RISCV_32 (1) of symbol 1 is a symbol's
        // address, which the kernel does not look up.
        let mut f = RV32.to_vec();
        f[RV32_RELA + 4..RV32_RELA + 8].copy_from_slice(&(1u32 << 8 | 1).to_le_bytes());
        assert_eq!(parse_for(&*f, END, EM_RISCV32), Err(ElfError::BadRelocations));
    }

    #[test]
    fn an_i686_program_needs_only_what_the_kernel_does() {
        let refused = |f: Vec<u8>, why: &str| assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::BadRelocations), "{why}");
        // R_386_32 (1) of symbol 1: a symbol's address.
        refused(with_rel32(I686, 0, 0x40_2000, 1 << 8 | 1), "R_386_32");
        // RELATIVE, but naming a symbol.
        refused(with_rel32(I686, 0, 0x40_2000, 1 << 8 | 8), "RELATIVE with a symbol");
        // x86_64's RELATIVE number is i386's too; AArch64's is not (and
        // does not fit 8 bits: its low byte, 3, is R_386_GOT32).
        refused(with_rel32(I686, 0, 0x40_2000, 1027), "type 1027");
        // Not aligned to 4, across a segment's end, between segments,
        // past the image.
        refused(with_rel32(I686, 0, 0x40_2002, 8), "unaligned");
        refused(with_rel32(I686, 0, 0x40_01bc, 8), "across the first segment's end");
        refused(with_rel32(I686, 0, 0x40_0ffc, 8), "between segments");
        refused(with_rel32(I686, 0, 0x40_3098, 8), "past the image");
        // Its word must be in the file: .bss's has none.
        refused(with_rel32(I686, 0, 0x40_3094, 8), "a word with no bytes in the file");
        // RELA tables, and RELA-sized entries: not i386's.
        refused(with_dynamic32(I686, 21, 8, 12), "DT_RELASZ");
        refused(with_dynamic32(I686, 19, 19, 12), "DT_RELENT 12");
        refused(with_dynamic32(I686, 18, 18, 47), "a part entry");
        // R_386_NONE is skipped: five left.
        let image = parse_for(&*with_rel32(I686, 0, 0, 0), END, EM_386).unwrap();
        assert_eq!(image.relocations.len(), 5);
        // Its type is r_info's low 8 bits alone: NONE naming a symbol is
        // still NONE, as RELA's is.
        let image = parse_for(&*with_rel32(I686, 0, 0, 1 << 8), END, EM_386).unwrap();
        assert_eq!(image.relocations.len(), 5);
        // A code word, at a fixed program (ET_EXEC): .dynamic not read.
        let mut f = with_rel32(I686, 0, 0x40_1000, 8);
        f[16] = 2;
        let image = parse_for(&*f, END, EM_386).unwrap();
        assert!(!image.movable && image.relocations.is_empty());
        // A late image (shlib-8): R_TAAJ_IMAGE_BASE has no ELF32 form,
        // so its low byte (1) is R_386_32 of image 0x54614A: refused.
        refused(with_rel32(I686, 0, 0x40_2000, R_TAAJ_IMAGE_BASE), "R_TAAJ_IMAGE_BASE");
        // DT_NEEDED: a shared library.
        assert_eq!(parse_for(&*with_dynamic32(I686, 21, 1, 1), END, EM_386), Err(ElfError::NeedsDynamicLinking));
    }

    #[test]
    fn a_program_of_the_other_class_is_refused() {
        // i686's file asked as x86_64's: another machine's number.
        assert_eq!(parse_for(I686, END, EM_X86_64), Err(ElfError::WrongMachine));
        assert_eq!(parse(I686, END), Err(ElfError::WrongMachine));
        // Its machine number made x86_64's: an ELF32 file, x86_64's is 64.
        let mut f = I686.to_vec();
        f[18] = EM_X86_64 as u8;
        assert_eq!(parse_for(&*f, END, EM_X86_64), Err(ElfError::WrongClass));
        // An ELF64 file saying EM_386.
        let mut f = typical();
        f[18..20].copy_from_slice(&EM_386.to_le_bytes());
        assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::WrongClass));
        // Neither class.
        let mut f = I686.to_vec();
        f[4] = 3;
        assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::WrongClass));
        // i686 big-endian: its type and machine swapped to match.
        let mut f = I686.to_vec();
        f[5] = 2;
        f.swap(16, 17);
        f.swap(18, 19);
        assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::WrongByteOrder));
        // ELF64's program header size in an ELF32 file.
        let mut f = I686.to_vec();
        f[42..44].copy_from_slice(&56u16.to_le_bytes());
        assert_eq!(parse_for(&*f, END, EM_386), Err(ElfError::BadProgramHeaders));
    }

    #[test]
    fn an_elf32_header_is_52_bytes() {
        // Between 52 and 64 bytes: an ELF32 header with its program
        // headers cut off; an ELF64 one too short.
        for length in 52..64 {
            assert_eq!(parse_for(&I686[..length], END, EM_386), Err(ElfError::BadProgramHeaders), "{length}");
            assert_eq!(parse_for(&typical()[..length], END, EM_X86_64), Err(ElfError::TooShort), "{length}");
        }
        assert_eq!(parse_for(&I686[..51], END, EM_386), Err(ElfError::TooShort));
    }

    #[test]
    fn a_word_is_written_as_its_class_reads_it() {
        let mut out = [0xEEu8; 9];
        ByteOrder::Little.put(Class::Elf32, &mut out, 0x1_2345_6789);
        assert_eq!(out, [0x89, 0x67, 0x45, 0x23, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE], "the low 32 bits, nothing past them");
        ByteOrder::Big.put(Class::Elf32, &mut out, 0x1_2345_6789);
        assert_eq!(&out[..5], &[0x23, 0x45, 0x67, 0x89, 0xEE]);
        ByteOrder::Big.put(Class::Elf64, &mut out, 0x1_2345_6789);
        assert_eq!(out, [0, 0, 0, 1, 0x23, 0x45, 0x67, 0x89, 0xEE]);
        ByteOrder::Little.put(Class::Elf64, &mut out, 0x1_2345_6789);
        assert_eq!(out, [0x89, 0x67, 0x45, 0x23, 1, 0, 0, 0, 0xEE]);
        assert_eq!((Class::Elf32.word(), Class::Elf64.word()), (4, 8));
    }

    #[test]
    #[cfg_attr(miri, ignore = "every truncation of a real program: minutes under Miri, and no unsafe here")]
    fn no_damaged_i686_program_panics() {
        let check = |f: &[u8]| {
            if let Ok(mut image) = parse_for(f, END, EM_386) {
                assert_eq!(image.class, Class::Elf32);
                for s in &image.segments {
                    assert!(s.file_range.end <= f.len() && s.file_range.len() as u64 <= s.virtual_range.end - s.virtual_range.start);
                    assert!(s.virtual_range.end <= 1 << 32);
                }
                for r in &image.relocations {
                    assert!(r.address.is_multiple_of(4));
                    assert!(image.segments.iter().any(|s| s.virtual_range.start <= r.address && r.address + 4 <= s.virtual_range.end));
                }
                if image.movable && image.place(BASE32, END).is_ok() && image.span().end - image.span().start <= 16 << 20 {
                    assert!(image.span().end <= 1 << 32);
                    let _ = load(&image, f);
                }
            }
        };
        for length in 0..I686.len() {
            check(&I686[..length]);
        }
        let places = (0..52 + 8 * 32).chain(I686_DYNAMIC).chain(I686_REL..I686_REL + 48);
        for position in places {
            for flip in [0x01, 0x80, 0xFF] {
                let mut f = I686.to_vec();
                f[position] ^= flip;
                check(&f);
            }
        }
    }
}
