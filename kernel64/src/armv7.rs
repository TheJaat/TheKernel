//! ARMv7-A (K175, k175-armv7-1): the numbers the 32-bit ARM kernel is
//! built on - where QEMU's `virt` puts memory and the image, the
//! boot-time page tables, the system registers' values the first
//! instructions load, what a fault's status register says, and the
//! rules of a program's entry and system call - as plain values,
//! tested on the host like the rest of the library (arch/arm is the
//! code that uses them).
//!
//! The layout is k175-4's (`memory::windows::W32`): the kernel's half
//! is 0x8000_0000 up, its image inside the direct map. QEMU's `virt` has
//! its RAM from 1 GiB (0x4000_0000), so the direct map starts at the
//! RAM's base (k175-armv7-2, `memory::windows::W32_ARM`): physical p at
//! p + 0x4000_0000, and low memory is the RAM's first 1.25 GiB - all of
//! `-m 1G`. RAM above that is left out with mm.rs's line until high
//! memory (k175-8). The page tables are `paging::Format::ArmLpae`:
//! LPAE's long descriptors, TTBR0 for programs and TTBR1 for the kernel,
//! the 2/2 split by TTBCR's T0SZ = T1SZ = 1.

use crate::memory::windows::{W32, W32_ARM};

/// Where the kernel's half starts: the direct map (k175-4).
pub const KERNEL_WINDOW: u64 = W32.kernel_window;

/// Where QEMU's `virt` has its RAM (and, at its very start, the device
/// tree it makes for a `-kernel` that is an ELF file).
pub const RAM_START: u64 = W32_ARM.ram_base;

/// What a physical address in the RAM gains in the direct map - and so
/// in the image, which is in it: 0x4000_0000 (linker-armv7.ld's
/// IMAGE_OFFSET).
pub const IMAGE_OFFSET: u64 = W32_ARM.physical_offset();

/// Where the image is loaded, physically: 2 MiB into the RAM, clear of
/// the device tree at its start (QEMU puts it there, below the image,
/// when the image leaves room).
pub const LOAD_ADDRESS: u64 = RAM_START + (2 << 20);

/// The address the image is linked at: 0x8020_0000.
pub const KERNEL_LINK: u64 = IMAGE_OFFSET + LOAD_ADDRESS;

/// Where QEMU leaves the device tree for an ELF `-kernel`: the start of
/// the RAM. The entry looks at r2 first (a loader of Linux's kind puts
/// it there), then here.
pub const QEMU_DEVICE_TREE: u64 = RAM_START;

/// TTBR1's offset into the kernel's root: its first-level table is the
/// root's entries 2 and 3 (`Format::ArmLpae`), 16 bytes in.
pub const TTBR1_OFFSET: u64 = 16;

/// The boot-time page tables the first instructions write
/// (arch/arm/entry.rs) with the MMU off: one directory of 2 MiB blocks
/// over the RAM's first 256 MiB, entered twice in a root of four - at
/// the RAM's own address (the identity, where the instructions that
/// turn the MMU on run) and at the direct map's start (where the image
/// is linked). TTBR0 alone translates then (TTBCR's T0SZ 0): the split
/// comes with the kernel's own tables (`TTBCR_SPLIT`). Two 2 MiB slots
/// at the top of the temporary window are for the devices needed before
/// the memory manager (the console): `DEVICE_WINDOW`, mapped again at
/// the same place in the kernel's own tables. That window is in the
/// last GiB, which has a directory of its own (since k175-armv7-2: the
/// direct map's GiB is the third, no longer the fourth).
pub mod early {
    use super::*;

    /// Bytes each directory entry maps: 2 MiB.
    pub const BLOCK: u64 = 2 << 20;
    pub const DIRECTORY_ENTRIES: usize = 512;
    /// How much RAM the boot tables map, at both places: 256 MiB - the
    /// device tree, the image, its stack, and the first frames for page
    /// tables. All of it is low memory (W32_ARM's 1.25 GiB from the RAM's
    /// base); mm.rs maps the rest of low memory once it has frames.
    pub const REACH: u64 = 256 << 20;
    pub const RAM_BLOCKS: usize = (REACH / BLOCK) as usize;
    /// The root's entries the directory goes in: the RAM's own GiB (1)
    /// and the direct map's (0x8000_0000 >> 30 = 2).
    pub const ROOT_SLOTS: [usize; 2] = [(RAM_START >> 30) as usize, ((IMAGE_OFFSET + RAM_START) >> 30) as usize];
    /// A table descriptor: valid and a table, nothing restricted.
    pub const TABLE: u64 = 0b11;
    /// A RAM block: valid (bit 0; bit 1 clear, a block), AttrIndx 0
    /// (MAIR0's normal, write-back memory), inner shareable (SH 11), AF;
    /// AP 00 (the kernel reads and writes), executable. The kernel's own
    /// tables give each part of the image its own permissions.
    pub const RAM_BLOCK: u64 = 0b01 | 0b11 << 8 | 1 << 10;
    /// A device block: AttrIndx 1 (MAIR0's device memory), AF, never
    /// executed (PXN and XN, bits 53 and 54).
    pub const DEVICE_BLOCK: u64 = 0b01 | 1 << 2 | 1 << 10 | 3 << 53;
    /// The early device window: `DEVICE_SLOTS` blocks from here, the
    /// top of the temporary window (k175-8's, unused until then).
    pub const DEVICE_WINDOW: u64 = 0xFF80_0000;
    pub const DEVICE_SLOTS: usize = 2;
    /// The directory's entry for the window's first slot: the window's
    /// place in the window GiB's directory.
    pub const DEVICE_FIRST: usize = ((DEVICE_WINDOW >> 21) & 511) as usize;
    /// The root's entry the device window's directory goes in: the last.
    pub const DEVICE_ROOT_SLOT: usize = (DEVICE_WINDOW >> 30) as usize;

    /// The directory's entry `index`: the RAM's block `index`.
    pub const fn directory_entry(index: usize) -> u64 {
        (RAM_START + index as u64 * BLOCK) | RAM_BLOCK
    }

    /// A device window entry for the 2 MiB holding `physical`.
    pub const fn device_entry(physical: u64) -> u64 {
        (physical & !(BLOCK - 1)) | DEVICE_BLOCK
    }

    /// The tables the first instructions write, given the physical
    /// addresses of the RAM's directory and the device window's: the
    /// root's four entries and the RAM's directory. The device window's
    /// directory starts empty.
    pub fn tables(directory: u64, devices: u64) -> ([u64; 4], [u64; DIRECTORY_ENTRIES]) {
        for table in [directory, devices] {
            assert!(table.is_multiple_of(4096) && table < 1 << 40, "a directory must be a page LPAE can name");
        }
        let mut root = [0; 4];
        for slot in ROOT_SLOTS {
            root[slot] = directory | TABLE;
        }
        root[DEVICE_ROOT_SLOT] = devices | TABLE;
        let mut entries = [0; DIRECTORY_ENTRIES];
        for (n, entry) in entries.iter_mut().enumerate().take(RAM_BLOCKS) {
            *entry = directory_entry(n);
        }
        (root, entries)
    }

    // One directory serves both places: the window and the RAM are on
    // root entries' boundaries, in different entries.
    const _: () = assert!(IMAGE_OFFSET.is_multiple_of(1 << 30) && RAM_START.is_multiple_of(1 << 30) && ROOT_SLOTS[0] != ROOT_SLOTS[1]);
    const _: () = assert!(IMAGE_OFFSET + RAM_START == KERNEL_WINDOW, "the RAM's base at the direct map's start");
    // The image is inside the reach, and the reach inside low memory.
    const _: () = assert!(LOAD_ADDRESS >= RAM_START && LOAD_ADDRESS < RAM_START + REACH);
    const _: () = assert!(W32_ARM.low_memory.is_some() && RAM_START + REACH <= W32_ARM.low_memory.unwrap());
    // The device slots are in a root entry of their own, in the
    // temporary window, below the guard.
    const _: () = assert!(DEVICE_ROOT_SLOT != ROOT_SLOTS[0] && DEVICE_ROOT_SLOT != ROOT_SLOTS[1] && DEVICE_ROOT_SLOT < 4);
    const _: () = assert!(DEVICE_FIRST + DEVICE_SLOTS <= DIRECTORY_ENTRIES);
    const _: () = assert!(DEVICE_WINDOW >= W32_ARM.temporary && DEVICE_WINDOW + DEVICE_SLOTS as u64 * BLOCK <= W32_ARM.end);
}

/// System registers' values (ARM DDI 0406C, B4.1).
pub mod regs {
    /// TTBCR with the long descriptors (EAE), TTBR0 translating all of
    /// the 4 GiB (T0SZ 0): the boot tables'. Walks cached write-back,
    /// write-allocate, inner and outer (IRGN0, ORGN0 01), inner
    /// shareable (SH0 11).
    pub const TTBCR_BOOT: u32 = 1 << 31 | 0b01 << 8 | 0b01 << 10 | 0b11 << 12;
    /// The 2/2 split: T0SZ = T1SZ = 1, so TTBR0 holds 0..2 GiB and TTBR1
    /// 2..4 GiB; TTBR1's walks as TTBR0's (IRGN1, ORGN1, SH1).
    pub const TTBCR_SPLIT: u32 = TTBCR_BOOT | 1 | 1 << 16 | 0b01 << 24 | 0b01 << 26 | 0b11 << 28;
    /// MAIR0: attribute 0 normal memory, write-back, read- and
    /// write-allocate (0xFF); 1 a device (0x04, Device-nGnRE); 2 normal
    /// memory not cached (0x44). paging.rs's AttrIndx values (a64's
    /// KIND_*) are these three.
    pub const MAIR0: u32 = 0x00_44_04_FF;
    /// SCTLR: M (the MMU), C (data cache), Z (branch prediction), I
    /// (instruction cache); and the ones cleared: A (alignment faults:
    /// the kernel's target asks for aligned code already), V (vectors
    /// at VBAR, not 0xFFFF_0000), TRE, AFE (both meaningless with LPAE,
    /// AF faults are always on), TE (exceptions in A32).
    pub const SCTLR_SET: u32 = 1 << 0 | 1 << 2 | 1 << 11 | 1 << 12;
    pub const SCTLR_CLEAR: u32 = 1 << 1 | 1 << 13 | 1 << 28 | 1 << 29 | 1 << 30;

    /// TTBR0 with an ASID (k175-armv7-2): LPAE's 64-bit TTBR0 has the
    /// ASID in bits 55-48 (TTBCR.A1 clear: TTBR0's names the current
    /// one), 8 bits of it - spaces.rs's 255 tags and 0. The root's
    /// address in bits 39-0. One write changes both, so the CPU never
    /// walks one space's tables under another's ASID.
    pub const fn ttbr0(root: u64, asid: u16) -> u64 {
        (root & 0xFF_FFFF_FFFF) | ((asid as u64 & 0xFF) << 48)
    }

    /// The ASID of a TTBR0 value.
    pub const fn ttbr0_asid(value: u64) -> u16 {
        ((value >> 48) & 0xFF) as u16
    }

    /// CPSR's mode field and the modes.
    pub const MODE_MASK: u32 = 0x1F;
    pub const MODE_USER: u32 = 0x10;
    pub const MODE_FIQ: u32 = 0x11;
    pub const MODE_IRQ: u32 = 0x12;
    pub const MODE_SVC: u32 = 0x13;
    pub const MODE_ABORT: u32 = 0x17;
    pub const MODE_HYP: u32 = 0x1A;
    pub const MODE_UNDEFINED: u32 = 0x1B;
    pub const MODE_SYSTEM: u32 = 0x1F;
    /// CPSR's masks: asynchronous aborts (A), IRQs (I), FIQs (F); and the
    /// Thumb state (T).
    pub const CPSR_A: u32 = 1 << 8;
    pub const CPSR_I: u32 = 1 << 7;
    pub const CPSR_F: u32 = 1 << 6;
    pub const CPSR_T: u32 = 1 << 5;
    /// What a program may set in its CPSR (from a signal's context): the
    /// flags N, Z, C, V, Q, and GE[3:0]. The mode, the masks, the state
    /// bits and the endianness stay the kernel's choice.
    pub const CPSR_USER_FLAGS: u32 = 0xF800_0000 | 0xF << 16;

    /// The mode's name, for a report.
    pub fn mode_name(cpsr: u32) -> &'static str {
        match cpsr & MODE_MASK {
            MODE_USER => "user",
            MODE_FIQ => "FIQ",
            MODE_IRQ => "IRQ",
            MODE_SVC => "supervisor",
            MODE_ABORT => "abort",
            MODE_HYP => "hypervisor",
            MODE_UNDEFINED => "undefined",
            MODE_SYSTEM => "system",
            _ => "unknown",
        }
    }
}

/// What a data or prefetch abort's status register says (DFSR, IFSR in
/// the long-descriptor format, which TTBCR.EAE selects: B4.1.52).
pub mod fault {
    /// The kinds of abort the kernel tells apart.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        /// Nothing mapped at some level (0b0001LL).
        Translation(u32),
        /// The access flag clear (0b0010LL): the kernel sets it in every
        /// entry, so this means an entry it did not write.
        AccessFlag(u32),
        /// Mapped, without the right (0b0011LL).
        Permission(u32),
        /// An unaligned access the CPU refused (0b100001).
        Alignment,
        /// The memory system said no (0b010000, 0b0101LL, and their
        /// parity and asynchronous forms).
        External,
        /// A debug event (0b100010).
        Debug,
        Other(u32),
    }

    /// The status field, bits 5-0.
    pub const STATUS: u32 = 0x3F;
    /// DFSR's WnR: the access was a write.
    pub const WRITE: u32 = 1 << 11;
    /// DFSR's ExT and CM bits are not needed here.

    pub fn kind(fsr: u32) -> Kind {
        let status = fsr & STATUS;
        let level = status & 3;
        match status >> 2 {
            0b0001 => Kind::Translation(level),
            0b0010 => Kind::AccessFlag(level),
            0b0011 => Kind::Permission(level),
            _ => match status {
                0b100001 => Kind::Alignment,
                0b100010 => Kind::Debug,
                0b010000 | 0b010001 | 0b011000 | 0b011001 | 0b010100..=0b010111 | 0b011100..=0b011111 => Kind::External,
                other => Kind::Other(other),
            },
        }
    }

    /// Whether the abort is one `process::fault_in` may answer: no page
    /// there, or a write to a page still shared - a translation or a
    /// permission fault (not an instruction fetch's permission fault:
    /// code is never filled by a write).
    pub fn may_fill(kind: Kind) -> bool {
        matches!(kind, Kind::Translation(_) | Kind::Permission(_))
    }

    /// The signal an abort the kernel did not fill means: SIGBUS for an
    /// alignment or the memory system's error, SIGSEGV for the rest
    /// (a debug event is the debugger's, not a signal).
    pub fn signal(kind: Kind) -> Option<u64> {
        use abi::signal::*;
        match kind {
            Kind::Alignment | Kind::External => Some(SIGBUS),
            Kind::Translation(_) | Kind::AccessFlag(_) | Kind::Permission(_) | Kind::Other(_) => Some(SIGSEGV),
            Kind::Debug => None,
        }
    }

    pub fn name(kind: Kind) -> &'static str {
        match kind {
            Kind::Translation(_) => "translation fault",
            Kind::AccessFlag(_) => "access flag fault",
            Kind::Permission(_) => "permission fault",
            Kind::Alignment => "alignment fault",
            Kind::External => "external abort",
            Kind::Debug => "debug event",
            Kind::Other(_) => "abort",
        }
    }
}

/// Programs on ARMv7 (k175-armv7-1): the system call's convention
/// (k175-1's: `svc #0`, the number in r7, the six u64 arguments as a
/// block at r0, the answer in r1:r0), a program's first registers, and
/// a signal's context - the rules arch/arm follows, as values.
pub mod user {
    use abi::signal::Context;

    /// The argument block at r0: six u64s (abi::Arguments), little-endian.
    pub const ARGUMENTS_SIZE: u64 = (abi::ARGUMENTS * 8) as u64;

    /// The six arguments from the block's bytes.
    pub fn arguments(bytes: &[u8]) -> abi::Arguments {
        let mut args = [0u64; abi::ARGUMENTS];
        for (arg, word) in args.iter_mut().zip(bytes.chunks_exact(8)) {
            *arg = u64::from_le_bytes(word.try_into().expect("eight bytes"));
        }
        args
    }

    /// The answer's registers: r0 the low half, r1 the high.
    pub fn answer(value: u64) -> (u32, u32) {
        (value as u32, (value >> 32) as u32)
    }

    /// r0 to r3 at a program's (or thread's) first instruction: `_start`
    /// is an AAPCS function of two u64s, and a u64 argument takes an
    /// even-numbered pair, low half first - the first in r0:r1, the
    /// second in r2:r3.
    pub fn entry_registers(first: u64, second: u64) -> [u32; 4] {
        [first as u32, (first >> 32) as u32, second as u32, (second >> 32) as u32]
    }

    /// The CPSR a program starts with: user mode, A32 - or Thumb, if the
    /// entry's address has bit 0 set (an interworking address) - with
    /// interrupts on; and the entry with that bit dropped.
    pub fn entry_state(entry: u32) -> (u32, u32) {
        use super::regs::{CPSR_T, MODE_USER};
        if entry & 1 != 0 { (entry & !1, MODE_USER | CPSR_T) } else { (entry, MODE_USER) }
    }

    /// A program's CPSR after a handler's context: its flags as the
    /// context says, everything else (mode, masks, state) as it was.
    pub fn user_cpsr(old: u32, asked: u32) -> u32 {
        use super::regs::CPSR_USER_FLAGS;
        old & !CPSR_USER_FLAGS | asked & CPSR_USER_FLAGS
    }

    /// A program's registers into a signal's context: r0 to r12 in the
    /// first thirteen slots, sp (r13) in the fourteenth and in `sp`, lr
    /// (r14) in the fifteenth, pc and the CPSR in `pc` and `flags`.
    pub fn registers_to_context(context: &mut Context, r: &[u32; 13], sp: u32, lr: u32, pc: u32, cpsr: u32) {
        for (slot, &value) in context.registers.iter_mut().zip(r.iter()) {
            *slot = u64::from(value);
        }
        context.registers[13] = u64::from(sp);
        context.registers[14] = u64::from(lr);
        context.sp = u64::from(sp);
        context.pc = u64::from(pc);
        context.flags = u64::from(cpsr);
    }

    /// The other way: r0-r12, sp, lr, pc and the CPSR, each the slot's
    /// low 32 bits. `sp` is the context's own field (what a handler
    /// changes to move the stack).
    pub fn context_to_registers(context: &Context) -> ([u32; 13], u32, u32, u32, u32) {
        let r = core::array::from_fn(|n| context.registers[n] as u32);
        (r, context.sp as u32, context.registers[14] as u32, context.pc as u32, context.flags as u32)
    }
}

/// The other CPUs (k175-armv7-2): what the boot CPU hands a CPU it
/// starts with PSCI's CPU_ON, and how a GICv2 software interrupt names
/// the CPUs it goes to.
pub mod smp {
    use crate::smp::CpuSet;

    /// What `secondary_start` (arch/arm/entry.rs) reads, with its MMU
    /// off, from the physical address CPU_ON gave it in r0: 32-bit words
    /// at these offsets.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Start {
        /// TTBR0 while the MMU comes on: the boot tables, whose identity
        /// of the RAM's first 256 MiB holds the code that does it.
        pub boot_root: u32,
        /// TTBR1: the kernel's root plus `TTBR1_OFFSET`.
        pub kernel_root: u32,
        /// The top of the CPU's own stack (a kernel address).
        pub stack_top: u32,
        /// The kernel's number for the CPU (TPIDRPRW, `arch::cpu()`).
        pub index: u32,
    }

    pub const BOOT_ROOT: usize = core::mem::offset_of!(Start, boot_root);
    pub const KERNEL_ROOT: usize = core::mem::offset_of!(Start, kernel_root);
    pub const STACK_TOP: usize = core::mem::offset_of!(Start, stack_top);
    pub const INDEX: usize = core::mem::offset_of!(Start, index);

    impl Start {
        /// The words for CPU `index`: None if a root is not a page below
        /// 4 GiB (the entry loads only TTBRx's low word) or the stack
        /// is not in the kernel's half, 8-byte aligned.
        pub fn new(boot_root: u64, kernel_root: u64, stack_top: u64, index: usize) -> Option<Start> {
            let page = |root: u64| root < 1 << 32 && root.is_multiple_of(4096);
            let stack = (0x8000_0000..=0xFFFF_FFFF).contains(&stack_top) && stack_top.is_multiple_of(8);
            (page(boot_root) && page(kernel_root) && stack && index < crate::smp::MAX_CPUS).then(|| Start {
                boot_root: boot_root as u32,
                kernel_root: (kernel_root + super::TTBR1_OFFSET) as u32,
                stack_top: stack_top as u32,
                index: index as u32,
            })
        }
    }

    /// A GICv2 software interrupt's target list (GICD_SGIR bits 23-16)
    /// for the CPUs in `cpus` among the started ones: each CPU's own bit
    /// (`targets[cpu]`, what its banked GICD_ITARGETSR0 reads) or'ed.
    /// Only the first 8 CPU interfaces can be named; a CPU past them or
    /// not started is left out.
    pub fn target_list(targets: &[u8], cpus: &CpuSet) -> u8 {
        targets.iter().enumerate().filter(|&(cpu, _)| cpus.contains(cpu)).fold(0, |list, (_, &bit)| list | bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::addr::{PhysAddr, VirtAddr};
    use crate::paging::{Flags, Format, PageSize, PageTables};

    #[test]
    fn the_image_is_linked_in_the_direct_map_2_mib_into_the_ram() {
        assert_eq!((KERNEL_WINDOW, LOAD_ADDRESS, KERNEL_LINK, IMAGE_OFFSET), (0x8000_0000, 0x4020_0000, 0x8020_0000, 0x4000_0000));
        assert_eq!(W32_ARM.direct_map + (LOAD_ADDRESS - RAM_START), KERNEL_LINK);
        // The image's first page is low memory: the direct map holds it.
        assert_eq!(W32_ARM.low_part(LOAD_ADDRESS..LOAD_ADDRESS + 4096), Some(LOAD_ADDRESS..LOAD_ADDRESS + 4096));
    }

    #[test]
    fn the_linker_script_says_what_this_file_says() {
        let script = include_str!("../linker-armv7.ld");
        let value = |name: &str| {
            let line = script.lines().find(|l| l.starts_with(name) && l.contains('=')).unwrap_or_else(|| panic!("{name} not in linker-armv7.ld"));
            let hex = line.split('=').nth(1).unwrap().trim().trim_end_matches(';').trim_start_matches("0x");
            u64::from_str_radix(hex, 16).unwrap()
        };
        assert_eq!(value("IMAGE_OFFSET"), IMAGE_OFFSET);
        assert_eq!(value("LOAD_ADDRESS"), LOAD_ADDRESS);
    }

    /// Memory standing in for physical RAM: the root and the directory
    /// at the physical addresses given, read through `base`.
    struct Fake {
        pages: Vec<[u64; 512]>,
        first: u64,
    }

    impl Fake {
        fn offset(&self) -> u64 {
            (self.pages.as_ptr() as u64).wrapping_sub(self.first)
        }
    }

    fn boot_tables() -> (Fake, PageTables) {
        let first = RAM_START + 0x10_0000;
        let mut fake = Fake { pages: vec![[0; 512]; 3], first };
        let (root, directory) = early::tables(first + 4096, first + 8192);
        fake.pages[0][..4].copy_from_slice(&root);
        fake.pages[1] = directory;
        // SAFETY: the three pages are the whole tree, at physical `first`
        // to `first + 8192`, read through the offset.
        let tables = unsafe { PageTables::adopt(PhysAddr::new(first), fake.offset(), Format::ArmLpae) };
        (fake, tables)
    }

    #[test]
    fn the_boot_tables_map_the_rams_start_at_itself_and_at_the_window() {
        let (_fake, tables) = boot_tables();
        for physical in [RAM_START, LOAD_ADDRESS, LOAD_ADDRESS + 0x1234, RAM_START + early::REACH - 1] {
            for virt in [physical, IMAGE_OFFSET + physical] {
                let t = tables.translate(VirtAddr::new(virt)).unwrap_or_else(|| panic!("{virt:#x} unmapped"));
                assert_eq!(t.physical, PhysAddr::new(physical), "{virt:#x}");
                assert_eq!(t.page_size, early::BLOCK);
                // Writable, executable, the kernel's only, cached.
                assert!(t.flags.contains(Flags::WRITABLE) && !t.flags.contains(Flags::NO_EXECUTE | Flags::USER), "{virt:#x}: {:?}", t.flags);
                assert!(!t.flags.contains(Flags::NO_CACHE) && !t.flags.contains(Flags::WRITE_THROUGH));
            }
        }
        assert_eq!(tables.translate(VirtAddr::new(KERNEL_LINK)).unwrap().physical, PhysAddr::new(LOAD_ADDRESS));
        // Nothing past the reach, nor in the other root entries, nor in
        // the device window before a device is put there.
        for virt in [RAM_START + early::REACH, KERNEL_WINDOW + early::REACH, 0, 0x0900_0000, 0xC000_0000, 0xC020_0000, early::DEVICE_WINDOW] {
            assert_eq!(tables.translate(VirtAddr::new(virt)), None, "{virt:#x}");
        }
    }

    /// Pages for paging.rs to make a tree in, physical addresses from
    /// `Fake::first`, handed out in order.
    struct Frames<'a> {
        fake: &'a mut Fake,
        next: usize,
    }

    impl crate::paging::FrameSource for Frames<'_> {
        fn allocate_frame(&mut self) -> Option<PhysAddr> {
            let n = self.next;
            (n < self.fake.pages.len()).then(|| {
                self.fake.pages[n] = [0; 512];
                self.next += 1;
                PhysAddr::new(self.fake.first + n as u64 * 4096)
            })
        }
        fn free_frame(&mut self, _frame: PhysAddr) {}
    }

    /// The raw leaf for `virt` at level 2 in a tree of `fake`'s pages
    /// whose root is its first.
    fn block_entry(fake: &Fake, virt: u64) -> u64 {
        let directory = fake.pages[0][(virt >> 30) as usize] & 0xFF_FFFF_F000;
        fake.pages[((directory - fake.first) / 4096) as usize][((virt >> 21) & 511) as usize]
    }

    #[test]
    fn the_boot_tables_are_what_the_page_tables_code_writes() {
        let (boot, _) = boot_tables();
        // paging.rs's own entries for the same blocks: the same bits, but
        // for XN (paging.rs never lets programs run a kernel page; the
        // boot tables need not say it, having no program).
        let mut fake = Fake { pages: vec![[0; 512]; 4], first: RAM_START + 0x10_0000 };
        let offset = fake.offset();
        let mut frames = Frames { fake: &mut fake, next: 0 };
        // SAFETY: every frame handed out is one of `fake`'s pages, read
        // through `offset`.
        let mut tables = unsafe { PageTables::new_in(&mut frames, offset, Format::ArmLpae) }.unwrap();
        let virt = KERNEL_WINDOW;
        tables.map(VirtAddr::new(virt), PhysAddr::new(RAM_START), PageSize::Size2M, Flags::WRITABLE | Flags::GLOBAL, &mut frames).unwrap();
        let device = early::DEVICE_WINDOW;
        let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE;
        tables.map(VirtAddr::new(device), PhysAddr::new(0x0900_0000 & !(early::BLOCK - 1)), PageSize::Size2M, flags, &mut frames).unwrap();
        assert_eq!(block_entry(&fake, virt) & !(1 << 54), boot.pages[1][0]);
        // A device block: shareable or not, devices ignore SH.
        assert_eq!(block_entry(&fake, device) & !(0b11 << 8), early::device_entry(0x0900_1000));
        // The root's entries: a table, nothing restricted - as paging.rs's.
        assert_eq!(boot.pages[0][1], (boot.first + 4096) | 0b11);
        assert_eq!(boot.pages[0][2], boot.pages[0][1]);
        assert_eq!(boot.pages[0][3], (boot.first + 8192) | 0b11, "the device window's directory");
        assert_eq!(boot.pages[0][0], 0);
        assert_eq!(fake.pages[0][2] & !0xFF_FFFF_F000, 0b11);
    }

    #[test]
    fn the_device_window_holds_a_device_where_the_boot_tables_put_it() {
        let (mut fake, tables) = boot_tables();
        fake.pages[2][early::DEVICE_FIRST + 1] = early::device_entry(0x0900_0000);
        let t = tables.translate(VirtAddr::new(early::DEVICE_WINDOW + early::BLOCK + 0x1018)).unwrap();
        assert_eq!(t.physical, PhysAddr::new(0x0900_1018));
        assert!(t.flags.contains(Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::NO_EXECUTE | Flags::WRITABLE));
        assert_eq!(early::DEVICE_FIRST, 508);
    }

    #[test]
    fn the_boot_tables_refuse_a_directory_they_cannot_point_at() {
        assert!(std::panic::catch_unwind(|| early::tables(0x4000_0800, 0x4010_1000)).is_err());
        assert!(std::panic::catch_unwind(|| early::tables(1 << 40, 0x4010_1000)).is_err());
        assert!(std::panic::catch_unwind(|| early::tables(0x4010_0000, 0x4010_1800)).is_err());
        let (root, directory) = early::tables(0x4010_0000, 0x4010_1000);
        assert_eq!(root, [0, 0x4010_0003, 0x4010_0003, 0x4010_1003]);
        assert_eq!(directory[0], 0x4000_0701);
        assert_eq!(directory[early::RAM_BLOCKS - 1], 0x4FE0_0701);
        assert!(directory[early::RAM_BLOCKS..].iter().all(|&e| e == 0));
    }

    #[test]
    fn ttbr0_holds_the_asid_above_the_root() {
        use regs::*;
        assert_eq!(ttbr0(0x4123_4000, 0), 0x4123_4000);
        assert_eq!(ttbr0(0x4123_4000, 1), 0x0001_0000_4123_4000);
        assert_eq!(ttbr0(0x4123_4000, 255), 0x00FF_0000_4123_4000);
        // The high word, as `mcrr` takes it: the ASID in bits 23-16.
        assert_eq!((ttbr0(0x4123_4000, 0x5A) >> 32) as u32, 0x5A << 16);
        assert_eq!(ttbr0_asid(ttbr0(0x4123_4000, 200)), 200);
        // Only 8 bits: spaces.rs's tags are 1 to 255.
        assert_eq!(ttbr0_asid(ttbr0(0x1000, 0x1FF)), 0xFF);
        assert!(crate::memory::windows::LOW_MEMORY_32 < 1 << 40);
        // TTBCR.A1 clear: TTBR0's ASID is the one in use.
        assert_eq!(TTBCR_SPLIT & 1 << 22, 0);
    }

    #[test]
    fn a_started_cpu_reads_four_words() {
        assert_eq!((smp::BOOT_ROOT, smp::KERNEL_ROOT, smp::STACK_TOP, smp::INDEX), (0, 4, 8, 12));
        assert_eq!(core::mem::size_of::<smp::Start>(), 16);
        let start = smp::Start::new(0x4021_3000, 0x412b_a000, 0xE001_0000, 3).unwrap();
        assert_eq!(start, smp::Start { boot_root: 0x4021_3000, kernel_root: 0x412b_a010, stack_top: 0xE001_0000, index: 3 });
        assert_eq!(smp::Start::new(0x4021_3800, 0x412b_a000, 0xE001_0000, 1), None, "a root off a page");
        assert_eq!(smp::Start::new(0x4021_3000, 0x1_0000_0000, 0xE001_0000, 1), None, "a root above 4 GiB");
        assert_eq!(smp::Start::new(0x4021_3000, 0x412b_a000, 0x7FFF_FFF8, 1), None, "a stack in the programs' half");
        assert_eq!(smp::Start::new(0x4021_3000, 0x412b_a000, 0xE001_0004, 1), None, "a stack off 8 bytes");
        assert_eq!(smp::Start::new(0x4021_3000, 0x412b_a000, 0xE001_0000, crate::smp::MAX_CPUS), None);
    }

    #[test]
    fn a_software_interrupt_names_each_cpu_by_its_own_bit() {
        use crate::smp::CpuSet;
        let targets = [1u8, 2, 4, 8];
        assert_eq!(smp::target_list(&targets, &CpuSet::ALL), 0x0F);
        assert_eq!(smp::target_list(&targets, &CpuSet::one(2)), 0x04);
        assert_eq!(smp::target_list(&targets, &CpuSet::ALL.without(0)), 0x0E);
        assert_eq!(smp::target_list(&targets[..2], &CpuSet::one(3)), 0, "a CPU not started");
        assert_eq!(smp::target_list(&[0x10, 0x01], &CpuSet::one(0)), 0x10, "the GIC's numbering, not the kernel's");
        assert_eq!(smp::target_list(&targets, &CpuSet::EMPTY), 0);
    }

    #[test]
    fn the_registers_are_the_manuals() {
        use regs::*;
        // EAE, T0SZ 0, the walks' attributes.
        assert_eq!(TTBCR_BOOT, 0x8000_3500);
        // T0SZ 1, T1SZ 1, both halves' walks alike.
        assert_eq!(TTBCR_SPLIT, 0xB501_3501);
        assert_eq!(TTBCR_SPLIT & 7, 1);
        assert_eq!(TTBCR_SPLIT >> 16 & 7, 1);
        // paging.rs's kinds index these MAIR0 bytes.
        assert_eq!(MAIR0 & 0xFF, 0xFF);
        assert_eq!(MAIR0 >> 8 & 0xFF, 0x04);
        assert_eq!(MAIR0 >> 16 & 0xFF, 0x44);
        assert_eq!(SCTLR_SET & SCTLR_CLEAR, 0);
        assert_eq!(SCTLR_SET, 0x1805);
        assert_eq!(mode_name(0x6000_01D3), "supervisor");
        assert_eq!(mode_name(0x10), "user");
    }

    #[test]
    fn the_long_descriptor_status_says_what_happened() {
        use fault::*;
        assert_eq!(kind(0b000101), Kind::Translation(1));
        assert_eq!(kind(0b000111 | WRITE), Kind::Translation(3));
        assert_eq!(kind(0b001011), Kind::AccessFlag(3));
        assert_eq!(kind(0b001110), Kind::Permission(2));
        assert_eq!(kind(0b001111), Kind::Permission(3));
        assert_eq!(kind(0b100001), Kind::Alignment);
        assert_eq!(kind(0b100010), Kind::Debug);
        assert_eq!(kind(0b010000), Kind::External);
        assert_eq!(kind(0b010101), Kind::External);
        assert_eq!(kind(0b011000), Kind::External);
        assert_eq!(kind(0b110000), Kind::Other(0b110000));
        // Bits above the status do not change it.
        assert_eq!(kind(0xFFFF_F000 | 0b000110), Kind::Translation(2));
        assert!(may_fill(Kind::Translation(3)) && may_fill(Kind::Permission(3)));
        assert!(!may_fill(Kind::Alignment) && !may_fill(Kind::AccessFlag(3)) && !may_fill(Kind::External));
        use abi::signal::{SIGBUS, SIGSEGV};
        assert_eq!(signal(Kind::Alignment), Some(SIGBUS));
        assert_eq!(signal(Kind::External), Some(SIGBUS));
        assert_eq!(signal(Kind::Permission(3)), Some(SIGSEGV));
        assert_eq!(signal(Kind::Translation(1)), Some(SIGSEGV));
        assert_eq!(signal(Kind::Debug), None);
    }

    #[test]
    fn the_argument_block_is_six_little_endian_words() {
        assert_eq!(user::ARGUMENTS_SIZE, 48);
        let mut bytes = [0u8; 48];
        for n in 0..6u64 {
            bytes[n as usize * 8..][..8].copy_from_slice(&(0x1111_2222_0000_0000 * (n + 1) + n).to_le_bytes());
        }
        let args = user::arguments(&bytes);
        for n in 0..6u64 {
            assert_eq!(args[n as usize], 0x1111_2222_0000_0000 * (n + 1) + n);
        }
        assert_eq!(user::answer(0xFFFF_FFFF_FFFF_FFF2), (0xFFFF_FFF2, 0xFFFF_FFFF));
        assert_eq!(user::answer(0x1_0000_0002), (2, 1));
    }

    #[test]
    fn a_program_starts_as_if_called_with_two_u64s() {
        assert_eq!(user::entry_registers(0x1111_2222_3333_4444, 5), [0x3333_4444, 0x1111_2222, 5, 0]);
        assert_eq!(user::entry_state(0x40_1000), (0x40_1000, regs::MODE_USER));
        assert_eq!(user::entry_state(0x40_1001), (0x40_1000, regs::MODE_USER | regs::CPSR_T));
        // A handler can set the flags, nothing else.
        let old = regs::MODE_USER | regs::CPSR_T;
        assert_eq!(user::user_cpsr(old, 0xFFFF_FFFF), old | regs::CPSR_USER_FLAGS);
        assert_eq!(user::user_cpsr(old | 0xF000_0000, regs::MODE_SVC | regs::CPSR_I), old);
    }

    #[test]
    fn a_context_holds_the_registers_where_debug_reads_them() {
        let r: [u32; 13] = core::array::from_fn(|n| 0x100 + n as u32);
        let mut context = abi::signal::Context::zeroed();
        context.registers[20] = 77;
        user::registers_to_context(&mut context, &r, 0x7FFF_0000, 0x40_2001, 0x40_1000, 0x6000_0010);
        assert_eq!(context.registers[0], 0x100);
        assert_eq!(context.registers[12], 0x10C);
        assert_eq!((context.registers[13], context.registers[14]), (0x7FFF_0000, 0x40_2001));
        assert_eq!((context.sp, context.pc, context.flags), (0x7FFF_0000, 0x40_1000, 0x6000_0010));
        assert_eq!(context.registers[20], 77, "the slots ARM has no register for are left alone");
        context.registers[3] |= 0xDEAD_0000_0000_0000;
        context.sp = 0x7FFE_0000;
        let (back, sp, lr, pc, cpsr) = user::context_to_registers(&context);
        assert_eq!(back, r);
        assert_eq!((sp, lr, pc, cpsr), (0x7FFE_0000, 0x40_2001, 0x40_1000, 0x6000_0010));
    }
}
