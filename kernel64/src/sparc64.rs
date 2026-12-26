//! SPARC64 (K173): the numbers the kernel's SPARC code is built on -
//! where the image is, the trap table's shape, the MMU's translation
//! table entries (TTEs) and what a page-table leaf becomes, which window
//! a TLB miss is answered from, the tick timer's compare value, what
//! OpenBIOS says about memory - as plain values, tested on the host like
//! the rest of the library (arch/sparc64 is the code that uses them).
//!
//! The machine is QEMU's `sun4u` (an UltraSPARC-IIi, "Spitfire"'s MMU)
//! with OpenBIOS as its firmware. The names are the UltraSPARC-IIi
//! User's Manual's and SPARC V9's.
//!
//! # The address space
//!
//! The sun4u MMU has no page-table walker: every TLB miss traps, and the
//! kernel's handler (arch/sparc64/traps.rs) writes the TLB itself. So,
//! as on MIPS, part of the address space is answered without tables:
//!
//! ```text
//!   0x0000_0000_0000_0000  programs (a process's tree); before the
//!                          kernel's tables the first 2 GiB physical (the
//!                          boot identity window, `Window::Identity`)
//!   0x0000_0000_8000_0000  the image's window, in context 0 only: the
//!                          first 2 GiB physical, 4 MiB TTEs made by the
//!                          miss handler
//!   0xFFFF_8000_0000_0000  the direct map: physical memory, 4 MiB TTEs
//!                          made by the miss handler (no tables)
//!   0xFFFF_C000_0000_0000  heap, thread stacks, devices: the kernel's
//!                          tree, as on the other 64-bit CPUs (memory::
//!                          windows::W64)
//! ```
//!
//! The image is where OpenBIOS put it, physical 0x404000 (QEMU's
//! KERNEL_LOAD_ADDR), and is linked at the window's address for it -
//! below 4 GiB, not in the top 2 GiB as on the other CPUs: Rust's SPARC
//! code reaches a symbol with `sethi %hi` and `or %lo` (32 bits), or in
//! its "large" model with an R_SPARC_HI22 for the low word that the
//! linker refuses above 4 GiB. So the image is in the low half, in the
//! kernel's own context (0), where a program's context never sees it:
//! its TTEs are not global. The kernel's half (the direct map and its
//! tree) is global: it matches whatever the context register says, and
//! only privileged code may touch it (P). A program's TTEs are its
//! context's.
//!
//! Real UltraSPARC I-III cores translate 44 bits, with a hole in the
//! middle (the "VA hole"); QEMU translates all 64. The layout above
//! (and abi's user layout, up to 2^47) needs 48 - as UltraSPARC T1 and
//! later have. On a 44-bit core the user layout would have to change
//! (K173's journal says so).

/// Where the image's window starts: at 2 GiB, in context 0 (see above).
pub const KERNEL_WINDOW: u64 = 0x8000_0000;

/// How much of physical memory the image's window shows: 2 GiB, up to 4
/// GiB, the most a 32-bit symbol reaches.
pub const KERNEL_WINDOW_SIZE: u64 = 2 << 30;

/// Where the image is in physical memory (QEMU's `-kernel` for sun4u
/// loads a raw image at 0x404000, OpenBIOS maps it at 0x40004000 and
/// jumps there with the client interface's address in %o4).
pub const LOAD_ADDRESS: u64 = 0x40_4000;

/// Where OpenBIOS runs the image: its virtual address for LOAD_ADDRESS.
pub const FIRMWARE_ENTRY: u64 = 0x4000_4000;

/// The direct map (W64's): physical memory at this offset.
pub const DIRECT_MAP: u64 = 0xFFFF_8000_0000_0000;

/// How much the direct map reaches: up to the heap's window.
pub const DIRECT_MAP_SIZE: u64 = 0xFFFF_C000_0000_0000 - DIRECT_MAP;

/// What the boot identity window reaches (before the kernel's tables):
/// up to the image's window.
pub const IDENTITY_SIZE: u64 = KERNEL_WINDOW;

/// The size of the TTEs the miss handler makes for its windows: 4 MiB.
pub const WINDOW_PAGE: u64 = 4 << 20;

/// The 16550 on the PCI bus's ISA bridge (QEMU's sun4u: the EBus at
/// physical 0x1FE_0200_0000, COM1's 0x3F8 in it), reached by a load or
/// store with ASI_PHYS_BYPASS_EC_WITH_EBIT - physical, uncached, no TLB.
pub const UART: u64 = 0x1FE_0200_03F8;

/// The address space identifiers the kernel uses.
pub mod asi {
    /// Physical memory, cacheable: the miss handler's table reads.
    pub const PHYS_USE_EC: u8 = 0x14;
    /// Physical, uncached, side effects: device registers.
    pub const PHYS_BYPASS_EC_E: u8 = 0x15;
    /// As if from user mode, in the secondary context (k173-5): where a
    /// program's register windows are spilled and filled - privilege
    /// checked as the program's own access would be.
    pub const AS_IF_USER_SECONDARY: u8 = 0x11;
    /// A program's default ASI (TSTATE's ASI on its way in): the
    /// primary context, no-fault loads allowed, as Linux gives.
    pub const PRIMARY_NO_FAULT: u8 = 0x82;
    /// The instruction MMU's registers; its TLB's data-in, data access
    /// and tag read; its demap.
    pub const IMMU: u8 = 0x50;
    pub const ITLB_DATA_IN: u8 = 0x54;
    pub const ITLB_DATA_ACCESS: u8 = 0x55;
    pub const ITLB_TAG_READ: u8 = 0x56;
    pub const IMMU_DEMAP: u8 = 0x57;
    /// The data MMU's.
    pub const DMMU: u8 = 0x58;
    pub const DTLB_DATA_IN: u8 = 0x5C;
    pub const DTLB_DATA_ACCESS: u8 = 0x5D;
    pub const DTLB_TAG_READ: u8 = 0x5E;
    pub const DMMU_DEMAP: u8 = 0x5F;
}

/// Registers in the MMUs' ASIs (by their virtual address there).
pub mod mmu_register {
    /// The context a program's accesses use at TL 0 (DMMU).
    pub const PRIMARY_CONTEXT: u64 = 0x08;
    pub const SECONDARY_CONTEXT: u64 = 0x10;
    /// The fault status and address registers (DMMU).
    pub const SFSR: u64 = 0x18;
    pub const SFAR: u64 = 0x20;
    /// The tag access register: the missing address and its context.
    pub const TAG_ACCESS: u64 = 0x30;
}

/// The TLBs' sizes on the UltraSPARC-IIi: 64 entries each.
pub const TLB_ENTRIES: u64 = 64;

/// PSTATE's bits.
pub mod pstate {
    /// Alternate globals (a trap's).
    pub const AG: u64 = 1 << 0;
    /// Interrupts enabled.
    pub const IE: u64 = 1 << 1;
    /// Privileged mode.
    pub const PRIV: u64 = 1 << 2;
    /// 32-bit address masking: never.
    pub const AM: u64 = 1 << 3;
    /// The FPU enabled.
    pub const PEF: u64 = 1 << 4;
    /// The MMU globals (a TLB miss's), and the interrupt globals.
    pub const MG: u64 = 1 << 10;
    pub const IG: u64 = 1 << 11;
    /// How the kernel runs: privileged, the FPU on (the kernel's code is
    /// not soft-float - Rust's SPARC64 target has the FPU), the normal
    /// globals, interrupts as asked.
    pub const KERNEL: u64 = PRIV | PEF;
}

/// TSTATE's fields: the CCR, ASI, PSTATE and CWP the trap saved.
pub mod tstate {
    pub const CWP_MASK: u64 = 0x1F;
    pub const PSTATE_SHIFT: u32 = 8;
    pub const ASI_SHIFT: u32 = 24;
    pub const CCR_SHIFT: u32 = 32;

    /// The PSTATE a trap came from.
    pub const fn pstate(tstate: u64) -> u64 {
        (tstate >> PSTATE_SHIFT) & 0xFFF
    }

    /// Whether the trap came from the kernel (PSTATE.PRIV).
    pub const fn from_kernel(tstate: u64) -> bool {
        pstate(tstate) & super::pstate::PRIV != 0
    }

    /// TSTATE with its CWP field changed to `cwp`: what `retry` loads,
    /// once the window the trap came from is current again - the same
    /// registers, but perhaps not the same window number, if the thread
    /// was switched away meanwhile (arch/sparc64/traps.rs).
    pub const fn with_cwp(tstate: u64, cwp: u64) -> u64 {
        (tstate & !CWP_MASK) | (cwp & CWP_MASK)
    }

    /// PSTATE.PRIV as TSTATE holds it, for the assembly's test.
    pub const PRIV: u64 = super::pstate::PRIV << PSTATE_SHIFT;
    /// PSTATE.PEF as TSTATE holds it.
    pub const PEF: u64 = super::pstate::PEF << PSTATE_SHIFT;
    /// The condition codes (CCR), as TSTATE holds them.
    pub const CCR_MASK: u64 = 0xFF << CCR_SHIFT;

    /// What a program starts with (k173-5): user mode, interrupts on,
    /// the FPU as `fpu` says (off until its first use), its default ASI
    /// (primary, no-fault), no condition codes; CWP is the entry's.
    pub const fn for_program(fpu: bool) -> u64 {
        ((super::asi::PRIMARY_NO_FAULT as u64) << ASI_SHIFT) | (super::pstate::IE << PSTATE_SHIFT) | if fpu { PEF } else { 0 }
    }

    /// TSTATE with the FPU on or off for the way back to a program.
    pub const fn with_fpu(tstate: u64, fpu: bool) -> u64 {
        if fpu {
            tstate | PEF
        } else {
            tstate & !PEF
        }
    }

    /// The condition codes a program may set (a signal handler's return):
    /// CCR only; the rest of TSTATE stays the kernel's.
    pub const fn with_ccr(tstate: u64, ccr: u64) -> u64 {
        (tstate & !CCR_MASK) | ((ccr & 0xFF) << CCR_SHIFT)
    }

    pub const fn ccr(tstate: u64) -> u64 {
        (tstate & CCR_MASK) >> CCR_SHIFT
    }
}

/// WSTATE (k173-5): which spill and fill traps the windows take. Its
/// low three bits ("normal") are for the running mode's own windows,
/// the next three ("other") for a program's windows while the kernel
/// runs (%otherwin).
pub mod wstate {
    /// The kernel's windows: spill_0_normal and fill_0_normal, to and
    /// from the kernel's stacks.
    pub const KERNEL_WINDOWS: u64 = 0;
    /// A program's: spill_1 and fill_1, to and from its stack through
    /// the secondary context, as if from user mode.
    pub const PROGRAM_WINDOWS: u64 = 1;
    /// In the kernel: its windows normal, a program's other.
    pub const KERNEL: u64 = KERNEL_WINDOWS | PROGRAM_WINDOWS << 3;
    /// In a program: its windows normal (other is never used there).
    pub const PROGRAM: u64 = PROGRAM_WINDOWS | PROGRAM_WINDOWS << 3;
}

/// The window buffer (k173-5): where a program's register windows go
/// when the kernel needs the CPU's windows while it runs for the program
/// (spill_1_other, and the trap entry's own spill when no window is
/// free). The kernel's spill cannot write the program's stack itself: a
/// fault there, with the trap levels nested, has no way back. So each
/// window is kept here, with the stack pointer it belongs at, and
/// written to the program's stack by ordinary code before the return to
/// the program (arch/sparc64/traps.rs), where a fault is a page to fill
/// or a program to stop. At the top of the thread's kernel stack:
/// a count, then the windows in the order they were spilled.
pub mod windows {
    /// The most windows held: a program has at most NWINDOWS - 1 in the
    /// CPU when it traps (8 windows on the UltraSPARC-IIi).
    pub const SLOTS: u64 = 8;
    /// A window: %l0-%l7, %i0-%i7, then its %sp.
    pub const WORDS: u64 = 17;
    pub const SLOT: u64 = WORDS * 8;
    /// The stack pointer's place in a slot.
    pub const SP: u64 = 16 * 8;
    /// The buffer's size, below the kernel stack's top: the count and
    /// the slots, rounded up to 64.
    pub const SIZE: u64 = (8 + SLOTS * SLOT).div_ceil(64) * 64;

    /// Where slot `n` starts in the buffer.
    pub const fn slot(n: u64) -> u64 {
        8 + n * SLOT
    }
}

/// sun4u's device interrupts (k173-5): the PCI host bridge (QEMU's
/// "sabre", Sun's Sabre/Psycho) turns each device's line - an
/// interrupt number (INO) - into an interrupt vector sent to the CPU
/// (trap 0x60), as its mapping register for that INO says: valid
/// (bit 31) and to which CPU. The vector's first data word is the
/// interrupt number (IGN << 6 | INO). One line is in service at a time:
/// the bridge sends no other until the line's clear register is written
/// (or its mapping made invalid). The INOs below 0x20 are the PCI slots'
/// (four each), from 0x20 the on-board devices' (OBIO): QEMU wires the
/// EBus's ISA lines to them - the 16550's (ISA 4) to 0x2B.
pub mod sabre {
    /// The bridge's registers, physical.
    pub const REGISTERS: u64 = 0x1FE_0000_0000;
    /// A mapping register's valid bit (in its low 32 bits).
    pub const VALID: u32 = 1 << 31;
    /// The 16550's line, as QEMU's sun4u wires it (OBIO_SER_IRQ).
    pub const SERIAL: u32 = 0x2B;
    /// The on-board lines QEMU's bridge has mapping registers for.
    pub const OBIO_FIRST: u32 = 0x20;
    pub const OBIO_END: u32 = 0x30;
    /// The PCI slots' lines: eight mapping registers of four lines each.
    pub const PCI_END: u32 = 0x20;

    /// Whether `ino` is a line the kernel drives through a mapping
    /// register.
    pub const fn is_line(ino: u32) -> bool {
        ino < PCI_END || (ino >= OBIO_FIRST && ino < OBIO_END)
    }

    /// The offset of `ino`'s mapping register from REGISTERS: one per
    /// PCI slot (its four lines share it) from 0xC00, one per on-board
    /// line from 0x1000.
    pub const fn mapping(ino: u32) -> Option<u64> {
        if ino < PCI_END {
            Some(0xC00 + 8 * (ino as u64 >> 2))
        } else if ino >= OBIO_FIRST && ino < OBIO_END {
            Some(0x1000 + 8 * (ino - OBIO_FIRST) as u64)
        } else {
            None
        }
    }

    /// The offset of `ino`'s clear register: one per line, from 0x1400
    /// for the PCI slots' lines, from 0x1800 for the on-board ones.
    pub const fn clear(ino: u32) -> Option<u64> {
        if ino < PCI_END {
            Some(0x1400 + 8 * ino as u64)
        } else if ino >= OBIO_FIRST && ino < OBIO_END {
            Some(0x1800 + 8 * (ino - OBIO_FIRST) as u64)
        } else {
            None
        }
    }

    /// The register's low 32 bits are what the bridge acts on: written as
    /// a 32-bit store four bytes in (big-endian).
    pub const LOW_WORD: u64 = 4;

    /// A mapping register's value: valid or not, to CPU 0 (the target
    /// ID, bits 30-26, 0).
    pub const fn mapping_value(on: bool) -> u32 {
        if on {
            VALID
        } else {
            0
        }
    }

    /// The INO in an interrupt vector's first data word.
    pub const fn ino_of(data: u64) -> u32 {
        (data & 0x3F) as u32
    }

    /// The ASIs and addresses of the CPU's incoming vector: its status
    /// (busy, bit 5), cleared by writing 0; its three data words.
    pub const ASI_RECEIVE: u8 = 0x49;
    pub const ASI_DATA: u8 = 0x7F;
    pub const DATA_0: u64 = 0x40;
    pub const BUSY: u64 = 1 << 5;

    // ---- the bridge's PCI bus (k173-6) ----

    /// Configuration space, physical: 16 MiB, a function's 256 bytes at
    /// `config_offset`. Little-endian, as PCI is: read and written
    /// through the little-endian physical ASI.
    pub const CONFIG: u64 = 0x1FE_0100_0000;
    /// The bus's ports, physical: port `p` at PORTS + p.
    pub const PORTS: u64 = 0x1FE_0200_0000;
    /// The bus's 32-bit memory space, physical: bus address `a` at
    /// MEMORY + a (4 GiB).
    pub const MEMORY: u64 = 0x1FF_0000_0000;
    pub const MEMORY_SIZE: u64 = 0x1_0000_0000;
    /// The IOMMU's control register (from REGISTERS): bit 0 turns
    /// translation on. Off, a device's address is the physical one.
    pub const IOMMU_CONTROL: u64 = 0x200;
    pub const IOMMU_ENABLE: u64 = 1;
    /// The physical little-endian ASI (ASI_PHYS_BYPASS_EC_E_LITTLE).
    pub const ASI_PHYS_LITTLE: u8 = 0x1D;
    /// The Simba bridges on bus 0: device 1, function 0 is bus B's (the
    /// slots left for cards: QEMU's `bus=pciB`), function 1 bus A's (the
    /// board's own: the EBus with the console, the NIC, the IDE, VGA).
    pub const SIMBA_DEVICE: u8 = 1;
    pub const SIMBA_B: u8 = 0;
    pub const SIMBA_A: u8 = 1;
    pub const SIMBA_IDS: u32 = 0x5000_108E;
    /// A bridge's secondary bus number, in its configuration space.
    pub const SECONDARY_BUS: u8 = 0x19;

    /// A function's configuration register `offset`, from CONFIG: the
    /// bus, device and function as a PCI configuration address.
    pub const fn config_offset(address: crate::pci::Address, offset: u8) -> u64 {
        (address.bus as u64) << 16 | ((address.device & 0x1F) as u64) << 11 | ((address.function & 7) as u64) << 8 | offset as u64
    }

    /// The line (INO) a card's pin (1-4: INTA#-INTD#) on bus B arrives
    /// on: each of bus B's slots has four, from 0x10. None for no pin or
    /// a slot past the four the bus has.
    pub const fn bus_b_line(slot: u8, pin: u8) -> Option<u32> {
        if pin == 0 || pin > 4 || slot > 3 {
            return None;
        }
        Some(0x10 + ((slot as u32) << 2) + (pin as u32 - 1))
    }
}

/// The TSB (k173-6): the miss handler's table of the walk's answers
/// (arch/sparc64/mmu.rs), looked in before it walks. Direct-mapped by
/// page: entry `entry(address)` holds (tag, TTE), the tag the MMU's tag
/// access register's value for the miss - the page's address and the
/// context - so one page in two contexts, or two pages ENTRIES apart,
/// take turns in one entry. The kernel computes the entry itself rather
/// than through the MMU's TSB pointer registers: the handler reads the
/// table physically, and the same code serves both TLBs.
/// The board's clock (k173-7): an M48T59 - 8 KiB of NVRAM whose last
/// eight bytes are a clock, in BCD - on the EBus. OpenBIOS's tree says
/// where (`/pci/pci@1,1/ebus@1/eeprom`, model "mk48t59"): `reg` 0x14
/// 0x2000 0x2000, 8 KiB at 0x2000 of the EBus's port BAR, which is at 0
/// of the bus's ports (`sabre::PORTS`, where the 16550's 0x3f8 is too) -
/// each byte at its own address, read as memory. The year is two digits
/// from 1968, Sun's base (Solaris and Linux read it so).
pub mod m48t59 {
    use crate::rtc::{from_bcd, Date};

    /// The NVRAM's first byte, in the bus's ports.
    pub const PORT: u64 = 0x2000;
    /// The clock's eight bytes, from here: control, seconds, minutes,
    /// hours, the day of the week, the day, the month, the year.
    pub const CLOCK: u16 = 0x1FF8;
    /// The year that is 00.
    pub const BASE_YEAR: u32 = 1968;

    /// The date the clock's eight bytes say, or None if they are not
    /// one. The seconds' top bit is the oscillator's stop bit, and the
    /// day of the week's and the hours' top bits are flags: masked.
    pub fn date(clock: &[u8; 8]) -> Option<Date> {
        let bcd = |byte: u8| (byte >> 4 <= 9 && byte & 0xF <= 9).then(|| u32::from(from_bcd(byte)));
        let date = Date {
            second: bcd(clock[1] & 0x7F)?,
            minute: bcd(clock[2] & 0x7F)?,
            hour: bcd(clock[3] & 0x3F)?,
            day: bcd(clock[5] & 0x3F)?,
            month: bcd(clock[6] & 0x1F)?,
            year: BASE_YEAR + bcd(clock[7])?,
        };
        let valid = (1..=12).contains(&date.month) && date.day >= 1 && date.day <= crate::rtc::days_in_month(date.year, date.month) && date.hour < 24 && date.minute < 60 && date.second < 60;
        valid.then_some(date)
    }
}

pub mod tsb {
    /// Entries: 16 KiB of them. A power of two, its mask an immediate
    /// (13 bits signed) in the handler's `and`.
    pub const ENTRIES: u64 = 1024;

    /// The entry `address`'s page has (8 KiB pages).
    pub const fn entry(address: u64) -> u64 {
        (address >> 13) & (ENTRIES - 1)
    }
}

/// The MMU context (13 bits) a program's address-space tag runs under
/// (k173-5): the tag itself (spaces.rs's 1-255); a space without a tag
/// one context kept for all of them, forgotten at every switch. Never
/// 0, the kernel's (its image's window is context 0's).
pub const UNTAGGED_CONTEXT: u64 = 0x1FFF;

pub const fn context_of(tag: u16) -> u64 {
    let context = tag as u64 & UNTAGGED_CONTEXT;
    if context == 0 {
        UNTAGGED_CONTEXT
    } else {
        context
    }
}

/// VER's fields: who made the CPU, which part, how many register
/// windows and trap levels.
pub mod ver {
    pub const fn manufacturer(ver: u64) -> u64 {
        ver >> 48
    }
    pub const fn implementation(ver: u64) -> u64 {
        (ver >> 32) & 0xFFFF
    }
    pub const fn max_trap_level(ver: u64) -> u64 {
        (ver >> 8) & 0xFF
    }
    pub const fn windows(ver: u64) -> u64 {
        (ver & 0x1F) + 1
    }
}

/// Trap types (TT) the kernel acts on.
pub mod trap {
    pub const ILLEGAL_INSTRUCTION: u64 = 0x10;
    pub const PRIVILEGED_OPCODE: u64 = 0x11;
    pub const FP_DISABLED: u64 = 0x20;
    pub const CLEAN_WINDOW: u64 = 0x24;
    pub const DIVISION_BY_ZERO: u64 = 0x28;
    pub const DATA_ACCESS_EXCEPTION: u64 = 0x30;
    pub const MEM_ADDRESS_NOT_ALIGNED: u64 = 0x34;
    /// Interrupt levels 1 to 15: TT 0x41 to 0x4F. Level 14 is the tick
    /// compare's.
    pub const INTERRUPT_LEVEL_1: u64 = 0x41;
    pub const INTERRUPT_LEVEL_15: u64 = 0x4F;
    pub const TICK_LEVEL: u64 = 14;
    /// A device's interrupt: a vector from the bus (the I/O bridge).
    pub const INTERRUPT_VECTOR: u64 = 0x60;
    pub const INSTRUCTION_MISS: u64 = 0x64;
    pub const DATA_MISS: u64 = 0x68;
    pub const DATA_PROTECTION: u64 = 0x6C;
    pub const SPILL_0_NORMAL: u64 = 0x80;
    pub const FILL_0_NORMAL: u64 = 0xC0;
    /// `ta n`: TT 0x100 + n.
    pub const TRAP_INSTRUCTION: u64 = 0x100;
    /// The kernel's breakpoint, `ta 1` (as Solaris's).
    pub const BREAKPOINT: u64 = TRAP_INSTRUCTION + 1;
    /// A program's system call, `ta 0x6d` (k173-2's convention).
    pub const SYSCALL: u64 = TRAP_INSTRUCTION + 0x6D;
    /// The instruction access exception (a program's fetch from a page
    /// it may not run: the kernel's, privileged).
    pub const INSTRUCTION_ACCESS_EXCEPTION: u64 = 0x08;

    /// The spill and fill traps of WSTATE's `n` (0-7), for the normal
    /// windows (`other` false: the running mode's own) or the other ones
    /// (%otherwin: a program's, while the kernel runs): four entries
    /// each, from 0x80, 0xA0, 0xC0 and 0xE0.
    pub const fn spill(n: u64, other: bool) -> u64 {
        0x80 + if other { 0x20 } else { 0 } + 4 * (n & 7)
    }
    pub const fn fill(n: u64, other: bool) -> u64 {
        0xC0 + if other { 0x20 } else { 0 } + 4 * (n & 7)
    }

    /// A program's own spill or fill (WSTATE's normal 1, from user
    /// mode): the traps whose fault on the program's stack the kernel
    /// recovers from (arch/sparc64/entry.rs, `sparc_nested`).
    pub const SPILL_PROGRAM: u64 = spill(super::wstate::PROGRAM_WINDOWS, false);
    pub const FILL_PROGRAM: u64 = fill(super::wstate::PROGRAM_WINDOWS, false);
    /// A program's windows spilled while the kernel runs (WSTATE's other
    /// 1): into the thread's window buffer (`windows`).
    pub const SPILL_OTHER: u64 = spill(super::wstate::PROGRAM_WINDOWS, true);
    pub const FILL_OTHER: u64 = fill(super::wstate::PROGRAM_WINDOWS, true);

    /// Whether a trap a program took, recovered from a fault inside its
    /// own spill or fill, was one.
    pub const fn is_program_window(tt: u64) -> bool {
        tt == SPILL_PROGRAM || tt == FILL_PROGRAM
    }

    /// The signal a program gets for a trap the kernel cannot answer.
    pub const fn signal(tt: u64) -> u64 {
        match tt {
            INSTRUCTION_MISS | DATA_MISS | DATA_PROTECTION | DATA_ACCESS_EXCEPTION | INSTRUCTION_ACCESS_EXCEPTION => abi::signal::SIGSEGV,
            SPILL_PROGRAM | FILL_PROGRAM => abi::signal::SIGSEGV,
            MEM_ADDRESS_NOT_ALIGNED => abi::signal::SIGBUS,
            DIVISION_BY_ZERO | 0x21 | 0x22 => abi::signal::SIGFPE,
            BREAKPOINT => abi::signal::SIGTRAP,
            _ => abi::signal::SIGILL,
        }
    }

    /// The interrupt level of an interrupt's TT.
    pub const fn interrupt_level(tt: u64) -> Option<u64> {
        if tt >= INTERRUPT_LEVEL_1 && tt <= INTERRUPT_LEVEL_15 {
            Some(tt - INTERRUPT_LEVEL_1 + 1)
        } else {
            None
        }
    }

    /// A TT's name, for a report.
    pub const fn name(tt: u64) -> &'static str {
        match tt {
            ILLEGAL_INSTRUCTION => "illegal instruction",
            PRIVILEGED_OPCODE => "privileged opcode",
            FP_DISABLED => "FPU disabled",
            DIVISION_BY_ZERO => "division by zero",
            DATA_ACCESS_EXCEPTION => "data access exception",
            MEM_ADDRESS_NOT_ALIGNED => "misaligned address",
            INSTRUCTION_MISS => "instruction TLB miss",
            INSTRUCTION_ACCESS_EXCEPTION => "instruction access exception",
            SPILL_PROGRAM => "register window spill to a bad stack",
            FILL_PROGRAM => "register window fill from a bad stack",
            SYSCALL => "system call",
            0x21 | 0x22 => "floating-point exception",
            DATA_MISS => "data TLB miss",
            DATA_PROTECTION => "write to a read-only page",
            0x0A => "instruction access error",
            0x40 => "asynchronous data error",
            _ if tt >= 0x41 && tt <= 0x4F => "interrupt",
            _ if tt >= 0x80 && tt < 0x100 => "register window spill or fill",
            _ if tt >= 0x100 => "trap instruction",
            _ => "unexpected trap",
        }
    }
}

/// The trap table: 512 entries of 32 bytes for traps taken at TL 0,
/// then 512 for those taken at TL > 0 - 32 KiB, aligned to 32 KiB (TBA's
/// low 15 bits are the CPU's).
pub const TRAP_ENTRY: u64 = 32;
pub const TRAP_TABLE_HALF: u64 = 512 * TRAP_ENTRY;
pub const TRAP_TABLE_ALIGN: u64 = 2 * TRAP_TABLE_HALF;

/// Where the CPU goes for trap `tt` taken from trap level `tl`: TBA plus
/// this.
pub const fn trap_offset(tt: u64, tl: u64) -> u64 {
    (if tl > 0 { TRAP_TABLE_HALF } else { 0 }) + (tt & 0x1FF) * TRAP_ENTRY
}

/// The stack bias: SPARC V9's %sp and %fp point 2047 bytes below the
/// frame they name, so that a 64-bit frame is told from a 32-bit one.
pub const STACK_BIAS: u64 = 2047;

/// A frame's least: the 16 registers a window spill writes, then six
/// words for a callee's arguments - 176 bytes, rounded up to 16.
pub const MINIMUM_FRAME: u64 = 192;

/// The TTE's data word (the sun4u layout: bit 63 valid, 62-61 the size,
/// 40-13 the physical address, 6 locked, 5 cacheable physically, 4
/// cacheable virtually, 3 side effects, 2 privileged, 1 writable, 0
/// global).
pub mod tte {
    pub const VALID: u64 = 1 << 63;
    pub const SIZE_SHIFT: u32 = 61;
    pub const SIZE_8K: u64 = 0 << 61;
    pub const SIZE_64K: u64 = 1 << 61;
    pub const SIZE_512K: u64 = 2 << 61;
    pub const SIZE_4M: u64 = 3 << 61;
    pub const ADDRESS_MASK: u64 = 0x0000_01FF_FFFF_E000;
    pub const LOCKED: u64 = 1 << 6;
    pub const CP: u64 = 1 << 5;
    pub const CV: u64 = 1 << 4;
    pub const SIDE_EFFECT: u64 = 1 << 3;
    pub const PRIVILEGED: u64 = 1 << 2;
    pub const WRITABLE: u64 = 1 << 1;
    pub const GLOBAL: u64 = 1 << 0;

    /// The flags of the windows' TTEs: cacheable, privileged, writable
    /// - and global for the kernel's half (the direct map), not for the
    /// image's window and the identity window, which are context 0's.
    pub const WINDOW_FLAGS: u64 = CP | CV | PRIVILEGED | WRITABLE;

    /// A 4 MiB window TTE for physical `physical` (rounded down to its
    /// 4 MiB): what the miss handler loads for the image's window, the
    /// direct map (`global`) and the boot identity window.
    pub const fn window(physical: u64, global: bool) -> u64 {
        VALID | SIZE_4M | (physical & ADDRESS_MASK & !(super::WINDOW_PAGE - 1)) | WINDOW_FLAGS | if global { GLOBAL } else { 0 }
    }

    /// A locked 4 MiB TTE: the image's, loaded at boot, which the trap
    /// table and the miss handler run from.
    pub const fn locked(physical: u64) -> u64 {
        window(physical, false) | LOCKED
    }
}

/// A page-table leaf as the kernel keeps it (paging.rs's `Format::Sparc`):
/// the TTE's own bits where the TLB takes them - writable, privileged,
/// side effects, the two cacheable bits, the address - and the kernel's
/// in bit 0 and in the TTE's software bits (12-7). Bit 0 is the TTE's
/// G; the miss handler sets G from the half the address is in instead
/// (`tte_of_leaf`). Bit 12 is in the address only with 4 KiB pages (the
/// host tests' tables); the kernel's pages are 8 KiB.
pub mod leaf {
    /// The kernel's: the entry is in use (any level).
    pub const PRESENT: u64 = 1 << 0;
    pub const WRITABLE: u64 = super::tte::WRITABLE;
    pub const PRIVILEGED: u64 = super::tte::PRIVILEGED;
    pub const SIDE_EFFECT: u64 = super::tte::SIDE_EFFECT;
    pub const CV: u64 = super::tte::CV;
    pub const CP: u64 = super::tte::CP;
    /// The kernel's, in the TTE's software bits: a big page above the
    /// last level, a program's page, not executable (kept, not enforced:
    /// the sun4u MMU has no such bit), the frame the space's own, global.
    pub const BIG: u64 = 1 << 7;
    pub const USER: u64 = 1 << 8;
    pub const NO_EXECUTE: u64 = 1 << 9;
    pub const OWNED: u64 = 1 << 10;
    pub const GLOBAL: u64 = 1 << 11;
    /// The physical address, of a table or a page.
    pub const ADDRESS_MASK: u64 = 0x0000_01FF_FFFF_F000;
    /// What of a leaf the TTE takes as it is.
    pub const TTE_BITS: u64 = super::tte::ADDRESS_MASK | WRITABLE | PRIVILEGED | SIDE_EFFECT | CV | CP;
}

/// The TTE for an 8 KiB leaf at an address in the kernel's half or not:
/// the leaf's TLB bits, valid, global in the kernel's half. None for an
/// entry not in use. (arch/sparc64/traps.rs's miss handler does the
/// same in assembly; this is the rule it follows, tested.)
pub const fn tte_of_leaf(leaf: u64, kernel_half: bool) -> Option<u64> {
    if leaf & leaf::PRESENT == 0 {
        return None;
    }
    Some(tte::VALID | (leaf & leaf::TTE_BITS) | if kernel_half { tte::GLOBAL } else { 0 })
}

/// The TTE for `address` in a big page's leaf `leaf` (8 MiB with the
/// kernel's 8 KiB pages - more than the MMU's biggest TTE, 4 MiB): the
/// 4 MiB TTE of the half `address` is in. None for an entry not in use.
pub const fn tte_of_big(leaf: u64, address: u64, kernel_half: bool) -> Option<u64> {
    if leaf & leaf::PRESENT == 0 {
        return None;
    }
    let big = if crate::memory::addr::BIG_PAGE_SIZE > WINDOW_PAGE { crate::memory::addr::BIG_PAGE_SIZE } else { WINDOW_PAGE };
    let physical = (leaf & tte::ADDRESS_MASK & !(big - 1)) | (address & (big - 1) & !(WINDOW_PAGE - 1));
    Some(tte::VALID | tte::SIZE_4M | physical | (leaf & leaf::TTE_BITS & !tte::ADDRESS_MASK) | if kernel_half { tte::GLOBAL } else { 0 })
}

/// The kernel's page size on SPARC64: 8 KiB, the MMU's smallest.
pub const PAGE_SHIFT: u32 = 13;

/// The tree's levels with 8 KiB pages: tables of 1024 entries (10 bits),
/// four levels over 48 bits (13 + 10 + 10 + 10 + 5: the root uses 32 of
/// its entries).
pub const LEVELS: u32 = 4;
pub const INDEX_BITS: u32 = 10;

/// The lowest address bit level `level`'s index takes.
pub const fn shift(level: u32) -> u32 {
    PAGE_SHIFT + INDEX_BITS * (level - 1)
}

/// The index at `level` (1 the last, 4 the root) for `address`, as the
/// miss handler takes it: 10 bits, the root's 5.
pub const fn index(address: u64, level: u32) -> u64 {
    let bits = if level == LEVELS { 48 - shift(LEVELS) } else { INDEX_BITS };
    (address >> shift(level)) & ((1 << bits) - 1)
}

/// Where a TLB miss is answered from (arch/sparc64/traps.rs's handler,
/// in this order).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Window {
    /// The image's window: physical = address - KERNEL_WINDOW.
    Image,
    /// The direct map: physical = address - DIRECT_MAP.
    Direct,
    /// Before the kernel's tables, the low 4 GiB as physical memory.
    Identity,
    /// The kernel's tree (its half), or the running process's.
    KernelTree,
    ProcessTree,
    /// Nothing: a low address in the kernel's context once the identity
    /// window is closed (k173-5). The kernel reaches programs' memory
    /// only through its copies, and their pages are their contexts':
    /// one made in context 0 would outlive the process's switch.
    Nothing,
}

/// Which window answers a miss at `address` in `context`, with the boot
/// identity window open or not. The image's and the identity window are
/// context 0's, the kernel's: a program's context has only its tree in
/// the low half.
pub const fn window_of(address: u64, context: u64, identity: bool) -> Window {
    if context == 0 && address.wrapping_sub(KERNEL_WINDOW) < KERNEL_WINDOW_SIZE {
        Window::Image
    } else if address.wrapping_sub(DIRECT_MAP) < DIRECT_MAP_SIZE {
        Window::Direct
    } else if address >> 63 != 0 {
        Window::KernelTree
    } else if context == 0 && identity && address < IDENTITY_SIZE {
        Window::Identity
    } else if context == 0 {
        Window::Nothing
    } else {
        Window::ProcessTree
    }
}

/// Whether a window's TTEs are global: the direct map's (the kernel's
/// half).
pub const fn window_is_global(window: Window) -> bool {
    matches!(window, Window::Direct)
}

/// The physical address a window gives `address`, for the windows the
/// miss handler answers without tables.
pub const fn window_physical(address: u64, window: Window) -> Option<u64> {
    match window {
        Window::Image => Some(address - KERNEL_WINDOW),
        Window::Direct => Some(address - DIRECT_MAP),
        Window::Identity => Some(address),
        Window::KernelTree | Window::ProcessTree | Window::Nothing => None,
    }
}

/// The tick counter's value: %tick without its NPT bit (63, "programs
/// may not read it").
pub const fn tick_count(tick: u64) -> u64 {
    tick & !(1 << 63)
}

/// What TICK_CMPR takes to interrupt `ticks` after `now`: the sum, in
/// the 63 bits the comparison uses, and bit 63 (INT_DIS) clear. The
/// interrupt comes when the count equals it, so at least one tick
/// ahead - a compare already passed would wait a whole turn.
pub const fn compare_after(now: u64, ticks: u64) -> u64 {
    let ticks = if ticks == 0 { 1 } else { ticks };
    tick_count(tick_count(now).wrapping_add(ticks))
}

/// TICK_CMPR's INT_DIS: no tick interrupt at all.
pub const TICK_INT_DIS: u64 = 1 << 63;

/// SOFTINT's bit for the tick compare's interrupt (TICK_INT, bit 0;
/// cleared through CLEAR_SOFTINT).
pub const SOFTINT_TICK: u64 = 1 << 0;

/// OpenBIOS's `/memory` node's `available` property: (address, size)
/// pairs of 64-bit cells, big-endian words as the firmware wrote them,
/// read here as u64s. The usable ranges, each at least a page, rounded
/// in to whole pages of `page`.
pub fn available_ranges(cells: &[u64], page: u64) -> impl Iterator<Item = core::ops::Range<u64>> + '_ {
    cells.chunks_exact(2).filter_map(move |pair| {
        let start = pair[0].checked_add(page - 1)? & !(page - 1);
        let end = pair[0].checked_add(pair[1])? & !(page - 1);
        (start < end).then_some(start..end)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_m48t59s_clock_is_read_from_1968() {
        // 2026-12-25 11:29:50, a Friday (5), the stop bit clear.
        let clock = [0x40, 0x50, 0x29, 0x11, 0x05, 0x25, 0x12, 0x58];
        let date = m48t59::date(&clock).unwrap();
        assert_eq!((date.year, date.month, date.day, date.hour, date.minute, date.second), (2026, 12, 25, 11, 29, 50));
        assert_eq!(date.unix_seconds(), Some(1_798_198_190));
        // The flags in the top bits are not the number.
        let flagged = [0x00, 0xD0, 0x29, 0xD1, 0x45, 0xE5, 0x12, 0x58];
        let date = m48t59::date(&flagged).unwrap();
        assert_eq!((date.day, date.hour, date.second), (25, 11, 50));
        // 1968 and 2067, the two ends.
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x01, 0x01, 0x00]).unwrap().year, 1968);
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x31, 0x12, 0x99]).unwrap().year, 2067);
        // The month's top three bits are not the number either.
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x25, 0x32, 0x58]).unwrap().month, 12);
        // Not BCD (0x1A would be 20 taken as BCD), or not a date: none.
        assert_eq!(m48t59::date(&[0, 0, 0x1A, 0, 1, 0x01, 0x01, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0x60, 0, 0, 1, 0x01, 0x01, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0, 0, 0x24, 1, 0x01, 0x01, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x00, 0x01, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x31, 0x11, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0, 0, 0, 1, 0x01, 0x13, 0x58]), None);
        assert_eq!(m48t59::date(&[0, 0, 0x60, 0, 1, 0x01, 0x01, 0x58]), None);
    }

    #[test]
    fn trap_table_entries_are_where_the_cpu_looks() {
        assert_eq!(trap_offset(0, 0), 0);
        assert_eq!(trap_offset(trap::DATA_MISS, 0), 0x68 * 32);
        assert_eq!(trap_offset(trap::DATA_MISS, 1), 0x4000 + 0x68 * 32);
        assert_eq!(trap_offset(trap::DATA_MISS, 3), 0x4000 + 0xD00);
        assert_eq!(trap_offset(trap::SPILL_0_NORMAL, 0), 0x1000);
        assert_eq!(trap_offset(trap::BREAKPOINT, 0), 0x2020);
        assert_eq!(trap_offset(0x1FF, 1), 0x7FE0);
        assert_eq!(TRAP_TABLE_ALIGN, 0x8000);
        assert_eq!(trap::interrupt_level(0x4E), Some(trap::TICK_LEVEL));
        assert_eq!(trap::interrupt_level(0x41), Some(1));
        assert_eq!(trap::interrupt_level(0x4F), Some(15));
        assert_eq!(trap::interrupt_level(0x40), None);
        assert_eq!(trap::interrupt_level(0x50), None);
        assert_eq!(trap::name(0x68), "data TLB miss");
        assert_eq!(trap::name(0x4E), "interrupt");
        assert_eq!(trap::name(0x101), "trap instruction");
    }

    #[test]
    fn tstate_and_ver_are_read() {
        // A trap from the kernel: PSTATE PRIV|PEF (0x14) at bits 8-19.
        let tstate = 0x44_0000_1404 | (0x80 << 24);
        assert!(tstate::from_kernel(tstate));
        assert_eq!(tstate::pstate(tstate), 0x14);
        assert!(!tstate::from_kernel(0x44_0000_0002));
        assert!(!tstate::from_kernel(0x1000), "the FPU on is not privileged");
        assert!(tstate::from_kernel(0x0400));
        assert_eq!(tstate::with_cwp(0x1407, 5), 0x1405);
        assert_eq!(tstate::with_cwp(0x141F, 0x23), 0x1403);
        // QEMU's UltraSPARC-IIi's VER, as read at boot.
        let ver = 0x0017_0012_9100_0507;
        assert_eq!(ver::manufacturer(ver), 0x17);
        assert_eq!(ver::implementation(ver), 0x12);
        assert_eq!(ver::max_trap_level(ver), 5);
        assert_eq!(ver::windows(ver), 8);
    }

    #[test]
    fn window_ttes_are_4_mib_global_and_cacheable() {
        let t = tte::window(0x40_4000, true);
        assert_eq!(t, 0xE000_0000_0040_0037);
        assert_eq!(tte::window(0x40_4000, false), 0xE000_0000_0040_0036);
        assert_eq!(tte::locked(0x40_4000), 0xE000_0000_0040_0076, "the image's: not global");
        assert_eq!(tte::window(0x1_2345_6789, true) & tte::ADDRESS_MASK, 0x1_2340_0000);
        assert_eq!(tte::window(0x3FF_FFFF_FFFF, true) & !tte::ADDRESS_MASK & !0xE000_0000_0000_00FF, 0, "nothing above bit 40");
    }

    #[test]
    fn leaves_become_ttes() {
        let leaf = 0x1234_6000 | leaf::PRESENT | leaf::WRITABLE | leaf::CP | leaf::CV | leaf::USER | leaf::OWNED;
        assert_eq!(tte_of_leaf(leaf, false), Some(tte::VALID | 0x1234_6000 | tte::WRITABLE | tte::CP | tte::CV));
        let kernel = 0x8000 | leaf::PRESENT | leaf::PRIVILEGED | leaf::CP | leaf::CV | leaf::GLOBAL | leaf::NO_EXECUTE;
        assert_eq!(tte_of_leaf(kernel, true), Some(tte::VALID | 0x8000 | tte::PRIVILEGED | tte::CP | tte::CV | tte::GLOBAL));
        // A device: side effects, not cacheable.
        let device = 0x1FE_0200_0000 | leaf::PRESENT | leaf::PRIVILEGED | leaf::WRITABLE | leaf::SIDE_EFFECT;
        assert_eq!(tte_of_leaf(device, true), Some(tte::VALID | 0x1FE_0200_0000 | 0xF));
        assert_eq!(tte_of_leaf(0x1234_6000 | leaf::WRITABLE, true), None);
        // The software bits and bit 12 never reach the TLB.
        assert_eq!(tte_of_leaf(0x1000 | 0xF81, false), Some(tte::VALID));
    }

    #[test]
    fn big_leaves_become_the_4_mib_ttes_of_their_halves() {
        let big = 0x4080_0000 | leaf::PRESENT | leaf::BIG | leaf::WRITABLE | leaf::CP | leaf::CV | leaf::USER;
        // The host's big pages are 2 MiB, the kernel's 8: each answer
        // is the 4 MiB TTE holding the address.
        let first = tte_of_big(big, 0x80_1234, false).unwrap();
        assert_eq!(first & tte::ADDRESS_MASK, 0x4080_0000);
        let low = 0x4000_0000 | leaf::PRESENT | leaf::BIG;
        assert_eq!(tte_of_big(low, 0x80_1234, true).unwrap() & tte::ADDRESS_MASK, 0x4000_0000, "the address's bits above the big page are not the frame's");
        assert_eq!(first & !tte::ADDRESS_MASK, tte::VALID | tte::SIZE_4M | tte::WRITABLE | tte::CP | tte::CV);
        if crate::memory::addr::BIG_PAGE_SIZE == 8 << 20 {
            assert_eq!(tte_of_big(big, 0xC0_0000, true).unwrap() & tte::ADDRESS_MASK, 0x40C0_0000);
        }
        assert_eq!(tte_of_big(big, 0, true).unwrap() & tte::GLOBAL, tte::GLOBAL);
        assert_eq!(tte_of_big(big & !leaf::PRESENT, 0, true), None);
    }

    #[test]
    fn the_tree_takes_48_bits_in_four_levels_of_8k_pages() {
        assert_eq!([shift(1), shift(2), shift(3), shift(4)], [13, 23, 33, 43]);
        let a = 0x0000_7FFF_FFFF_E000;
        assert_eq!([index(a, 1), index(a, 2), index(a, 3), index(a, 4)], [0x3FF, 0x3FF, 0x3FF, 0xF]);
        let k = 0xFFFF_C000_0000_2000;
        assert_eq!([index(k, 1), index(k, 2), index(k, 3), index(k, 4)], [1, 0, 0, 0x18]);
        assert_eq!(index(0x0000_0800_0000_0000, 4), 1);
        assert_eq!(index(0x0000_0400_0000_0000, 3), 0x200);
        assert_eq!(index(0x0000_0000_0080_0000, 2), 1);
    }

    #[test]
    fn misses_are_answered_from_the_right_window() {
        assert_eq!(window_of(KERNEL_WINDOW + LOAD_ADDRESS, 0, false), Window::Image);
        assert_eq!(window_of(KERNEL_WINDOW, 0, true), Window::Image);
        assert_eq!(window_of(KERNEL_WINDOW + KERNEL_WINDOW_SIZE - 1, 0, false), Window::Image);
        assert_eq!(window_of(KERNEL_WINDOW + KERNEL_WINDOW_SIZE, 0, false), Window::Nothing);
        assert_eq!(window_of(KERNEL_WINDOW + KERNEL_WINDOW_SIZE, 1, false), Window::ProcessTree);
        assert_eq!(window_of(KERNEL_WINDOW + LOAD_ADDRESS, 5, false), Window::ProcessTree, "a program's context: its own");
        assert_eq!(window_of(u64::MAX, 0, true), Window::KernelTree);
        assert_eq!(window_of(DIRECT_MAP, 0, false), Window::Direct);
        assert_eq!(window_of(DIRECT_MAP, 7, false), Window::Direct, "the kernel's half in any context");
        assert_eq!(window_of(DIRECT_MAP + DIRECT_MAP_SIZE - 1, 0, false), Window::Direct);
        assert_eq!(window_of(DIRECT_MAP + DIRECT_MAP_SIZE, 0, false), Window::KernelTree);
        assert_eq!(window_of(DIRECT_MAP - 1, 0, true), Window::KernelTree);
        assert_eq!(window_of(0x40_0000, 0, true), Window::Identity);
        assert_eq!(window_of(0x40_0000, 3, true), Window::ProcessTree);
        assert_eq!(window_of(IDENTITY_SIZE - 1, 0, true), Window::Identity);
        assert_eq!(window_of(0x40_0000, 0, false), Window::Nothing, "a program's page is never context 0's");
        assert_eq!(window_of(0x40_0000, 0x1FFF, false), Window::ProcessTree);
        assert_eq!(window_physical(0x40_0000, Window::Nothing), None);
        assert!(window_is_global(Window::Direct));
        assert!(!window_is_global(Window::Image) && !window_is_global(Window::Identity));
        assert_eq!(window_physical(KERNEL_WINDOW + LOAD_ADDRESS, Window::Image), Some(LOAD_ADDRESS));
        assert_eq!(window_physical(DIRECT_MAP + 0x1234_5678, Window::Direct), Some(0x1234_5678));
        assert_eq!(window_physical(0x5000, Window::Identity), Some(0x5000));
        assert_eq!(window_physical(0x5000, Window::ProcessTree), None);
    }

    #[test]
    fn the_tick_compare_is_ahead_in_63_bits() {
        assert_eq!(tick_count(0x8000_0000_062F_9EAD), 0x062F_9EAD);
        assert_eq!(compare_after(0x8000_0000_0000_1000, 0x100), 0x1100);
        assert_eq!(compare_after(0x1000, 0), 0x1001, "never the count itself");
        assert_eq!(compare_after(0x7FFF_FFFF_FFFF_FFFF, 2), 1, "wraps in 63 bits, INT_DIS clear");
        assert_eq!(compare_after(5, u64::MAX) & TICK_INT_DIS, 0);
    }

    #[test]
    fn openbios_memory_is_read_as_ranges() {
        // QEMU's sun4u with 256 MiB: OpenBIOS keeps the top 1.5 MiB.
        let cells = [0, 0x0FE8_0000];
        assert_eq!(available_ranges(&cells, 0x2000).collect::<alloc::vec::Vec<_>>(), [0..0x0FE8_0000]);
        let cells = [0x1001, 0x4000, 0x10_0000, 0x1000, 0x20_0000, 0x10_0000, u64::MAX - 5, 10];
        assert_eq!(available_ranges(&cells, 0x2000).collect::<alloc::vec::Vec<_>>(), [0x2000..0x4000, 0x20_0000..0x30_0000]);
        assert_eq!(available_ranges(&[1, 2, 3], 0x2000).count(), 0);
    }

    #[test]
    fn a_programs_windows_take_their_own_traps() {
        assert_eq!(trap::spill(0, false), trap::SPILL_0_NORMAL);
        assert_eq!(trap::fill(0, false), trap::FILL_0_NORMAL);
        assert_eq!(trap::SPILL_PROGRAM, 0x84);
        assert_eq!(trap::FILL_PROGRAM, 0xC4);
        assert_eq!(trap::SPILL_OTHER, 0xA4);
        assert_eq!(trap::FILL_OTHER, 0xE4);
        assert_eq!(trap::spill(7, true), 0xBC);
        assert_eq!(trap::fill(9, false), 0xC4, "n is three bits");
        assert_eq!(wstate::KERNEL, 0b001_000);
        assert_eq!(wstate::PROGRAM, 0b001_001);
        assert!(trap::is_program_window(0x84) && trap::is_program_window(0xC4));
        assert!(!trap::is_program_window(0xA4) && !trap::is_program_window(0x80) && !trap::is_program_window(0xC0));
        assert_eq!(trap::SYSCALL, 0x16D);
    }

    #[test]
    fn the_window_buffer_holds_every_window_a_program_can_have() {
        assert_eq!(windows::SLOT, 136);
        assert_eq!(windows::slot(0), 8);
        assert_eq!(windows::slot(7) + windows::SLOT, 8 + 8 * 136);
        assert!(windows::slot(windows::SLOTS) <= windows::SIZE);
        assert_eq!(windows::SIZE % 64, 0);
        assert_eq!(windows::SIZE, 1152);
        assert_eq!(windows::SP, 128);
        // The trap entry subtracts the buffer and the bias with one
        // immediate (13 bits, signed).
        assert!(windows::SIZE + STACK_BIAS < 4096);
    }

    #[test]
    fn a_program_starts_in_user_mode_with_interrupts_on() {
        let t = tstate::for_program(false);
        assert!(!tstate::from_kernel(t));
        assert_eq!(tstate::pstate(t), pstate::IE);
        assert_eq!((t >> tstate::ASI_SHIFT) & 0xFF, 0x82);
        assert_eq!(t & tstate::CWP_MASK, 0);
        assert_eq!(tstate::ccr(t), 0);
        assert_eq!(tstate::pstate(tstate::for_program(true)), pstate::IE | pstate::PEF);
        assert_eq!(tstate::with_fpu(t, true), tstate::for_program(true));
        assert_eq!(tstate::with_fpu(tstate::for_program(true), false), t);
        assert_eq!(tstate::PRIV, 0x400);
        let k = tstate::with_ccr(t | 3, 0x1CC);
        assert_eq!(tstate::ccr(k), 0xCC, "CCR is 8 bits");
        assert_eq!(k & !tstate::CCR_MASK, t | 3, "nothing else changes");
        assert_eq!(tstate::ccr(tstate::with_ccr(k, 0x0C)), 0x0C, "the old codes replaced, not kept");
    }

    #[test]
    fn a_programs_context_is_never_the_kernels() {
        assert_eq!(context_of(0), UNTAGGED_CONTEXT);
        assert_eq!(context_of(1), 1);
        assert_eq!(context_of(255), 255);
        assert_ne!(context_of(0x2000), 0, "13 bits, never 0");
        assert!(trap::signal(trap::DATA_PROTECTION) == abi::signal::SIGSEGV && trap::signal(trap::PRIVILEGED_OPCODE) == abi::signal::SIGILL);
        assert_eq!(trap::signal(trap::MEM_ADDRESS_NOT_ALIGNED), abi::signal::SIGBUS);
    }

    #[test]
    fn the_bridges_registers_are_found_by_line() {
        assert_eq!(sabre::mapping(sabre::SERIAL), Some(0x1058));
        assert_eq!(sabre::clear(sabre::SERIAL), Some(0x1858));
        assert_eq!(sabre::mapping(0x20), Some(0x1000));
        assert_eq!(sabre::mapping(0x2F), Some(0x1078));
        assert_eq!(sabre::mapping(0x30), None);
        assert_eq!(sabre::clear(0x30), None);
        assert_eq!(sabre::mapping(0), Some(0xC00));
        assert_eq!(sabre::mapping(3), Some(0xC00), "a slot's four lines share one");
        assert_eq!(sabre::mapping(4), Some(0xC08));
        assert_eq!(sabre::mapping(0x1F), Some(0xC38));
        assert_eq!(sabre::clear(5), Some(0x1428), "each line its own clear");
        assert_eq!(sabre::clear(0x1F), Some(0x14F8));
        assert!(sabre::is_line(0) && sabre::is_line(0x1F) && sabre::is_line(0x20) && sabre::is_line(0x2F));
        assert!(!sabre::is_line(0x30) && !sabre::is_line(0x3F) && !sabre::is_line(u32::MAX));
        assert_eq!(sabre::mapping_value(true), 0x8000_0000);
        assert_eq!(sabre::mapping_value(false), 0);
        assert_eq!(sabre::ino_of((0x1F << 6) | 0x2B), 0x2B, "QEMU's IGN 0x1F");
        assert_eq!(sabre::ino_of(0xFFFF_FFC0), 0);
    }

    #[test]
    fn the_tsb_is_found_by_page() {
        assert!(tsb::ENTRIES.is_power_of_two());
        assert!(tsb::ENTRIES - 1 < 4096, "the mask fits the handler's 13-bit immediate");
        assert_eq!(tsb::entry(0), 0);
        assert_eq!(tsb::entry(0x1FFF), 0, "an 8 KiB page: one entry");
        assert_eq!(tsb::entry(0x2000), 1);
        assert_eq!(tsb::entry(0x40_0000), 0x200);
        assert_eq!(tsb::entry(tsb::ENTRIES << 13), 0, "ENTRIES pages apart: the same entry");
        assert_eq!(tsb::entry(((tsb::ENTRIES - 1) << 13) | 0x1234), tsb::ENTRIES - 1);
        assert_eq!(tsb::entry(0xFFFF_D000_0020_0000), (0xFFFF_D000_0020_0000u64 >> 13) & 1023, "the kernel's half by its bits too");
        assert_eq!(tsb::entry(0xFFFF_FFFF_FFFF_E000), tsb::ENTRIES - 1);
    }

    #[test]
    fn the_bridges_pci_bus_is_found() {
        use crate::pci::Address;
        assert_eq!(sabre::config_offset(Address { bus: 0, device: 0, function: 0 }, 0), 0);
        assert_eq!(sabre::config_offset(Address { bus: 2, device: 0, function: 0 }, 0x10), 0x2_0010);
        assert_eq!(sabre::config_offset(Address { bus: 0, device: 1, function: 1 }, 0x19), 0x919);
        assert_eq!(sabre::config_offset(Address { bus: 0xFF, device: 31, function: 7 }, 0xFF), 0xFF_FFFF);
        assert_eq!(sabre::config_offset(Address { bus: 0, device: 0x3F, function: 0xF }, 0), 0xFF00, "the device and function masked");
        assert_eq!(sabre::bus_b_line(0, 1), Some(0x10), "slot 0's INTA#: OpenBIOS's interrupt-map says 0x10 too");
        assert_eq!(sabre::bus_b_line(0, 4), Some(0x13));
        assert_eq!(sabre::bus_b_line(1, 1), Some(0x14));
        assert_eq!(sabre::bus_b_line(3, 4), Some(0x1F));
        assert_eq!(sabre::bus_b_line(4, 1), None);
        assert_eq!(sabre::bus_b_line(0, 0), None);
        assert_eq!(sabre::bus_b_line(0, 5), None);
        for slot in 0..4 {
            for pin in 1..=4 {
                let line = sabre::bus_b_line(slot, pin).unwrap();
                assert!(sabre::is_line(line) && line >= 0x10 && line < sabre::PCI_END);
                assert_eq!(sabre::mapping(line), Some(0xC00 + 8 * (4 + u64::from(slot))), "a slot's own mapping register");
            }
        }
        assert_eq!(sabre::MEMORY + sabre::MEMORY_SIZE, 0x200_0000_0000, "the 41-bit physical space's top");
    }
}
