//! i686 (K175, k175-5): the numbers the 32-bit PC kernel is built on -
//! where the image is linked and loaded, the multiboot-1 header and the
//! information a multiboot loader hands over, and the boot-time page
//! tables - as plain values, tested on the host like the rest of the
//! library (arch/x86 is the code that uses them).
//!
//! The layout is k175-4's (`memory::windows::W32`): the kernel's half is
//! 0x8000_0000 up, and its image sits in the direct map, so the link
//! address is the window plus the physical load address. The page
//! tables are k175-2's `Format::X86Pae`: three levels under a root of
//! four entries, the root's entries P and the address only.

use crate::memory::windows::W32;
use crate::paging::Flags;

/// Where the kernel's image is linked: the start of the kernel's half,
/// which is also the direct map (k175-4: `kernel_window` = `direct_map`).
pub const KERNEL_WINDOW: u64 = W32.kernel_window;

/// Where a multiboot loader puts the image, physically: 1 MiB, above the
/// PC's real-mode memory, its BIOS and its video memory - where the old
/// C++ kernel (TheKernel's `kernel.ld`) was loaded too.
pub const LOAD_ADDRESS: u64 = 0x10_0000;

/// The address the image is linked at: 0x8010_0000.
pub const KERNEL_LINK: u64 = KERNEL_WINDOW + LOAD_ADDRESS;

/// Multiboot 1 (the Multiboot Specification, version 0.6.96): the header
/// a loader looks for in the image's first 8 KiB, and what it hands over.
pub mod multiboot {
    /// The header's first word.
    pub const MAGIC: u32 = 0x1BAD_B002;
    /// Flag 0: modules on 4 KiB boundaries.
    pub const PAGE_ALIGN: u32 = 1 << 0;
    /// Flag 1: the memory fields (and the map, when the loader has one).
    pub const MEMORY_INFO: u32 = 1 << 1;
    /// What this kernel asks for. Not flag 16 (the "a.out kludge"
    /// addresses): the image is an ELF file, which QEMU's `-kernel` and
    /// GRUB load by its program headers' physical addresses.
    pub const FLAGS: u32 = PAGE_ALIGN | MEMORY_INFO;
    /// The header's three words add up to 0 (mod 2^32).
    pub const CHECKSUM: u32 = 0u32.wrapping_sub(MAGIC).wrapping_sub(FLAGS);
    /// Where the loader looks: the header in the first 8 KiB of the file,
    /// on a 4-byte boundary.
    pub const SEARCH: u64 = 8192;

    /// What a multiboot loader leaves in eax.
    pub const BOOTLOADER_MAGIC: u32 = 0x2BAD_B002;

    /// The information structure's fields (byte offsets) and its flags.
    pub mod info {
        pub const FLAGS: usize = 0;
        pub const MEM_LOWER: usize = 4;
        pub const MEM_UPPER: usize = 8;
        pub const CMDLINE: usize = 16;
        pub const MMAP_LENGTH: usize = 44;
        pub const MMAP_ADDR: usize = 48;
        pub const LOADER_NAME: usize = 64;
        /// The fields read here, all within the first 68 bytes.
        pub const SIZE: usize = 68;

        /// mem_lower and mem_upper are valid.
        pub const HAS_MEMORY: u32 = 1 << 0;
        pub const HAS_CMDLINE: u32 = 1 << 2;
        pub const HAS_MMAP: u32 = 1 << 6;
        pub const HAS_LOADER_NAME: u32 = 1 << 9;
    }

    /// A map entry's type for memory the kernel may use.
    pub const AVAILABLE: u32 = 1;

    /// The parts of the information structure the kernel reads.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub struct Info {
        pub flags: u32,
        /// KiB from 0, and from 1 MiB, if HAS_MEMORY.
        pub memory: Option<(u32, u32)>,
        pub command_line: Option<u32>,
        /// The map's physical address and length in bytes.
        pub map: Option<(u32, u32)>,
        pub loader_name: Option<u32>,
    }

    fn word(bytes: &[u8; info::SIZE], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    impl Info {
        /// Reads the structure's first `info::SIZE` bytes. Fields whose
        /// flag is clear are None, whatever they hold.
        pub fn parse(bytes: &[u8; info::SIZE]) -> Info {
            let flags = word(bytes, info::FLAGS);
            let has = |flag: u32| flags & flag != 0;
            Info {
                flags,
                memory: has(info::HAS_MEMORY).then(|| (word(bytes, info::MEM_LOWER), word(bytes, info::MEM_UPPER))),
                command_line: has(info::HAS_CMDLINE).then(|| word(bytes, info::CMDLINE)),
                map: has(info::HAS_MMAP).then(|| (word(bytes, info::MMAP_ADDR), word(bytes, info::MMAP_LENGTH))),
                loader_name: has(info::HAS_LOADER_NAME).then(|| word(bytes, info::LOADER_NAME)),
            }
        }
    }

    /// One entry of the memory map.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Region {
        pub base: u64,
        pub length: u64,
        pub kind: u32,
    }

    impl Region {
        pub fn usable(&self) -> bool {
            self.kind == AVAILABLE
        }
    }

    /// The map's entries, from its bytes. Each entry starts with its own
    /// size, not counting that word (usually 20: base, length, type); an
    /// entry that does not fit what is left, or is shorter than 20,
    /// ends the walk.
    pub fn regions(map: &[u8]) -> impl Iterator<Item = Region> + '_ {
        let mut at = 0usize;
        core::iter::from_fn(move || {
            let size = map.get(at..at.checked_add(4)?)?;
            let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
            let body = map.get(at + 4..(at + 4).checked_add(size)?)?;
            if size < 20 {
                return None;
            }
            let q = |from: usize| u64::from_le_bytes(body[from..from + 8].try_into().unwrap());
            at += 4 + size;
            Some(Region { base: q(0), length: q(8), kind: u32::from_le_bytes(body[16..20].try_into().unwrap()) })
        })
    }
}

/// The boot-time page tables, made by the first instructions
/// (arch/x86/entry.rs) before paging is on: one page directory of 2 MiB
/// pages over the first GiB, entered twice in the root - at 0 (the
/// identity, which the instructions that turn paging on run in) and at
/// the kernel's window (where the image is linked, and the direct map).
pub mod early {
    use super::*;

    /// Bytes each page directory entry maps: 2 MiB.
    pub const PAGE: u64 = 2 << 20;
    /// Entries in a PAE page directory.
    pub const DIRECTORY_ENTRIES: usize = 512;
    /// How much the boot tables map, at both places: 1 GiB - the image,
    /// the boot stack, and whatever the loader put in low memory.
    pub const REACH: u64 = PAGE * DIRECTORY_ENTRIES as u64;
    /// The root's entries the directory is put in: the identity's and
    /// the window's (0x8000_0000 >> 30 = 2).
    pub const ROOT_SLOTS: [usize; 2] = [0, (KERNEL_WINDOW >> 30) as usize];
    /// A root (PDPT) entry: present and the address, nothing else -
    /// RW, US and NX are reserved there (k175-2, `table_entry`).
    pub const ROOT_ENTRY: u64 = Flags::PRESENT.bits();
    /// A directory entry: a 2 MiB page, present and writable, executable
    /// (no NX: EFER.NXE may be off, which makes bit 63 reserved). The
    /// kernel's own tables (k175-5b-1) give each part of the image its
    /// own permissions.
    pub const DIRECTORY_ENTRY: u64 = Flags::PRESENT.bits() | Flags::WRITABLE.bits() | Flags::HUGE.bits();

    /// CR4.PAE, CR0.PG and CR0.WP (writes to read-only pages fault in
    /// ring 0 too), EFER (MSR 0xC000_0080) and its NXE bit, CPUID's NX
    /// bit (leaf 0x8000_0001, edx).
    pub const CR4_PAE: u32 = 1 << 5;
    pub const CR0_PG: u32 = 1 << 31;
    pub const CR0_WP: u32 = 1 << 16;
    pub const EFER: u32 = 0xC000_0080;
    pub const EFER_NXE: u32 = 1 << 11;
    pub const CPUID_NX: u32 = 1 << 20;

    /// The directory's entry `index`: the 2 MiB page at index * 2 MiB.
    pub const fn directory_entry(index: usize) -> u64 {
        (index as u64) * PAGE | DIRECTORY_ENTRY
    }

    /// The tables the first instructions write, given the directory's
    /// physical address: the root's four entries and the directory.
    pub fn tables(directory: u64) -> ([u64; 4], [u64; DIRECTORY_ENTRIES]) {
        assert!(directory.is_multiple_of(4096) && directory < 1 << 32, "the directory must be a page below 4 GiB");
        let mut root = [0; 4];
        for slot in ROOT_SLOTS {
            root[slot] = directory | ROOT_ENTRY;
        }
        (root, core::array::from_fn(directory_entry))
    }

    // The window is on a root entry's boundary, so that one directory
    // serves both places.
    const _: () = assert!(KERNEL_WINDOW.is_multiple_of(1 << 30) && ROOT_SLOTS[1] < 4 && ROOT_SLOTS[1] != ROOT_SLOTS[0]);
    // The image (from 1 MiB) and the boot stack are inside the reach.
    const _: () = assert!(LOAD_ADDRESS < REACH);
}

/// The CPU's own walk of a PAE tree (Intel SDM vol. 3A, 4.4), written
/// from the manual's bits and not from paging.rs: the MMU's self-test
/// (arch/x86/mmu.rs, k175-5b-1) compares what paging.rs says of an
/// address with what this says the CPU will do.
pub mod walk {
    /// A PAE entry's address field: bits 12-51 (MAXPHYADDR at most 52).
    const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;
    const PRESENT: u64 = 1 << 0;
    const WRITABLE: u64 = 1 << 1;
    const USER: u64 = 1 << 2;
    const LARGE: u64 = 1 << 7;
    const NO_EXECUTE: u64 = 1 << 63;

    /// What the CPU makes of an address.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Found {
        pub physical: u64,
        /// 4 KiB or 2 MiB.
        pub size: u64,
        /// Writable, by ring 0 with CR0.WP on: RW in the directory entry
        /// and the page's.
        pub writable: bool,
        /// US in both.
        pub user: bool,
        /// No NX in either - and NX only counts with EFER.NXE on.
        pub executable: bool,
    }

    /// Translates `virt` through the tree whose root CR3 holds (`cr3`:
    /// the PDPT, 32-byte aligned), reading each 8-byte entry at its
    /// physical address with `read`. `nxe`: EFER.NXE, without which
    /// bit 63 means nothing to the walk (reserved, in fact: the CPU
    /// faults on it - which the kernel never writes then). The PDPT's
    /// entries have no RW, US or NX: only P and the address.
    pub fn translate(read: impl Fn(u64) -> u64, cr3: u32, virt: u32, nxe: bool) -> Option<Found> {
        let virt = u64::from(virt);
        let pdpte = read(u64::from(cr3 & !0x1F) + 8 * (virt >> 30));
        if pdpte & PRESENT == 0 {
            return None;
        }
        let pde = read((pdpte & ADDRESS) + 8 * ((virt >> 21) & 0x1FF));
        if pde & PRESENT == 0 {
            return None;
        }
        let (entries, physical, size) = if pde & LARGE != 0 {
            let page = 2 << 20;
            ([pde, pde], (pde & ADDRESS & !(page - 1)) + (virt & (page - 1)), page)
        } else {
            let pte = read((pde & ADDRESS) + 8 * ((virt >> 12) & 0x1FF));
            if pte & PRESENT == 0 {
                return None;
            }
            ([pde, pte], (pte & ADDRESS) + (virt & 0xFFF), 4096)
        };
        let all = |bit: u64| entries.iter().all(|&e| e & bit != 0);
        Some(Found {
            physical,
            size,
            writable: all(WRITABLE),
            user: all(USER),
            executable: !nxe || entries.iter().all(|&e| e & NO_EXECUTE == 0),
        })
    }
}

/// Switching the machine off (k175-5b-1): ACPI's S5, SLP_TYP and SLP_EN
/// written to PM1a's control register, and PM1b's if there is one, as
/// the FADT names them. QEMU's \_S5 is sleep type 0 on both its PCs;
/// the DSDT's own answer is k175-5b-2's to read. Without a FADT, QEMU's
/// port (0x604) as k175-5a had it.
pub mod power {
    /// QEMU's PM1a control register (both its PCs with SeaBIOS), for a
    /// machine whose FADT could not be read.
    pub const QEMU_PM1A_CONTROL: u16 = 0x604;
    /// QEMU's \_S5: sleep type 0.
    pub const QEMU_S5: u8 = 0;

    /// The ports to write, and whether the FADT gave them: from
    /// (pm1a, pm1b) as the FADT has them, None for no FADT. A FADT with
    /// no PM1a control register (0) is no better than none.
    pub fn ports(fadt: Option<(u16, u16)>) -> ([u16; 2], bool) {
        match fadt {
            Some((pm1a, pm1b)) if pm1a != 0 => ([pm1a, pm1b], true),
            _ => ([QEMU_PM1A_CONTROL, 0], false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::multiboot::{self, info, Info, Region};
    use super::*;
    use crate::memory::addr::{PhysAddr, VirtAddr};
    use crate::paging::{Format, PageSize, PageTables};

    #[test]
    fn the_image_is_linked_in_the_direct_map_at_1_mib() {
        assert_eq!(KERNEL_WINDOW, 0x8000_0000);
        assert_eq!(KERNEL_LINK, 0x8010_0000);
        assert_eq!(W32.direct_map, KERNEL_WINDOW, "the image's window is the direct map's");
        assert!(LOAD_ADDRESS < W32.direct_map_size);
    }

    #[test]
    fn the_multiboot_header_adds_up() {
        assert_eq!(multiboot::MAGIC.wrapping_add(multiboot::FLAGS).wrapping_add(multiboot::CHECKSUM), 0);
        assert_eq!(multiboot::FLAGS, 0b11);
        assert_eq!(multiboot::FLAGS & 1 << 16, 0, "not the a.out kludge: the loader reads the ELF headers");
        assert_eq!(multiboot::CHECKSUM, 0xE452_4FFB);
    }

    fn info_bytes(fields: &[(usize, u32)]) -> [u8; info::SIZE] {
        let mut bytes = [0xEE; info::SIZE];
        for &(at, value) in fields {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn the_information_is_read_by_its_flags() {
        let all = info_bytes(&[
            (info::FLAGS, info::HAS_MEMORY | info::HAS_CMDLINE | info::HAS_MMAP | info::HAS_LOADER_NAME),
            (info::MEM_LOWER, 639),
            (info::MEM_UPPER, 1047424),
            (info::CMDLINE, 0x9000),
            (info::MMAP_LENGTH, 144),
            (info::MMAP_ADDR, 0x9100),
            (info::LOADER_NAME, 0x9200),
        ]);
        let read = Info::parse(&all);
        assert_eq!(read.memory, Some((639, 1047424)));
        assert_eq!(read.command_line, Some(0x9000));
        assert_eq!(read.map, Some((0x9100, 144)));
        assert_eq!(read.loader_name, Some(0x9200));
        // The same bytes with no flags: nothing believed.
        let mut none = all;
        none[..4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Info::parse(&none), Info::default());
        // One flag at a time.
        let mut map_only = all;
        map_only[..4].copy_from_slice(&info::HAS_MMAP.to_le_bytes());
        let read = Info::parse(&map_only);
        assert_eq!((read.memory, read.command_line, read.map, read.loader_name), (None, None, Some((0x9100, 144)), None));
    }

    fn entry(size: u32, base: u64, length: u64, kind: u32) -> Vec<u8> {
        let mut bytes = size.to_le_bytes().to_vec();
        bytes.extend_from_slice(&base.to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.resize(4 + size as usize, 0);
        bytes
    }

    #[test]
    fn the_memory_map_is_walked_by_each_entrys_size() {
        // QEMU's `-m 1G` as a multiboot loader gives it, an entry with a
        // bigger size than 20 in the middle, and a cut-off one at the end.
        let mut map = entry(20, 0, 0x9_FC00, 1);
        map.extend(entry(20, 0x9_FC00, 0x400, 2));
        map.extend(entry(24, 0x10_0000, 0x3FEE_0000, 1));
        map.extend(entry(20, 0x1_0000_0000, 0x4000_0000, 1));
        let whole = map.len();
        map.extend(&entry(20, 0xFFFC_0000, 0x4_0000, 2)[..12]);
        let found: Vec<Region> = multiboot::regions(&map).collect();
        assert_eq!(
            found,
            [
                Region { base: 0, length: 0x9_FC00, kind: 1 },
                Region { base: 0x9_FC00, length: 0x400, kind: 2 },
                Region { base: 0x10_0000, length: 0x3FEE_0000, kind: 1 },
                Region { base: 0x1_0000_0000, length: 0x4000_0000, kind: 1 },
            ]
        );
        assert_eq!(found.iter().filter(|r| r.usable()).count(), 3);
        assert_eq!(multiboot::regions(&map[..whole]).count(), 4);
        // An entry claiming fewer than 20 bytes ends the walk, as does an
        // empty map or one too short for a size word.
        let mut short = entry(20, 0, 0x1000, 1);
        short.extend(entry(16, 0x1000, 0x1000, 1));
        short.extend(entry(20, 0x2000, 0x1000, 1));
        assert_eq!(multiboot::regions(&short).count(), 1);
        assert_eq!(multiboot::regions(&[]).count(), 0);
        assert_eq!(multiboot::regions(&[20, 0]).count(), 0);
        assert_eq!(multiboot::regions(&u32::MAX.to_le_bytes()).count(), 0);
    }

    /// Pages in a buffer, as physical memory for the page tables' code:
    /// frame `n` at `base + n * 4096`.
    #[repr(C, align(4096))]
    struct Page([u64; 512]);

    struct Memory {
        pages: Vec<Page>,
        next: usize,
    }

    impl Memory {
        fn new(count: usize) -> Memory {
            Memory { pages: (0..count).map(|_| Page([0; 512])).collect(), next: 1 }
        }
        fn base(&self) -> u64 {
            self.pages.as_ptr() as u64
        }
    }

    impl crate::paging::FrameSource for Memory {
        fn allocate_frame(&mut self) -> Option<PhysAddr> {
            (self.next < self.pages.len()).then(|| {
                self.next += 1;
                PhysAddr::new((self.next as u64 - 1) * 4096)
            })
        }
        fn free_frame(&mut self, _frame: PhysAddr) {}
    }

    #[test]
    fn the_boot_tables_map_the_first_gib_twice() {
        let mut memory = Memory::new(3);
        let (root, directory) = early::tables(0x2000);
        memory.pages[1].0[..4].copy_from_slice(&root);
        memory.pages[2].0.copy_from_slice(&directory);
        // SAFETY: the tree is in `memory`, every table at its address
        // plus the buffer's base; nothing else changes it.
        let tables = unsafe { PageTables::adopt(PhysAddr::new(0x1000), memory.base(), Format::X86Pae) };
        for physical in [0u64, LOAD_ADDRESS, LOAD_ADDRESS + 0x1234, 0x3FFF_F000, 0x2345_6789] {
            for virt in [physical, KERNEL_WINDOW + physical] {
                let found = tables.translate(VirtAddr::new(virt)).unwrap_or_else(|| panic!("{virt:#x} not mapped"));
                assert_eq!(found.physical, PhysAddr::new(physical), "{virt:#x}");
                assert_eq!(found.page_size, early::PAGE);
                assert!(found.flags.contains(Flags::WRITABLE | Flags::HUGE));
                assert!(!found.flags.contains(Flags::NO_EXECUTE), "executable: NXE may be off");
                assert!(!found.flags.contains(Flags::USER));
            }
        }
        // The link address is in it, and nothing past the reach or in the
        // root's other two quarters.
        assert_eq!(tables.translate(VirtAddr::new(KERNEL_LINK)).map(|t| t.physical), Some(PhysAddr::new(LOAD_ADDRESS)));
        for virt in [early::REACH, 0x7FFF_F000, KERNEL_WINDOW + early::REACH, 0xFFFF_F000] {
            assert_eq!(tables.translate(VirtAddr::new(virt)), None, "{virt:#x}");
        }
    }

    #[test]
    fn the_boot_tables_are_what_the_page_tables_code_writes() {
        // The same mappings made by paging.rs for X86Pae, 2 MiB pages:
        // the root's entries and the directory's, bit for bit.
        let mut memory = Memory::new(8);
        let base = memory.base();
        // SAFETY: as above; frames come from `memory`.
        let mut tables = unsafe { PageTables::new_in(&mut memory, base, Format::X86Pae) }.unwrap();
        for index in 0..early::DIRECTORY_ENTRIES as u64 {
            let physical = PhysAddr::new(index * early::PAGE);
            for virt in [index * early::PAGE, KERNEL_WINDOW + index * early::PAGE] {
                tables.map(VirtAddr::new(virt), physical, PageSize::Size2M, Flags::WRITABLE, &mut memory).unwrap();
            }
        }
        let root = &memory.pages[1].0;
        let (expected_root, expected_directory) = early::tables(root[0] & !0xFFF);
        // paging.rs makes a directory for each quarter; the boot code
        // shares one. So: the same flags at the same slots, and the same
        // entries in each directory.
        for slot in 0..4 {
            assert_eq!(root[slot] & 0xFFF, expected_root[slot] & 0xFFF, "root entry {slot}");
            assert_eq!(root[slot] == 0, expected_root[slot] == 0, "root entry {slot}");
        }
        for slot in early::ROOT_SLOTS {
            let directory = &memory.pages[(root[slot] >> 12) as usize].0;
            assert_eq!(directory, &expected_directory, "the directory under root entry {slot}");
        }
        assert_eq!(early::DIRECTORY_ENTRY, 0x83);
        assert_eq!(early::ROOT_ENTRY, 0x1);
        assert_eq!(early::ROOT_SLOTS, [0, 2]);
    }

    #[test]
    fn the_boot_tables_refuse_a_directory_they_cannot_point_at() {
        assert!(std::panic::catch_unwind(|| early::tables(0x2001)).is_err());
        assert!(std::panic::catch_unwind(|| early::tables(1 << 32)).is_err());
    }

    impl Memory {
        fn entry(&self, physical: u64) -> u64 {
            self.pages[(physical / 4096) as usize].0[((physical % 4096) / 8) as usize]
        }
    }

    #[test]
    fn the_cpu_walk_reads_what_the_page_tables_code_writes() {
        // The kernel's kinds of mapping (mm.rs on i686): code, constants,
        // variables in pages; the direct map in 2 MiB pages; a program's
        // page; a hole for the guard.
        let mut memory = Memory::new(16);
        let base = memory.base();
        // SAFETY: frames come from `memory`, at its base.
        let mut tables = unsafe { PageTables::new_in(&mut memory, base, Format::X86Pae) }.unwrap();
        let nx = Flags::NO_EXECUTE;
        let pages: [(u64, u64, Flags, PageSize); 7] = [
            (KERNEL_LINK, LOAD_ADDRESS, Flags::GLOBAL, PageSize::Size4K),
            (KERNEL_LINK + 0x7000, LOAD_ADDRESS + 0x7000, nx | Flags::GLOBAL, PageSize::Size4K),
            (KERNEL_LINK + 0x4A000, LOAD_ADDRESS + 0x4A000, Flags::WRITABLE | nx, PageSize::Size4K),
            (KERNEL_WINDOW + 0x40_0000, 0x40_0000, Flags::WRITABLE | nx | Flags::GLOBAL, PageSize::Size2M),
            (W32.heap, 0x7_3000, Flags::WRITABLE | nx, PageSize::Size4K),
            (0x0804_8000, 0x1234_5000, Flags::USER, PageSize::Size4K),
            (0x4000_0000, 0x0060_0000, Flags::USER | Flags::WRITABLE | nx, PageSize::Size2M),
        ];
        for &(virt, physical, flags, size) in &pages {
            tables.map(VirtAddr::new(virt), PhysAddr::new(physical), size, flags, &mut memory).unwrap();
        }
        let cr3 = (tables.root().as_u64()) as u32;
        let read = |physical: u64| memory.entry(physical);
        let mut checked = 0;
        for &(virt, _, _, size) in &pages {
            for offset in [0, 0x123, size.bytes() - 8] {
                let virt = virt + offset;
                let ours = tables.translate(VirtAddr::new(virt)).expect("mapped");
                let cpu = walk::translate(read, cr3, virt as u32, true).expect("the walk finds it");
                assert_eq!(cpu.physical, ours.physical.as_u64(), "{virt:#x}");
                assert_eq!(cpu.size, ours.page_size, "{virt:#x}");
                assert_eq!(cpu.writable, ours.flags.contains(Flags::WRITABLE), "{virt:#x}");
                assert_eq!(cpu.user, ours.flags.contains(Flags::USER), "{virt:#x}");
                assert_eq!(cpu.executable, !ours.flags.contains(Flags::NO_EXECUTE), "{virt:#x}");
                // Without NXE nothing is no-execute to the CPU.
                assert!(walk::translate(read, cr3, virt as u32, false).unwrap().executable);
                checked += 1;
            }
        }
        assert_eq!(checked, 21);
        // Unmapped: next to the pages, in an empty quarter, past the
        // 2 MiB page.
        for virt in [KERNEL_LINK + 0x1000, KERNEL_LINK - 0x1000, 0x0000_0000, 0xC000_0000, KERNEL_WINDOW + 0x60_0000] {
            assert_eq!(tables.translate(VirtAddr::new(virt)), None, "{virt:#x}");
            assert_eq!(walk::translate(read, cr3, virt as u32, true), None, "{virt:#x}");
        }
    }

    #[test]
    fn the_cpu_walk_follows_the_manual() {
        // A tree by hand: root at 0x1000 (low bits of CR3 ignored), a
        // directory at 0x2000, a table at 0x3000.
        let mut memory = Memory::new(4);
        memory.pages[1].0[2] = 0x2000 | 1;
        memory.pages[2].0[0] = 0x3000 | 0b111; // P RW US: a table
        memory.pages[2].0[1] = 0x0060_0000 | 0x83 | 1 << 63; // a 2 MiB page, RW, NX
        memory.pages[2].0[2] = 0x3000 | 0b101; // P US, not RW: its pages read-only
        memory.pages[3].0[5] = 0x0001_2000 | 0b111;
        memory.pages[3].0[6] = 0x0001_3000 | 0b011 | 1 << 63; // RW, not US, NX
        let read = |physical: u64| memory.entry(physical);
        let at = |virt: u32, nxe: bool| walk::translate(read, 0x1018, virt, nxe);
        let found = at(0x8000_5ABC, true).unwrap();
        assert_eq!((found.physical, found.size, found.writable, found.user, found.executable), (0x1_2ABC, 4096, true, true, true));
        let found = at(0x8000_6000, true).unwrap();
        assert_eq!((found.writable, found.user, found.executable), (true, false, false));
        assert!(at(0x8000_6000, false).unwrap().executable, "NX means nothing without NXE");
        let found = at(0x8034_5678, true).unwrap();
        assert_eq!((found.physical, found.size, found.writable, found.executable), (0x74_5678, 2 << 20, true, false));
        // RW must be in both: the directory's entry without it makes its
        // pages read-only, the table's own say what they like.
        let found = at(0x8040_5000, true).unwrap();
        assert_eq!((found.physical, found.writable, found.user), (0x1_2000, false, true));
        // Absent at each level.
        assert_eq!(at(0x0000_5000, true), None, "root entry 0 absent");
        assert_eq!(at(0x8060_0000, true), None, "directory entry 3 absent");
        assert_eq!(at(0x8000_7000, true), None, "table entry 7 absent");
    }

    #[test]
    fn power_off_takes_the_fadts_ports_or_qemus() {
        assert_eq!(power::ports(Some((0x604, 0))), ([0x604, 0], true));
        assert_eq!(power::ports(Some((0xB004, 0xB044))), ([0xB004, 0xB044], true));
        assert_eq!(power::ports(Some((0, 0x1234))), ([0x604, 0], false), "no PM1a: as no FADT");
        assert_eq!(power::ports(None), ([0x604, 0], false));
        assert_eq!(power::QEMU_S5, 0);
    }
}
