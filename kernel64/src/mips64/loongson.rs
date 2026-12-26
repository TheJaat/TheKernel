//! QEMU's `loongson3-virt` (k173-8): the second MIPS64 board, the one
//! with more than one CPU. Where its devices are, how its firmware
//! tables (LEFI) read, how its interrupt controller (LIOINTC) and its
//! inter-processor mailboxes (the IPI registers) are driven - as plain
//! values and functions, tested on the host; arch/mips64/loongson.rs
//! does the accesses.
//!
//! The board is QEMU's (hw/mips/loongson3_virt.c, 10.2), modelled on a
//! Loongson-3A machine: up to 16 cores in nodes of four, the 16550 at
//! 0x1FE0_01E0, a Goldfish real-time clock, a generic PCI Express host
//! (ECAM), a power register. QEMU's `-kernel` loads the ELF at its
//! segments' physical addresses, as Malta's does, and starts the first
//! CPU at its entry with Linux's LEFI arguments: a0 = 2 (argc), a1 = the
//! argument table (32-bit ckseg0 pointers, as YAMON's), a2 = the boot
//! parameters, in the boot ROM at `BOOT_PARAMS`. The other CPUs run a
//! few instructions QEMU put in the ROM: they wait for their mailbox's
//! first word to say where to go (`ipi`), as on real Loongson machines
//! with PMON.
//!
//! # Memory
//!
//! ```text
//!   0x0000_0000  the RAM's first 256 MiB (LEFI: 240 MiB of it usable;
//!                QEMU keeps the argument table at 0x0FF0_0000)
//!   0x1008_0000  the power register (PM_CONTROL at +0x10)
//!   0x1008_1000  the Goldfish clock
//!   0x1800_0000  PCI ports (the bus's port 0 here)
//!   0x1A00_0000  PCI configuration space (ECAM, 32 buses)
//!   0x1FC0_0000  the boot ROM; the LEFI tables at 0x1FC0_1000
//!   0x1FE0_01E0  the 16550
//!   0x3FF0_1000  the IPI registers, 0x100 a core
//!   0x3FF0_1400  the LIOINTC
//!   0x4000_0000  the PCI memory window (1 GiB, the bus's addresses the CPU's)
//!   0x8000_0000  all of the RAM again - its first 256 MiB the same bytes
//!                as at 0, so only what lies past them (from 0x9000_0000,
//!                as LEFI's second region says) is used here
//! ```

use crate::mips64::KERNEL_WINDOW;

/// The 16550: bytes one apart, as Malta's.
pub const UART: u64 = 0x1FE0_01E0;
/// The Goldfish real-time clock: nanoseconds since 1970 in two 32-bit
/// registers, low then high (reading the low latches the high).
pub const RTC: u64 = 0x1008_1000;
/// The power register: a byte - `POWER_OFF` ends QEMU, `POWER_RESET`
/// resets the board (QEMU's `loongson3_pm_write`).
pub const PM_CONTROL: u64 = 0x1008_0010;
pub const POWER_OFF: u8 = 0xFF;
pub const POWER_RESET: u8 = 0x00;

/// The PCI Express host (QEMU's GPEX): configuration space, a MiB a bus;
/// ports; the memory window.
pub const ECAM: u64 = 0x1A00_0000;
pub const ECAM_SIZE: u64 = 0x200_0000;
pub const PORTS: u64 = 0x1800_0000;
pub const PORTS_SIZE: u64 = 0x1_0000;
pub const MEMORY: u64 = 0x4000_0000;
pub const MEMORY_SIZE: u64 = 0x4000_0000;

/// The LIOINTC's inputs: the 16550, the clock, then PCI's INTA#-INTD#.
pub const UART_LINE: u32 = 0;
pub const RTC_LINE: u32 = 1;
pub const PCI_FIRST_LINE: u32 = 2;

/// Where QEMU puts the LEFI tables (`loader_rommap`'s LOADER_PARAM), and
/// how much room they have.
pub const BOOT_PARAMS: u64 = 0x1FC0_1000;
pub const BOOT_PARAMS_SIZE: usize = 0x1_0000;

/// The cores in a node: the IPI registers and the LIOINTC count by them.
pub const CORES_PER_NODE: u32 = 4;

/// Whether the kernel was started by loongson3-virt: argc 2 and a2 the
/// LEFI tables' ckseg0 address (Malta's a2 is its environment's, in the
/// low memory).
pub const fn is_board(a0: u64, a2: u64) -> bool {
    a0 == 2 && a2 == KERNEL_WINDOW + BOOT_PARAMS
}

/// What the LEFI tables say that the kernel uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lefi {
    /// The RAM, as (physical start, size) - at most four regions.
    pub memory: [(u64, u64); 4],
    pub regions: usize,
    /// CPUs in all, and the one that boots (its number among them).
    pub cpus: u32,
    pub boot_core: u16,
    /// The core's clock: Count runs at half of it.
    pub cpu_hz: u32,
    /// PRId, as the firmware read it.
    pub processor_id: u32,
}

/// The most CPUs LEFI is believed for (ports-64-jit-1, from review):
/// QEMU's loongson3-virt takes 16, as a Loongson-3 board of four nodes
/// of four. More, and the tables are refused - the IPI registers'
/// layout is worked out from the count (`ipi::interrupt_registers`).
pub const MOST_CPUS: u32 = 16;

/// Where the first 256 MiB of RAM appear a second time (the map above):
/// a LEFI region there would be the same bytes twice.
pub const ALIAS: core::ops::Range<u64> = 0x8000_0000..0x9000_0000;

/// LEFI's memory types the kernel takes: the low and the high RAM.
pub const SYSTEM_RAM_LOW: u32 = 1;
pub const SYSTEM_RAM_HIGH: u32 = 2;

/// The offset of `struct loongson_params` in `struct boot_params`: after
/// three 64-bit table pointers, `smbios_tables`' version (16 bits) and
/// its VGA BIOS address (64, at 8: QEMU's `smbios_tables` and
/// `efi_loongson` are not packed, unlike the tables they point to).
const PARAMS: usize = 3 * 8 + 8 + 8;
/// `loongson_params`' offsets, each from PARAMS itself.
const MEMORY_OFFSET: usize = 0;
const CPU_OFFSET: usize = 8;
/// An entry of the memory map, padded (`parse`).
const MEMORY_ENTRY: usize = 24;

fn read(bytes: &[u8], at: usize, width: usize) -> Option<u64> {
    let field = bytes.get(at..at.checked_add(width)?)?;
    Some(field.iter().rev().fold(0, |value, &byte| value << 8 | u64::from(byte)))
}

/// Reads the tables at the start of `params` (the bytes at BOOT_PARAMS,
/// little-endian as the CPU): the memory map and the CPU's description.
/// None if an offset leads outside them or nothing usable is there.
pub fn parse(params: &[u8]) -> Option<Lefi> {
    let table = |field: usize| -> Option<usize> {
        let offset = read(params, PARAMS + field, 8)?;
        let at = (PARAMS as u64).checked_add(offset)?;
        (at < params.len() as u64).then_some(at as usize)
    };
    let cpu = table(CPU_OFFSET)?;
    let memory = table(MEMORY_OFFSET)?;

    // efi_cpuinfo_loongson: vers (16), processor_id (32), cputype (32),
    // total_node (32), cpu_startup_core_id (16), reserved_cores_mask
    // (16), cpu_clock_freq (32), nr_cpus (32).
    let processor_id = read(params, cpu + 2, 4)? as u32;
    let boot_core = read(params, cpu + 14, 2)? as u16;
    let cpu_hz = read(params, cpu + 18, 4)? as u32;
    let cpus = read(params, cpu + 22, 4)? as u32;
    if cpus == 0 || cpus > MOST_CPUS || u32::from(boot_core) >= cpus {
        return None;
    }

    // efi_memory_map_loongson: vers (16), nr_map (32), mem_freq (32),
    // then entries of node_id (32), mem_type (32), mem_start (64) and
    // mem_size (32, in MiB) - 24 bytes each: the outer structure is
    // packed, the entries' own (`struct mem_map`) is not, so each is
    // padded to its 64-bit alignment.
    let count = read(params, memory + 2, 4)?;
    let mut found = Lefi { memory: [(0, 0); 4], regions: 0, cpus, boot_core, cpu_hz, processor_id };
    for n in 0..count.min(128) as usize {
        let entry = memory + 10 + MEMORY_ENTRY * n;
        let kind = read(params, entry + 4, 4)? as u32;
        let start = read(params, entry + 8, 8)?;
        let size = read(params, entry + 16, 4)? << 20;
        if (kind == SYSTEM_RAM_LOW || kind == SYSTEM_RAM_HIGH) && size != 0 && found.regions < found.memory.len() {
            // A region past the end of the address space is refused, and
            // what lies in the alias is cut off (ports-64-jit-1, from
            // review): the same frames twice would be handed out twice.
            let Some(end) = start.checked_add(size) else { continue };
            let (start, end) = if start < ALIAS.end && end > ALIAS.start {
                if end <= ALIAS.end && start >= ALIAS.start {
                    continue; // all of it the alias
                } else if start < ALIAS.start {
                    (start, ALIAS.start) // what lies below it
                } else {
                    (ALIAS.end, end) // what lies past it
                }
            } else {
                (start, end)
            };
            found.memory[found.regions] = (start, end - start);
            found.regions += 1;
        }
    }
    (found.regions > 0).then_some(found)
}

/// Count's rate from a measurement against the clock: `counted` ticks in
/// `nanoseconds`. To the nearest kHz, as Malta's against its i8254.
pub const fn count_hz(counted: u64, nanoseconds: u64) -> u64 {
    if nanoseconds == 0 {
        return 0;
    }
    let hz = (counted as u128 * 1_000_000_000 / nanoseconds as u128) as u64;
    (hz + 500) / 1000 * 1000
}

/// Where a PCI function's pin arrives: GPEX swizzles the four pins over
/// its four lines by the slot (`pci_swizzle_map_irq_fn`: (slot + pin) mod
/// 4, pins counted from 0), and QEMU wires them to the LIOINTC from
/// `PCI_FIRST_LINE`. `pin` is the configuration space's (1 = INTA#); None
/// for none.
pub const fn pci_line(slot: u8, pin: u8) -> Option<u32> {
    if pin == 0 || pin > 4 {
        return None;
    }
    Some(PCI_FIRST_LINE + (slot as u32 + pin as u32 - 1) % 4)
}

/// Loongson's local I/O interrupt controller: 32 level-triggered inputs,
/// each routed by a byte of its own to cores (bits 0-3) and to one of
/// the core's lines IP2-IP5 (bits 4-7), with one enable mask for all.
/// QEMU wires core n of node 0 (the nth CPU it makes, the boot CPU the
/// first) to bits n.
pub mod liointc {
    pub const REGISTERS: u64 = 0x3FF0_1400;
    /// The route bytes, one per input, from 0.
    pub const ROUTE: u64 = 0x00;
    /// Inputs asking, of those enabled; the enable mask; a write of ones
    /// enables, of ones disables.
    pub const STATUS: u64 = 0x20;
    pub const ENABLED: u64 = 0x24;
    pub const ENABLE: u64 = 0x28;
    pub const DISABLE: u64 = 0x2C;
    /// Inputs asking that are routed to `core`.
    pub const fn core_status(core: u32) -> u64 {
        0x40 + 8 * core as u64
    }
    pub const LINES: u32 = 32;

    /// The route byte for an input to `core`'s line IP(2 + `ip`).
    pub const fn route(core: u32, ip: u32) -> u8 {
        (1 << (core & 3)) | (1 << (4 + (ip & 3)))
    }

    /// The lowest input asking in `status`, if any.
    pub const fn next(status: u32) -> Option<u32> {
        if status == 0 { None } else { Some(status.trailing_zeros()) }
    }
}

/// The inter-processor interrupt registers: per core, a status word that
/// raises the core's IP6 while any of its bits is set (and enabled), a
/// set and a clear word for it, and four 64-bit mailbox words. A
/// starting core waits in the boot ROM for the first mailbox word to
/// name an address, and goes there with sp, gp and a1 from the next
/// three (Linux's `loongson3_boot_secondary`, QEMU's `init_boot_rom`).
pub mod ipi {
    pub const REGISTERS: u64 = 0x3FF0_1000;
    pub const STATUS: u64 = 0x00;
    pub const ENABLE: u64 = 0x04;
    pub const SET: u64 = 0x08;
    pub const CLEAR: u64 = 0x0C;
    /// The mailbox: where to go, the stack, gp, a1.
    pub const ENTRY: u64 = 0x20;
    pub const STACK: u64 = 0x28;
    pub const GP: u64 = 0x30;
    pub const ARGUMENT: u64 = 0x38;

    /// What an IPI asks, a bit of the status word each.
    pub const WAKE: u32 = 1 << 0;
    pub const STOP: u32 = 1 << 1;
    pub const FORGET: u32 = 1 << 2;
    /// Code was made at run time on another CPU (ports-64-jit-1): this
    /// CPU's instruction cache dropped.
    pub const CODE: u32 = 1 << 3;
    pub const ALL: u32 = WAKE | STOP | FORGET | CODE;

    /// The registers of the core whose EBase.CPUNum is `number`: a
    /// node's four cores 0x100 apart, nodes 2^44 apart - the address the
    /// boot ROM computes from its own CPUNum to find its mailbox.
    pub const fn registers(number: u32) -> u64 {
        ((number as u64 / super::CORES_PER_NODE as u64) << 44) | REGISTERS | ((number as u64 % super::CORES_PER_NODE as u64) << 8)
    }

    /// Whose IP6 the registers at `registers(n)` raise, as a CPUNum, on
    /// QEMU 10: QEMU makes the board's CPUs last first (`for (i = cpus -
    /// 1; i >= 0; --i)`), so the nth made has CPUNum `n`, but registers n
    /// are wired to the CPU of loop index n - CPUNum `cpus - 1 - n`. The
    /// mailboxes stay by CPUNum (the boot ROM reads its own). On a real
    /// Loongson-3 both are by core: `Layout::ByCore`. Which it is, the
    /// boot CPU finds by trying (arch/mips64/loongson.rs).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Layout {
        ByCore,
        Reversed,
    }

    /// The registers whose status raises CPUNum `number`'s IP6.
    pub const fn interrupt_registers(layout: Layout, number: u32, cpus: u32) -> u64 {
        match layout {
            Layout::ByCore => registers(number),
            Layout::Reversed => registers(cpus - 1 - number),
        }
    }
}

/// The Goldfish clock's two words as nanoseconds.
pub const fn nanoseconds(low: u32, high: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables as QEMU 10.2's `init_boot_param` lays them out for
    /// `cpus` CPUs and `ram` bytes (hw/mips/loongson3_bootp.c): the
    /// structures each rounded up to 64 bytes, after `boot_params`.
    fn qemus_tables(cpus: u32, ram: u64) -> alloc::vec::Vec<u8> {
        let mut bytes = alloc::vec![0u8; BOOT_PARAMS_SIZE];
        let put = |bytes: &mut [u8], at: usize, value: u64, width: usize| {
            bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
        };
        let boot_params: usize = 3 * 8 + (8 + 8 + 7 * 8) + 2 * 8 + 5 * 8; // efi_loongson + reset, aligned
        let mut at = boot_params.div_ceil(64) * 64;
        put(&mut bytes, 24, 1, 2); // smbios.vers
        // efi_cpuinfo_loongson
        let cpu = at;
        put(&mut bytes, cpu + 2, 0x6305, 4);
        put(&mut bytes, cpu + 6, 0x300, 4);
        put(&mut bytes, cpu + 10, u64::from(cpus.div_ceil(4)), 4);
        put(&mut bytes, cpu + 14, 0, 2);
        put(&mut bytes, cpu + 18, 800_000_000, 4);
        put(&mut bytes, cpu + 22, u64::from(cpus), 4);
        put(&mut bytes, PARAMS + CPU_OFFSET, (cpu - PARAMS) as u64, 8);
        at += (2 + 4 + 4 + 4 + 2 + 2 + 4 + 4 + 64usize).div_ceil(64) * 64;
        // efi_memory_map_loongson
        let memory = at;
        put(&mut bytes, memory + 2, 2, 4);
        put(&mut bytes, memory + 6, 300_000_000, 4);
        put(&mut bytes, memory + 10 + 4, 1, 4);
        put(&mut bytes, memory + 10 + 8, 0, 8);
        put(&mut bytes, memory + 10 + 16, 240, 4);
        put(&mut bytes, memory + 34 + 4, 2, 4);
        put(&mut bytes, memory + 34 + 8, 0x9000_0000, 8);
        put(&mut bytes, memory + 34 + 16, (ram >> 20) - 256, 4);
        put(&mut bytes, PARAMS + MEMORY_OFFSET, (memory - PARAMS) as u64, 8);
        bytes
    }

    #[test]
    fn the_board_is_known_by_its_arguments() {
        assert!(is_board(2, 0xFFFF_FFFF_9FC0_1000));
        assert!(!is_board(2, 0xFFFF_FFFF_8000_2000), "Malta's environment");
        assert!(!is_board(3, 0xFFFF_FFFF_9FC0_1000));
        assert!(!is_board(2, 0x1FC0_1000), "a physical address is not what QEMU gives");
    }

    #[test]
    fn qemus_lefi_tables_are_read() {
        // lp's place in QEMU's (unpacked) boot_params: 24 + 16.
        assert_eq!(PARAMS, 40);
        let found = parse(&qemus_tables(4, 1 << 30)).expect("QEMU's tables");
        assert_eq!(found.cpus, 4);
        assert_eq!(found.boot_core, 0);
        assert_eq!(found.cpu_hz, 800_000_000);
        assert_eq!(found.processor_id, 0x6305);
        assert_eq!(found.regions, 2);
        assert_eq!(found.memory[0], (0, 240 << 20));
        assert_eq!(found.memory[1], (0x9000_0000, 768 << 20), "the RAM past its first 256 MiB, where nothing aliases it");
        let two = parse(&qemus_tables(2, 1600 << 20)).unwrap();
        assert_eq!((two.cpus, two.memory[1].1), (2, 1344 << 20));
    }

    #[test]
    fn bad_tables_are_refused() {
        let mut bytes = qemus_tables(2, 1 << 30);
        bytes[PARAMS + CPU_OFFSET..PARAMS + CPU_OFFSET + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(parse(&bytes), None, "an offset out of the tables");
        let mut bytes = qemus_tables(2, 1 << 30);
        let cpu = PARAMS + read(&bytes, PARAMS + CPU_OFFSET, 8).unwrap() as usize;
        bytes[cpu + 22..cpu + 26].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse(&bytes), None, "no CPUs");
        let mut bytes = qemus_tables(2, 1 << 30);
        bytes[cpu + 14] = 2;
        assert_eq!(parse(&bytes), None, "a boot core that is not among them");
        let mut bytes = qemus_tables(2, 1 << 30);
        let memory = PARAMS + read(&bytes, PARAMS + MEMORY_OFFSET, 8).unwrap() as usize;
        bytes[memory + 10 + 4] = 3;
        bytes[memory + 34 + 4] = 4;
        assert_eq!(parse(&bytes), None, "no RAM among the regions");
        assert_eq!(parse(&bytes[..40]), None, "cut short");
        let mut bytes = qemus_tables(2, 1 << 30);
        bytes[cpu + 22..cpu + 26].copy_from_slice(&(MOST_CPUS + 1).to_le_bytes());
        assert_eq!(parse(&bytes), None, "more CPUs than a board has");
    }

    /// ports-64-jit-1 (from review): a region past the end of the
    /// address space is skipped; one reaching into the alias of the
    /// first 256 MiB is cut to what lies outside it.
    #[test]
    fn lefi_regions_outside_the_alias_and_the_address_space() {
        let memory_at = |bytes: &[u8]| PARAMS + read(bytes, PARAMS + MEMORY_OFFSET, 8).unwrap() as usize;
        let with_second = |start: u64, mib: u64| {
            let mut bytes = qemus_tables(2, 1 << 30);
            let memory = memory_at(&bytes);
            bytes[memory + 34 + 8..memory + 34 + 16].copy_from_slice(&start.to_le_bytes());
            bytes[memory + 34 + 16..memory + 34 + 20].copy_from_slice(&(mib as u32).to_le_bytes());
            parse(&bytes).unwrap()
        };
        let past_the_end = with_second(u64::MAX - (1 << 20), 2);
        assert_eq!(past_the_end.regions, 1, "a region wrapping past the end");
        let inside = with_second(0x8000_0000, 256);
        assert_eq!(inside.regions, 1, "a region that is all alias");
        let reaching_past = with_second(0x8000_0000, 1024);
        assert_eq!(reaching_past.memory[1], (0x9000_0000, 768 << 20), "cut to what lies past the alias");
        let reaching_in = with_second(0x7000_0000, 512);
        assert_eq!(reaching_in.memory[1], (0x7000_0000, 256 << 20), "cut to what lies below the alias");
        assert_eq!(with_second(0x9000_0000, 768).memory[1], (0x9000_0000, 768 << 20), "QEMU's own, unchanged");
    }

    #[test]
    fn counts_rate_is_measured_against_the_clock() {
        assert_eq!(count_hz(20_000_000, 50_000_000), 400_000_000);
        assert_eq!(count_hz(20_000_123, 50_000_000), 400_002_000);
        assert_eq!(count_hz(1, 0), 0);
    }

    #[test]
    fn pci_pins_are_swizzled_over_four_lines() {
        assert_eq!(pci_line(0, 1), Some(2));
        assert_eq!(pci_line(1, 1), Some(3), "slot 1's INTA# on the second line");
        assert_eq!(pci_line(3, 1), Some(5));
        assert_eq!(pci_line(4, 1), Some(2), "slot 4 wraps");
        assert_eq!(pci_line(2, 3), Some(2), "(2 + 2) mod 4");
        assert_eq!(pci_line(1, 4), Some(2));
        assert_eq!(pci_line(1, 0), None);
        assert_eq!(pci_line(1, 5), None);
    }

    #[test]
    fn the_liointc_is_routed_by_byte() {
        assert_eq!(liointc::route(0, 0), 0x11, "core 0, IP2");
        assert_eq!(liointc::route(1, 0), 0x12);
        assert_eq!(liointc::route(3, 3), 0x88);
        assert_eq!(liointc::core_status(0), 0x40);
        assert_eq!(liointc::core_status(3), 0x58);
        assert_eq!(liointc::next(0), None);
        assert_eq!(liointc::next(0b1100), Some(2));
        assert_eq!(liointc::next(1 << 31), Some(31));
    }

    #[test]
    fn the_ipi_registers_are_found_by_core() {
        use ipi::*;
        assert_eq!(registers(0), 0x3FF0_1000);
        assert_eq!(registers(1), 0x3FF0_1100);
        assert_eq!(registers(3), 0x3FF0_1300);
        assert_eq!(registers(4), 0x1000_3FF0_1000, "node 1's first core");
        assert_eq!(registers(6), 0x1000_3FF0_1200);
        // The mailbox words the boot ROM reads: FN, SP, GP, A1.
        assert_eq!((ENTRY, STACK, GP, ARGUMENT), (0x20, 0x28, 0x30, 0x38));
        assert_eq!((STATUS, ENABLE, SET, CLEAR), (0, 4, 8, 0xC));
        assert_eq!(interrupt_registers(Layout::ByCore, 1, 4), 0x3FF0_1100);
        assert_eq!(interrupt_registers(Layout::Reversed, 1, 4), 0x3FF0_1200);
        assert_eq!(interrupt_registers(Layout::Reversed, 3, 4), 0x3FF0_1000, "QEMU's boot CPU of four");
        assert_eq!(interrupt_registers(Layout::Reversed, 0, 1), 0x3FF0_1000);
        assert_eq!(ALL, 15);
    }

    #[test]
    fn the_clock_is_two_words() {
        assert_eq!(nanoseconds(0x8000_0000, 1), 0x1_8000_0000);
        assert_eq!(nanoseconds(5, 0), 5);
    }
}
