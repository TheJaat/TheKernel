//! PCI: finding the devices on the bus, and what each one needs.
//!
//! Every PCI function has a 256-byte configuration space: who made it
//! (vendor, device), what it is (class), where its registers are (the
//! BARs - base address registers), and a linked list of capabilities.
//! The firmware has already assigned every BAR an address; the kernel
//! reads them, sizes them, and turns them into capabilities of its own:
//! an I/O port range, a memory object, an interrupt.
//!
//! How configuration space is reached is the platform's business (on a
//! PC, ports 0xCF8 and 0xCFC); this module only needs `ConfigSpace`, so
//! it is tested on the host against a simulated bus.
//!
//! Interrupts: a PCI device's legacy interrupt pin is wired, through the
//! chipset, to an I/O APIC input that only the ACPI tables' AML code can
//! name, and it is level-triggered - it stays asserted until the driver
//! services the device. MSI-X avoids both problems: the device raises an
//! interrupt by writing a message - a vector - straight to a CPU's local
//! APIC, like a memory write. No routing, no shared lines, and each
//! message is one event (edge-like). It is what modern devices use.
//! MSI, its older form, does the same with one message (or a few) set
//! up in configuration space itself rather than in a table in a BAR:
//! what SATA controllers commonly have. The kernel sets up either.

use alloc::vec::Vec;
use core::ops::Range;

/// Bus, device (0-31) and function (0-7): where a function is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl Address {
    /// Its requester ID: how a message or DMA from it names it on the
    /// bus (bus << 8 | device << 3 | function) - what GICv3's ITS tells
    /// devices apart by (K207).
    pub fn requester(&self) -> u16 {
        u16::from(self.bus) << 8 | u16::from(self.device & 0x1F) << 3 | u16::from(self.function & 7)
    }

    /// The function a requester ID names (what an IOMMU's fault record
    /// says).
    pub const fn from_requester(id: u16) -> Address {
        Address { bus: (id >> 8) as u8, device: ((id >> 3) & 0x1F) as u8, function: (id & 7) as u8 }
    }
}

impl core::fmt::Display for Address {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

/// Reads and writes of configuration space, in aligned 32-bit words -
/// and, for a configuration window (prt-2), 8- and 16-bit writes.
pub trait ConfigSpace {
    fn read32(&mut self, address: Address, offset: u8) -> u32;
    fn write32(&mut self, address: Address, offset: u8, value: u32);
    /// The byte at `offset` alone, and the aligned 16 bits at `offset`
    /// alone. No default made of read32 and write32: writing a whole word
    /// back writes its other bytes too, and a register whose bits clear
    /// when written with 1 (a status register, many chipsets' own) would
    /// lose what it held. Each way of reaching the space does the narrow
    /// access itself, as AML's ByteAcc and WordAcc fields ask.
    fn write8(&mut self, address: Address, offset: u8, value: u8);
    fn write16(&mut self, address: Address, offset: u8, value: u16);

    fn read16(&mut self, address: Address, offset: u8) -> u16 {
        (self.read32(address, offset & !3) >> ((offset & 2) * 8)) as u16
    }

    fn read8(&mut self, address: Address, offset: u8) -> u8 {
        (self.read32(address, offset & !3) >> ((offset & 3) * 8)) as u8
    }
}

const VENDOR: u8 = 0x00;
const COMMAND: u8 = 0x04;
const STATUS: u8 = 0x06;
const CLASS: u8 = 0x08;
const HEADER_TYPE: u8 = 0x0E;
const BAR0: u8 = 0x10;
const CAPABILITIES: u8 = 0x34;
/// Which pin the function interrupts on: 1-4 for INTA#-INTD#, 0 for none (K14).
pub const INTERRUPT_PIN: u8 = 0x3D;

/// Command register bits.
pub const COMMAND_IO: u16 = 1 << 0;
pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
/// Legacy (pin) interrupts off: MSI-X or MSI only.
pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;

const STATUS_CAPABILITIES: u16 = 1 << 4;
pub const CAPABILITY_MSIX: u8 = 0x11;
pub const CAPABILITY_MSI: u8 = 0x05;
/// PCI Power Management (K83): the D-states.
pub const CAPABILITY_PM: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub address: Address,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
}

/// Every function on every bus. Brute force - 256 buses x 32 devices -
/// rather than following bridges: simpler, and still only a few thousand
/// reads, once, at boot.
pub fn scan(config: &mut impl ConfigSpace) -> Vec<Device> {
    scan_buses(config, 0..=255)
}

/// `scan`, of the buses `buses` only: an ECAM's (K167) may be fewer.
pub fn scan_buses(config: &mut impl ConfigSpace, buses: core::ops::RangeInclusive<u8>) -> Vec<Device> {
    let mut found = Vec::new();
    for bus in buses {
        for device in 0..32u8 {
            let first = Address { bus, device, function: 0 };
            if config.read16(first, VENDOR) == 0xFFFF {
                continue; // nothing in this slot
            }
            // Bit 7 of the header type: more than one function.
            let functions = if config.read8(first, HEADER_TYPE) & 0x80 != 0 { 8 } else { 1 };
            for function in 0..functions {
                let address = Address { bus, device, function };
                let id = config.read32(address, VENDOR);
                if id & 0xFFFF == 0xFFFF {
                    continue;
                }
                let class = config.read32(address, CLASS);
                found.push(Device {
                    address,
                    vendor: id as u16,
                    device: (id >> 16) as u16,
                    class: (class >> 24) as u8,
                    subclass: (class >> 16) as u8,
                    prog_if: (class >> 8) as u8,
                    header_type: config.read8(address, HEADER_TYPE) & 0x7F,
                });
            }
        }
    }
    found
}

/// Where a BAR points, and how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    Io { base: u32, size: u32 },
    Memory { base: u64, size: u64, prefetchable: bool },
}

/// The function's vendor and device ids, read again: for code that has
/// its address but not the scan's record.
pub fn ids(config: &mut impl ConfigSpace, address: Address) -> (u16, u16) {
    let id = config.read32(address, VENDOR);
    (id as u16, (id >> 16) as u16)
}

pub fn command(config: &mut impl ConfigSpace, address: Address) -> u16 {
    config.read16(address, COMMAND)
}

/// Writes the command register. The status register shares its word,
/// and its bits are cleared by writing 1 - so the word is written with
/// status 0, which changes nothing there.
pub fn set_command(config: &mut impl ConfigSpace, address: Address, value: u16) {
    config.write32(address, COMMAND, u32::from(value));
}

/// BAR `index` (0-5) of an ordinary device (header type 0): None if it
/// is unused. A 64-bit memory BAR takes two slots; `index` must be the
/// first.
///
/// The size is found the standard way: write all ones, read back which
/// bits stuck - the device hard-wires the low bits of its size to zero -
/// and put the original back. Decoding is off meanwhile, so the device
/// never answers at the all-ones address.
pub fn bar(config: &mut impl ConfigSpace, address: Address, index: u8) -> Option<Bar> {
    if index > 5 {
        return None;
    }
    let offset = BAR0 + 4 * index;
    let saved_command = command(config, address);
    set_command(config, address, saved_command & !(COMMAND_IO | COMMAND_MEMORY));

    let probe = |config: &mut dyn FnMut(u8, Option<u32>) -> u32, offset: u8| {
        let original = config(offset, None);
        config(offset, Some(u32::MAX));
        let mask = config(offset, None);
        config(offset, Some(original));
        (original, mask)
    };
    let mut access = |offset: u8, value: Option<u32>| match value {
        Some(value) => {
            config.write32(address, offset, value);
            0
        }
        None => config.read32(address, offset),
    };

    let (original, mask) = probe(&mut access, offset);
    let result = if mask == 0 {
        None
    } else if original & 1 == 1 {
        // I/O: bits 1:0 are flags; ports are 16-bit, whatever the BAR.
        let size = (!(mask & !0x3) & 0xFFFF).wrapping_add(1);
        Some(Bar::Io { base: original & !0x3, size })
    } else {
        let prefetchable = original & 0x8 != 0;
        let low_base = u64::from(original & !0xF);
        let low_mask = u64::from(mask & !0xF);
        if (original >> 1) & 0x3 == 0x2 && index < 5 {
            // 64-bit: the next BAR is the high half.
            let (high, high_mask) = probe(&mut access, offset + 4);
            let base = low_base | u64::from(high) << 32;
            let mask = low_mask | u64::from(high_mask) << 32;
            Some(Bar::Memory { base, size: (!mask).wrapping_add(1), prefetchable })
        } else {
            let size = (!(low_mask as u32)).wrapping_add(1);
            Some(Bar::Memory { base: low_base, size: u64::from(size), prefetchable })
        }
    };
    set_command(config, address, saved_command);
    result.filter(|bar| !matches!(bar, Bar::Io { size: 0, .. } | Bar::Memory { size: 0, .. }))
}

/// A function's expansion ROM BAR: an ordinary function's at 0x30, a
/// bridge's at 0x38.
const ROM_BAR: u8 = 0x30;
const BRIDGE_ROM_BAR: u8 = 0x38;
/// The ROM BAR's address, bits 31:11 (bit 0 enables it; written 0 while
/// sizing).
const ROM_ADDRESS: u32 = 0xFFFF_F800;

/// Where the firmware placed a function's expansion ROM (bus addresses),
/// if it did (platform-dev-1: no platform device may be given its
/// pages). Sized as a BAR is - all ones written, read back, the original
/// put back - with the enable bit clear and memory decoding off
/// meanwhile, so the ROM never answers at the all-ones address.
pub fn rom_bar(config: &mut impl ConfigSpace, address: Address, header_type: u8) -> Option<Range<u64>> {
    let offset = match header_type & 0x7F {
        0 => ROM_BAR,
        1 => BRIDGE_ROM_BAR,
        _ => return None,
    };
    let original = config.read32(address, offset);
    if original & ROM_ADDRESS == 0 {
        return None;
    }
    let saved_command = command(config, address);
    set_command(config, address, saved_command & !(COMMAND_IO | COMMAND_MEMORY));
    config.write32(address, offset, ROM_ADDRESS);
    let mask = config.read32(address, offset) & ROM_ADDRESS;
    config.write32(address, offset, original);
    set_command(config, address, saved_command);
    if mask == 0 {
        return None;
    }
    let base = u64::from(original & ROM_ADDRESS);
    Some(base..base + u64::from((!mask).wrapping_add(1)))
}

/// A PCI-to-PCI bridge's memory windows (bus addresses): the memory
/// one and the prefetchable one (its upper halves if 64-bit), each if
/// open - its base not above its limit (platform-dev-1: the devices
/// behind it answer there, enumerated or not).
pub fn bridge_windows(config: &mut impl ConfigSpace, address: Address) -> Vec<Range<u64>> {
    let mut windows = Vec::new();
    let memory = config.read32(address, BRIDGE_MEMORY);
    let (base, limit) = (u64::from(memory & 0xFFF0) << 16, u64::from(memory & 0xFFF0_0000) | (BRIDGE_GRANULE - 1));
    if base <= limit {
        windows.push(base..limit + 1);
    }
    let prefetch = config.read32(address, BRIDGE_PREFETCH);
    let (mut base, mut limit) = (u64::from(prefetch & 0xFFF0) << 16, u64::from(prefetch & 0xFFF0_0000) | (BRIDGE_GRANULE - 1));
    if prefetch & 0xF == 1 {
        base |= u64::from(config.read32(address, BRIDGE_PREFETCH_BASE_HIGH)) << 32;
        limit |= u64::from(config.read32(address, BRIDGE_PREFETCH_LIMIT_HIGH)) << 32;
    }
    if base <= limit {
        windows.push(base..limit.saturating_add(1));
    }
    windows
}

/// Why a memory BAR, as the CPU sees it (`range`), cannot be believed:
/// any byte of it in RAM (`memory`: the firmware's map's RAM of every
/// kind, `MemoryRegion::is_ram`; followups-1), or past
/// this machine's addresses (`limit`) - a lying device, or firmware,
/// whose BAR would give a driver the kernel's memory, or an alias of it
/// (the third review of platform-dev-1). None: it can.
pub fn bar_lie(range: &Range<u64>, memory: &[Range<u64>], limit: u64) -> Option<&'static str> {
    if range.end > limit || range.end < range.start {
        Some("past this machine's physical addresses")
    } else if memory.iter().any(|m| m.start < range.end && range.start < m.end) {
        Some("in RAM the firmware's map names")
    } else {
        None
    }
}

/// `bar_lie`'s reason once a `RamList` had to join RAM ranges with a gap
/// between them (a map longer than the list): the BAR is in RAM, or in
/// one of the gaps joined.
pub const IN_RAM_OR_JOINED: &str = "in RAM the firmware's map names, or between two of its RAM ranges joined (the map is longer than kept)";

/// The RAM the firmware's map names, as `bar_lie` checks BARs against it
/// (bugfix-3-1): at most N ranges, kept in address order, whatever order
/// the map is in. A region is joined to every kept range it touches or
/// overlaps - a map runs RAM of different kinds side by side (the
/// loader's, usable, ACPI's), so hundreds of regions keep to a few
/// ranges. With N kept and a new one apart from all, the two neighbours
/// with the smallest gap between them are joined, gap and all: the list
/// then covers the fewest bytes that are not RAM, and a big hole (a PC's
/// 32-bit PCI window below 4 GiB) is joined over only once every smaller
/// gap has been. A BAR in a gap joined is refused (fail closed); one in
/// any gap not joined is believed. followups-1's list of 128 left a
/// longer map's rest unchecked.
pub struct RamList<const N: usize> {
    ranges: [Range<u64>; N],
    count: usize,
    /// The largest gap joined over to keep within N (0: none).
    joined_gap: u64,
}

impl<const N: usize> RamList<N> {
    pub const fn new() -> RamList<N> {
        RamList { ranges: [const { 0..0 }; N], count: 0, joined_gap: 0 }
    }

    /// Region `region` of the firmware's map: kept if it is RAM, of any
    /// kind (`MemoryRegion::is_ram`).
    pub fn note(&mut self, region: &crate::bootinfo::MemoryRegion) {
        if region.is_ram() {
            self.add(region.base..region.base.saturating_add(region.length));
        }
    }

    /// RAM at `range`: joined to every kept range it touches or overlaps,
    /// then put in its place in address order; with N kept already, the
    /// closest two neighbours (the new one among them) are joined first.
    /// An empty range is nothing.
    pub fn add(&mut self, range: Range<u64>) {
        if range.start >= range.end || N == 0 {
            return;
        }
        let mut range = range;
        let mut i = 0;
        while i < self.count {
            let kept = &self.ranges[i];
            if kept.start <= range.end && range.start <= kept.end {
                range = kept.start.min(range.start)..kept.end.max(range.end);
                self.remove(i);
            } else {
                i += 1;
            }
        }
        // Where it goes: the kept ranges are apart from it now, in order.
        let at = self.ranges[..self.count].partition_point(|kept| kept.end < range.start);
        if self.count == N {
            // The N + 1 ranges in order, `range` at `at`: the pair with the
            // smallest gap.
            let nth = |k: usize| -> &Range<u64> {
                if k < at {
                    &self.ranges[k]
                } else if k == at {
                    &range
                } else {
                    &self.ranges[k - 1]
                }
            };
            let (mut best, mut gap) = (0, u64::MAX);
            for k in 0..N {
                let between = nth(k + 1).start - nth(k).end;
                if between < gap {
                    (best, gap) = (k, between);
                }
            }
            self.joined_gap = self.joined_gap.max(gap);
            if best + 1 == at {
                // The one before it and the new one.
                range.start = self.ranges[at - 1].start;
                self.remove(at - 1);
                self.insert(at - 1, range);
            } else if best == at {
                // The new one and the one after it.
                range.end = self.ranges[at].end;
                self.ranges[at] = range;
            } else {
                // Two kept ones: joined, and a place made for the new one.
                let (k, l) = if best < at { (best, best + 1) } else { (best - 1, best) };
                self.ranges[k].end = self.ranges[l].end;
                self.remove(l);
                let at = if l < at { at - 1 } else { at };
                self.insert(at, range);
            }
        } else {
            self.insert(at, range);
        }
    }

    fn remove(&mut self, i: usize) {
        self.ranges[i..self.count].rotate_left(1);
        self.count -= 1;
    }

    fn insert(&mut self, i: usize, range: Range<u64>) {
        self.ranges[self.count] = range;
        self.ranges[i..=self.count].rotate_right(1);
        self.count += 1;
    }

    /// The largest gap between RAM regions joined over to keep within N
    /// ranges; None if the map fitted.
    pub fn joined(&self) -> Option<u64> {
        (self.joined_gap > 0).then_some(self.joined_gap)
    }

    /// The ranges kept, in address order.
    pub fn kept(&self) -> &[Range<u64>] {
        &self.ranges[..self.count]
    }

    /// Why a memory BAR at `range` cannot be believed (`bar_lie`) against
    /// this RAM and `also` (the kernel's image). None: it can.
    pub fn lie(&self, range: &Range<u64>, also: &[Range<u64>], limit: u64) -> Option<&'static str> {
        match bar_lie(range, self.kept(), limit) {
            Some(why) if why == "in RAM the firmware's map names" && self.joined().is_some() => Some(IN_RAM_OR_JOINED),
            Some(why) => Some(why),
            None => bar_lie(range, also, limit),
        }
    }
}

/// Points memory BAR `index` at `base` (on the bus), both halves of a
/// 64-bit one (K167: no firmware has, on a machine started without it).
/// Decoding must be off: the caller's, before the device is used.
pub fn set_bar(config: &mut impl ConfigSpace, address: Address, index: u8, base: u64, wide: bool) {
    let offset = BAR0 + 4 * index;
    config.write32(address, offset, base as u32);
    if wide {
        config.write32(address, offset + 4, (base >> 32) as u32);
    }
}

/// Where in an ECAM (PCI Express's configuration space in memory) a
/// function's register is, from the start of `first_bus`'s: a MiB a
/// bus, 32 KiB a device, 4 KiB a function (K167).
pub fn ecam_offset(address: Address, first_bus: u8, offset: u16) -> u64 {
    u64::from(address.bus - first_bus) << 20 | u64::from(address.device & 0x1F) << 15 | u64::from(address.function & 7) << 12 | u64::from(offset & 0xFFF)
}

/// A window of addresses a host bridge passes on to its bus, from which
/// BARs are given places (K167): on a machine no firmware set up, the
/// kernel puts every device's registers somewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The window's first address on the bus, and the CPU's for it.
    pub pci: u64,
    pub cpu: u64,
    pub size: u64,
    /// The next address not yet given.
    next: u64,
}

impl Window {
    pub fn new(pci: u64, cpu: u64, size: u64) -> Window {
        Window { pci, cpu, size, next: pci }
    }

    /// A place for a BAR of `size` bytes (a power of two), aligned to
    /// it as a BAR must be: its address on the bus. None if the window
    /// has no room left.
    pub fn place(&mut self, size: u64) -> Option<u64> {
        if !size.is_power_of_two() {
            return None;
        }
        let at = self.next.checked_next_multiple_of(size)?;
        let end = at.checked_add(size)?;
        if end > self.pci + self.size {
            return None;
        }
        self.next = end;
        Some(at)
    }

    /// The CPU's address for `pci`, if it is in the window.
    pub fn to_cpu(&self, pci: u64) -> Option<u64> {
        (pci >= self.pci && pci - self.pci < self.size).then(|| self.cpu + (pci - self.pci))
    }
}

/// PCI-to-PCI bridges (header type 1), numbered and given windows by
/// the kernel (K207): firmware does it on a PC, but a machine started
/// without firmware (QEMU's `virt` with `-kernel`) leaves every bridge
/// at bus 0 to 0, so nothing behind one can be seen.
///
/// Bus numbers first, depth first, as firmware gives them: a bridge's
/// secondary bus is the next number free, and its subordinate the
/// highest number behind it. Then memory: each bridge's window is
/// sized for everything behind it - its devices' memory BARs and its
/// own bridges' windows - and placed in `window`, and the BARs inside
/// it. A window is a power of two, at least the 1 MiB a bridge's
/// window counts in, aligned to its size: placed largest first, the
/// things in it then need no gaps. Every memory BAR behind a bridge
/// goes in the bridge's one memory window, below 4 GiB: a 64-bit or
/// prefetchable BAR may live there too, and the prefetchable window is
/// left shut. I/O BARs behind a bridge go in its I/O window, placed in
/// `io` - the host bridge's I/O window, where there is one - each in a
/// 4 KiB page of its own (`IO_SLOT`); without `io`, I/O windows stay shut.
///
/// Devices on `first` itself are not placed here: the caller places
/// theirs as it always has, after this, from what is left of `window`.
pub fn assign_bridges(config: &mut impl ConfigSpace, first: u8, last: u8, window: &mut Window, io: Option<&mut Window>) -> Bridges {
    let mut done = Bridges { last_bus: first, bridges: 0, placed: 0, dropped: 0 };
    let mut next = first.checked_add(1);
    let items = number(config, first, last, true, &mut next, &mut done);
    // The root bus's own things (its bridges) in the caller's windows.
    place_all(config, &items, Some(window), io, &mut done);
    done
}

/// What `assign_bridges` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bridges {
    /// The highest bus number given (the first bus if none was).
    pub last_bus: u8,
    pub bridges: usize,
    /// BARs behind bridges given a place; and those not (no room).
    pub placed: usize,
    pub dropped: usize,
}

const BRIDGE_BUSES: u8 = 0x18;
const BRIDGE_IO: u8 = 0x1C;
const BRIDGE_MEMORY: u8 = 0x20;
const BRIDGE_PREFETCH: u8 = 0x24;
const BRIDGE_PREFETCH_BASE_HIGH: u8 = 0x28;
const BRIDGE_PREFETCH_LIMIT_HIGH: u8 = 0x2C;
const BRIDGE_IO_HIGH: u8 = 0x30;
/// A bridge's memory window counts in MiB.
const BRIDGE_GRANULE: u64 = 1 << 20;
/// A bridge's I/O window counts in 4 KiB.
const BRIDGE_IO_GRANULE: u64 = 1 << 12;
/// What an I/O BAR is given where the kernel places them (K207): a
/// 4 KiB page of ports of its own, whatever its size (at most 256). On
/// a machine whose ports are memory (AArch64), a driver is given its
/// ports by the page, and must not be given another device's with them.
/// So with AArch64's 16 KiB pages it is 16 KiB (three in the 64 KiB of
/// ports, past the legacy first 4 KiB), and with 64 KiB pages the whole
/// port space is one page, which no device is given: no I/O BARs, only
/// memory BARs, which every modern device has (K205).
pub const IO_SLOT: u64 = if crate::memory::addr::PAGE_SIZE > 1 << 12 { crate::memory::addr::PAGE_SIZE } else { 1 << 12 };

/// A thing to be placed: a device's BAR (memory, or I/O), or a bridge's
/// windows with what is behind them.
#[derive(Debug)]
enum Item {
    Bar { address: Address, index: u8, size: u64, wide: bool, io: bool },
    Bridge { address: Address, memory: u64, io: u64, inside: Vec<Item> },
}

impl Item {
    /// What it needs of a memory window (`io` false) or an I/O one.
    fn size(&self, of_io: bool) -> u64 {
        match self {
            Item::Bar { size, io, .. } => {
                if *io == of_io {
                    *size
                } else {
                    0
                }
            }
            Item::Bridge { memory, io, .. } => {
                if of_io {
                    *io
                } else {
                    *memory
                }
            }
        }
    }
}

/// A bridge's control register (type 1 header, 16 bits at 0x3E).
pub const BRIDGE_CONTROL: u8 = 0x3E;
/// Its VGA enable: the bridge forwards the legacy VGA ranges (memory
/// 0xA0000-0xBFFFF, the VGA ports) to its secondary side.
pub const BRIDGE_VGA_ENABLE: u16 = 1 << 3;
/// The legacy VGA memory window.
pub const LEGACY_VGA: core::ops::Range<u64> = 0xA_0000..0xC_0000;

/// Whether function `address` is the device that shows the boot
/// framebuffer at `framebuffer` (a CPU physical address): it decodes
/// memory, and one of its memory BARs, `bars` (CPU addresses, as sized),
/// holds it - or, for the legacy VGA window, it is a VGA-compatible
/// controller (class 03, subclass 00) with every bridge above it, at
/// most `BRIDGES_MAX`, forwarding VGA (the tenth review: as the pin
/// swizzle's walk; `bridges`, the boot scan's, as `bridge_above` takes
/// them since boot-12). Its bus mastering is the one the firmware's is kept for
/// (k221-rest-2's ninth review): an integrated GPU may scan its screen
/// out of memory.
pub fn shows_framebuffer(config: &mut impl ConfigSpace, bridges: &[Address], address: Address, bars: &[Option<Bar>; 6], framebuffer: u64) -> bool {
    // A function not decoding memory shows nothing (k221-rest-2's tenth
    // review: its BAR may still say an address the screen is at).
    if command(config, address) & COMMAND_MEMORY == 0 {
        return false;
    }
    let in_bar = bars.iter().any(|bar| match *bar {
        Some(Bar::Memory { base, size, .. }) => (base..base.saturating_add(size)).contains(&framebuffer),
        _ => false,
    });
    if in_bar {
        return true;
    }
    if !LEGACY_VGA.contains(&framebuffer) {
        return false;
    }
    let class = config.read32(address, 0x08) >> 16;
    if class != 0x0300 {
        return false;
    }
    let mut bus = address.bus;
    for _ in 0..=BRIDGES_MAX {
        match bridge_above(config, bridges, bus) {
            None => return true,
            Some(bridge) => {
                if config.read16(bridge, BRIDGE_CONTROL) & BRIDGE_VGA_ENABLE == 0 {
                    return false;
                }
                bus = bridge.bus;
            }
        }
    }
    false
}

/// The PCI-to-PCI bridges (header type 1) among `devices` - a `scan`'s:
/// the candidates `bridge_above` looks at.
pub fn bridges(devices: &[Device]) -> Vec<Address> {
    devices.iter().filter(|d| d.header_type & 0x7F == 1).map(|d| d.address).collect()
}

/// The bridge whose secondary bus is `bus`: one of `bridges` (the boot
/// scan's, `bridges`) on some other bus; None for a root bus. Every
/// bridge is looked at - firmware numbers bridges depth first, but
/// nothing says it must - its bus numbers read now. Only the bridges
/// already found, not every slot of every bus again: that was 8160
/// reads, two port accesses each, and under KVM some 100 ms a call -
/// init asked twice for each held driver, and waited 0.2 s at every
/// boot (boot-12).
pub fn bridge_above(config: &mut impl ConfigSpace, bridges: &[Address], bus: u8) -> Option<Address> {
    bridges.iter().copied().find(|&address| {
        address.bus != bus && config.read8(address, HEADER_TYPE) & 0x7F == 1 && (config.read32(address, BRIDGE_BUSES) >> 8) as u8 == bus
    })
}

/// The last bus behind root bus `root`'s bridges, as firmware numbered
/// them (k171-3: pseries's SLOF numbers the bridges behind its host
/// bridge, and a scan of the root bus alone missed what is behind them):
/// the highest subordinate bus of a bridge on `root` whose numbers make
/// sense - its primary bus `root`, its secondary past `root`, its
/// subordinate not before its secondary - up to `limit`. `root` if
/// there is none, or none is numbered yet.
pub fn last_bus_behind(config: &mut impl ConfigSpace, root: u8, limit: u8) -> u8 {
    let mut last = root;
    for device in 0..32u8 {
        for address in functions(config, root, device) {
            if config.read8(address, HEADER_TYPE) & 0x7F != 1 {
                continue;
            }
            let buses = config.read32(address, BRIDGE_BUSES);
            let (primary, secondary, subordinate) = (buses as u8, (buses >> 8) as u8, (buses >> 16) as u8);
            if primary == root && secondary > root && subordinate >= secondary {
                last = last.max(subordinate.min(limit));
            }
        }
    }
    last
}

/// Bridges a pin is followed up through, at most: a chain longer than
/// this is a loop in what the bridges say.
pub const BRIDGES_MAX: u8 = 8;

/// Where the pin `pin` (1-4, INTA#-INTD#) of the function at `address`
/// arrives on a root bus (K14): each PCI-to-PCI bridge on the way passes
/// it up as its own pin, rotated by the slot below it - the PCI-to-PCI
/// bridge specification's swizzle, pin' = (pin - 1 + slot) mod 4 + 1.
/// Returns (the root bus, the slot there - the topmost bridge's, or the
/// function's own if it is on a root bus - the pin there, how many
/// bridges were crossed); None for a pin out of range or a chain longer
/// than `BRIDGES_MAX`.
///
/// A bridge's own `_PRT`, if it has one, is power's to apply (K14's
/// bridges: `path_to_root` gives it the bridges, aml::routing::route_path
/// decides); this is the whole swizzle, for power's `Route`.
pub fn pin_at_root(config: &mut impl ConfigSpace, bridges: &[Address], address: Address, pin: u8) -> Option<(u8, u8, u8, u8)> {
    if !(1..=4).contains(&pin) {
        return None;
    }
    let (mut bus, mut slot, mut pin) = (address.bus, address.device, pin);
    for hops in 0..=BRIDGES_MAX {
        let Some(bridge) = bridge_above(config, bridges, bus) else {
            return Some((bus, slot, pin, hops));
        };
        pin = swizzle(slot, pin);
        (bus, slot) = (bridge.bus, bridge.device);
    }
    None
}

/// The PCI-to-PCI bridges above the function at `address`, from the root
/// bus down (K14's bridges, for power's `RoutePath`): the root bus, and
/// each bridge's address, the first on the root bus. Empty for a
/// function on a root bus; None for a chain longer than `BRIDGES_MAX`
/// (bridges that loop).
pub fn path_to_root(config: &mut impl ConfigSpace, bridges: &[Address], address: Address) -> Option<(u8, Vec<Address>)> {
    let mut path = Vec::new();
    let mut bus = address.bus;
    while let Some(bridge) = bridge_above(config, bridges, bus) {
        if path.len() == usize::from(BRIDGES_MAX) {
            return None;
        }
        path.push(bridge);
        bus = bridge.bus;
    }
    path.reverse();
    Some((bus, path))
}

/// One bridge's swizzle: the pin (1-4) a function in `slot` behind it
/// raises comes out of the bridge as this pin.
pub fn swizzle(slot: u8, pin: u8) -> u8 {
    (pin - 1 + slot) % 4 + 1
}

/// The functions in a slot: one, or eight if the first says so.
fn functions(config: &mut impl ConfigSpace, bus: u8, device: u8) -> Vec<Address> {
    let first = Address { bus, device, function: 0 };
    if config.read16(first, VENDOR) == 0xFFFF {
        return Vec::new();
    }
    let count = if config.read8(first, HEADER_TYPE) & 0x80 != 0 { 8 } else { 1 };
    (0..count).map(|function| Address { bus, device, function }).filter(|&a| config.read16(a, VENDOR) != 0xFFFF).collect()
}

/// A window's size for what is behind a bridge: a power of two, at
/// least `granule`; 0 for nothing.
fn window_for(needed: u64, granule: u64) -> u64 {
    if needed == 0 {
        0
    } else {
        needed.max(granule).next_power_of_two()
    }
}

/// Numbers the bridges on `bus` and behind them, and returns what is to
/// be placed in windows for `bus`'s things: its bridges always, and -
/// not on the first bus (`root`: its devices are the caller's) - its
/// devices' BARs.
fn number(config: &mut impl ConfigSpace, bus: u8, last: u8, root: bool, next: &mut Option<u8>, done: &mut Bridges) -> Vec<Item> {
    let mut items = Vec::new();
    for device in 0..32u8 {
        for address in functions(config, bus, device) {
            match config.read8(address, HEADER_TYPE) & 0x7F {
                1 => {
                    let Some(secondary) = next.filter(|&n| n <= last) else {
                        // No bus number left: the bridge stays shut.
                        continue;
                    };
                    *next = secondary.checked_add(1);
                    done.bridges += 1;
                    done.last_bus = done.last_bus.max(secondary);
                    // Keep the latency timer (bits 31:24); everything
                    // behind it may be reached while it is numbered.
                    let keep = config.read32(address, BRIDGE_BUSES) & 0xFF00_0000;
                    config.write32(address, BRIDGE_BUSES, keep | u32::from(last) << 16 | u32::from(secondary) << 8 | u32::from(bus));
                    let inside = number(config, secondary, last, false, next, done);
                    let subordinate = next.map_or(last, |n| n - 1);
                    config.write32(address, BRIDGE_BUSES, keep | u32::from(subordinate) << 16 | u32::from(secondary) << 8 | u32::from(bus));
                    let memory = window_for(inside.iter().map(|item| item.size(false)).sum(), BRIDGE_GRANULE);
                    let io = window_for(inside.iter().map(|item| item.size(true)).sum(), BRIDGE_IO_GRANULE);
                    items.push(Item::Bridge { address, memory, io, inside });
                }
                0 if !root => {
                    let mut index = 0;
                    while index < 6 {
                        let raw = config.read32(address, BAR0 + 4 * index);
                        let wide = raw & 1 == 0 && (raw >> 1) & 0x3 == 0x2;
                        match bar(config, address, index) {
                            Some(Bar::Memory { size, .. }) if size.is_power_of_two() => {
                                items.push(Item::Bar { address, index, size, wide, io: false });
                            }
                            Some(Bar::Io { size, .. }) if size.is_power_of_two() && u64::from(size) <= IO_SLOT => {
                                items.push(Item::Bar { address, index, size: IO_SLOT, wide: false, io: true });
                            }
                            _ => {}
                        }
                        index += if wide { 2 } else { 1 };
                    }
                }
                _ => {}
            }
        }
    }
    items
}

/// Places `items` - the things of one bus - in its windows: memory ones
/// in `memory`, I/O ones in `io`, each largest first (all powers of two,
/// so none leaves a gap). A BAR is set; a bridge's windows are set,
/// opened, and what is behind them placed inside.
fn place_all(config: &mut impl ConfigSpace, items: &[Item], mut memory: Option<&mut Window>, mut io: Option<&mut Window>, done: &mut Bridges) {
    let mut at: Vec<(Option<u64>, Option<u64>)> = alloc::vec![(None, None); items.len()];
    for of_io in [false, true] {
        let window = if of_io { io.as_deref_mut() } else { memory.as_deref_mut() };
        let Some(window) = window else { continue };
        let mut order: Vec<usize> = (0..items.len()).filter(|&n| items[n].size(of_io) > 0).collect();
        order.sort_by(|&a, &b| items[b].size(of_io).cmp(&items[a].size(of_io)));
        for n in order {
            let size = items[n].size(of_io);
            // Memory below 4 GiB: a bridge's one memory window says 32 bits.
            let place = window.place(size).filter(|&p| of_io || p + size <= 1 << 32);
            let cpu = place.and_then(|p| window.to_cpu(p));
            if of_io {
                at[n].1 = place.zip(cpu).map(|(p, _)| p);
            } else {
                at[n].0 = place.zip(cpu).map(|(p, _)| p);
            }
        }
    }
    for (item, &(memory_at, io_at)) in items.iter().zip(&at) {
        match item {
            Item::Bar { address, index, wide, io: is_io, .. } => match if *is_io { io_at } else { memory_at } {
                Some(place) => {
                    set_bar(config, *address, *index, place, *wide);
                    done.placed += 1;
                }
                None => done.dropped += 1,
            },
            Item::Bridge { address, memory: memory_size, io: io_size, inside } => {
                // Shut first: the prefetchable window (base above limit,
                // high halves 0) - it is never used - and the others,
                // until they are set below.
                config.write32(*address, BRIDGE_PREFETCH, 0x0000_FFF0);
                config.write32(*address, BRIDGE_PREFETCH_BASE_HIGH, 0);
                config.write32(*address, BRIDGE_PREFETCH_LIMIT_HIGH, 0);
                // The secondary status (high half) is kept as read: its
                // bits are cleared by writing 1s, which says nothing here.
                let status = config.read32(*address, BRIDGE_IO) & 0xFFFF_0000;
                config.write32(*address, BRIDGE_IO, status | 0x00F0);
                config.write32(*address, BRIDGE_IO_HIGH, 0);
                config.write32(*address, BRIDGE_MEMORY, 0x0000_FFF0);
                let mut command = command(config, *address);
                let mut inner_memory = None;
                let mut inner_io = None;
                if let (Some(place), Some(window)) = (memory_at, memory.as_deref()) {
                    let limit = place + memory_size - 1;
                    config.write32(*address, BRIDGE_MEMORY, ((limit >> 16) as u32 & 0xFFF0) << 16 | ((place >> 16) as u32 & 0xFFF0));
                    inner_memory = Some(Window::new(place, window.to_cpu(place).unwrap_or(place), *memory_size));
                    command |= COMMAND_MEMORY;
                }
                if let (Some(place), Some(window)) = (io_at, io.as_deref()) {
                    // 16-bit I/O: base and limit bits 15:12 in two bytes.
                    let limit = place + io_size - 1;
                    config.write32(*address, BRIDGE_IO, status | ((limit >> 8) as u32 & 0xF0) << 8 | ((place >> 8) as u32 & 0xF0));
                    inner_io = Some(Window::new(place, window.to_cpu(place).unwrap_or(place), *io_size));
                    command |= COMMAND_IO;
                }
                // What could not be placed inside (no window for it) is
                // counted as dropped by the recursion: a BAR finds no
                // window, so it is not set.
                place_all(config, inside, inner_memory.as_mut(), inner_io.as_mut(), done);
                // Passes what it has windows for both ways: to its
                // devices, and theirs (DMA, MSI) upstream. A bridge with
                // no window open is left as it was: nothing passes.
                if command & (COMMAND_MEMORY | COMMAND_IO) != 0 {
                    set_command(config, *address, command | COMMAND_BUS_MASTER);
                }
            }
        }
    }
}

/// What `quiesce` did with a function given back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quiesced {
    /// Neither PCI Express nor Advanced Features: no transactions to wait
    /// for, no reset to ask.
    NotExpress,
    /// Its transactions done, then reset (Function Level Reset) and what
    /// the reset cleared put back (`quiesce`).
    Reset,
    /// Its transactions done; it cannot reset itself alone - or Linux
    /// knows the reset to hang it (`NO_FLR`).
    Drained,
    /// Still had transactions pending after QUIESCE_POLLS waits.
    Busy,
}

/// How many 1 ms waits `quiesce` gives Transactions Pending to clear.
pub const QUIESCE_POLLS: u32 = 100;

/// The Advanced Features capability (PCI's ECN, for functions that are
/// not PCI Express - an Intel PCH's I219): its own Transactions Pending
/// and Function Level Reset.
pub const CAPABILITY_AF: u8 = 0x13;
// The expansion ROM's BAR: ROM_BAR above (platform-dev-1's, the same
// 0x30; stack-night-2 keeps one).

/// Functions a Function Level Reset may hang, as Linux's `quirk_no_flr`
/// lists them (drivers/pci/quirks.c, read 2026-12-26): (vendor, device).
/// Linux's SolidRun SNET DPU (vendor 0xd063, device 0x1000) is left out:
/// only its revision 1 hangs, and the vendor number is not confirmed here.
pub const NO_FLR: [(u16, u16); 11] = [
    (0x1022, 0x1487), // AMD Starship/Matisse HD Audio
    (0x1022, 0x148c), // AMD Starship USB 3.0
    (0x1022, 0x149c), // AMD Matisse USB 3.0
    (0x1022, 0x7901), // AMD (listed by Linux without a name)
    (0x1022, 0x1502), // AMD Neural Processing Unit
    (0x1022, 0x17f0), // AMD Neural Processing Unit
    (0x8086, 0x1502), // Intel 82579LM
    (0x8086, 0x1503), // Intel 82579V
    (0x8086, 0x4905), // Intel DG1
    (0x14c3, 0x0616), // MediaTek MT7922
    (0x14c3, 0x7925), // MediaTek MT7925
];

/// A function whose bus mastering was just turned off, made to stop
/// reaching memory before the caller frees what it was given
/// (k225-rest-2's second and third reviews). Its Transactions Pending
/// waited for, up to QUIESCE_POLLS times `wait_ms(1)` - PCI Express's
/// (Device Status bit 5) or, for a function that is not Express,
/// Advanced Features' (AF Status bit 0, if AF Capabilities bit 0 says
/// it has it). Then, if it can (Device Capabilities bit 28, or AF
/// Capabilities bit 1) and Linux does not know it to hang (`NO_FLR`), a
/// Function Level Reset (Device Control bit 15, or AF Control bit 0) and
/// the 100 ms the specification gives it, after which what the reset
/// cleared is written back, as Linux's pci_restore_state does: its BARs
/// and ROM BAR, its interrupt line, Express's Device Control (payload and
/// read request sizes, relaxed ordering, no snoop) and, in a version 2
/// capability, Device Control 2 (completion timeout, ARI, LTR, 10-bit
/// tags; k225-rest-2's fourth review), MSI's address, data,
/// mask and control, MSI-X's control - and last its command, bus
/// mastering still off - so its next driver finds it where it was.
/// (MSI-X's table is in the function's own memory, not here: the next
/// driver writes its entries, which the reset left masked.)
pub fn quiesce(config: &mut impl ConfigSpace, address: Address, mut wait_ms: impl FnMut(u32)) -> Quiesced {
    let list = capabilities(config, address);
    let find = |id: u8| list.iter().find(|&&(at_id, _)| at_id == id).map(|&(_, at)| at);
    // (Transactions Pending's register and bit, whether it may reset, and
    // how.)
    // An Express capability too close to the end for its registers (it
    // runs to +0x3C) is not believed: its offsets would wrap, and an
    // overflow panics in the kernel (ddk-2's code review, S-1).
    let (pending_at, pending_bit, can_reset, reset_at, reset_bit, express) = if let Some(express) = find(CAPABILITY_EXPRESS).filter(|&at| at <= 0xFF - 0x3C) {
        (express + 10, 1u16 << 5, config.read32(address, express + 4) & (1 << 28) != 0, express + 8, 1u16 << 15, Some(express))
    } else if let Some(af) = find(CAPABILITY_AF) {
        let has = config.read8(address, af + 3);
        if has & 1 == 0 {
            return Quiesced::NotExpress;
        }
        (af + 4, 1u16 << 8, has & 2 != 0, af + 4, 1, None)
    } else {
        return Quiesced::NotExpress;
    };
    let mut polls = 0;
    while config.read16(address, pending_at) & pending_bit != 0 {
        if polls == QUIESCE_POLLS {
            return Quiesced::Busy;
        }
        wait_ms(1);
        polls += 1;
    }
    let id = config.read32(address, VENDOR);
    if !can_reset || NO_FLR.contains(&(id as u16, (id >> 16) as u16)) {
        return Quiesced::Drained;
    }
    // What the reset clears: the header's BARs, ROM BAR and interrupt
    // line; Device Control; MSI's registers; MSI-X's control.
    let header: [u8; 8] = [0x10, 0x14, 0x18, 0x1C, 0x20, 0x24, ROM_BAR, 0x3C];
    let saved: [u32; 8] = header.map(|at| config.read32(address, at));
    let command = command(config, address) & !COMMAND_BUS_MASTER;
    let control = express.map(|express| config.read16(address, express + 8) & !(1 << 15));
    // Device Control 2 (+0x28), only in a version 2 capability (its
    // Capabilities register's bits 0-3): in version 1 it is reserved.
    let control2 = express.filter(|&express| config.read16(address, express + 2) & 0xF >= 2).map(|express| (express, config.read16(address, express + 0x28)));
    let msi = find(CAPABILITY_MSI).map(|msi| {
        let message = config.read16(address, msi + 2);
        // Address (and its high half, if 64-bit), data, and the mask if it
        // has one - never Pending, which is read-only.
        let words = 2 + usize::from(message & 1 << 7 != 0) + usize::from(message & 1 << 8 != 0);
        let body: [u32; 4] = core::array::from_fn(|n| if n < words { config.read32(address, msi + 4 + 4 * n as u8) } else { 0 });
        (msi, message, words, body)
    });
    let msix = find(CAPABILITY_MSIX).map(|msix| (msix, config.read16(address, msix + 2)));
    match express {
        Some(_) => {
            let before = config.read16(address, reset_at);
            config.write16(address, reset_at, before | reset_bit);
        }
        None => config.write8(address, reset_at, reset_bit as u8),
    }
    wait_ms(100);
    for (&at, &word) in header.iter().zip(&saved) {
        config.write32(address, at, word);
    }
    if let (Some(express), Some(control)) = (express, control) {
        config.write16(address, express + 8, control);
    }
    if let Some((express, control2)) = control2 {
        config.write16(address, express + 0x28, control2);
    }
    if let Some((msi, message, words, body)) = msi {
        for (n, &word) in body[..words].iter().enumerate() {
            config.write32(address, msi + 4 + 4 * n as u8, word);
        }
        config.write16(address, msi + 2, message);
    }
    if let Some((msix, message)) = msix {
        config.write16(address, msix + 2, message);
    }
    set_command(config, address, command);
    Quiesced::Reset
}

/// The capability list: (id, offset) of each. At most 48 entries - the
/// most 192 bytes of capabilities can hold - so a corrupt list that
/// loops cannot hang the kernel.
pub fn capabilities(config: &mut impl ConfigSpace, address: Address) -> Vec<(u8, u8)> {
    let mut list = Vec::new();
    if config.read16(address, STATUS) & STATUS_CAPABILITIES == 0 {
        return list;
    }
    let mut offset = config.read8(address, CAPABILITIES) & 0xFC;
    while offset >= 0x40 && list.len() < 48 {
        let word = config.read32(address, offset);
        list.push((word as u8, offset));
        offset = (word >> 8) as u8 & 0xFC;
    }
    list
}

// ---- Configuration windows (K14, prt-2) ---------------------------------
//
// The firmware's AML sets a PCI interrupt link by writing a chipset's
// own registers - an Intel LPC bridge's PIRQ routing at 0x60-0x6B -
// through a PCI_Config operation region. power, which runs the AML, is
// given a window: writes to one range of one function's space, nothing
// else (abi::device::CONFIG_WINDOW). What a window may never cover is
// what would let its holder reach past that range: the standard header
// (0x00-0x3F: the command register's DMA and decoding bits, the BARs,
// a bridge's bus numbers and windows) and the capabilities the kernel
// keeps or whose size it cannot know.

/// The first offset a window may start at: past the standard header.
pub const WINDOW_FIRST: u16 = 0x40;

/// The capabilities the kernel keeps, and their size: power management
/// (devpower-1), MSI (24 bytes at most: 64-bit, with masking), PCI
/// Express, MSI-X.
const KEPT_CAPABILITIES: [(u8, u16); 4] = [(0x01, 8), (0x05, 24), (0x10, 0x3C), (0x11, 12)];
/// A vendor-specific capability: refused whole, as far as its length byte
/// (at +2) says - at least its 3-byte header. Its body is the vendor's,
/// and what the vendor keeps there is unknown, so a window over it could
/// be one over a control the kernel never sees (TheJat-WSL's review,
/// mail 291: a window touches no capability at all).
const VENDOR_SPECIFIC: u8 = 0x09;
/// The EHCI debug port capability (EHCI 1.0, appendix C.2.2): a 4-byte
/// header - its id, next pointer and where its registers are in a BAR.
/// Its registers are in that BAR, not here, so it spans 4 bytes: taken
/// to run to the end of the space, as an unknown last capability is, it
/// covered Intel ICH's EHCI legacy support at 0x68 (debug port at 0x58,
/// last), and no driver could take the controller from the firmware
/// (big-usb-fault-1's review).
const DEBUG_PORT: u8 = 0x0A;
const DEBUG_PORT_SIZE: u16 = 4;

/// Whether a window over `[start, end)` of the function's configuration
/// space may be given: inside its first 256 bytes, past the header, and
/// touching no capability: those the kernel keeps by their size
/// (`KEPT_CAPABILITIES`), a vendor-specific one by its length byte, and
/// any other - whose size is not known - taken to run to the next one
/// above it (or the end).
pub fn window_allowed(config: &mut impl ConfigSpace, address: Address, start: u16, end: u16) -> bool {
    if start < WINDOW_FIRST || end > 0x100 || start >= end {
        return false;
    }
    let list = capabilities(config, address);
    list.iter().all(|&(id, at)| {
        let at = u16::from(at);
        let span = match KEPT_CAPABILITIES.iter().find(|(kept, _)| *kept == id) {
            Some(&(_, size)) => size,
            None if id == VENDOR_SPECIFIC => u16::from(config.read8(address, (at as u8).wrapping_add(2))).max(3),
            None if id == DEBUG_PORT => DEBUG_PORT_SIZE,
            None => list.iter().map(|&(_, other)| u16::from(other)).filter(|&other| other > at).min().unwrap_or(0x100) - at,
        };
        end <= at || start >= at.saturating_add(span)
    })
}

/// An EHCI controller's class: serial bus, USB, interface 0x20.
pub const EHCI_CLASS: u32 = 0x0C_03_20;
/// The USB legacy support extended capability's id (EHCI 1.0, 2.1.7) and
/// its size: USBLEGSUP and USBLEGCTLSTS.
pub const EHCI_LEGACY_SUPPORT: u8 = 0x01;
pub const EHCI_LEGACY_SIZE: u16 = 8;

/// Whether `[start, end)` is exactly an EHCI controller's USB legacy
/// support capability, for its driver to take the controller from the
/// firmware (EHCI 1.0, 5.1). EHCI's extended capabilities are a chain of
/// their own from `eecp` (HCCPARAMS bits 15:8, a register in the
/// controller's BAR - the caller reads it), not on the PCI list, so
/// `window_allowed` cannot know them. Only for an EHCI function, only
/// one USBLEGSUP entry's 8 bytes, inside 0x40-0xFF, and touching no
/// capability the kernel keeps (by its size).
pub fn ehci_legacy_window(config: &mut impl ConfigSpace, address: Address, eecp: u8, start: u16, end: u16) -> bool {
    if config.read32(address, 0x08) >> 8 != EHCI_CLASS || start < WINDOW_FIRST || end > 0x100 || end != start + EHCI_LEGACY_SIZE {
        return false;
    }
    let mut at = eecp & 0xFC;
    let mut found = false;
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        let word = config.read32(address, at);
        if word as u8 == EHCI_LEGACY_SUPPORT && u16::from(at) == start {
            found = true;
            break;
        }
        at = (word >> 8) as u8 & 0xFC;
    }
    found
        && capabilities(config, address).iter().all(|&(id, cap)| {
            let cap = u16::from(cap);
            // Kept ones by their size, a vendor's by its length byte, any
            // other by its header: the window is the chain's own entry.
            let span = match KEPT_CAPABILITIES.iter().find(|(kept, _)| *kept == id) {
                Some(&(_, size)) => size,
                None if id == VENDOR_SPECIFIC => u16::from(config.read8(address, (cap as u8).wrapping_add(2))).max(3),
                None => 4,
            };
            end <= cap || start >= cap + span
        })
}

/// Where an EHCI controller's capability registers are, for the kernel
/// to read HCCPARAMS (`ehci_legacy_window`'s EECP): BAR 0 as the boot
/// scan sized and recorded it - a memory BAR of at least 0x10 bytes - and
/// only while the live register still says the same. A BAR moved since
/// (a driver, or a device that lies) could point anywhere, RAM included:
/// never followed. Not while the function is asleep or does not decode
/// memory. None: refused.
pub fn ehci_registers(config: &mut impl ConfigSpace, address: Address, recorded: Option<Bar>) -> Option<u64> {
    let Some(Bar::Memory { base, size, .. }) = recorded else { return None };
    if base == 0 || size < 0x10 || config.read32(address, 0x08) >> 8 != EHCI_CLASS {
        return None;
    }
    if command(config, address) & COMMAND_MEMORY == 0 {
        return None;
    }
    if let Some(pm) = power_management(config, address) {
        if power_state(config, address, &pm) != D0 {
            return None;
        }
    }
    let low = config.read32(address, BAR0);
    if low & 1 != 0 {
        return None;
    }
    let high = if (low >> 1) & 0x3 == 0x2 { u64::from(config.read32(address, BAR0 + 4)) } else { 0 };
    (u64::from(low & !0xF) | high << 32 == base).then_some(base)
}

/// EECP from HCCPARAMS as read: None for all ones (a device that did not
/// answer - asleep, or gone), which is never kept.
pub fn eecp_of(hccparams: u32) -> Option<u8> {
    (hccparams != u32::MAX).then_some((hccparams >> 8) as u8)
}

/// The kernel's mappings of EHCI controllers' capability registers, and
/// the EECP read through each. One mapping per function and recorded
/// BAR 0 - both fixed by the boot scan, so there are never more than the
/// EHCI functions it recorded, whatever a device says later: an id that
/// changes (a device that flips its device id, or one swapped) only
/// clears the EECP kept, which is read again through the same mapping.
/// The MMIO window gives nothing back, so a mapping made per id would
/// let a device and a loop of window requests use it all up.
#[derive(Default)]
pub struct EhciMappings {
    entries: Vec<EhciMapping>,
}

struct EhciMapping {
    address: Address,
    base: u64,
    mapped: u64,
    ids: (u16, u16),
    eecp: Option<u8>,
}

impl EhciMappings {
    pub const fn new() -> EhciMappings {
        EhciMappings { entries: Vec::new() }
    }

    /// The EECP of the function at `address`, its recorded BAR 0 at
    /// `base` (checked by `ehci_registers`) and its ids now. `map` maps
    /// the registers (None: could not), only the first time; `read`
    /// reads HCCPARAMS through the mapping. All ones is not kept.
    pub fn eecp(&mut self, address: Address, base: u64, ids: (u16, u16), map: impl FnOnce(u64) -> Option<u64>, read: impl FnOnce(u64) -> u32) -> Option<u8> {
        let n = match self.entries.iter().position(|e| e.address == address && e.base == base) {
            Some(n) => n,
            None => {
                let mapped = map(base)?;
                self.entries.push(EhciMapping { address, base, mapped, ids, eecp: None });
                self.entries.len() - 1
            }
        };
        let entry = &mut self.entries[n];
        if entry.ids != ids {
            entry.ids = ids;
            entry.eecp = None;
        }
        if entry.eecp.is_none() {
            entry.eecp = eecp_of(read(entry.mapped));
        }
        entry.eecp
    }

    /// How many mappings: bounded by the EHCI functions recorded at boot.
    pub fn mappings(&self) -> usize {
        self.entries.len()
    }
}

// ---- Device power states (K83, devpower-1) ------------------------------
//
// PCI Power Management 1.2: a function with the capability (id 1) has
// a control/status register (PMCSR, at the capability + 4) whose low
// two bits are its state - D0 on, D3hot off but still answering
// configuration cycles - and D1/D2 if its capabilities say so. Going
// from D3hot to D0 takes 10 ms, and resets the function unless it says
// "No_Soft_Reset": its configuration (BARs, command, MSI) must then be
// written again - `save_config` and `restore_config`.

/// D0 (on) to D3hot: PMCSR's PowerState.
pub const D0: u8 = 0;
pub const D1: u8 = 1;
pub const D2: u8 = 2;
pub const D3HOT: u8 = 3;

/// A function's power management capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerManagement {
    pub capability: u8,
    pub d1: bool,
    pub d2: bool,
    /// Its state survives D3hot -> D0: nothing to write again.
    pub no_soft_reset: bool,
}

const PMCSR_STATE: u32 = 0x3;
const PMCSR_NO_SOFT_RESET: u32 = 1 << 3;
/// Write 1 to clear: never written as 1 here, so a wake event the
/// function recorded is not lost.
const PMCSR_PME_STATUS: u32 = 1 << 15;

pub fn power_management(config: &mut impl ConfigSpace, address: Address) -> Option<PowerManagement> {
    let (_, capability) = capabilities(config, address).into_iter().find(|&(id, _)| id == CAPABILITY_PM)?;
    let pmc = config.read32(address, capability) >> 16;
    let pmcsr = config.read32(address, capability + 4);
    Some(PowerManagement { capability, d1: pmc & (1 << 9) != 0, d2: pmc & (1 << 10) != 0, no_soft_reset: pmcsr & PMCSR_NO_SOFT_RESET != 0 })
}

/// The function's D-state now.
pub fn power_state(config: &mut impl ConfigSpace, address: Address, pm: &PowerManagement) -> u8 {
    (config.read32(address, pm.capability + 4) & PMCSR_STATE) as u8
}

/// Puts the function in `state`; false (and nothing written) for a
/// state it does not have. The wait the change needs is the caller's
/// (`transition_wait_us`).
pub fn set_power_state(config: &mut impl ConfigSpace, address: Address, pm: &PowerManagement, state: u8) -> bool {
    let allowed = match state {
        D0 | D3HOT => true,
        D1 => pm.d1,
        D2 => pm.d2,
        _ => false,
    };
    if !allowed {
        return false;
    }
    let word = config.read32(address, pm.capability + 4);
    config.write32(address, pm.capability + 4, (word & !PMCSR_STATE & !PMCSR_PME_STATUS) | u32::from(state));
    true
}

/// How long a function needs after going from `from` to `to` before it
/// may be touched again (PCI PM 1.2, table 18): 10 ms out of D3hot (and
/// into it), 200 us out of D2, none otherwise.
pub fn transition_wait_us(from: u8, to: u8) -> u64 {
    match (from, to) {
        (D3HOT, _) | (_, D3HOT) if from != to => 10_000,
        (D2, _) | (_, D2) if from != to => 200,
        _ => 0,
    }
}

/// A function's whole configuration space (the 256 bytes the PC's ports
/// reach), as it is: to write again after a reset (D3hot -> D0, S3).
pub fn save_config(config: &mut impl ConfigSpace, address: Address) -> [u32; 64] {
    let mut words = [0u32; 64];
    for (i, w) in words.iter_mut().enumerate() {
        *w = config.read32(address, (i * 4) as u8);
    }
    words
}

/// `saved` written back: the capabilities first (MSI's address and data,
/// MSI-X's enable, PCI Express' control) - but never PMCSR, which would
/// change the state - then the header from the end down, the BARs before
/// the command register, which is last: a function decodes only once
/// its addresses are right. Its ids and status (words 0 and 2, and the
/// status half of 1) are not written. Bus mastering only if `master`
/// (k221-rest-2's seventh review: written back as saved, it went on
/// again with no driver holding it - the caller says whether one does).
pub fn restore_config(config: &mut impl ConfigSpace, address: Address, saved: &[u32; 64], master: bool) {
    let pmcsr = power_management(config, address).map(|pm| usize::from(pm.capability) / 4 + 1);
    for i in (16..64).rev().filter(|&i| Some(i) != pmcsr) {
        config.write32(address, (i * 4) as u8, saved[i]);
    }
    for i in (4..16).rev() {
        config.write32(address, (i * 4) as u8, saved[i]);
    }
    config.write32(address, 0x0C, saved[3]);
    let command = saved[1] & 0xFFFF;
    let command = if master { command } else { command & !u32::from(COMMAND_BUS_MASTER) };
    config.write32(address, 0x04, command);
}

/// A function's MSI-X capability: where its table of messages is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsiX {
    /// The capability's offset in configuration space.
    pub capability: u8,
    /// Which BAR the table is in, and where in it.
    pub table_bar: u8,
    pub table_offset: u32,
    /// And the pending-bit array's: often the same BAR, after the table.
    pub pending_bar: u8,
    pub pending_offset: u32,
    pub entries: u16,
}

impl MsiX {
    /// Where in BAR `bar` the first MSI-X structure lies, if any is in
    /// it: memory from there on is the kernel's, not a driver's.
    pub fn first_in(&self, bar: u8) -> Option<u32> {
        let table = (self.table_bar == bar).then_some(self.table_offset);
        let pending = (self.pending_bar == bar).then_some(self.pending_offset);
        match (table, pending) {
            (Some(t), Some(p)) => Some(t.min(p)),
            (t, p) => t.or(p),
        }
    }
}

/// Each table entry: address (low, high), data, vector control.
pub const MSIX_ENTRY_SIZE: u64 = 16;
const MSIX_ENABLE: u32 = 1 << 15;
const MSIX_FUNCTION_MASK: u32 = 1 << 14;

pub fn msix(config: &mut impl ConfigSpace, address: Address) -> Option<MsiX> {
    let (_, capability) = capabilities(config, address).into_iter().find(|&(id, _)| id == CAPABILITY_MSIX)?;
    let control = config.read32(address, capability) >> 16;
    let table = config.read32(address, capability + 4);
    let pending = config.read32(address, capability + 8);
    Some(MsiX {
        capability,
        table_bar: (table & 0x7) as u8,
        table_offset: table & !0x7,
        pending_bar: (pending & 0x7) as u8,
        pending_offset: pending & !0x7,
        entries: (control & 0x7FF) as u16 + 1,
    })
}

/// Turns MSI-X on (and the whole-function mask off). Program the table
/// entries first: from now on the device may send them.
pub fn enable_msix(config: &mut impl ConfigSpace, address: Address, msix: &MsiX) {
    let word = config.read32(address, msix.capability);
    config.write32(address, msix.capability, (word | MSIX_ENABLE << 16) & !(MSIX_FUNCTION_MASK << 16));
}

/// A function's MSI capability: where it is, and its shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Msi {
    pub capability: u8,
    /// The address may be 64 bits (one word more before the data).
    pub wide: bool,
    /// Each message can be masked: a mask word after the data.
    pub maskable: bool,
}

/// MSI's control word (the capability's high half): enable, how many
/// messages are in use (bits 6:4, as a power of two), 64-bit, masking.
const MSI_ENABLE: u32 = 1 << 0;
const MSI_MESSAGES_ENABLED: u32 = 0x7 << 4;
const MSI_64_BIT: u32 = 1 << 7;
const MSI_MASKABLE: u32 = 1 << 8;

pub fn msi(config: &mut impl ConfigSpace, address: Address) -> Option<Msi> {
    let (_, capability) = capabilities(config, address).into_iter().find(|&(id, _)| id == CAPABILITY_MSI)?;
    let control = config.read32(address, capability) >> 16;
    Some(Msi { capability, wide: control & MSI_64_BIT != 0, maskable: control & MSI_MASKABLE != 0 })
}

/// Points MSI's one message at `message_address` with `data`, and turns
/// MSI on. One message only, whatever the device could use: a driver
/// that waits on one interrupt handle needs no more.
///
/// The layout after the capability's first word: the address (low),
/// then for a 64-bit one its high half, then the data (16 bits), then,
/// if maskable, the mask bits - cleared here, so message 0 is let out.
pub fn enable_msi(config: &mut impl ConfigSpace, address: Address, msi: &Msi, message_address: u64, data: u32) {
    let at = msi.capability;
    config.write32(address, at + 4, message_address as u32);
    let data_at = if msi.wide {
        config.write32(address, at + 8, (message_address >> 32) as u32);
        at + 12
    } else {
        at + 8
    };
    config.write32(address, data_at, data & 0xFFFF);
    if msi.maskable {
        config.write32(address, data_at + 4, 0);
    }
    let word = config.read32(address, at);
    let control = (word >> 16) & !MSI_MESSAGES_ENABLED | MSI_ENABLE;
    config.write32(address, at, (word & 0xFFFF) | control << 16);
}

/// The message that raises `vector` on the CPU whose local APIC id is
/// `apic`: an address in the APIC's 0xFEE window naming the CPU, and
/// data naming the vector (fixed delivery, edge).
pub fn msi_message(apic: u8, vector: u8) -> (u64, u32) {
    (0xFEE0_0000 | u64::from(apic) << 12, u32::from(vector))
}

/// What may happen to the functions on the bus, and when, where the
/// kernel keeps one for itself (rv-iommu-2): an IOMMU that is itself a
/// PCI function (RISC-V's `riscv-iommu-pci`). Three rules, kept here so
/// that they can be tested away from any bus:
///
/// - the kernel's function is never handed out - no driver, no handle;
/// - nothing a driver asks turns its bus mastering on (the kernel does
///   that itself, for the IOMMU's own reads of its tables);
/// - no other function's bus mastering goes on until the IOMMU is
///   decided - set up and translating, or found unusable and left
///   aside (Track E's policy: then devices reach all memory, and the
///   boot says so). A device must never reach memory between the two.
///
/// With nothing kept (every machine but that one), every function may
/// be handed out and every driver's bus mastering goes on, as before.
///
/// The kernel may keep other functions too (`keep`: K225's network card
/// for debugging): never handed out, never a driver's bus master, and no
/// wait for anyone else.
pub struct Gate {
    kept: Vec<Address>,
    /// An IOMMU is among those kept: others wait for `decided`.
    iommu: bool,
    decided: bool,
}

/// Why `Gate::may_master` said no.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The function is the kernel's own.
    Kept,
    /// The IOMMU that will translate it is not set up yet.
    IommuNotReady,
}

impl Gate {
    pub const fn new() -> Gate {
        Gate { kept: Vec::new(), iommu: false, decided: false }
    }

    /// The kernel keeps `address` for itself - not an IOMMU, so nobody
    /// else waits for it (K225's card).
    pub fn keep(&mut self, address: Address) {
        if !self.kept.contains(&address) {
            self.kept.push(address);
        }
    }

    /// The kernel keeps `address`, an IOMMU, for itself. From here, no
    /// other function's bus mastering until `decided`.
    pub fn keep_iommu(&mut self, address: Address) {
        self.keep(address);
        self.iommu = true;
        self.decided = false;
    }

    /// The IOMMU was set up, or will not be used: other functions'
    /// bus mastering may go on (through it, or not).
    pub fn decided(&mut self) {
        self.decided = true;
    }

    /// The kernel lets `address` go again (k225-rest-2: a card kept for
    /// debugging whose start failed): handed out to init as any other,
    /// its driver's bus mastering allowed. Not for an IOMMU.
    pub fn release(&mut self, address: Address) {
        self.kept.retain(|&kept| kept != address);
    }

    pub fn kept(&self, address: Address) -> bool {
        self.kept.contains(&address)
    }

    /// Whether `address` may be handed out, to init and a driver.
    pub fn may_hand_out(&self, address: Address) -> bool {
        !self.kept(address)
    }

    /// Whether a driver may turn `address`'s bus mastering on now.
    pub fn may_master(&self, address: Address) -> Result<(), Refusal> {
        if self.kept(address) {
            Err(Refusal::Kept)
        } else if self.iommu && !self.decided {
            Err(Refusal::IommuNotReady)
        } else {
            Ok(())
        }
    }
}

impl Default for Gate {
    fn default() -> Gate {
        Gate::new()
    }
}

/// Who a function's DMA and messages say they come from, as the IOMMU
/// sees them (K27, interrupt remapping): its own requester id - or, if a
/// bridge on its way up re-issues them, an alias. A conventional PCI
/// bus does not carry requester ids at all: the bridge onto PCI Express
/// makes up one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Exactly this requester id (VT-d's SVT 01, all 16 bits).
    Exact(u16),
    /// Any requester on buses `first..=last` (SVT 10): for a function
    /// behind a bridge to conventional PCI or PCI-X, whose messages may
    /// carry the bridge's id, the id it makes up (secondary bus, 00.0),
    /// or - PCI-X - the function's own. The functions on one
    /// conventional bus cannot be told apart by the IOMMU anyway.
    Buses { first: u8, last: u8 },
}

/// PCI Express capability: its id, and the device/port types in it that
/// are bridges.
const CAPABILITY_EXPRESS: u8 = 0x10;
const PORT_ROOT: u8 = 0x4;
const PORT_UPSTREAM: u8 = 0x5;
const PORT_DOWNSTREAM: u8 = 0x6;
/// PCI Express to PCI or PCI-X: requests from below take the id
/// (secondary bus, device 0, function 0).
const PORT_TO_PCI: u8 = 0x7;
/// PCI or PCI-X to PCI Express (a reverse bridge): requests from below
/// take the bridge's own id.
const PORT_FROM_PCI: u8 = 0x8;

/// Where `target`'s messages come from, walking up through the bridges
/// in `devices` (a scan's: every function, bridges included) to a root
/// bus - bus `root` and those no bridge leads to that are a host
/// bridge's own. As Linux's pci_for_each_dma_alias does, and VT-d's
/// specification (section 5.1.1) describes. Err - and why - if the walk
/// cannot decide: a bus no bridge leads to that is not the root, a
/// bridge of a kind it does not know, or a loop.
pub fn interrupt_source(config: &mut impl ConfigSpace, devices: &[Device], target: Address, root: u8) -> Result<Source, &'static str> {
    let own = target.requester();
    let mut alias: Option<u16> = None;
    let mut at = target;
    for _ in 0..256 {
        if at.bus == root {
            return Ok(match alias {
                None => Source::Exact(own),
                Some(alias) => {
                    let (a, b) = ((alias >> 8) as u8, target.bus);
                    Source::Buses { first: a.min(b), last: a.max(b) }
                }
            });
        }
        let bridge = devices
            .iter()
            .filter(|d| d.header_type == 1)
            .find(|d| (config.read32(d.address, BRIDGE_BUSES) >> 8) as u8 == at.bus)
            .ok_or("a bus no bridge leads to")?;
        let express = capabilities(config, bridge.address).into_iter().find(|&(id, _)| id == CAPABILITY_EXPRESS);
        match express.map(|(_, offset)| (config.read16(bridge.address, offset + 2) >> 4) as u8 & 0xF) {
            // A PCI Express port: requests pass with their own id.
            Some(PORT_ROOT | PORT_UPSTREAM | PORT_DOWNSTREAM) => {}
            Some(PORT_TO_PCI) => alias = Some(u16::from(at.bus) << 8),
            Some(PORT_FROM_PCI) => alias = Some(bridge.address.requester()),
            Some(_) => return Err("a bridge of a kind not known"),
            // No PCI Express capability: a conventional PCI-to-PCI
            // bridge, which takes requests over as its own.
            None => alias = Some(bridge.address.requester()),
        }
        at = bridge.address;
    }
    Err("a loop of bridges")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// platform-dev-1's third review: an expansion ROM the firmware
    /// placed is found and sized, decoding put back as it was; one not
    /// placed, or none, is not there.
    #[test]
    fn an_expansion_rom_is_found_where_the_firmware_placed_it() {
        let mut bus = Bus::default();
        let a = at(0, 3, 0);
        let mut f = device(0x1000, 0);
        f.rom = 0x1_0000;
        f.words[12] = 0xFEB4_0000; // placed, not enabled
        f.words[1] = u32::from(COMMAND_MEMORY);
        bus.0.insert(a, f);
        assert_eq!(rom_bar(&mut bus, a, 0), Some(0xFEB4_0000..0xFEB5_0000));
        assert_eq!(bus.read32(a, ROM_BAR), 0xFEB4_0000, "the ROM BAR put back");
        assert_eq!(command(&mut bus, a), COMMAND_MEMORY, "decoding put back");
        assert!(!bus.0[&a].rom_sized_decoding, "sized with decoding off");
        // Enabled: the same range.
        bus.0.get_mut(&a).unwrap().words[12] = 0xFEB4_0001;
        assert_eq!(rom_bar(&mut bus, a, 0), Some(0xFEB4_0000..0xFEB5_0000));
        assert_eq!(bus.read32(a, ROM_BAR), 0xFEB4_0001);
        // Not placed; no ROM at all; a header type of neither kind.
        bus.0.get_mut(&a).unwrap().words[12] = 0;
        assert_eq!(rom_bar(&mut bus, a, 0), None);
        let b = at(0, 4, 0);
        bus.0.insert(b, device(0x1000, 0));
        assert_eq!(rom_bar(&mut bus, b, 0), None);
        assert_eq!(rom_bar(&mut bus, b, 2), None);
        // A bridge's ROM BAR is at 0x38; its 0x30 is its I/O windows'
        // upper halves.
        let c = at(0, 5, 0);
        let mut br = bridge();
        br.rom = 0x800;
        br.words[14] = 0xFEB8_0000;
        br.words[12] = 0x1234_5678;
        br.words[1] = u32::from(COMMAND_MEMORY);
        bus.0.insert(c, br);
        assert_eq!(rom_bar(&mut bus, c, 1), Some(0xFEB8_0000..0xFEB8_0800));
        assert_eq!(bus.read32(c, BRIDGE_ROM_BAR), 0xFEB8_0000);
        assert_eq!(bus.read32(c, ROM_BAR), 0x1234_5678, "its I/O windows' upper halves untouched");
        assert!(!bus.0[&c].rom_sized_decoding, "sized with decoding off");
    }

    #[test]
    fn a_bridges_open_windows_are_its_memory_and_prefetchable_ones() {
        let mut bus = Bus::default();
        let a = at(0, 1, 0);
        bus.0.insert(a, bridge());
        // Memory 0xFE000000-0xFE1FFFFF; prefetchable 64-bit
        // 0x8_0000_0000-0x8_000F_FFFF.
        bus.write32(a, BRIDGE_MEMORY, 0xFE10_FE00);
        bus.write32(a, BRIDGE_PREFETCH, 0x0001_0001);
        bus.write32(a, BRIDGE_PREFETCH_BASE_HIGH, 8);
        bus.write32(a, BRIDGE_PREFETCH_LIMIT_HIGH, 8);
        assert_eq!(bridge_windows(&mut bus, a), [0xFE00_0000..0xFE20_0000, 0x8_0000_0000..0x8_0010_0000]);
        // Closed (base above limit), and a 32-bit prefetchable one: its
        // upper halves not read.
        bus.write32(a, BRIDGE_MEMORY, 0x0000_FFF0);
        bus.write32(a, BRIDGE_PREFETCH, 0xC000_C000);
        assert_eq!(bridge_windows(&mut bus, a), [0xC000_0000..0xC010_0000]);
    }

    #[test]
    fn a_bar_in_usable_memory_or_past_the_machine_is_not_believed() {
        let memory = [0..0xA_0000, 0x10_0000..0x8000_0000];
        let limit = 1 << 39;
        assert_eq!(bar_lie(&(0xFEB0_0000..0xFEB0_1000), &memory, limit), None);
        assert_eq!(bar_lie(&(0x7FFF_F000..0x8000_1000), &memory, limit), Some("in RAM the firmware's map names"));
        assert_eq!(bar_lie(&(0x9_F000..0xA_0000), &memory, limit), Some("in RAM the firmware's map names"));
        assert_eq!(bar_lie(&(0xA_0000..0xC_0000), &memory, limit), None, "the legacy hole");
        assert_eq!(bar_lie(&(limit - 0x1000..limit), &memory, limit), None);
        assert_eq!(bar_lie(&(limit - 0x1000..limit + 0x1000), &memory, limit), Some("past this machine's physical addresses"));
        assert_eq!(bar_lie(&(1 << 52..(1 << 52) + 0x1000), &memory, limit), Some("past this machine's physical addresses"));
    }

    /// followups-1: a BAR over RAM at its start, at its end, inside it,
    /// or around it is refused; one that only touches RAM on either side
    /// is not. A 64-bit BAR above 4 GiB likewise; one whose end wraps is
    /// past the machine.
    #[test]
    fn a_bar_overlapping_ram_anywhere_is_refused_and_one_beside_it_is_not() {
        const RAM: Option<&str> = Some("in RAM the firmware's map names");
        let memory = [0x10_0000..0x8000_0000, 0x1_0000_0000..0x2_4000_0000];
        let limit = 1 << 46;
        let check = |start: u64, end: u64| bar_lie(&(start..end), &memory, limit);
        // RAM 0x10_0000..0x8000_0000.
        assert_eq!(check(0x7FFF_F000, 0x8000_1000), RAM, "its start in RAM's end");
        assert_eq!(check(0xF_F000, 0x10_1000), RAM, "its end in RAM's start");
        assert_eq!(check(0x20_0000, 0x20_1000), RAM, "inside");
        assert_eq!(check(0x10_0000, 0x8000_0000), RAM, "the same");
        assert_eq!(check(0, 0x9000_0000), RAM, "around");
        assert_eq!(check(0x8000_0000, 0x8000_1000), None, "beside its end");
        assert_eq!(check(0xF_F000, 0x10_0000), None, "beside its start");
        // A 64-bit BAR, RAM above 4 GiB.
        assert_eq!(check(0x2_3FFF_0000, 0x2_4001_0000), RAM, "64-bit: its start in RAM");
        assert_eq!(check(0xF000_0000, 0x1_0000_1000), RAM, "64-bit: its end in RAM");
        assert_eq!(check(0x2_4000_0000, 0x2_8000_0000), None, "64-bit: beside");
        assert_eq!(check(0x80_0000_0000, 0x80_1000_0000), None, "64-bit: far above it");
        // A size that wraps the end round (base + size past 2^64).
        let base = 0xFFFF_FFFF_F000_0000u64;
        assert_eq!(check(base, base.wrapping_add(0x2000_0000)), Some("past this machine's physical addresses"));
        assert_eq!(check(0x20_0000, 0x20_0000), RAM, "an empty one at an address in RAM: not believed either");
    }

    /// bugfix-3-1: a crafted firmware map, through `RamList` as the boot
    /// feeds it (`platform_devices::note_memory`): every RAM kind kept,
    /// runs of RAM side by side joined, reserved, the firmware's own,
    /// persistent and soft-reserved memory left for devices; a BAR over
    /// any RAM refused, one in a hole or reserved range believed.
    #[test]
    fn a_crafted_maps_ram_refuses_the_bars_over_it() {
        use crate::bootinfo::*;
        const RAM: Option<&str> = Some("in RAM the firmware's map names");
        let limit = 1 << 46;
        let map = [
            MemoryRegion::new(0, 0x9_F000, MEMORY_USABLE),
            MemoryRegion::new(0x9_F000, 0x1000, MEMORY_RESERVED), // the EBDA
            MemoryRegion::new(0x10_0000, 0x70_0000, MEMORY_LOADER),
            MemoryRegion::new(0x80_0000, 0x7000_0000, MEMORY_USABLE),
            MemoryRegion::new(0x7080_0000, 0x10_0000, MEMORY_ACPI_RECLAIMABLE),
            MemoryRegion::new(0x7090_0000, 0x10_0000, MEMORY_ACPI_NVS),
            MemoryRegion::new(0x70A0_0000, 0x1000, MEMORY_BAD),
            MemoryRegion::new(0x70A0_1000, 0x5F_F000, MEMORY_UNACCEPTED),
            MemoryRegion::new(0x7100_0000, 0x100_0000, MEMORY_FIRMWARE),
            MemoryRegion::new(0xB000_0000, 0x1000_0000, MEMORY_RESERVED), // an ECAM
            MemoryRegion::new(0x1_0000_0000, 0x1_0000_0000, MEMORY_USABLE),
            MemoryRegion::new(0x2_0000_0000, 0x1_0000_0000, MEMORY_PERSISTENT),
            MemoryRegion::new(0x3_0000_0000, 0x1000_0000, MEMORY_SOFT_RESERVED),
            MemoryRegion::new(0x3_1000_0000, 0, MEMORY_USABLE), // empty
        ];
        let mut ram = RamList::<8>::new();
        for region in &map {
            ram.note(region);
        }
        // The low RAM and the run from the loader's to the unaccepted, all
        // side by side, joined: three ranges.
        assert_eq!(ram.kept(), [0..0x9_F000, 0x10_0000..0x7100_0000, 0x1_0000_0000..0x2_0000_0000]);
        assert_eq!(ram.joined(), None);
        let kernel = [0x7200_0000..0x7220_0000]; // outside the map's RAM: a loader that said reserved
        let check = |start: u64, size: u64| ram.lie(&(start..start + size), &kernel, limit);
        for (at, what) in [(0x9_E000, "usable, low"), (0x20_0000, "the loader's"), (0x7080_0000, "ACPI reclaimable"), (0x7090_0000, "ACPI NVS"), (0x70A0_0000, "bad"), (0x70A0_1000, "unaccepted"), (0x1_8000_0000, "usable, high")] {
            assert_eq!(check(at, 0x1000), RAM, "{what}");
        }
        assert_eq!(check(0x70FF_F000, 0x2000), RAM, "the run's last page and the firmware's first");
        assert_eq!(check(0x7210_0000, 0x1000), RAM, "the kernel's image");
        for (at, what) in [(0x9_F000, "the EBDA"), (0xA_0000, "the legacy hole"), (0x7100_0000, "the firmware's own"), (0xB000_0000, "the ECAM"), (0xFEB0_0000, "the PCI hole"), (0x2_0000_0000, "persistent"), (0x3_0000_0000, "soft-reserved"), (0x3_1000_0000, "past the map")] {
            assert_eq!(check(at, 0x1000), None, "{what}");
        }
        assert_eq!(check(0x1_0000_0000 - 0x1000, 0x1000), None, "beside the high RAM's start");
        assert_eq!(check(0x1_0000_0000 - 0x1000, 0x2000), RAM, "into it");
    }

    /// bugfix-3-1 (and its review): a map with more RAM ranges than kept -
    /// 300 regions, RAM and reserved by turns, in a shuffled order, with a
    /// PC's 32-bit PCI hole at 3-4 GiB. The closest neighbours are joined:
    /// every RAM region still refused, a BAR in the hole (and above all
    /// RAM, and below it) still believed; only small gaps joined.
    #[test]
    fn a_long_maps_ram_is_joined_where_the_gaps_are_smallest() {
        use crate::bootinfo::*;
        const RAM: Option<&str> = Some("in RAM the firmware's map names");
        let limit = 1 << 46;
        // n < 150 below the hole (from 1 GiB, 8 MiB apart), the rest from
        // 4 GiB; gaps of 1 MiB, except every tenth of 2 MiB.
        let place = |n: u64| {
            let base = if n < 150 { 0x4000_0000 + n * 0x80_0000 } else { 0x1_0000_0000 + (n - 150) * 0x80_0000 };
            let ram = if n % 10 == 9 { 0x60_0000 } else { 0x70_0000 };
            (base, ram)
        };
        let mut regions = alloc::vec::Vec::new();
        for n in 0..300u64 {
            let (base, ram) = place(n);
            regions.push(MemoryRegion::new(base, ram, MEMORY_USABLE));
            regions.push(MemoryRegion::new(base + ram, 0x80_0000 - ram, MEMORY_RESERVED));
        }
        // Shuffled (a firmware's map need not be in order): a fixed walk.
        let mut order: alloc::vec::Vec<usize> = (0..regions.len()).collect();
        let mut seed = 12345u64;
        for i in (1..order.len()).rev() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            order.swap(i, (seed >> 33) as usize % (i + 1));
        }
        let mut ram = RamList::<128>::new();
        for &i in &order {
            ram.note(&regions[i]);
        }
        assert_eq!(ram.kept().len(), 128);
        assert!(ram.kept().windows(2).all(|w| w[0].end < w[1].start), "in order, apart");
        // Joined online, in the map's order, so not always the smallest
        // true gap - but never the hole (1.3 GiB), which is the largest.
        let joined = ram.joined().expect("300 RAM regions, 128 kept");
        assert!(joined < 0x1000_0000, "a gap of {joined:#x} joined");
        for n in 0..300 {
            let (base, size) = place(n);
            assert!(ram.lie(&(base..base + size), &[], limit).is_some(), "RAM region {n}");
            assert!(ram.lie(&(base + size - 1..base + size), &[], limit).is_some(), "RAM region {n}'s last byte");
        }
        for (at, what) in [(0xC000_0000, "the hole's start"), (0xE000_0000, "the 32-bit PCI hole"), (0xFEB0_0000, "the hole's top"), (0x3FFF_F000, "below all RAM")] {
            assert_eq!(ram.lie(&(at..at + 0x1000), &[], limit), None, "{what}");
        }
        // The reserved gaps: some joined (refused), the rest believed.
        let refused = (0..299).filter(|&n| {
            let (base, size) = place(n);
            ram.lie(&(base + size..base + size + 0x1000), &[], limit).is_some()
        }).count();
        assert!(refused > 0 && refused < 299, "{refused} gaps refused");
        let (last, size) = place(299);
        assert_eq!(ram.lie(&(last + size..last + size + 0x1000), &[], limit), None, "after the last RAM: never joined");
        assert_eq!(ram.lie(&(last + 0x80_0000..last + 0x80_1000), &[], limit), None, "above all RAM");
        assert_eq!(ram.lie(&(0x20_0000..0x20_1000), &[], limit), None);
        assert_eq!(ram.lie(&(0x4000_0000..0x4000_1000), &[], limit), Some(IN_RAM_OR_JOINED), "RAM, said with the joining");
        assert_eq!(ram.lie(&(limit..limit + 0x1000), &[], limit), Some("past this machine's physical addresses"));
        // A list that fits: no joining, the plain reason.
        let mut fits = RamList::<4>::new();
        fits.add(0x1000..0x2000);
        assert_eq!((fits.joined(), fits.lie(&(0x1000..0x1001), &[], limit)), (None, RAM));
        // Joining by hand, each case: the new one with the one before it,
        // with the one after it, and two kept ones with a place made.
        let mut ram = RamList::<2>::new();
        ram.add(0x5000..0x6000);
        ram.add(0x1000..0x2000);
        ram.add(0x1800..0x5000);
        assert_eq!(ram.kept(), [0x1000..0x6000], "out of order, overlapping and touching: one");
        ram.add(0x9000..0xA000);
        ram.add(0x6800..0x7000);
        assert_eq!(ram.kept(), [0x1000..0x7000, 0x9000..0xA000], "the new one joined to the one before it (gap 0x800)");
        ram.add(0x9800..0x9900);
        ram.add(0xA100..0xB000);
        assert_eq!(ram.kept(), [0x1000..0x7000, 0x9000..0xB000], "the new one joined to the one before it (gap 0x100)");
        ram.add(0x8F00..0x8F80);
        assert_eq!(ram.kept(), [0x1000..0x7000, 0x8F00..0xB000], "the new one joined to the one after it (gap 0x80)");
        let mut ram = RamList::<3>::new();
        ram.add(0x1000..0x2000);
        ram.add(0x2100..0x3000);
        ram.add(0x9000..0xA000);
        ram.add(0x20000..0x21000);
        assert_eq!(ram.kept(), [0x1000..0x3000, 0x9000..0xA000, 0x20000..0x21000], "two kept ones joined (gap 0x100), the new one placed");
        assert_eq!(ram.joined(), Some(0x100));
        ram.add(0x10..0x10);
        assert_eq!(ram.kept().len(), 3, "an empty range is nothing");
        // One below a kept range, touching it: the range grows down.
        let mut ram = RamList::<1>::new();
        ram.add(0x5000..0x6000);
        ram.add(0x4000..0x5000);
        assert_eq!((ram.kept(), ram.joined()), (&[0x4000..0x6000][..], None));
    }

    #[test]
    fn the_ids_are_read_from_the_function_s_configuration() {
        let mut bus = Bus::default();
        let at = Address { bus: 0, device: 2, function: 0 };
        bus.0.insert(at, function(0x1234, 0x1111, 0x03_00_00, false));
        assert_eq!(ids(&mut bus, at), (0x1234, 0x1111));
    }

    /// A simulated function: 64 words of configuration space, and BAR
    /// sizes, so sizing behaves as real hardware does.
    #[derive(Clone)]
    struct Function {
        words: [u32; 64],
        /// Size of each BAR slot's region (0 = unused); for a 64-bit BAR,
        /// slot n holds the size and slot n+1 the marker u64::MAX.
        sizes: [u64; 6],
        /// Its expansion ROM's size (0 = none: the ROM BAR reads 0).
        rom: u32,
        /// The ROM BAR was sized (all ones written) while the function
        /// decoded memory: it would have answered at the probe's address.
        rom_sized_decoding: bool,
    }

    #[derive(Default)]
    struct Bus(BTreeMap<Address, Function>);

    impl ConfigSpace for Bus {
        fn read32(&mut self, address: Address, offset: u8) -> u32 {
            self.0.get(&address).map_or(u32::MAX, |f| f.words[offset as usize / 4])
        }

        // The test bus's narrow writes: its words have no bits that clear
        // when written, so a word written back is the same thing here.
        fn write8(&mut self, address: Address, offset: u8, value: u8) {
            let shift = (offset & 3) * 8;
            let word = self.read32(address, offset & !3) & !(0xFF << shift) | u32::from(value) << shift;
            self.write32(address, offset & !3, word);
        }

        fn write16(&mut self, address: Address, offset: u8, value: u16) {
            let shift = (offset & 2) * 8;
            let word = self.read32(address, offset & !3) & !(0xFFFF << shift) | u32::from(value) << shift;
            self.write32(address, offset & !3, word);
        }

        fn write32(&mut self, address: Address, offset: u8, value: u32) {
            let Some(f) = self.0.get_mut(&address) else { return };
            let word = offset as usize / 4;
            // A bridge (header type 1) has two BARs; its 0x18 on are its
            // buses and windows.
            let last_bar = if (f.words[3] >> 16) & 0x7F == 1 { 5 } else { 9 };
            match word {
                1 => f.words[1] = (f.words[1] & 0xFFFF_0000) | (value & 0xFFFF), // status read-only here
                4..=9 if word <= last_bar => {
                    let slot = word - 4;
                    let (size, flags_mask, high) = match f.sizes[slot] {
                        u64::MAX => (f.sizes[slot - 1], 0, true),
                        size => (size, if f.words[word] & 1 == 1 { 0x3 } else { 0xF }, false),
                    };
                    let mask = (!(size.max(1) - 1)) >> if high { 32 } else { 0 };
                    let flags = f.words[word] & flags_mask;
                    f.words[word] = if size == 0 { 0 } else { (value & mask as u32) | flags };
                }
                // The ROM BAR, an ordinary function's or a bridge's: its
                // size's bits stick.
                12 if last_bar == 9 => {
                    f.rom_sized_decoding |= value & ROM_ADDRESS == ROM_ADDRESS && f.words[1] & u32::from(COMMAND_MEMORY) != 0;
                    f.words[12] = if f.rom == 0 { 0 } else { value & ((!(f.rom - 1) & ROM_ADDRESS) | 1) };
                }
                14 if last_bar == 5 => {
                    f.rom_sized_decoding |= value & ROM_ADDRESS == ROM_ADDRESS && f.words[1] & u32::from(COMMAND_MEMORY) != 0;
                    f.words[14] = if f.rom == 0 { 0 } else { value & ((!(f.rom - 1) & ROM_ADDRESS) | 1) };
                }
                _ => f.words[word] = value,
            }
        }
    }

    fn function(vendor: u16, device: u16, class: u32, multi: bool) -> Function {
        let mut words = [0u32; 64];
        words[0] = u32::from(device) << 16 | u32::from(vendor);
        words[2] = class << 8;
        words[3] = if multi { 0x80 << 16 } else { 0 };
        Function { words, sizes: [0; 6], rom: 0, rom_sized_decoding: false }
    }

    fn at(bus: u8, device: u8, function: u8) -> Address {
        Address { bus, device, function }
    }

    /// `shows_framebuffer` with the fake bus's bridges as the boot scan
    /// lists them (`bridges`; stack-night-2: boot-12's list beside
    /// k221-rest-2's walk).
    fn shows(bus: &mut Bus, address: Address, bars: &[Option<Bar>; 6], at: u64) -> bool {
        let bridges: Vec<Address> = bus.0.iter().filter(|(_, f)| (f.words[3] >> 16) & 0x7F == 1).map(|(a, _)| *a).collect();
        shows_framebuffer(bus, &bridges, address, bars, at)
    }

    #[test]
    fn the_boot_framebuffer_s_device_is_the_one_whose_bar_or_vga_window_holds_it() {
        let mut bus = Bus::default();
        let gpu = at(0, 2, 0);
        bus.0.insert(gpu, function(0x1234, 0x1111, 0x03_00_00, false));
        let bars = [Some(Bar::Memory { base: 0x8000_0000, size: 0x100_0000, prefetchable: true }), None, None, None, None, None];
        assert!(!shows(&mut bus, gpu, &bars, 0x8000_0000), "not decoding memory");
        bus.write16(gpu, COMMAND, COMMAND_MEMORY);
        assert!(shows(&mut bus, gpu, &bars, 0x8000_0000), "at its BAR's start");
        assert!(shows(&mut bus, gpu, &bars, 0x80FF_FFFF), "at its last byte");
        assert!(!shows(&mut bus, gpu, &bars, 0x8100_0000), "just past it");
        assert!(!shows(&mut bus, gpu, &bars, 0x7FFF_FFFF), "just before it");
        // The legacy window: a VGA controller decoding memory, on the
        // root bus.
        let none = [None; 6];
        bus.write16(gpu, COMMAND, 0);
        assert!(!shows(&mut bus, gpu, &none, 0xB8000), "memory decoding off");
        bus.write16(gpu, COMMAND, COMMAND_MEMORY);
        assert!(shows(&mut bus, gpu, &none, 0xB8000), "VGA on the root bus");
        assert!(!shows(&mut bus, gpu, &none, 0xC0000), "past the VGA window");
        let other = at(0, 3, 0);
        bus.0.insert(other, function(0x1234, 0x2222, 0x03_80_00, false));
        bus.write16(other, COMMAND, COMMAND_MEMORY);
        assert!(!shows(&mut bus, other, &none, 0xB8000), "a display controller that is not VGA-compatible");
        // Behind a bridge: only if it forwards VGA.
        let port = at(0, 4, 0);
        let mut b = bridge();
        b.words[6] = 1 << 16 | 1 << 8; // secondary and subordinate 1
        bus.0.insert(port, b);
        let behind = at(1, 0, 0);
        bus.0.insert(behind, function(0x1234, 0x3333, 0x03_00_00, false));
        bus.write16(behind, COMMAND, COMMAND_MEMORY);
        assert!(!shows(&mut bus, behind, &none, 0xA0000), "its bridge does not forward VGA");
        bus.write16(port, BRIDGE_CONTROL, BRIDGE_VGA_ENABLE);
        assert!(shows(&mut bus, behind, &none, 0xA0000), "its bridge forwards VGA");
        // Bridges that loop (each one's secondary bus the next one's
        // own): the walk ends after BRIDGES_MAX, and says no.
        let mut looping = Bus::default();
        for n in 0..4u8 {
            let mut b = bridge();
            let below = (n + 1) % 4;
            b.words[6] = u32::from(below) << 16 | u32::from(below) << 8 | u32::from(n);
            b.words[0x3C / 4] |= u32::from(BRIDGE_VGA_ENABLE) << 16;
            looping.0.insert(at(n, 0, 0), b);
        }
        let vga = at(2, 5, 0);
        looping.0.insert(vga, function(0x1234, 0x4444, 0x03_00_00, false));
        looping.write16(vga, COMMAND, COMMAND_MEMORY);
        assert!(!shows(&mut looping, vga, &none, 0xA0000), "bridges that loop");
    }

    /// A PCI-to-PCI bridge, as QEMU's pcie-root-port: header type 1,
    /// its buses all 0 until numbered.
    fn bridge() -> Function {
        let mut f = function(0x1B36, 0x000C, 0x06_04_00, false);
        f.words[3] = 0x01 << 16;
        f
    }

    /// A device with a 32-bit memory BAR 0 of `bar0` bytes and, if not
    /// 0, a 64-bit prefetchable BAR 2 of `bar2`.
    fn device(bar0: u64, bar2: u64) -> Function {
        let mut f = function(0x8086, 0x10D3, 0x02_00_00, false);
        f.sizes[0] = bar0;
        if bar2 != 0 {
            f.words[6] = 0xC; // 64-bit, prefetchable, at 0
            f.sizes[2] = bar2;
            f.sizes[3] = u64::MAX; // the high half
        }
        f
    }

    #[test]
    fn a_pin_behind_bridges_is_swizzled_up_to_the_root_bus() {
        // The swizzle itself: slot 0 passes the pin through; each slot
        // after rotates it one further; INTD# wraps to INTA#.
        assert_eq!((1..=4).map(|pin| swizzle(0, pin)).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!((1..=4).map(|pin| swizzle(1, pin)).collect::<Vec<_>>(), [2, 3, 4, 1]);
        assert_eq!(swizzle(3, 4), 3);
        assert_eq!(swizzle(31, 1), 4, "slot 31: 31 mod 4 = 3 on");

        // Two bridges deep, as the night's q35 boot is one deep: bus 0
        // with bridge A in slot 2 (to bus 1); behind it, bridge B in
        // slot 3 (to bus 2) and a device in slot 1; behind B a device
        // in slot 5. Numbered as firmware would (assign_bridges).
        let mut bus = Bus::default();
        bus.0.insert(at(0, 0, 0), function(0x1B36, 0x0008, 0x06_00_00, false));
        bus.0.insert(at(0, 2, 0), bridge());
        bus.0.insert(at(1, 1, 0), device(0x1000, 0));
        bus.0.insert(at(1, 3, 0), bridge());
        bus.0.insert(at(2, 5, 0), device(0x1000, 0));
        bus.0.insert(at(0, 4, 0), device(0x1000, 0));
        let mut window = Window::new(0x1000_0000, 0x1000_0000, 0x1000_0000);
        assign_bridges(&mut bus, 0, 255, &mut window, None);
        let found = bridges(&scan(&mut bus));
        assert_eq!(found, [at(0, 2, 0), at(1, 3, 0)], "the scan's bridges");
        assert_eq!(bridge_above(&mut bus, &found, 1), Some(at(0, 2, 0)));
        assert_eq!(bridge_above(&mut bus, &found, 2), Some(at(1, 3, 0)));
        assert_eq!(bridge_above(&mut bus, &found, 0), None, "bus 0 is a root");

        // On the root bus: unchanged, no bridge crossed.
        assert_eq!(pin_at_root(&mut bus, &found, at(0, 4, 0), 2), Some((0, 4, 2, 0)));
        // One deep: slot 1's INTA# leaves A as INTB#, at A's slot 2.
        assert_eq!(pin_at_root(&mut bus, &found, at(1, 1, 0), 1), Some((0, 2, 2, 1)));
        // Two deep: slot 5's INTC# - through B (slot 5: +1) as INTD#,
        // then through A (B is in slot 3: +3) as INTC#.
        assert_eq!(pin_at_root(&mut bus, &found, at(2, 5, 0), 3), Some((0, 2, 3, 2)));
        // Every pin two deep: +1 then +3 is a whole turn - each pin comes
        // out as itself, and the four stay four different root pins.
        let pins: Vec<u8> = (1..=4).map(|pin| pin_at_root(&mut bus, &found, at(2, 5, 0), pin).unwrap().2).collect();
        assert_eq!(pins, [1, 2, 3, 4]);
        // The device one deep in slot 1, every pin: +1.
        let pins: Vec<u8> = (1..=4).map(|pin| pin_at_root(&mut bus, &found, at(1, 1, 0), pin).unwrap().2).collect();
        assert_eq!(pins, [2, 3, 4, 1]);
        // A pin that is not one.
        assert_eq!(pin_at_root(&mut bus, &found, at(2, 5, 0), 0), None);
        assert_eq!(pin_at_root(&mut bus, &found, at(2, 5, 0), 5), None);

        // The bridges themselves, from the root down (K14's bridges).
        assert_eq!(path_to_root(&mut bus, &found, at(0, 4, 0)), Some((0, vec![])));
        assert_eq!(path_to_root(&mut bus, &found, at(1, 1, 0)), Some((0, vec![at(0, 2, 0)])));
        assert_eq!(path_to_root(&mut bus, &found, at(2, 5, 0)), Some((0, vec![at(0, 2, 0), at(1, 3, 0)])));
        // And the same pin worked out from them, as power's RoutePath does
        // with no bridge _PRT: the whole swizzle, PIN_AT_ROOT's answer.
        let (_, path) = path_to_root(&mut bus, &found, at(2, 5, 0)).unwrap();
        let (mut slot, mut pin) = (5, 3);
        for bridge in path.iter().rev() {
            pin = swizzle(slot, pin);
            slot = bridge.device;
        }
        assert_eq!(Some((0, slot, pin, path.len() as u8)), pin_at_root(&mut bus, &found, at(2, 5, 0), 3));
    }

    #[test]
    fn a_loop_of_bridges_ends() {
        // Two bridges each saying the other's bus is theirs: bus 1's
        // bridge forwards to 2, bus 2's to 1 - nothing real, but no hang.
        let mut bus = Bus::default();
        let mut a = bridge();
        a.words[6] = 0x00_02_01; // primary 1, secondary 2
        let mut b = bridge();
        b.words[6] = 0x00_01_02; // primary 2, secondary 1
        bus.0.insert(at(1, 0, 0), a);
        bus.0.insert(at(2, 0, 0), b);
        let found = bridges(&scan(&mut bus));
        assert_eq!(pin_at_root(&mut bus, &found, at(2, 0, 0), 1), None);
        assert_eq!(path_to_root(&mut bus, &found, at(2, 0, 0)), None);
    }

    #[test]
    fn a_functions_requester_id_is_its_bus_device_and_function() {
        assert_eq!(Address { bus: 3, device: 0, function: 0 }.requester(), 0x0300);
        assert_eq!(Address { bus: 0, device: 2, function: 1 }.requester(), 0x0011);
        assert_eq!(Address { bus: 0xFF, device: 31, function: 7 }.requester(), 0xFFFF);
        assert_eq!(Address::from_requester(0x0011), Address { bus: 0, device: 2, function: 1 });
        assert_eq!(Address::from_requester(0xFFFF), Address { bus: 0xFF, device: 31, function: 7 });
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn bridges_are_numbered_and_given_windows_with_their_devices_inside() {
        // Bus 0: a host bridge, root port A (to bus 1), a device of its
        // own, root port B with nothing behind it. Behind A, on bus 1: a
        // device with a 16 KiB and a 1 MiB BAR, and another port (to bus
        // 2) with a 4 KiB device. The buses are where depth first puts
        // them: A's 1, its port's 2, B's 3.
        let mut bus = Bus::default();
        bus.0.insert(at(0, 0, 0), function(0x1B36, 0x0008, 0x06_00_00, false));
        bus.0.insert(at(0, 1, 0), bridge());
        bus.0.insert(at(0, 2, 0), device(0x1000, 0));
        bus.0.insert(at(0, 3, 0), bridge());
        bus.0.insert(at(1, 0, 0), device(0x4000, 0x10_0000));
        bus.0.insert(at(1, 1, 0), bridge());
        bus.0.insert(at(2, 0, 0), device(0x1000, 0));
        let mut window = Window::new(0x1000_0000, 0x1000_0000, 0x1000_0000);

        let done = assign_bridges(&mut bus, 0, 255, &mut window, None);
        assert_eq!(done, Bridges { last_bus: 3, bridges: 3, placed: 3, dropped: 0 });
        let buses = |bus: &mut Bus, a| bus.read32(a, BRIDGE_BUSES) & 0xFF_FFFF;
        assert_eq!(buses(&mut bus, at(0, 1, 0)), 0x02_01_00, "A: primary 0, secondary 1, subordinate 2");
        assert_eq!(buses(&mut bus, at(1, 1, 0)), 0x02_02_01, "A's port: 1, 2, 2");
        assert_eq!(buses(&mut bus, at(0, 3, 0)), 0x03_03_00, "B: 0, 3, 3");

        // Behind A: 1 MiB + 1 MiB (its port's window, for 4 KiB) + 16
        // KiB, rounded up: 4 MiB, at the window's start.
        let memory = |bus: &mut Bus, a| bus.read32(a, BRIDGE_MEMORY);
        assert_eq!(memory(&mut bus, at(0, 1, 0)), 0x1030_1000, "A forwards 0x1000_0000 to 0x103F_FFFF");
        assert_eq!(memory(&mut bus, at(1, 1, 0)), 0x1010_1010, "its port forwards 0x1010_0000 to 0x101F_FFFF");
        assert_eq!(memory(&mut bus, at(0, 3, 0)) & 0xFFFF, 0xFFF0, "B, with nothing behind it, is shut");
        // The devices' BARs inside their bridges' windows, largest first.
        assert_eq!(bar(&mut bus, at(1, 0, 0), 2), Some(Bar::Memory { base: 0x1000_0000, size: 0x10_0000, prefetchable: true }));
        assert_eq!(bar(&mut bus, at(1, 0, 0), 0), Some(Bar::Memory { base: 0x1020_0000, size: 0x4000, prefetchable: false }));
        assert_eq!(bar(&mut bus, at(2, 0, 0), 0), Some(Bar::Memory { base: 0x1010_0000, size: 0x1000, prefetchable: false }));
        // The first bus's own device is left to the caller, which places
        // it after the bridges, in what is left.
        assert_eq!(bar(&mut bus, at(0, 2, 0), 0), Some(Bar::Memory { base: 0, size: 0x1000, prefetchable: false }));
        assert_eq!(window.place(0x1000), Some(0x1040_0000));
        // Each open bridge passes memory both ways; prefetch and I/O shut.
        assert_eq!(command(&mut bus, at(0, 1, 0)) & (COMMAND_MEMORY | COMMAND_BUS_MASTER), COMMAND_MEMORY | COMMAND_BUS_MASTER);
        assert_eq!(bus.read32(at(0, 1, 0), BRIDGE_PREFETCH), 0x0000_FFF0);
        assert_eq!(bus.read32(at(0, 1, 0), BRIDGE_IO) & 0xFFFF, 0x00F0);
        // And a scan of the numbered buses finds all of it.
        assert_eq!(scan_buses(&mut bus, 0..=done.last_bus).len(), 7);
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn bridges_past_the_last_bus_or_the_window_are_left_shut() {
        let mut bus = Bus::default();
        bus.0.insert(at(0, 1, 0), bridge());
        bus.0.insert(at(1, 0, 0), device(0x4000, 0));
        bus.0.insert(at(0, 2, 0), bridge());
        // Bus numbers 0 and 1 only: the second bridge gets none.
        let mut window = Window::new(0x1000_0000, 0x1000_0000, 0x10_0000);
        let done = assign_bridges(&mut bus, 0, 1, &mut window, None);
        assert_eq!((done.last_bus, done.bridges), (1, 1));
        assert_eq!(bus.read32(at(0, 2, 0), BRIDGE_BUSES) & 0xFF_FFFF, 0, "no number for it");
        // A window of 1 MiB holds the first bridge's; nothing is left.
        assert_eq!((done.placed, done.dropped), (1, 0));
        let mut small = Window::new(0x1000_0000, 0x1000_0000, 0x8_0000);
        let mut bus2 = Bus::default();
        bus2.0.insert(at(0, 1, 0), bridge());
        bus2.0.insert(at(1, 0, 0), device(0x4000, 0));
        let done = assign_bridges(&mut bus2, 0, 255, &mut small, None);
        assert_eq!((done.placed, done.dropped), (0, 1), "512 KiB cannot hold a bridge's 1 MiB");
        assert_eq!(bus2.read32(at(0, 1, 0), BRIDGE_MEMORY) & 0xFFFF, 0xFFF0);
    }

    /// A device with an I/O BAR 0 of `ports` ports and a memory BAR 1
    /// of 4 KiB - as a legacy virtio device.
    fn ported(ports: u64) -> Function {
        let mut f = function(0x1AF4, 0x1001, 0x01_00_00, false);
        f.words[4] = 1; // I/O
        f.sizes[0] = ports;
        f.sizes[1] = 0x1000;
        f
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn io_bars_behind_bridges_get_a_page_each_in_the_bridges_io_windows() {
        // Root port A (bus 1): a device with 32 ports, and another port
        // (bus 2) with a device of 256. Root port B (bus 3): a device
        // with only memory - its I/O window stays shut.
        let mut bus = Bus::default();
        bus.0.insert(at(0, 1, 0), bridge());
        bus.0.insert(at(1, 0, 0), ported(0x20));
        bus.0.insert(at(1, 1, 0), bridge());
        bus.0.insert(at(2, 0, 0), ported(0x100));
        bus.0.insert(at(0, 2, 0), bridge());
        bus.0.insert(at(3, 0, 0), device(0x1000, 0));
        let mut window = Window::new(0x1000_0000, 0x1000_0000, 0x1000_0000);
        // QEMU's virt: ports 0 to 0xFFFF at 0x3EFF_0000; the first page
        // left alone (the legacy ports).
        let mut io = Window::new(0x1000, 0x3EFF_1000, 0xF000);
        let done = assign_bridges(&mut bus, 0, 255, &mut window, Some(&mut io));
        assert_eq!(done, Bridges { last_bus: 3, bridges: 3, placed: 5, dropped: 0 });
        // A: a page for its device, a page for its port's window: 8 KiB,
        // aligned to it - 0x2000 to 0x3FFF. Its port: 0x3000 to 0x3FFF.
        assert_eq!(bus.read32(at(0, 1, 0), BRIDGE_IO) & 0xFFFF, 0x3020);
        assert_eq!(bus.read32(at(1, 1, 0), BRIDGE_IO) & 0xFFFF, 0x3030);
        assert_eq!(bus.read32(at(0, 1, 0), BRIDGE_IO_HIGH), 0);
        assert_eq!(bar(&mut bus, at(1, 0, 0), 0), Some(Bar::Io { base: 0x2000, size: 0x20 }));
        assert_eq!(bar(&mut bus, at(2, 0, 0), 0), Some(Bar::Io { base: 0x3000, size: 0x100 }));
        // Both pass ports and memory; B passes memory only.
        let both = COMMAND_IO | COMMAND_MEMORY | COMMAND_BUS_MASTER;
        assert_eq!(command(&mut bus, at(0, 1, 0)) & both, both);
        assert_eq!(command(&mut bus, at(1, 1, 0)) & both, both);
        assert_eq!(command(&mut bus, at(0, 2, 0)) & both, COMMAND_MEMORY | COMMAND_BUS_MASTER);
        assert_eq!(bus.read32(at(0, 2, 0), BRIDGE_IO) & 0xFFFF, 0x00F0, "B's I/O window shut");
        // What is left of the I/O window: from 0x4000, for bus 0's own.
        assert_eq!(io.place(IO_SLOT), Some(0x4000));

        // Without an I/O window (the caller has none): I/O windows shut,
        // the I/O BARs not placed.
        let mut bus = Bus::default();
        bus.0.insert(at(0, 1, 0), bridge());
        bus.0.insert(at(1, 0, 0), ported(0x20));
        let mut window = Window::new(0x1000_0000, 0x1000_0000, 0x1000_0000);
        let done = assign_bridges(&mut bus, 0, 255, &mut window, None);
        assert_eq!((done.placed, done.dropped), (1, 1), "the memory BAR placed, the ports not");
        assert_eq!(bus.read32(at(0, 1, 0), BRIDGE_IO) & 0xFFFF, 0x00F0);
        assert_eq!(command(&mut bus, at(0, 1, 0)) & COMMAND_IO, 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn scan_finds_every_function() {
        let mut bus = Bus::default();
        bus.0.insert(at(0, 0, 0), function(0x8086, 0x1237, 0x06_00_00, false));
        bus.0.insert(at(0, 1, 0), function(0x8086, 0x7000, 0x06_01_00, true));
        bus.0.insert(at(0, 1, 1), function(0x8086, 0x7010, 0x01_01_80, false));
        bus.0.insert(at(0, 1, 3), function(0x8086, 0x7113, 0x06_80_00, false));
        bus.0.insert(at(0, 4, 0), function(0x1AF4, 0x1001, 0x01_00_00, false));
        // A function 2 behind a single-function device is not looked at.
        bus.0.insert(at(0, 4, 2), function(0xDEAD, 0xBEEF, 0, false));
        bus.0.insert(at(3, 31, 0), function(0x1234, 0x5678, 0x02_00_00, false));
        let found = scan(&mut bus);
        let addresses: Vec<Address> = found.iter().map(|d| d.address).collect();
        assert_eq!(addresses, vec![at(0, 0, 0), at(0, 1, 0), at(0, 1, 1), at(0, 1, 3), at(0, 4, 0), at(3, 31, 0)]);
        let virtio = found[4];
        assert_eq!((virtio.vendor, virtio.device, virtio.class, virtio.subclass), (0x1AF4, 0x1001, 1, 0));
        assert_eq!(found[2].prog_if, 0x80);
        assert_eq!((found[2].class, found[2].subclass), (0x01, 0x01), "an IDE controller");
    }

    #[test]
    fn bars_are_decoded_and_sized() {
        let mut bus = Bus::default();
        let mut f = function(0x1AF4, 0x1001, 0x01_00_00, false);
        f.words[1] = 0x0010_0007; // capabilities; IO, memory, bus master on
        f.words[4] = 0xC041; // I/O at 0xC040
        f.sizes[0] = 0x40;
        f.words[5] = 0xFEBD_1000; // 32-bit memory
        f.sizes[1] = 0x1000;
        f.words[8] = 0xFE00_000C; // 64-bit prefetchable...
        f.words[9] = 0x0000_0001; // ...at 0x1_FE00_0000
        f.sizes[4] = 0x4000;
        f.sizes[5] = u64::MAX;
        let a = at(0, 4, 0);
        bus.0.insert(a, f);
        assert_eq!(bar(&mut bus, a, 0), Some(Bar::Io { base: 0xC040, size: 0x40 }));
        assert_eq!(bar(&mut bus, a, 1), Some(Bar::Memory { base: 0xFEBD_1000, size: 0x1000, prefetchable: false }));
        assert_eq!(bar(&mut bus, a, 2), None, "unused");
        assert_eq!(bar(&mut bus, a, 4), Some(Bar::Memory { base: 0x1_FE00_0000, size: 0x4000, prefetchable: true }));
        assert_eq!(bar(&mut bus, a, 6), None);
        // Sizing put everything back, decoding included.
        assert_eq!(bus.read32(a, BAR0), 0xC041);
        assert_eq!(bus.read32(a, BAR0 + 0x14), 1);
        assert_eq!(command(&mut bus, a), 0x0007);
    }

    #[test]
    fn capabilities_and_msix() {
        let mut bus = Bus::default();
        let mut f = function(0x1AF4, 0x1001, 0x01_00_00, false);
        f.words[1] = 0x0010_0000;
        f.words[CAPABILITIES as usize / 4] = 0x40;
        f.words[0x40 / 4] = 0x0000_5009; // vendor-specific (9), next 0x50
        f.words[0x50 / 4] = 0x0001_0011; // MSI-X, last; 2 entries
        f.words[0x54 / 4] = 0x0000_0001; // table in BAR1 at offset 0
        f.words[0x58 / 4] = 0x0000_0801; // pending bits in BAR1 at 0x800
        let a = at(0, 4, 0);
        bus.0.insert(a, f);
        assert_eq!(capabilities(&mut bus, a), vec![(0x09, 0x40), (0x11, 0x50)]);
        let m = msix(&mut bus, a).unwrap();
        assert_eq!(m, MsiX { capability: 0x50, table_bar: 1, table_offset: 0, pending_bar: 1, pending_offset: 0x800, entries: 2 });
        assert_eq!((m.first_in(1), m.first_in(0)), (Some(0), None));
        let nvme = MsiX { table_bar: 0, table_offset: 0x3000, pending_bar: 0, pending_offset: 0x2000, ..m };
        assert_eq!(nvme.first_in(0), Some(0x2000), "whichever comes first");
        let split = MsiX { table_bar: 0, table_offset: 0x3000, pending_bar: 2, ..m };
        assert_eq!((split.first_in(0), split.first_in(2)), (Some(0x3000), Some(0x800)));
        enable_msix(&mut bus, a, &m);
        assert_eq!(bus.read32(a, 0x50) >> 16, 0x8001, "enabled, entry count kept");
        assert_eq!(msi_message(3, 0x30), (0xFEE0_3000, 0x30));
    }

    /// A function with PM at 0x40 (D1 and D2 offered when `d12`), then
    /// MSI at 0x50.
    fn with_pm(d12: bool) -> Function {
        let mut f = function(0x1AF4, 0x1041, 0x02_00_00, false);
        f.words[1] = 0x0010_0007;
        f.words[CAPABILITIES as usize / 4] = 0x40;
        f.words[0x40 / 4] = 0x0003_5001 | if d12 { 0x0600 << 16 } else { 0 };
        f.words[0x44 / 4] = 0x0000_8000; // D0, a PME recorded
        f.words[0x50 / 4] = 0x0081_0005; // MSI, 64-bit, enabled
        f.words[0x54 / 4] = 0xFEE0_0000;
        f.words[0x5C / 4] = 0x0000_0031;
        f
    }

    #[test]
    fn power_states_are_set_through_pmcsr() {
        let mut bus = Bus::default();
        let a = at(0, 5, 0);
        bus.0.insert(a, with_pm(false));
        let pm = power_management(&mut bus, a).unwrap();
        assert_eq!(pm, PowerManagement { capability: 0x40, d1: false, d2: false, no_soft_reset: false });
        assert_eq!(power_state(&mut bus, a, &pm), D0);
        assert!(set_power_state(&mut bus, a, &pm, D3HOT));
        assert_eq!(bus.read32(a, 0x44), 0x0000_0003, "D3hot; the PME status not written as 1 (not cleared)");
        assert_eq!(power_state(&mut bus, a, &pm), D3HOT);
        assert!(!set_power_state(&mut bus, a, &pm, D1), "D1 not offered");
        assert!(!set_power_state(&mut bus, a, &pm, 4));
        assert_eq!(power_state(&mut bus, a, &pm), D3HOT, "nothing written for a refused state");
        let mut b = Bus::default();
        b.0.insert(a, with_pm(true));
        let pm = power_management(&mut b, a).unwrap();
        assert!(pm.d1 && pm.d2 && set_power_state(&mut b, a, &pm, D2));
        assert_eq!((transition_wait_us(D3HOT, D0), transition_wait_us(D0, D3HOT), transition_wait_us(D2, D0), transition_wait_us(D0, D0)), (10_000, 10_000, 200, 0));
        let mut none = Bus::default();
        none.0.insert(a, function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(power_management(&mut none, a), None);
    }

    #[test]
    fn a_reset_function_gets_its_configuration_back_but_not_its_state() {
        let mut bus = Bus::default();
        let a = at(0, 5, 0);
        let mut f = with_pm(false);
        f.sizes[0] = 0x1000;
        f.words[4] = 0xFEB0_0000;
        bus.0.insert(a, f);
        let saved = save_config(&mut bus, a);
        let pm = power_management(&mut bus, a).unwrap();
        set_power_state(&mut bus, a, &pm, D3HOT);
        // D3hot -> D0 without No_Soft_Reset: the function is reset.
        {
            let f = bus.0.get_mut(&a).unwrap();
            f.words[1] &= 0xFFFF_0000;
            f.words[4] = 0;
            f.words[0x50 / 4] &= !(1 << 16);
            f.words[0x54 / 4] = 0;
            f.words[0x5C / 4] = 0;
        }
        let reset = bus.0.get(&a).unwrap().words;
        restore_config(&mut bus, a, &saved, false);
        assert_eq!(bus.read32(a, 0x04) & 0xFFFF, 0x0003, "decoding back, bus mastering not: no driver holds it");
        bus.0.get_mut(&a).unwrap().words = reset;
        restore_config(&mut bus, a, &saved, true);
        assert_eq!(bus.read32(a, 0x04) & 0xFFFF, 0x0007, "decoding and bus mastering back");
        assert_eq!(bus.read32(a, 0x10), 0xFEB0_0000, "BAR 0 back");
        assert_eq!((bus.read32(a, 0x50) >> 16 & 1, bus.read32(a, 0x54), bus.read32(a, 0x5C)), (1, 0xFEE0_0000, 0x31), "MSI back");
        assert_eq!(power_state(&mut bus, a, &pm), D3HOT, "PMCSR not written by the restore");
    }

    #[test]
    fn msi_is_found_and_pointed_at_a_cpu() {
        let mut bus = Bus::default();
        let mut f = function(0x8086, 0x2922, 0x01_06_01, false);
        f.words[1] = 0x0010_0000;
        f.words[CAPABILITIES as usize / 4] = 0x80;
        // QEMU's ICH9 AHCI: MSI at 0x80, 32-bit, one message; then SATA.
        f.words[0x80 / 4] = 0x0000_A805;
        f.words[0xA8 / 4] = 0x0010_0012;
        let a = at(0, 4, 0);
        bus.0.insert(a, f.clone());
        let m = msi(&mut bus, a).unwrap();
        assert_eq!(m, Msi { capability: 0x80, wide: false, maskable: false });
        assert_eq!(msix(&mut bus, a), None);
        enable_msi(&mut bus, a, &m, 0xFEE0_1000, 0x31);
        assert_eq!(bus.read32(a, 0x84), 0xFEE0_1000);
        assert_eq!(bus.read32(a, 0x88), 0x31);
        assert_eq!(bus.read32(a, 0x80), 0x0001_A805, "on, the id and next kept");

        // 64-bit and maskable: the data and the mask move along; a
        // device that came up with more messages enabled gets one.
        let mut f = f;
        // 64-bit, maskable, capable of 32 messages (bits 3:1), 8 enabled.
        f.words[0x80 / 4] = 0x018A_A805 | 0x3 << 20;
        f.words[0x90 / 4] = 0xFFFF_FFFF; // all masked
        bus.0.insert(a, f);
        let m = msi(&mut bus, a).unwrap();
        assert_eq!(m, Msi { capability: 0x80, wide: true, maskable: true });
        enable_msi(&mut bus, a, &m, 0xFEE0_2000, 0x40);
        assert_eq!((bus.read32(a, 0x84), bus.read32(a, 0x88), bus.read32(a, 0x8C)), (0xFEE0_2000, 0, 0x40));
        assert_eq!(bus.read32(a, 0x90), 0, "message 0 unmasked");
        assert_eq!(bus.read32(a, 0x80) >> 16, 0x018B, "one message, on; what it is capable of kept");
    }

    /// big-usb-fault-1: Intel ICH's EHCI - power management at 0x50, the
    /// debug port at 0x58 (last on the list), the legacy support
    /// capability at EECP 0x68. Its 8 bytes may be a window; nothing
    /// over power management is.
    #[test]
    fn an_ich_ehci_controllers_legacy_support_may_be_a_window() {
        let mut bus = Bus::default();
        let mut f = function(0x8086, 0x293A, 0x0C_03_20, false);
        f.words[1] = 0x0010_0000;
        f.words[CAPABILITIES as usize / 4] = 0x50;
        f.words[0x50 / 4] = 0xC9C2_5801; // PM, next 0x58
        f.words[0x58 / 4] = 0x20A0_000A; // debug port, last
        f.words[0x68 / 4] = 0x0001_0001; // USBLEGSUP, the BIOS's
        let a = at(0, 0x1D, 7);
        bus.0.insert(a, f);
        // The debug port is its 4-byte header: 0x5C on is free.
        assert!(window_allowed(&mut bus, a, 0x68, 0x70), "past the debug port's header");
        assert!(!window_allowed(&mut bus, a, 0x58, 0x5C), "the debug port's header");
        assert!(!window_allowed(&mut bus, a, 0x54, 0x58), "power management's control");
        // Through EECP: exactly the capability's 8 bytes.
        assert!(ehci_legacy_window(&mut bus, a, 0x68, 0x68, 0x70));
        assert!(!ehci_legacy_window(&mut bus, a, 0x68, 0x68, 0x6C), "not the whole capability");
        assert!(!ehci_legacy_window(&mut bus, a, 0x68, 0x6C, 0x74), "not where the capability is");
        assert!(!ehci_legacy_window(&mut bus, a, 0x50, 0x50, 0x58), "power management, named as EECP");
        assert!(!ehci_legacy_window(&mut bus, a, 0x00, 0x68, 0x70), "no EECP");
        // A chain: a capability of another id first, then USBLEGSUP.
        bus.0.get_mut(&a).unwrap().words[0x60 / 4] = 0x0000_680A;
        assert!(ehci_legacy_window(&mut bus, a, 0x60, 0x68, 0x70));
        assert!(!ehci_legacy_window(&mut bus, a, 0x60, 0x60, 0x68), "an extended capability that is not legacy support");
        // Not an EHCI controller: never.
        let mut x = function(0x8086, 0x293A, 0x0C_03_30, false);
        x.words[0x68 / 4] = 0x0001_0001;
        let b = at(0, 0x14, 0);
        bus.0.insert(b, x);
        assert!(!ehci_legacy_window(&mut bus, b, 0x68, 0x68, 0x70), "an xHCI controller");
        // A USBLEGSUP over power management: refused.
        let mut y = function(0x8086, 0x293A, 0x0C_03_20, false);
        y.words[1] = 0x0010_0000;
        y.words[CAPABILITIES as usize / 4] = 0x68;
        y.words[0x68 / 4] = 0x0000_0001;
        let c = at(0, 0x1A, 7);
        bus.0.insert(c, y);
        assert!(!ehci_legacy_window(&mut bus, c, 0x68, 0x68, 0x70), "power management's registers");
    }

    /// big-usb-fault-1's second review: HCCPARAMS is read only through
    /// BAR 0 as recorded at boot, and only while the live BAR agrees.
    #[test]
    fn an_ehci_controllers_registers_are_its_recorded_bar_0_only() {
        let mut bus = Bus::default();
        let mut f = function(0x8086, 0x293A, 0x0C_03_20, false);
        f.words[1] = u32::from(COMMAND_MEMORY);
        f.words[BAR0 as usize / 4] = 0xFEBF_1000;
        let a = at(0, 0x1D, 7);
        bus.0.insert(a, f);
        let recorded = Some(Bar::Memory { base: 0xFEBF_1000, size: 0x400, prefetchable: false });
        assert_eq!(ehci_registers(&mut bus, a, recorded), Some(0xFEBF_1000));
        // Moved since boot: to RAM, say.
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0x0010_0000;
        assert_eq!(ehci_registers(&mut bus, a, recorded), None, "a BAR that is not the recorded one");
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0xFEBF_1000;
        // An I/O BAR, recorded or live; too small; no record.
        assert_eq!(ehci_registers(&mut bus, a, Some(Bar::Io { base: 0xC000, size: 0x20 })), None, "an I/O BAR");
        assert_eq!(ehci_registers(&mut bus, a, Some(Bar::Memory { base: 0xFEBF_1000, size: 8, prefetchable: false })), None, "too small");
        assert_eq!(ehci_registers(&mut bus, a, None), None);
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0xC001;
        assert_eq!(ehci_registers(&mut bus, a, recorded), None, "an I/O BAR live");
        // Each check alone: an I/O BAR live at the recorded memory base,
        // and a recorded I/O BAR whose base the live register names.
        let low = Some(Bar::Memory { base: 0xC000, size: 0x400, prefetchable: false });
        assert_eq!(ehci_registers(&mut bus, a, low), None, "an I/O BAR live, at the recorded base");
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0xC000;
        assert_eq!(ehci_registers(&mut bus, a, Some(Bar::Io { base: 0xC000, size: 0x20 })), None, "a recorded I/O BAR");
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0xFEBF_1000;
        // Memory not decoded.
        bus.0.get_mut(&a).unwrap().words[1] = 0;
        assert_eq!(ehci_registers(&mut bus, a, recorded), None, "memory not decoded");
        bus.0.get_mut(&a).unwrap().words[1] = u32::from(COMMAND_MEMORY) | 0x0010_0000;
        // Asleep: power management at 0x50 in D3hot.
        bus.0.get_mut(&a).unwrap().words[CAPABILITIES as usize / 4] = 0x50;
        bus.0.get_mut(&a).unwrap().words[0x50 / 4] = 0xC9C2_0001;
        bus.0.get_mut(&a).unwrap().words[0x54 / 4] = 3;
        assert_eq!(ehci_registers(&mut bus, a, recorded), None, "in D3hot");
        bus.0.get_mut(&a).unwrap().words[0x54 / 4] = 0;
        assert_eq!(ehci_registers(&mut bus, a, recorded), Some(0xFEBF_1000), "in D0");
        // A 64-bit BAR: both halves must agree.
        let wide = Some(Bar::Memory { base: 0x1_FEBF_1000, size: 0x400, prefetchable: false });
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4] = 0xFEBF_1004;
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4 + 1] = 1;
        assert_eq!(ehci_registers(&mut bus, a, wide), Some(0x1_FEBF_1000));
        bus.0.get_mut(&a).unwrap().words[BAR0 as usize / 4 + 1] = 0;
        assert_eq!(ehci_registers(&mut bus, a, wide), None, "the high half moved");
        // Not EHCI.
        let mut x = function(0x8086, 0x1E31, 0x0C_03_30, false);
        x.words[1] = u32::from(COMMAND_MEMORY);
        x.words[BAR0 as usize / 4] = 0xFEBF_1000;
        let b = at(0, 0x14, 0);
        bus.0.insert(b, x);
        assert_eq!(ehci_registers(&mut bus, b, recorded), None, "xHCI");
        // All ones: not an answer.
        assert_eq!(eecp_of(u32::MAX), None, "all ones");
        assert_eq!(eecp_of(0x0000_6871), Some(0x68));
        assert_eq!(eecp_of(0x0000_0001), Some(0));
    }

    /// big-usb-fault-1's fourth review: a device that flips its ids does
    /// not make the kernel map again - one mapping per function and
    /// recorded BAR, the EECP read again through it.
    #[test]
    fn ehci_mappings_are_one_per_function_whatever_its_ids_say() {
        let mut m = EhciMappings::new();
        let a = at(0, 0x1D, 7);
        let mut maps = 0;
        let mut reads = 0;
        for n in 0..1000u16 {
            let ids = (0x8086, 0x293A ^ (n & 1));
            let got = m.eecp(a, 0xFEBF_1000, ids, |base| { maps += 1; Some(base | 0xFFFF_0000_0000_0000) }, |mapped| {
                assert_eq!(mapped, 0xFFFF_0000_FEBF_1000, "read through the one mapping");
                reads += 1;
                0x0000_6871
            });
            assert_eq!(got, Some(0x68));
        }
        assert_eq!((maps, m.mappings()), (1, 1), "ids flipping 1000 times: one mapping");
        assert_eq!(reads, 1000, "each id change reads again");
        // The same ids: read once, then kept.
        let before = reads;
        for _ in 0..10 {
            m.eecp(a, 0xFEBF_1000, (0x8086, 0x293B), |_| panic!("mapped again"), |_| { reads += 1; 0x0000_6871 });
        }
        assert_eq!(reads, before, "kept while the ids stay");
        // All ones: not kept, read again next time; a failed map: None,
        // nothing kept.
        let b = at(0, 0x1A, 7);
        assert_eq!(m.eecp(b, 0xFEBF_2000, (0x8086, 0x2938), |base| Some(base), |_| u32::MAX), None);
        assert_eq!(m.eecp(b, 0xFEBF_2000, (0x8086, 0x2938), |_| panic!("mapped again"), |_| 0x0000_6871), Some(0x68));
        let c = at(0, 0x1B, 7);
        assert_eq!(m.eecp(c, 0xFEBF_3000, (0x8086, 0x2938), |_| None, |_| panic!("no mapping to read")), None);
        assert_eq!(m.mappings(), 2);
    }

    /// prt-2: a window is given over a chipset's own registers, never
    /// over the header or any capability (a vendor-specific one by its length).
    #[test]
    fn configuration_windows_keep_the_header_and_every_capability() {
        let mut bus = Bus::default();
        // An LPC bridge as Intel's: PIRQ routing at 0x60-0x6B, a
        // vendor-specific capability at 0xE0, last.
        let mut lpc = function(0x8086, 0x7000, 0x06_01_00, true);
        lpc.words[1] = 0x0010_0000;
        lpc.words[CAPABILITIES as usize / 4] = 0xE0;
        lpc.words[0xE0 / 4] = 0x000C_0009;
        let a = at(0, 0x1F, 0);
        bus.0.insert(a, lpc);
        assert!(window_allowed(&mut bus, a, 0x60, 0x6C), "the PIRQ registers");
        assert!(window_allowed(&mut bus, a, 0x40, 0xE0), "everything below the capability");
        assert!(!window_allowed(&mut bus, a, 0xE3, 0x100), "the vendor's body, as far as its length (12)");
        assert!(!window_allowed(&mut bus, a, 0xE8, 0xEC), "the vendor's last bytes");
        assert!(window_allowed(&mut bus, a, 0xEC, 0x100), "past the vendor capability");
        assert!(!window_allowed(&mut bus, a, 0xE0, 0xE4), "the vendor capability's header");
        assert!(!window_allowed(&mut bus, a, 0x3C, 0x44), "the header's last bytes");
        assert!(!window_allowed(&mut bus, a, 0x04, 0x06), "the command register");
        assert!(!window_allowed(&mut bus, a, 0x10, 0x14), "a BAR");
        assert!(!window_allowed(&mut bus, a, 0x60, 0x60), "empty");
        assert!(!window_allowed(&mut bus, a, 0x60, 0x101), "past 256 bytes");
        // PM at 0x40 (8 bytes), MSI at 0x50 (24), an unknown one (AGP, 2)
        // at 0x80, then MSI-X at 0xA0 (12), last.
        let mut f = function(0x1AF4, 0x1041, 0x02_00_00, false);
        f.words[1] = 0x0010_0000;
        f.words[CAPABILITIES as usize / 4] = 0x40;
        f.words[0x40 / 4] = 0x0003_5001;
        f.words[0x50 / 4] = 0x0080_8005;
        f.words[0x80 / 4] = 0x0000_A002;
        f.words[0xA0 / 4] = 0x0000_0011;
        let b = at(0, 5, 0);
        bus.0.insert(b, f);
        assert!(window_allowed(&mut bus, b, 0x48, 0x50), "between PM and MSI");
        assert!(!window_allowed(&mut bus, b, 0x44, 0x48), "PM's control register");
        assert!(!window_allowed(&mut bus, b, 0x60, 0x6C), "MSI runs to 0x68");
        assert!(window_allowed(&mut bus, b, 0x68, 0x80), "past MSI's most");
        assert!(!window_allowed(&mut bus, b, 0x90, 0x94), "the unknown one runs to the next, 0xA0");
        assert!(!window_allowed(&mut bus, b, 0xA8, 0xAC), "MSI-X");
        assert!(window_allowed(&mut bus, b, 0xAC, 0x100), "after MSI-X");
        // Narrow writes change only their bytes.
        bus.write32(a, 0x60, 0x8080_8080);
        bus.write8(a, 0x61, 0x0B);
        bus.write16(a, 0x62, 0x0A05);
        assert_eq!(bus.read32(a, 0x60), 0x0A05_0B80);
    }

    #[test]
    fn a_looping_capability_list_ends() {
        let mut bus = Bus::default();
        let mut f = function(1, 2, 0, false);
        f.words[1] = 0x0010_0000;
        f.words[CAPABILITIES as usize / 4] = 0x40;
        f.words[0x40 / 4] = 0x0000_4005; // points at itself
        let a = at(0, 0, 0);
        bus.0.insert(a, f);
        assert_eq!(capabilities(&mut bus, a).len(), 48);
        assert_eq!(msix(&mut bus, a), None);
    }

    #[test]
    fn scan_of_some_buses_finds_only_theirs() {
        let mut bus = Bus::default();
        bus.0.insert(at(0, 2, 0), function(0x8086, 0x2922, 0x01_06_01, false));
        bus.0.insert(at(5, 0, 0), function(0x1B36, 0x0010, 0x01_08_02, false));
        assert_eq!(scan_buses(&mut bus, 0..=0).iter().map(|d| d.address).collect::<Vec<_>>(), [at(0, 2, 0)]);
        assert_eq!(scan_buses(&mut bus, 1..=5).len(), 1);
    }

    #[test]
    fn ecam_has_a_mib_a_bus_and_4_kib_a_function() {
        assert_eq!(ecam_offset(at(0, 0, 0), 0, 0), 0);
        assert_eq!(ecam_offset(at(0, 2, 0), 0, 0x10), 0x1_0010);
        assert_eq!(ecam_offset(at(3, 31, 7), 2, 0xFFC), 0x1F_FFFC);
    }

    #[test]
    fn bars_are_given_places_in_a_window_aligned_to_their_size() {
        let mut window = Window::new(0x1000_0000, 0x4_1000_0000, 0x10_0000);
        assert_eq!(window.place(0x1000), Some(0x1000_0000));
        assert_eq!(window.place(0x4_0000), Some(0x1004_0000), "aligned to its size");
        assert_eq!(window.place(0x1000), Some(0x1008_0000));
        assert_eq!(window.place(0x3000), None, "not a power of two");
        assert_eq!(window.place(0x10_0000), None, "no room left");
        assert_eq!(window.to_cpu(0x1004_0010), Some(0x4_1004_0010));
        assert_eq!(window.to_cpu(0x2000_0000), None);
    }

    #[test]
    fn a_bar_set_reads_back_where_it_was_put() {
        let mut bus = Bus::default();
        let mut f = function(0x1B36, 0x0010, 0x01_08_02, false);
        f.words[4] = 0x4; // 64-bit memory
        f.sizes[0] = 0x4000;
        f.sizes[1] = u64::MAX;
        bus.0.insert(at(0, 3, 0), f);
        set_bar(&mut bus, at(0, 3, 0), 0, 0x80_1000_4000, true);
        assert_eq!(bar(&mut bus, at(0, 3, 0), 0), Some(Bar::Memory { base: 0x80_1000_4000, size: 0x4000, prefetchable: false }));
    }

    #[test]
    fn a_card_kept_for_debugging_is_never_handed_out_and_nobody_waits_for_it() {
        let (card, disk) = (at(0, 3, 0), at(0, 4, 0));
        let mut gate = Gate::new();
        gate.keep(card);
        gate.keep(card);
        assert!(!gate.may_hand_out(card));
        assert!(gate.may_hand_out(disk));
        assert_eq!(gate.may_master(card), Err(Refusal::Kept));
        // Not an IOMMU: nobody's bus mastering waits for a decision.
        assert_eq!(gate.may_master(disk), Ok(()));
        // An IOMMU kept as well: the others wait for it, the card stays kept.
        gate.keep_iommu(at(0, 1, 0));
        assert_eq!(gate.may_master(disk), Err(Refusal::IommuNotReady));
        gate.decided();
        assert_eq!(gate.may_master(disk), Ok(()));
        assert_eq!(gate.may_master(card), Err(Refusal::Kept));
    }

    #[test]
    fn a_card_whose_start_failed_is_let_go_to_init() {
        let (card, other) = (at(0, 3, 0), at(0, 4, 0));
        let mut gate = Gate::new();
        gate.keep(card);
        gate.keep(other);
        gate.release(card);
        assert!(gate.may_hand_out(card), "init gets it");
        assert_eq!(gate.may_master(card), Ok(()), "and its driver may use it");
        assert!(!gate.may_hand_out(other), "the other stays kept");
        gate.release(card);
        assert!(gate.may_hand_out(card), "twice is harmless");
    }

    #[test]
    fn with_nothing_kept_every_function_is_handed_out_and_may_master() {
        let gate = Gate::new();
        assert!(gate.may_hand_out(at(0, 1, 0)));
        assert_eq!(gate.may_master(at(0, 1, 0)), Ok(()));
        assert_eq!(gate.may_master(at(3, 0, 0)), Ok(()));
    }

    #[test]
    fn a_kept_iommu_is_never_handed_out_and_others_wait_for_it() {
        let (iommu, disk, card) = (at(0, 1, 0), at(0, 2, 0), at(1, 0, 0));
        let mut gate = Gate::new();
        gate.keep_iommu(iommu);
        // Kept: no driver, ever; its bus mastering is the kernel's.
        assert!(!gate.may_hand_out(iommu));
        assert!(gate.may_hand_out(disk) && gate.may_hand_out(card));
        // Before the IOMMU is decided, no device may reach memory.
        assert_eq!(gate.may_master(disk), Err(Refusal::IommuNotReady));
        assert_eq!(gate.may_master(card), Err(Refusal::IommuNotReady));
        assert_eq!(gate.may_master(iommu), Err(Refusal::Kept));
        gate.decided();
        assert_eq!(gate.may_master(disk), Ok(()));
        assert_eq!(gate.may_master(card), Ok(()));
        // Still the kernel's after.
        assert_eq!(gate.may_master(iommu), Err(Refusal::Kept));
        assert!(!gate.may_hand_out(iommu));
    }

    #[test]
    fn keeping_an_iommu_again_closes_the_gate_until_it_is_decided() {
        let mut gate = Gate::new();
        gate.keep_iommu(at(0, 1, 0));
        gate.decided();
        gate.keep_iommu(at(0, 3, 0));
        assert_eq!(gate.may_master(at(0, 2, 0)), Err(Refusal::IommuNotReady));
        gate.keep_iommu(at(0, 3, 0));
        gate.decided();
        assert_eq!(gate.may_master(at(0, 2, 0)), Ok(()));
        assert!(!gate.may_hand_out(at(0, 1, 0)) && !gate.may_hand_out(at(0, 3, 0)));
    }

    /// A bridge numbered `primary` -> `secondary..=subordinate`, with a
    /// PCI Express capability of port type `port` (None: conventional).
    fn numbered_bridge(primary: u8, secondary: u8, subordinate: u8, port: Option<u8>) -> Function {
        let mut f = bridge();
        f.words[6] = u32::from(subordinate) << 16 | u32::from(secondary) << 8 | u32::from(primary);
        if let Some(port) = port {
            f.words[1] |= u32::from(STATUS_CAPABILITIES) << 16;
            f.words[0x34 / 4] = 0x40;
            f.words[0x40 / 4] = u32::from(port) << 20 | u32::from(CAPABILITY_EXPRESS);
        }
        f
    }

    fn walk(bus: &mut Bus, target: Address) -> Result<Source, &'static str> {
        let devices = scan(bus);
        interrupt_source(bus, &devices, target, 0)
    }

    /// A function for `quiesce`, PCI Express or (`af`) one with Advanced
    /// Features at 0x40: Transactions Pending for its first `pending`
    /// status reads; a Function Level Reset clears its command, BARs, ROM
    /// BAR, interrupt line, Device Control, MSI's registers and MSI-X's
    /// control, as real hardware's does.
    struct Express {
        bus: Bus,
        pending: u32,
        resets: u32,
        af: bool,
    }

    impl ConfigSpace for Express {
        fn read32(&mut self, address: Address, offset: u8) -> u32 {
            let word = self.bus.read32(address, offset);
            if offset == 0x48 && self.pending > 0 && !self.af {
                self.pending -= 1;
                return word | 1 << (16 + 5);
            }
            if offset == 0x44 && self.pending > 0 && self.af {
                self.pending -= 1;
                return word | 1 << 8;
            }
            word
        }
        fn write32(&mut self, address: Address, offset: u8, value: u32) {
            self.bus.write32(address, offset, value);
        }
        fn write8(&mut self, address: Address, offset: u8, value: u8) {
            if self.af && offset == 0x44 && value & 1 != 0 {
                self.reset(address);
                return;
            }
            self.bus.write8(address, offset, value);
        }
        fn write16(&mut self, address: Address, offset: u8, value: u16) {
            if !self.af && offset == 0x48 && value & 1 << 15 != 0 {
                self.reset(address);
                return;
            }
            self.bus.write16(address, offset, value);
        }
    }

    impl Express {
        fn reset(&mut self, address: Address) {
            self.resets += 1;
            let af = self.af;
            let f = self.bus.0.get_mut(&address).unwrap();
            f.words[1] &= 0xFFFF_0000;
            f.words[4..10].fill(0);
            f.words[12] = 0;
            f.words[15] = 0;
            if !af {
                f.words[0x48 / 4] &= 0xFFFF_0000;
                f.words[0x68 / 4] &= 0xFFFF_0000;
            }
            // MSI's control (its read-only 64-bit and masking bits stay)
            // and registers; MSI-X's control (its table size stays).
            f.words[0x80 / 4] &= 0x0180_FFFF;
            f.words[0x84 / 4..0x84 / 4 + 4].fill(0);
            f.words[0xA0 / 4] &= 0x07FF_FFFF;
        }
    }

    /// Max read request 512 (bits 12-14: 2), no snoop (11), max payload
    /// 256 (5-7: 1), relaxed ordering (4).
    const DEVICE_CONTROL: u16 = 0x2830;
    /// LTR (bit 10), ARI forwarding (5), completion timeout range 5.
    const DEVICE_CONTROL_2: u16 = 0x0425;
    const MSI_ADDRESS: u32 = 0xFEE0_1000;

    fn express_with(vendor: u16, device: u16, af: bool, flr: bool, pending: u32) -> (Express, Address) {
        let mut f = function(vendor, device, 0x02_00_00, false);
        f.words[1] = u32::from(STATUS_CAPABILITIES) << 16 | 0x0002;
        f.words[4] = 0xFEB8_0000;
        f.sizes[0] = 0x2_0000;
        f.words[12] = 0xFEC0_0001; // ROM, enabled
        // A 64 KiB ROM: the fake keeps the BAR's writable bits only
        // (platform-dev-1's ROM sizing; stack-night-2).
        f.rom = 0x1_0000;
        f.words[15] = 0x0000_010B;
        f.words[0x34 / 4] = 0x40;
        if af {
            // AF: TP and (if `flr`) FLR capable, at byte +3.
            f.words[0x40 / 4] = u32::from(CAPABILITY_AF) | 0x80 << 8 | 6 << 16 | (1 | if flr { 2 } else { 0 }) << 24;
        } else {
            // Version 2, an endpoint.
            f.words[0x40 / 4] = u32::from(CAPABILITY_EXPRESS) | 0x80 << 8 | 2 << 16;
            f.words[0x44 / 4] = if flr { 1 << 28 } else { 0 };
            f.words[0x48 / 4] = u32::from(DEVICE_CONTROL);
            f.words[0x68 / 4] = u32::from(DEVICE_CONTROL_2);
        }
        // MSI at 0x80: 64-bit, per-vector masking (24 bytes), enabled;
        // MSI-X at 0xA0, its function mask set.
        f.words[0x80 / 4] = u32::from(CAPABILITY_MSI) | 0xA0 << 8 | (1 << 7 | 1 << 8 | 1) << 16;
        f.words[0x84 / 4] = MSI_ADDRESS;
        f.words[0x88 / 4] = 0;
        f.words[0x8C / 4] = 0x4041;
        f.words[0x90 / 4] = 0x0000_0003; // MSI's mask bits (vector 0, 1)
        f.words[0xA0 / 4] = u32::from(CAPABILITY_MSIX) | (1 << 14 | 7) << 16;
        let mut bus = Bus::default();
        bus.0.insert(at(0, 2, 0), f);
        (Express { bus, pending, resets: 0, af }, at(0, 2, 0))
    }

    fn express(flr: bool, pending: u32) -> (Express, Address) {
        express_with(0x8086, 0x10D3, false, flr, pending)
    }

    fn put_back(config: &mut Express, address: Address) {
        assert_eq!(config.read32(address, 0x10), 0xFEB8_0000, "its BAR back");
        assert_eq!(config.read32(address, 0x30), 0xFEC0_0001, "its ROM BAR back");
        assert_eq!(config.read32(address, 0x3C), 0x0000_010B, "its interrupt line back");
        assert_eq!(command(config, address), 0x0002, "memory on, bus mastering off");
        assert_eq!(config.read16(address, 0x82), 1 << 7 | 1 << 8 | 1, "MSI's control back, enabled");
        assert_eq!((config.read32(address, 0x84), config.read32(address, 0x8C)), (MSI_ADDRESS, 0x4041), "MSI's address and data back");
        assert_eq!(config.read32(address, 0x90), 3, "MSI's mask bits back");
        assert_eq!(config.read16(address, 0xA2), 1 << 14 | 7, "MSI-X's control back");
    }

    #[test]
    fn a_function_given_back_is_drained_then_reset_and_put_back_where_it_was() {
        let (mut config, address) = express(true, 3);
        let mut waited = std::vec::Vec::new();
        assert_eq!(quiesce(&mut config, address, |ms| waited.push(ms)), Quiesced::Reset);
        assert_eq!(waited, [1, 1, 1, 100], "three polls, then the reset's 100 ms");
        assert_eq!(config.resets, 1);
        put_back(&mut config, address);
        assert_eq!(config.read16(address, 0x48), DEVICE_CONTROL, "Device Control back, without the reset's bit");
        assert_eq!(config.read16(address, 0x68), DEVICE_CONTROL_2, "Device Control 2 back (k225-rest-2's fourth review)");
        // A version 1 capability: its +0x28 is reserved, never written.
        let (mut config, address) = express(true, 0);
        config.bus.write32(address, 0x40, u32::from(CAPABILITY_EXPRESS) | 0x80 << 8 | 1 << 16);
        config.bus.write32(address, 0x68, 0x0000_BEEF);
        assert_eq!(quiesce(&mut config, address, |_| {}), Quiesced::Reset);
        assert_eq!(config.read16(address, 0x68), 0, "version 1: +0x28 left as the reset left it");
        // Without FLR: drained only.
        let (mut config, address) = express(false, 0);
        assert_eq!(quiesce(&mut config, address, |_| {}), Quiesced::Drained);
        assert_eq!(config.resets, 0);
        // Never drained: not reset, said.
        let (mut config, address) = express(true, u32::MAX);
        let mut waits = 0;
        assert_eq!(quiesce(&mut config, address, |_| waits += 1), Quiesced::Busy);
        assert_eq!((waits, config.resets), (QUIESCE_POLLS, 0));
        // Conventional PCI.
        let mut bus = Bus::default();
        bus.0.insert(at(0, 3, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(quiesce(&mut bus, at(0, 3, 0), |_| panic!("no waits")), Quiesced::NotExpress);
    }

    /// k225-rest-2's third review: the I219 (an Intel PCH's, not Express)
    /// resets through Advanced Features.
    #[test]
    fn a_function_with_advanced_features_resets_through_them() {
        let (mut config, address) = express_with(0x8086, 0x15BC, true, true, 2);
        let mut waited = std::vec::Vec::new();
        assert_eq!(quiesce(&mut config, address, |ms| waited.push(ms)), Quiesced::Reset);
        assert_eq!(waited, [1, 1, 100], "AF's Transactions Pending, then the reset");
        assert_eq!(config.resets, 1);
        put_back(&mut config, address);
        // AF with TP but no FLR: drained only.
        let (mut config, address) = express_with(0x8086, 0x15BC, true, false, 1);
        assert_eq!(quiesce(&mut config, address, |_| {}), Quiesced::Drained);
        assert_eq!(config.resets, 0);
    }

    #[test]
    fn functions_linux_knows_flr_to_hang_are_not_reset() {
        for (vendor, device) in [(0x8086, 0x1502), (0x8086, 0x1503), (0x1022, 0x149c), (0x14c3, 0x0616)] {
            let (mut config, address) = express_with(vendor, device, false, true, 0);
            assert_eq!(quiesce(&mut config, address, |_| {}), Quiesced::Drained, "{vendor:04x}:{device:04x}");
            assert_eq!(config.resets, 0);
        }
        // The same device number from another vendor: reset.
        let (mut config, address) = express_with(0x10EC, 0x1502, false, true, 0);
        assert_eq!(quiesce(&mut config, address, |_| {}), Quiesced::Reset);
    }

    #[test]
    fn the_buses_behind_numbered_bridges() {
        let mut bus = Bus::default();
        bus.0.insert(at(0, 0, 0), function(0x1AF4, 0x1001, 0x01_00_00, false));
        assert_eq!(last_bus_behind(&mut bus, 0, 255), 0, "no bridge");
        // Two bridges on the root bus, one with another behind it.
        bus.0.insert(at(0, 2, 0), numbered_bridge(0, 1, 2, None));
        bus.0.insert(at(1, 0, 0), numbered_bridge(1, 2, 2, None));
        bus.0.insert(at(0, 3, 0), numbered_bridge(0, 3, 3, None));
        assert_eq!(last_bus_behind(&mut bus, 0, 255), 3);
        assert_eq!(last_bus_behind(&mut bus, 0, 2), 2, "no further than the host bridge's buses");
        // One not numbered (as firmware may leave it), one numbered
        // backwards, one whose primary is another bus: none counts.
        let mut bus = Bus::default();
        bus.0.insert(at(0, 1, 0), numbered_bridge(0, 0, 0, None));
        bus.0.insert(at(0, 2, 0), numbered_bridge(0, 5, 4, None));
        bus.0.insert(at(0, 3, 0), numbered_bridge(7, 8, 9, None));
        assert_eq!(last_bus_behind(&mut bus, 0, 255), 0);
        // A root bus that is not 0.
        let mut bus = Bus::default();
        bus.0.insert(at(4, 1, 0), numbered_bridge(4, 5, 6, None));
        assert_eq!(last_bus_behind(&mut bus, 4, 255), 6);
        assert_eq!(last_bus_behind(&mut bus, 0, 255), 0);
    }

    #[test]
    fn a_function_behind_express_ports_keeps_its_own_id() {
        let mut bus = Bus::default();
        bus.0.insert(at(0, 0, 0), function(0x8086, 0x29C0, 0x06_00_00, false));
        bus.0.insert(at(0, 4, 0), function(0x1B36, 0x0010, 0x01_08_02, false));
        // Root port -> switch upstream -> downstream -> NVMe on bus 3.
        bus.0.insert(at(0, 1, 0), numbered_bridge(0, 1, 3, Some(PORT_ROOT)));
        bus.0.insert(at(1, 0, 0), numbered_bridge(1, 2, 3, Some(PORT_UPSTREAM)));
        bus.0.insert(at(2, 0, 0), numbered_bridge(2, 3, 3, Some(PORT_DOWNSTREAM)));
        bus.0.insert(at(3, 0, 0), function(0x1B36, 0x0010, 0x01_08_02, false));
        assert_eq!(walk(&mut bus, at(0, 4, 0)), Ok(Source::Exact(0x0020)), "on the root bus");
        assert_eq!(walk(&mut bus, at(3, 0, 0)), Ok(Source::Exact(0x0300)));
    }

    #[test]
    fn behind_a_bridge_to_pci_messages_carry_an_alias() {
        let mut bus = Bus::default();
        // Root port 00:1c.0 -> PCIe-to-PCI bridge 01:00.0 -> bus 2, an
        // old card at 02:03.0.
        bus.0.insert(at(0, 0x1C, 0), numbered_bridge(0, 1, 2, Some(PORT_ROOT)));
        bus.0.insert(at(1, 0, 0), numbered_bridge(1, 2, 2, Some(PORT_TO_PCI)));
        bus.0.insert(at(2, 3, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        // Alias 02:00.0: bus 2 alone.
        assert_eq!(walk(&mut bus, at(2, 3, 0)), Ok(Source::Buses { first: 2, last: 2 }));
        // A conventional PCI-to-PCI bridge under it, 02:04.0 -> bus 3:
        // the outer bridge's alias (bus 2) wins - buses 2 to 3.
        bus.0.get_mut(&at(1, 0, 0)).unwrap().words[6] = 3 << 16 | 2 << 8 | 1;
        bus.0.get_mut(&at(0, 0x1C, 0)).unwrap().words[6] = 3 << 16 | 1 << 8;
        bus.0.insert(at(2, 4, 0), numbered_bridge(2, 3, 3, None));
        bus.0.insert(at(3, 0, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(walk(&mut bus, at(3, 0, 0)), Ok(Source::Buses { first: 2, last: 3 }));
    }

    #[test]
    fn a_conventional_bridge_and_a_reverse_one_lend_their_own_id() {
        let mut bus = Bus::default();
        // A conventional bridge on the root bus, 00:1e.0 -> bus 5.
        bus.0.insert(at(0, 0x1E, 0), numbered_bridge(0, 5, 5, None));
        bus.0.insert(at(5, 1, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(walk(&mut bus, at(5, 1, 0)), Ok(Source::Buses { first: 0, last: 5 }), "alias 00:1e.0");
        // A reverse bridge (PCI to PCI Express), 00:1f.0 -> bus 6.
        bus.0.insert(at(0, 0x1F, 0), numbered_bridge(0, 6, 6, Some(PORT_FROM_PCI)));
        bus.0.insert(at(6, 0, 0), function(0x8086, 0x10D3, 0x02_00_00, false));
        assert_eq!(walk(&mut bus, at(6, 0, 0)), Ok(Source::Buses { first: 0, last: 6 }));
    }

    #[test]
    fn a_walk_that_cannot_decide_says_why() {
        let mut bus = Bus::default();
        // Bus 7 with no bridge to it (another host bridge's root bus).
        bus.0.insert(at(7, 0, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(walk(&mut bus, at(7, 0, 0)), Err("a bus no bridge leads to"));
        // A bridge whose port type is not a bridge's (an endpoint's, 0).
        bus.0.insert(at(0, 2, 0), numbered_bridge(0, 7, 7, Some(0)));
        assert_eq!(walk(&mut bus, at(7, 0, 0)), Err("a bridge of a kind not known"));
        // A bridge that says it leads to its own bus: a loop.
        let mut bus = Bus::default();
        bus.0.insert(at(4, 0, 0), numbered_bridge(4, 4, 4, Some(PORT_DOWNSTREAM)));
        bus.0.insert(at(4, 1, 0), function(0x8086, 0x100E, 0x02_00_00, false));
        assert_eq!(walk(&mut bus, at(4, 1, 0)), Err("a loop of bridges"));
    }
}
