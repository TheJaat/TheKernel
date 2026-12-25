//! RISC-V 64 (K169): the numbers the kernel's RISC-V code is built on -
//! where the image goes, how a page-table entry and `satp` are made,
//! the supervisor registers' bits, what a trap's cause means - as plain
//! values, so that they are tested on the host like the rest of the
//! library (arch/riscv64 is the code that uses them).
//!
//! The names are the privileged manual's.

/// Where the kernel is linked: the top 2 GiB, as on the other CPUs.
pub const KERNEL_WINDOW: u64 = 0xFFFF_FFFF_8000_0000;

/// How far into the window the image starts: 2 MiB. OpenSBI, the
/// firmware that runs below the kernel (in machine mode), keeps the
/// first 2 MiB of memory for itself and puts the kernel after it - at
/// 0x8020_0000 on QEMU's `virt`. The boot tables map the image in
/// 2 MiB pages, the first of them window + 2 MiB.
pub const TEXT_OFFSET: u64 = 0x20_0000;

/// The last GiB of the address space: devices the kernel needs before
/// it has a memory manager (its console), in 2 MiB pages.
pub const DEVICE_WINDOW: u64 = 0xFFFF_FFFF_C000_0000;
/// The size of one of those pages, and how many the GiB has.
pub const BLOCK_SIZE: u64 = 2 << 20;
pub const DEVICE_SLOTS: usize = 512;

/// How much of the image the boot tables map: 32 MiB, sixteen 2 MiB
/// pages. The image is some 6 MiB, `.bss` included; one that outgrows
/// this stops at once rather than run unmapped.
pub const KERNEL_REACH: u64 = 32 << 20;

/// How many low GiBs Sv39's boot root can map to themselves: 256, its
/// lower half (k169-sv39-2). entry.rs maps the image's GiB and the
/// tree's at their own addresses, as root entries of 1 GiB; in Sv39 a
/// GiB n of 256 or more would be entry n all right, but the address
/// n GiB is not canonical there (bit 38 set, the bits above clear), so
/// the next instruction fetched, or the tree's first byte read, faults.
/// So the Sv39 path stops, saying why, past this - not past 510, where
/// the windows' entries begin, as k169-sv39-1 had it. Under Sv48 every
/// GiB below 512 is in the root's entry 0, canonical.
pub const SV39_SELF_MAPPED_GIBS: u64 = 256;

/// `satp`: the root of the page tables, and how to read them.
pub mod satp {
    /// Sv39: three levels, 39-bit addresses - every RV64 hart with an
    /// MMU has it (the manual: Sv48 implies Sv39). Halves of 256 GiB.
    pub const MODE_SV39: u64 = 8 << 60;
    /// Sv48: four levels, 48-bit addresses. Kept where the hart has it
    /// (k169-sv39-1); the layout is Sv39's either way, so under Sv48 the
    /// root's entries 0 and 511 are the only ones used.
    pub const MODE_SV48: u64 = 9 << 60;
    /// The mode field, bits 60-63.
    pub const MODE_MASK: u64 = 0xF << 60;
    /// Where the address-space tag (ASID) goes: bits 44-59.
    pub const ASID_SHIFT: u32 = 44;

    /// The value that makes the table at physical `root` the CPU's, read
    /// in `mode` (MODE_SV39 or MODE_SV48), tagged `asid`.
    pub const fn make(mode: u64, root: u64, asid: u16) -> u64 {
        mode | ((asid as u64) << ASID_SHIFT) | (root >> 12)
    }

    /// `make` in Sv48.
    pub const fn sv48(root: u64, asid: u16) -> u64 {
        make(MODE_SV48, root, asid)
    }
}

/// The paging mode the kernel runs in (k169-sv39-1): Sv48 where the hart
/// has it, else Sv39. Chosen once, at boot, by entry.rs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Sv39,
    Sv48,
}

impl Mode {
    /// `satp`'s mode field for it.
    pub const fn bits(self) -> u64 {
        match self {
            Mode::Sv39 => satp::MODE_SV39,
            Mode::Sv48 => satp::MODE_SV48,
        }
    }

    /// How many levels its tree has.
    pub const fn levels(self) -> u32 {
        match self {
            Mode::Sv39 => 3,
            Mode::Sv48 => 4,
        }
    }

    /// How many bits of address it translates.
    pub const fn va_bits(self) -> u32 {
        match self {
            Mode::Sv39 => 39,
            Mode::Sv48 => 48,
        }
    }

    /// The mode `satp` holds, if it is one of these (Bare, Sv57 or a
    /// reserved value: None).
    pub const fn of_satp(value: u64) -> Option<Mode> {
        match value & satp::MODE_MASK {
            satp::MODE_SV39 => Some(Mode::Sv39),
            satp::MODE_SV48 => Some(Mode::Sv48),
            _ => None,
        }
    }

    /// What a CPU node's `mmu-type` says the kernel can use: the deepest
    /// mode the hart has, cut to Sv48 (the kernel never needs Sv57, which
    /// implies Sv48). Read for the log and as a cross-check only - the
    /// probe decides, since a tree can be wrong or say nothing.
    pub fn from_mmu_type(name: &[u8]) -> Option<Mode> {
        match name {
            b"riscv,sv39" => Some(Mode::Sv39),
            b"riscv,sv48" | b"riscv,sv57" => Some(Mode::Sv48),
            _ => None,
        }
    }

    /// Whether `virt` is canonical in this mode: the bits above the top
    /// one all copies of it.
    pub const fn canonical(self, virt: u64) -> bool {
        let unused = 64 - self.va_bits();
        ((virt as i64) << unused >> unused) as u64 == virt
    }

    /// The probe, as entry.rs makes it in assembly (the privileged
    /// manual's rule, and Linux's `set_satp_mode`): a `satp` write with
    /// a mode the hart lacks changes nothing, so each mode is written in
    /// turn, deepest first, and the first that reads back as written is
    /// the one. `write_and_read(value)` is the hart: it writes `value`
    /// and says what `satp` then holds. None: no mode stuck - the hart
    /// has no MMU the kernel can use.
    pub fn probe(sv48_root: u64, sv39_root: u64, mut write_and_read: impl FnMut(u64) -> u64) -> Option<Mode> {
        [(Mode::Sv48, sv48_root), (Mode::Sv39, sv39_root)].into_iter().find_map(|(mode, root)| {
            let value = satp::make(mode.bits(), root, 0);
            (write_and_read(value) == value).then_some(mode)
        })
    }
}

/// The kernel's half on RISC-V 64 (k169-sv39-1): the compact layout of
/// k169-2's journal, section 3, inside Sv39's top 256 GiB - so it holds
/// under Sv39 and, unchanged, under Sv48 (where it is all in the root's
/// entry 511). The PC's and AArch64's halves start at
/// 0xFFFF_8000_0000_0000, which Sv39 cannot even form.
pub mod half {
    /// The bottom of Sv39's upper half: bit 38 and all above it set.
    pub const START: u64 = 0xFFFF_FFC0_0000_0000;
    /// All physical memory below `DIRECT_MAP_SIZE`, read/write.
    pub const DIRECT_MAP: u64 = START;
    /// 128 GiB: memory above it is not used (boot_riscv64.rs drops it,
    /// saying so). Every board K174 names has a few GiB, from 2 GiB.
    pub const DIRECT_MAP_SIZE: u64 = 128 << 30;
    /// The kernel heap: 32 GiB of room (mm.rs uses up to HEAP_MAX).
    pub const HEAP_START: u64 = DIRECT_MAP + DIRECT_MAP_SIZE;
    pub const HEAP_SIZE: u64 = 32 << 30;
    /// Kernel thread stacks: 32 GiB of room (mm.rs uses 1 GiB).
    pub const STACKS_START: u64 = HEAP_START + HEAP_SIZE;
    pub const STACKS_SIZE: u64 = 32 << 30;
    /// Device registers, up to the kernel's window: about 62 GiB.
    pub const MMIO_START: u64 = STACKS_START + STACKS_SIZE;
    pub const MMIO_SIZE: u64 = super::KERNEL_WINDOW - MMIO_START;
    /// A page nothing else uses, for the paging self-tests (selftest.rs,
    /// and 2 MiB above it arch/riscv64/mmu.rs's): half way into the
    /// heap's room, of which mm.rs uses 256 MiB. (The PC's,
    /// 0xFFFF_D000_0000_0000, is not an Sv39 address.)
    pub const SELFTEST_PAGE: u64 = HEAP_START + HEAP_SIZE / 2;

    /// Where the device tree should be read from for good (k169-sv39-2):
    /// `Ok(None)` where it is (below `DIRECT_MAP_SIZE`, so the direct map
    /// holds it), `Ok(Some(at))` a page-aligned place to copy it to
    /// first, `Err(())` no such place.
    ///
    /// Why: QEMU's `virt` puts the tree at the top of memory (it was at
    /// 0x20_FFE0_0000 with 130 GiB), and the kernel keeps reading it
    /// after the boot tables' low mapping is gone - `Machine` borrows its
    /// strings - through the direct map, which ends at 128 GiB. So a
    /// tree past it is copied down while the low mapping still reaches
    /// both: into `usable` memory inside `reach` (the image's GiB,
    /// entry.rs's), below 128 GiB, clear of everything `occupied` lists
    /// (the reserved ranges and the kernel's image - what mm::init
    /// keeps the frame bitmap off too). `usable` and `occupied` are
    /// functions, as `find_free_space_avoiding` takes them: no heap yet.
    pub fn tree_home<U, R, I>(tree: core::ops::Range<u64>, usable: U, occupied: R, reach: core::ops::Range<u64>) -> Result<Option<u64>, ()>
    where
        U: IntoIterator<Item = core::ops::Range<u64>>,
        R: Fn() -> I,
        I: IntoIterator<Item = core::ops::Range<u64>>,
    {
        use crate::memory::{addr::PAGE_SIZE, layout};
        if tree.end <= DIRECT_MAP_SIZE {
            return Ok(None);
        }
        let below = 0..DIRECT_MAP_SIZE;
        let room = usable.into_iter().filter_map(|range| layout::inside(&range, &reach)).filter_map(|range| layout::inside(&range, &below));
        layout::find_free_space_avoiding(room, occupied, tree.end - tree.start, PAGE_SIZE, DIRECT_MAP_SIZE).map(Some).ok_or(())
    }
}

/// Page-table entries, as the boot tables need them (paging.rs makes
/// all the others).
pub mod pte {
    pub const VALID: u64 = 1 << 0;
    pub const READ: u64 = 1 << 1;
    pub const WRITE: u64 = 1 << 2;
    pub const EXECUTE: u64 = 1 << 3;
    pub const GLOBAL: u64 = 1 << 5;
    pub const ACCESSED: u64 = 1 << 6;
    pub const DIRTY: u64 = 1 << 7;
    /// A page the kernel reads, writes and runs, in every address
    /// space, with A and D set (a CPU may fault rather than set them).
    pub const KERNEL_LEAF: u64 = VALID | READ | WRITE | EXECUTE | GLOBAL | ACCESSED | DIRTY;
    /// The same for a device: never run.
    pub const DEVICE_LEAF: u64 = VALID | READ | WRITE | GLOBAL | ACCESSED | DIRTY;

    /// An entry pointing at `physical` (a table, or a page with `flags`).
    pub const fn entry(physical: u64, flags: u64) -> u64 {
        (physical >> 12) << 10 | flags
    }

    /// Where an entry points.
    pub const fn address(entry: u64) -> u64 {
        ((entry >> 10) & ((1 << 44) - 1)) << 12
    }
}

/// The index of `virt` in the table of each level: 0 the last (bits
/// 20-12), 2 Sv39's root (bits 38-30), 3 Sv48's (bits 47-39). The same
/// in both modes below the root, so one walk serves both, from
/// `Mode::levels() - 1` down.
pub const fn index(virt: u64, level: u32) -> usize {
    ((virt >> (12 + 9 * level)) & 0x1FF) as usize
}

/// `sstatus` bits.
pub mod sstatus {
    /// Supervisor interrupts on.
    pub const SIE: u64 = 1 << 1;
    /// What SIE was before the trap; `sret` puts it back.
    pub const SPIE: u64 = 1 << 5;
    /// The trap came from supervisor mode (else from a program).
    pub const SPP: u64 = 1 << 8;
    /// The floating-point state: 0 off, so a program's first FP
    /// instruction traps.
    pub const FS: u64 = 3 << 13;
    /// The kernel may touch user pages ("supervisor user memory").
    /// Off: the RISC-V form of PAN and SMAP.
    pub const SUM: u64 = 1 << 18;
}

/// `sie` and `sip`: which interrupts are let in, and which are waiting.
pub mod interrupt {
    /// A software interrupt: another CPU's poke.
    pub const SOFTWARE: u64 = 1 << 1;
    /// The timer.
    pub const TIMER: u64 = 1 << 5;
    /// A device, through the PLIC.
    pub const EXTERNAL: u64 = 1 << 9;
}

/// What `scause` says.
pub mod cause {
    /// Set for an interrupt; clear for an exception.
    pub const INTERRUPT: u64 = 1 << 63;
    pub const SOFTWARE: u64 = 1;
    pub const TIMER: u64 = 5;
    pub const EXTERNAL: u64 = 9;

    pub const INSTRUCTION_MISALIGNED: u64 = 0;
    pub const INSTRUCTION_ACCESS: u64 = 1;
    pub const ILLEGAL_INSTRUCTION: u64 = 2;
    pub const BREAKPOINT: u64 = 3;
    pub const LOAD_MISALIGNED: u64 = 4;
    pub const LOAD_ACCESS: u64 = 5;
    pub const STORE_MISALIGNED: u64 = 6;
    pub const STORE_ACCESS: u64 = 7;
    pub const USER_CALL: u64 = 8;
    pub const SUPERVISOR_CALL: u64 = 9;
    pub const INSTRUCTION_PAGE_FAULT: u64 = 12;
    pub const LOAD_PAGE_FAULT: u64 = 13;
    pub const STORE_PAGE_FAULT: u64 = 15;

    /// What a cause is called, for a fault report.
    pub fn name(scause: u64) -> &'static str {
        if scause & INTERRUPT != 0 {
            return match scause & !INTERRUPT {
                SOFTWARE => "software interrupt",
                TIMER => "timer interrupt",
                EXTERNAL => "external interrupt",
                _ => "unknown interrupt",
            };
        }
        match scause {
            INSTRUCTION_MISALIGNED => "instruction address misaligned",
            INSTRUCTION_ACCESS => "instruction access fault",
            ILLEGAL_INSTRUCTION => "illegal instruction",
            BREAKPOINT => "breakpoint",
            LOAD_MISALIGNED => "load address misaligned",
            LOAD_ACCESS => "load access fault",
            STORE_MISALIGNED => "store address misaligned",
            STORE_ACCESS => "store access fault",
            USER_CALL => "system call from a program",
            SUPERVISOR_CALL => "environment call from the kernel",
            INSTRUCTION_PAGE_FAULT => "instruction page fault",
            LOAD_PAGE_FAULT => "load page fault",
            STORE_PAGE_FAULT => "store page fault",
            _ => "unknown exception",
        }
    }

    /// The signal a program's exception means (POSIX's choices, as
    /// Linux makes them on RISC-V): a bad instruction SIGILL, a
    /// breakpoint SIGTRAP, a misaligned access SIGBUS, an access or
    /// page fault SIGSEGV; anything else SIGILL.
    pub fn signal(scause: u64) -> u64 {
        use abi::signal::{SIGBUS, SIGILL, SIGSEGV, SIGTRAP};
        match scause {
            ILLEGAL_INSTRUCTION => SIGILL,
            BREAKPOINT => SIGTRAP,
            INSTRUCTION_MISALIGNED | LOAD_MISALIGNED | STORE_MISALIGNED => SIGBUS,
            INSTRUCTION_ACCESS | LOAD_ACCESS | STORE_ACCESS | INSTRUCTION_PAGE_FAULT | LOAD_PAGE_FAULT | STORE_PAGE_FAULT => SIGSEGV,
            _ => SIGILL,
        }
    }

    /// Whether a cause is a page fault, and if so whether a write.
    pub fn page_fault(scause: u64) -> Option<bool> {
        match scause {
            INSTRUCTION_PAGE_FAULT | LOAD_PAGE_FAULT => Some(false),
            STORE_PAGE_FAULT => Some(true),
            _ => None,
        }
    }
}

/// The length of the instruction whose first two bytes are `low`: 2 if
/// it is a compressed one (its low two bits not both set), else 4. For
/// stepping over an `ebreak`, which may be either.
pub const fn instruction_length(low: u16) -> u64 {
    if low & 0b11 == 0b11 {
        4
    } else {
        2
    }
}

pub mod aia;
pub mod asid;
pub mod cbom;
pub mod fp;
pub mod harts;
pub mod spurious;

/// The SBI - the firmware's interface, called with `ecall`: an
/// extension number in a7, a function in a6.
pub mod sbi {
    /// The console, one byte at a time (legacy extension 1): for when
    /// the tree describes no serial port the kernel knows.
    pub const LEGACY_PUTCHAR: u64 = 0x01;
    /// The debug console ("DBCN", SBI 2.0): a whole string in one call -
    /// its length, then its physical address (low, high). entry.rs's
    /// word when the hart has no MMU it can use (k169-sv39-1).
    pub const DEBUG_CONSOLE: u64 = 0x4442_434E;
    pub const DEBUG_CONSOLE_WRITE: u64 = 0;
    /// The timer ("TIME"): set the next interrupt.
    pub const TIMER: u64 = 0x5449_4D45;
    /// Inter-processor interrupts ("sPI").
    pub const IPI: u64 = 0x0073_5049;
    /// Harts: starting the others ("HSM").
    pub const HSM: u64 = 0x0048_534D;
    pub const HSM_HART_START: u64 = 0;
    pub const HSM_HART_GET_STATUS: u64 = 2;
    /// Fences done on other harts for the kernel ("RFNC"): `fence.i`,
    /// and `sfence.vma` for a range. The call returns once each named
    /// hart has done it.
    pub const RFENCE: u64 = 0x5246_4E43;
    pub const RFENCE_FENCE_I: u64 = 0;
    pub const RFENCE_SFENCE_VMA: u64 = 1;
    /// `sfence.vma` for a range under one ASID (rv-asid-1): the SBI
    /// specification's `sbi_remote_sfence_vma_asid`, function 2.
    pub const RFENCE_SFENCE_VMA_ASID: u64 = 2;
    /// Resetting or switching off the system ("SRST").
    pub const RESET: u64 = 0x5352_5354;
    /// The base extension: what the firmware has.
    pub const BASE: u64 = 0x10;
    pub const BASE_PROBE: u64 = 3;
    pub const BASE_IMPLEMENTATION: u64 = 1;
    pub const BASE_VERSION: u64 = 0;

    /// SRST's kinds and reasons.
    pub const RESET_SHUTDOWN: u64 = 0;
    pub const RESET_COLD: u64 = 1;

    /// Who wrote the firmware (BASE_IMPLEMENTATION's answer).
    pub fn implementation(id: u64) -> &'static str {
        match id {
            0 => "Berkeley Boot Loader",
            1 => "OpenSBI",
            2 => "Xvisor",
            3 => "KVM",
            4 => "RustSBI",
            5 => "Diosix",
            6 => "Coffer",
            _ => "an unknown firmware",
        }
    }
}

/// SiFive's test device (QEMU `virt`): one register; these values in
/// it switch the machine off, or reset it.
pub mod test_device {
    pub const PASS: u32 = 0x5555;
    pub const RESET: u32 = 0x7777;
}

/// The PLIC's registers, as offsets from its base: a priority per line,
/// a pending bit per line, an enable bit per line per context, and per
/// context a threshold and the claim register.
pub mod plic {
    pub const fn priority(line: u32) -> u64 {
        4 * line as u64
    }
    pub const fn enable(context: u32, line: u32) -> u64 {
        0x2000 + 0x80 * context as u64 + 4 * (line / 32) as u64
    }
    pub const fn threshold(context: u32) -> u64 {
        0x20_0000 + 0x1000 * context as u64
    }
    pub const fn claim(context: u32) -> u64 {
        threshold(context) + 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_fits() {
        // The window, its 2 MiB pages from TEXT_OFFSET on, and the
        // device window are in one table of the top GiBs: entries 510
        // and 511 of the high GiB table.
        assert_eq!(index(KERNEL_WINDOW, 3), 511);
        assert_eq!(index(KERNEL_WINDOW, 2), 510);
        assert_eq!(index(DEVICE_WINDOW, 2), 511);
        assert_eq!(index(KERNEL_WINDOW + TEXT_OFFSET, 1), 1);
        assert!(TEXT_OFFSET + KERNEL_REACH <= 1 << 30);
        assert_eq!(DEVICE_SLOTS as u64 * BLOCK_SIZE, 1 << 30);
    }

    #[test]
    fn the_windows_are_entries_510_and_511_of_sv39s_root() {
        // entry.rs makes the Sv39 root from boot_gib_low with these two
        // entries copied from boot_gib_high: the same tables, one level up.
        assert_eq!(index(KERNEL_WINDOW, 2), 510);
        assert_eq!(index(DEVICE_WINDOW, 2), 511);
        assert!(Mode::Sv39.canonical(KERNEL_WINDOW) && Mode::Sv39.canonical(DEVICE_WINDOW));
        // A low GiB n mapped to itself is its own entry n in the same
        // table - but only below SV39_SELF_MAPPED_GIBS is that address
        // canonical (sv39_maps_only_its_lower_half_to_itself).
        assert_eq!(index(255 << 30, 2), 255);
    }

    #[test]
    fn sv39_maps_only_its_lower_half_to_itself() {
        // k169-sv39-2: entry.rs's Sv39 path stops for an image or a tree
        // at SV39_SELF_MAPPED_GIBS or above. Every GiB below it is a
        // canonical Sv39 address, first byte and last, and its own root
        // entry; the next one is not canonical, though still below 510.
        const GIB: u64 = 1 << 30;
        for n in 0..SV39_SELF_MAPPED_GIBS {
            let (first, last) = (n * GIB, n * GIB + GIB - 1);
            assert!(Mode::Sv39.canonical(first) && Mode::Sv39.canonical(last), "GiB {n}");
            assert_eq!(index(first, 2), n as usize);
        }
        assert!(!Mode::Sv39.canonical(SV39_SELF_MAPPED_GIBS * GIB), "GiB 256 is not an Sv39 address");
        assert!(!Mode::Sv39.canonical(509 * GIB), "k169-sv39-1's limit of 510 let GiB 509 through");
        // And it stays below the windows' entries, which the Sv39 root
        // takes from boot_gib_high.
        assert!(SV39_SELF_MAPPED_GIBS <= index(KERNEL_WINDOW, 2) as u64);
        // Under Sv48 the low mapping is the root's entry 0: all 512 GiBs.
        assert!(Mode::Sv48.canonical(511 * GIB + GIB - 1) && index(511 * GIB, 3) == 0);
    }

    #[test]
    fn a_tree_past_the_direct_map_finds_a_home_below_it() {
        // k169-sv39-2: QEMU's `virt` with 130 GiB put the tree at
        // 0x20_FFE0_0000; the kernel stopped at "the device tree ... is
        // past the 128 GiB the direct map holds". Now it is copied down.
        use half::{tree_home, DIRECT_MAP_SIZE};
        const GIB: u64 = 1 << 30;
        let reach = 2 * GIB..3 * GIB; // the image's GiB: loaded at 0x8020_0000
        let usable = || [0x8000_0000..DIRECT_MAP_SIZE];
        let firmware = 0x8000_0000..0x8006_0000; // OpenSBI, reserved
        let kernel = 0x8020_0000..0x80E0_0000;
        let occupied = || [firmware.clone(), kernel.clone()];
        let tree = 0x20_FFE0_0000..0x20_FFE0_2454; // 9300 bytes

        // Below the direct map's end: stays, wherever it is.
        assert_eq!(tree_home(0x9FE0_0000..0x9FE0_2454, usable(), occupied, reach.clone()), Ok(None));
        assert_eq!(tree_home(DIRECT_MAP_SIZE - 0x2454..DIRECT_MAP_SIZE, usable(), occupied, reach.clone()), Ok(None));
        // Past it: the first free page in the image's GiB, clear of the
        // firmware and of the kernel.
        assert_eq!(tree_home(tree.clone(), usable(), occupied, reach.clone()), Ok(Some(0x8006_0000)));
        // One byte over the end is enough to move it.
        assert!(matches!(tree_home(DIRECT_MAP_SIZE - 0x2454..DIRECT_MAP_SIZE + 1, usable(), occupied, reach.clone()), Ok(Some(_))));
        // A gap too small for it is skipped: after the kernel, then.
        let crowded = || [0x8000_0000..0x801F_E000, kernel.clone()];
        let small = 0x20_FFE0_0000..0x20_FFE0_3000; // three pages; two free before the kernel
        let at = tree_home(small.clone(), usable(), crowded, reach.clone()).unwrap().unwrap();
        assert_eq!(at, kernel.end);
        // Never into memory the direct map does not hold, nor outside
        // the low mapping: a GiB with no usable memory gives no home.
        assert_eq!(tree_home(tree.clone(), [DIRECT_MAP_SIZE..DIRECT_MAP_SIZE + GIB], occupied, DIRECT_MAP_SIZE..DIRECT_MAP_SIZE + GIB), Err(()));
        assert_eq!(tree_home(tree.clone(), [4 * GIB..5 * GIB], occupied, reach.clone()), Err(()));
        // Whatever it picks is usable, in reach, page-aligned, and clear
        // of everything occupied.
        for gaps in [&[0x8000_0000..0x8006_0000][..], &[0x8000_0000..0x8006_0000, 0x8006_1000..0x8008_0000], &[0x8000_0000..0x80FF_F000]] {
            let occupied = || gaps.iter().cloned().chain([kernel.clone()]);
            let at = tree_home(tree.clone(), usable(), occupied, reach.clone()).unwrap().unwrap();
            let home = at..at + (tree.end - tree.start);
            assert!(at % 4096 == 0 && reach.start <= home.start && home.end <= reach.end, "{home:x?}");
            assert!(occupied().into_iter().all(|o| home.end <= o.start || o.end <= home.start), "{home:x?} over {gaps:x?}");
        }
    }

    #[test]
    fn the_kernel_half_fits_sv39_and_sv48() {
        use half::*;
        let regions = [
            (DIRECT_MAP, DIRECT_MAP_SIZE),
            (HEAP_START, HEAP_SIZE),
            (STACKS_START, STACKS_SIZE),
            (MMIO_START, MMIO_SIZE),
            (KERNEL_WINDOW, 1 << 30),
            (DEVICE_WINDOW, 1 << 30),
        ];
        let mut end = START;
        for (start, size) in regions {
            assert!(start >= end, "{start:#x} overlaps the region below it");
            assert!(size > 0 && start % (1 << 30) == 0, "{start:#x}: whole GiBs");
            let last = start + (size - 1);
            for mode in [Mode::Sv39, Mode::Sv48] {
                assert!(mode.canonical(start) && mode.canonical(last), "{start:#x} in {mode:?}");
            }
            // Under Sv48 the whole half is the root's last entry.
            assert_eq!((index(start, 3), index(last, 3)), (511, 511));
            end = start.wrapping_add(size);
        }
        assert_eq!(end, 0, "the regions reach the top of the address space");
        // The journal's numbers (k169-2, section 3).
        assert_eq!((HEAP_START, STACKS_START, MMIO_START), (0xFFFF_FFE0_0000_0000, 0xFFFF_FFE8_0000_0000, 0xFFFF_FFF0_0000_0000));
        // The self-tests' pages: in the heap's room, far past its 256 MiB.
        assert!(SELFTEST_PAGE - HEAP_START >= 1 << 30 && SELFTEST_PAGE + (4 << 20) < STACKS_START);
        // The PC's half is not canonical in Sv39: why RISC-V has its own.
        assert!(!Mode::Sv39.canonical(0xFFFF_8000_0000_0000));
    }

    #[test]
    fn the_probe_takes_the_deepest_mode_that_sticks() {
        // A hart is a set of modes; a write of one it lacks is ignored
        // (satp keeps its 0), one it has is kept.
        let hart = |has: &'static [u64]| {
            move |value: u64| if has.contains(&(value & satp::MODE_MASK)) { value } else { 0 }
        };
        let (r48, r39) = (0x8040_0000, 0x8040_1000);
        assert_eq!(Mode::probe(r48, r39, hart(&[satp::MODE_SV39, satp::MODE_SV48])), Some(Mode::Sv48), "QEMU's default rv64");
        assert_eq!(Mode::probe(r48, r39, hart(&[satp::MODE_SV39])), Some(Mode::Sv39), "a U74, a C906: sv48=false");
        assert_eq!(Mode::probe(r48, r39, hart(&[])), None, "no MMU: say so and stop");
        // The Sv39 write carries the Sv39 root, not the Sv48 one.
        let mut written = Vec::new();
        Mode::probe(r48, r39, |value| {
            written.push(value);
            0
        });
        assert_eq!(written, [satp::make(satp::MODE_SV48, r48, 0), satp::make(satp::MODE_SV39, r39, 0)]);
        // A hart that keeps something else (a WARL field changed) is not
        // taken for one that has the mode.
        assert_eq!(Mode::probe(r48, r39, |value| value ^ 1), None);
    }

    #[test]
    fn modes_and_the_trees_word_for_them() {
        assert_eq!(Mode::of_satp(satp::make(satp::MODE_SV39, 0x8000_0000, 7)), Some(Mode::Sv39));
        assert_eq!(Mode::of_satp(satp::sv48(0x8000_0000, 0)), Some(Mode::Sv48));
        assert_eq!(Mode::of_satp(0), None, "Bare: the MMU off");
        assert_eq!(Mode::of_satp(10 << 60), None, "Sv57: never written");
        assert_eq!(Mode::from_mmu_type(b"riscv,sv39"), Some(Mode::Sv39));
        assert_eq!(Mode::from_mmu_type(b"riscv,sv57"), Some(Mode::Sv48));
        assert_eq!(Mode::from_mmu_type(b"riscv,none"), None);
        assert_eq!((Mode::Sv39.levels(), Mode::Sv48.levels()), (3, 4));
        assert!(Mode::Sv48.canonical(0xFFFF_8000_0000_0000) && !Mode::Sv48.canonical(0x0000_8000_0000_0000));
        assert!(Mode::Sv39.canonical(0x3F_FFFF_F000) && !Mode::Sv39.canonical(0x40_0000_0000));
        // The ABI's RISC-V half is Sv39's lower half exactly.
        assert_eq!(abi::user_space::SV39.end, 1 << (Mode::Sv39.va_bits() - 1));
    }

    #[test]
    fn entries_and_satp() {
        let entry = pte::entry(0x8020_0000, pte::KERNEL_LEAF);
        assert_eq!(entry, 0x2008_0000 | 0xEF);
        assert_eq!(pte::address(entry), 0x8020_0000);
        assert_eq!(satp::sv48(0x8040_1000, 0), 9 << 60 | 0x80401);
        assert_eq!(satp::sv48(0, 3) >> satp::ASID_SHIFT & 0xFFFF, 3);
        assert_eq!(satp::make(satp::MODE_SV39, 0x8040_1000, 0), 8 << 60 | 0x80401);
    }

    #[test]
    fn causes() {
        assert_eq!(cause::name(cause::BREAKPOINT), "breakpoint");
        assert_eq!(cause::name(cause::INTERRUPT | cause::TIMER), "timer interrupt");
        assert_eq!(cause::page_fault(cause::STORE_PAGE_FAULT), Some(true));
        assert_eq!(cause::page_fault(cause::ILLEGAL_INSTRUCTION), None);
        assert_eq!(cause::signal(cause::ILLEGAL_INSTRUCTION), abi::signal::SIGILL);
        assert_eq!(cause::signal(cause::STORE_PAGE_FAULT), abi::signal::SIGSEGV);
        assert_eq!(cause::signal(cause::LOAD_ACCESS), abi::signal::SIGSEGV);
        assert_eq!(cause::signal(cause::LOAD_MISALIGNED), abi::signal::SIGBUS);
        assert_eq!(cause::signal(cause::BREAKPOINT), abi::signal::SIGTRAP);
        assert_eq!(instruction_length(0x9002), 2); // c.ebreak
        assert_eq!(instruction_length(0x0073), 4); // ebreak's low half
    }

    #[test]
    fn plic_registers() {
        // Context 1 is hart 0's supervisor context on QEMU's virt.
        assert_eq!(plic::enable(1, 10), 0x2080);
        assert_eq!(plic::threshold(1), 0x20_1000);
        assert_eq!(plic::claim(1), 0x20_1004);
        assert_eq!(plic::priority(10), 40);
    }
}
