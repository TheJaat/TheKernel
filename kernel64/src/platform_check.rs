//! What the kernel refuses to hand out as a platform device
//! (abi::device::PLATFORM, platform-dev-1; MaK-WSL's rules, mail 589).
//!
//! A platform device is memory and a line the firmware names - the AML's
//! `_CRS` on a PC (power's word), a device-tree node's `reg` and
//! `interrupts` elsewhere (the kernel's own reading). Nothing on a bus
//! can be asked whether it is really a device's, so the kernel checks it
//! against everything it knows is *not* free to give: memory, its own
//! pages, other devices' registers, the interrupt controllers, its own
//! devices and lines. This is that check, apart from where the facts
//! come from (the kernel's `platform_devices`), so that every refusal is
//! tested here on the host and again by the kernel's self-test.

use core::ops::Range;

/// The line a platform device asks for, in its controller's numbering:
/// a GSI on the PC, an INTID on a GIC, a source on a PLIC or APLIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub number: u32,
    pub level: bool,
    pub active_low: bool,
}

/// One ask: whole pages, and maybe a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    pub start: u64,
    pub size: u64,
    pub line: Option<Line>,
}

/// Why an ask was refused. Each is said in the kernel's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No size, a range that wraps, or more than PLATFORM_SIZE_MAX.
    Malformed,
    /// Not page-aligned: the asker rounds out to whole pages first.
    Unaligned,
    /// Memory the firmware's map calls usable (or ACPI's memory).
    UsableMemory,
    /// The kernel's own pages.
    KernelPages,
    /// A PCI function's BAR, or a PCI host's window of them.
    PciBar,
    /// Another platform device's pages.
    Granted,
    /// The TPM's page (tpmd's).
    Tpm,
    /// An Intel display's OpRegion (its driver's).
    OpRegion,
    /// An interrupt controller's frame: LAPIC, I/O APIC, GIC, ITS, v2m,
    /// PLIC, APLIC, IMSIC.
    InterruptController,
    /// A device the kernel drives itself: its serial port, its clock,
    /// fw_cfg, an IOMMU.
    KernelDevice,
    /// A line no interrupt controller here has.
    NoSuchLine,
    /// A line the kernel keeps: the timer's, the IPIs', the GIC's
    /// maintenance and every private one, the PC's ISA 0, 1, 2, 4, 12.
    KernelLine,
    /// A line another holder has: routed already, a PCI function's
    /// route, another grant's, a virtio place's.
    LineHeld,
}

impl Refusal {
    /// What the log says.
    pub fn why(self) -> &'static str {
        match self {
            Refusal::Malformed => "a range of no size, that wraps, or larger than PLATFORM_SIZE_MAX",
            Refusal::Unaligned => "a range not page-aligned",
            Refusal::UsableMemory => "memory the firmware's map calls usable",
            Refusal::KernelPages => "the kernel's own pages",
            Refusal::PciBar => "a PCI BAR or a PCI host's window",
            Refusal::Granted => "another platform device's pages",
            Refusal::Tpm => "the TPM's page",
            Refusal::OpRegion => "an Intel display's OpRegion",
            Refusal::InterruptController => "an interrupt controller's frame",
            Refusal::KernelDevice => "a device the kernel drives itself",
            Refusal::NoSuchLine => "an interrupt no controller here has",
            Refusal::KernelLine => "one of the kernel's interrupts (timer, IPI, private, ISA)",
            Refusal::LineHeld => "an interrupt another holder has",
        }
    }

    /// Every refusal, for the self-test's count.
    pub const ALL: [Refusal; 13] = [
        Refusal::Malformed,
        Refusal::Unaligned,
        Refusal::UsableMemory,
        Refusal::KernelPages,
        Refusal::PciBar,
        Refusal::Granted,
        Refusal::Tpm,
        Refusal::OpRegion,
        Refusal::InterruptController,
        Refusal::KernelDevice,
        Refusal::NoSuchLine,
        Refusal::KernelLine,
        Refusal::LineHeld,
    ];
}

/// What the kernel knows is not free to give, as physical ranges and
/// questions about lines.
pub struct Facts<'a> {
    pub page: u64,
    pub size_max: u64,
    pub usable: &'a [Range<u64>],
    pub kernel: &'a [Range<u64>],
    pub bars: &'a [Range<u64>],
    pub granted: &'a [Range<u64>],
    pub tpm: &'a [Range<u64>],
    pub opregion: &'a [Range<u64>],
    pub controllers: &'a [Range<u64>],
    pub kernel_devices: &'a [Range<u64>],
    /// Lines other platform devices have.
    pub granted_lines: &'a [u32],
    /// Whether a controller here has the line.
    pub line_exists: &'a dyn Fn(u32) -> bool,
    /// Whether the kernel keeps it for itself.
    pub line_kernels: &'a dyn Fn(u32) -> bool,
    /// Whether another holder has it already.
    pub line_held: &'a dyn Fn(u32) -> bool,
}

fn overlaps(range: &Range<u64>, others: &[Range<u64>]) -> bool {
    others.iter().any(|other| other.start < range.end && range.start < other.end)
}

/// Whether `ask` may be granted, given `facts`: the pages it covers if
/// so, else the first rule it breaks, in the order the doc lists them.
pub fn check(ask: &Ask, facts: &Facts<'_>) -> Result<Range<u64>, Refusal> {
    let end = ask.start.checked_add(ask.size).ok_or(Refusal::Malformed)?;
    if ask.size == 0 || ask.size > facts.size_max {
        return Err(Refusal::Malformed);
    }
    if ask.start % facts.page != 0 || ask.size % facts.page != 0 {
        return Err(Refusal::Unaligned);
    }
    let range = ask.start..end;
    let rules: [(&[Range<u64>], Refusal); 8] = [
        (facts.kernel, Refusal::KernelPages),
        (facts.usable, Refusal::UsableMemory),
        (facts.bars, Refusal::PciBar),
        (facts.granted, Refusal::Granted),
        (facts.tpm, Refusal::Tpm),
        (facts.opregion, Refusal::OpRegion),
        (facts.controllers, Refusal::InterruptController),
        (facts.kernel_devices, Refusal::KernelDevice),
    ];
    for (ranges, refusal) in rules {
        if overlaps(&range, ranges) {
            return Err(refusal);
        }
    }
    if let Some(line) = ask.line {
        if !(facts.line_exists)(line.number) {
            return Err(Refusal::NoSuchLine);
        }
        if (facts.line_kernels)(line.number) {
            return Err(Refusal::KernelLine);
        }
        if facts.granted_lines.contains(&line.number) || (facts.line_held)(line.number) {
            return Err(Refusal::LineHeld);
        }
    }
    Ok(range)
}

/// Whether a GIC line is the kernel's: every SGI (0-15, the IPIs) and
/// PPI (16-31: the timers, the maintenance interrupt 25, the PMU) is
/// private to each CPU, never a device's to give.
pub const fn gic_kernels(intid: u32) -> bool {
    intid < 32
}

/// Whether a PC's GSI is the kernel's: ISA IRQ 0's (the timer), 1's
/// (the keyboard), 4's (COM1) and 12's (the mouse), wherever the MADT
/// routes them (`isa_gsi(irq)`), and GSI 2 (the 8254's usual override
/// target, the old cascade).
pub fn pc_kernels(gsi: u32, isa_gsi: impl Fn(u8) -> u32) -> bool {
    gsi == 2 || [0u8, 1, 4, 12].iter().any(|&irq| isa_gsi(irq) == gsi)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 0x1000;

    struct World {
        usable: [Range<u64>; 2],
        kernel: [Range<u64>; 1],
        bars: [Range<u64>; 1],
        granted: [Range<u64>; 1],
        tpm: [Range<u64>; 1],
        opregion: [Range<u64>; 1],
        controllers: [Range<u64>; 2],
        kernel_devices: [Range<u64>; 1],
        granted_lines: [u32; 1],
    }

    fn world() -> World {
        World {
            usable: [0..0x9F000, 0x10_0000..0x4000_0000],
            kernel: [0x20_0000..0x40_0000],
            bars: [0xFEB0_0000..0xFEB0_4000],
            granted: [0xFEDC_2000..0xFEDC_3000],
            tpm: [0xFED4_0000..0xFED4_5000],
            opregion: [0x7F00_0000..0x7F00_2000],
            controllers: [0xFEC0_0000..0xFEC0_1000, 0xFEE0_0000..0xFEE0_1000],
            kernel_devices: [0xFE00_0000..0xFE00_1000],
            granted_lines: [10],
        }
    }

    fn with<R>(w: &World, f: impl FnOnce(&Facts<'_>) -> R) -> R {
        let exists = |n: u32| n < 24;
        let kernels = |n: u32| pc_kernels(n, |irq| if irq == 0 { 2 } else { u32::from(irq) });
        let held = |n: u32| n == 11;
        f(&Facts {
            page: PAGE,
            size_max: 16 << 20,
            usable: &w.usable,
            kernel: &w.kernel,
            bars: &w.bars,
            granted: &w.granted,
            tpm: &w.tpm,
            opregion: &w.opregion,
            controllers: &w.controllers,
            kernel_devices: &w.kernel_devices,
            granted_lines: &w.granted_lines,
            line_exists: &exists,
            line_kernels: &kernels,
            line_held: &held,
        })
    }

    fn ask(start: u64, size: u64, line: Option<u32>) -> Ask {
        Ask { start, size, line: line.map(|number| Line { number, level: true, active_low: true }) }
    }

    #[test]
    fn a_free_page_and_a_free_line_are_granted() {
        let w = world();
        with(&w, |f| assert_eq!(check(&ask(0xFED8_1000, PAGE, Some(7)), f), Ok(0xFED8_1000..0xFED8_2000)));
        with(&w, |f| assert_eq!(check(&ask(0xFED8_1000, 2 * PAGE, None), f), Ok(0xFED8_1000..0xFED8_3000), "no line: polled"));
        // Right beside each refused range: no overlap is no refusal.
        with(&w, |f| assert!(check(&ask(0xFEB0_4000, PAGE, None), f).is_ok(), "the page after a BAR"));
        with(&w, |f| assert!(check(&ask(0xFEDC_1000, PAGE, None), f).is_ok(), "the page before a grant"));
    }

    #[test]
    fn every_range_rule_refuses() {
        let w = world();
        let cases = [
            (ask(0xFED8_1000, 0, None), Refusal::Malformed),
            (ask(u64::MAX - 0xFFF, 2 * PAGE, None), Refusal::Malformed),
            (ask(0xFE00_0000, 32 << 20, None), Refusal::Malformed),
            (ask(0xFED8_1500, 0x400, None), Refusal::Unaligned),
            (ask(0xFED8_1000, 0x400, None), Refusal::Unaligned),
            (ask(0x3FFF_F000, PAGE, None), Refusal::UsableMemory),
            (ask(0x9E000, 2 * PAGE, None), Refusal::UsableMemory),
            (ask(0x20_0000, PAGE, None), Refusal::KernelPages),
            (ask(0xFEB0_3000, 2 * PAGE, None), Refusal::PciBar),
            (ask(0xFEDC_2000, PAGE, None), Refusal::Granted),
            (ask(0xFED4_4000, PAGE, None), Refusal::Tpm),
            (ask(0x7F00_1000, PAGE, None), Refusal::OpRegion),
            (ask(0xFEE0_0000, PAGE, None), Refusal::InterruptController),
            (ask(0xFEC0_0000, PAGE, None), Refusal::InterruptController),
            (ask(0xFE00_0000, PAGE, None), Refusal::KernelDevice),
        ];
        for (asked, refusal) in cases {
            with(&w, |f| assert_eq!(check(&asked, f), Err(refusal), "{asked:x?}"));
        }
    }

    #[test]
    fn the_kernels_pages_are_refused_even_outside_usable_memory() {
        // The image in memory the map does not call usable (a loader's
        // own region): still the kernel's.
        let mut w = world();
        w.usable = [0..0x9F000, 0x50_0000..0x4000_0000];
        with(&w, |f| assert_eq!(check(&ask(0x30_0000, PAGE, None), f), Err(Refusal::KernelPages)));
    }

    #[test]
    fn every_line_rule_refuses() {
        let w = world();
        let page = 0xFED8_1000;
        for (line, refusal) in [(24, Refusal::NoSuchLine), (2, Refusal::KernelLine), (1, Refusal::KernelLine), (4, Refusal::KernelLine), (12, Refusal::KernelLine), (10, Refusal::LineHeld), (11, Refusal::LineHeld)] {
            with(&w, |f| assert_eq!(check(&ask(page, PAGE, Some(line)), f), Err(refusal), "line {line}"));
        }
    }

    #[test]
    fn the_gic_keeps_its_private_lines() {
        assert!(gic_kernels(0) && gic_kernels(15) && gic_kernels(25) && gic_kernels(27) && gic_kernels(31));
        assert!(!gic_kernels(32) && !gic_kernels(39));
    }

    #[test]
    fn the_pcs_isa_lines_are_found_where_the_madt_routes_them() {
        // QEMU: ISA 0 overridden to GSI 2; a board routing COM1 to 20.
        let route = |irq: u8| match irq {
            0 => 2,
            4 => 20,
            irq => u32::from(irq),
        };
        assert!(pc_kernels(20, route) && pc_kernels(2, route) && pc_kernels(1, route) && pc_kernels(12, route));
        assert!(!pc_kernels(4, route), "COM1 is at 20 here, so GSI 4 is free");
        assert!(!pc_kernels(7, route) && !pc_kernels(9, route));
        // No override at all: ISA 0 at GSI 0, and GSI 2 - the old
        // cascade - still nobody's to be given.
        let identity = |irq: u8| u32::from(irq);
        assert!(pc_kernels(0, identity) && pc_kernels(2, identity));
    }
}
