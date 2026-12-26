//! Platform devices (abi::device::PLATFORM, platform-dev-1; MaK-WSL's
//! rules, mail 589): devices the firmware names that no bus can be
//! asked about, handed out as device handles shaped like a PCI one's -
//! registers and a wired line, no DMA.
//!
//! Who may ask: the holder of the platform handle (`Object::Platform`),
//! offered to init as "platform" with the right to copy it. init gives a
//! copy to power alone (for what the AML describes: an AMD laptop's GPIO
//! and I2C controllers) and keeps its own for the device table's `dt`
//! rows. A driver gets the device that results, never the handle.
//!
//! What is asked: on a machine with a device tree, a node's number from
//! its "dtnode" message - the range and line are the kernel's own
//! reading of the tree (`Tree::platform_nodes`), so the asker cannot name
//! an address. On a PC, a `PlatformAsk`: power's reading of `_CRS`.
//!
//! What is refused: kernel64::platform_check's rules, on the facts
//! gathered here - the firmware's memory map and the kernel's image
//! (`note_memory`, from mm::init), the PCI BARs and OpRegions
//! (devices.rs), the TPM's page (tpm.rs), the interrupt controllers'
//! frames and lines (arch), the tree's own devices. Each grant is kept
//! for good, as every PCI function's device is: asked again - a
//! restarted init or power - the same device.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use abi::device::{self as op, PlatformAsk};
use abi::{DtNodeInfo, Error};
use kernel64::cap::Rights;
use kernel64::devicetree::PlatformNode;
use kernel64::platform_check::{self as rules, Ask, Facts, Line, Refusal};
use kernel64::sync::SpinLock;

use crate::device::{Bus, Device};
use crate::ipc::{self, Object};

const PAGE: u64 = kernel64::memory::addr::PAGE_SIZE;

/// The firmware's memory map's memory (usable, ACPI reclaimable, ACPI
/// NVS) and the kernel's image, from mm::init - before the heap, so
/// fixed. A map longer than kept refuses every ask (fail closed).
const MEMORY_MAX: usize = 128;
struct Memory {
    ranges: [Range<u64>; MEMORY_MAX],
    count: usize,
    overflow: bool,
    kernel: Range<u64>,
}
static MEMORY: SpinLock<Memory> = SpinLock::new(Memory { ranges: [const { 0..0 }; MEMORY_MAX], count: 0, overflow: false, kernel: 0..0 });

/// What else is not free: the TPM's page, the interrupt controllers'
/// frames, the tree's devices the kernel drives, PCI hosts' windows,
/// the lines the tree gives virtio places and the serial port.
struct Kept {
    tpm: Vec<Range<u64>>,
    controllers: Vec<Range<u64>>,
    kernel_devices: Vec<Range<u64>>,
    windows: Vec<Range<u64>>,
    #[cfg_attr(not(any(target_arch = "aarch64", target_arch = "riscv64")), allow(dead_code))]
    lines: Vec<u32>,
}
static KEPT: SpinLock<Kept> = SpinLock::new(Kept { tpm: Vec::new(), controllers: Vec::new(), kernel_devices: Vec::new(), windows: Vec::new(), lines: Vec::new() });

/// The tree's nodes, as sent to init: PLATFORM's node numbers index it.
static NODES: SpinLock<Vec<PlatformNode>> = SpinLock::new(Vec::new());

/// What a grant was asked as, to give the same device when asked again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Node(u32),
    Acpi(PlatformAsk),
}

/// One device granted, for good.
struct Grant {
    key: Key,
    pages: Range<u64>,
    line: Option<Line>,
    device: Arc<Device>,
}
static GRANTS: SpinLock<Vec<Grant>> = SpinLock::new(Vec::new());

fn range(start: u64, size: u64) -> Range<u64> {
    start..start.saturating_add(size)
}

/// mm::init: the firmware's map and the kernel's physical image.
pub fn note_memory(regions: &[kernel64::bootinfo::MemoryRegion], kernel: Range<u64>) {
    use kernel64::bootinfo::{MEMORY_ACPI_NVS, MEMORY_ACPI_RECLAIMABLE};
    let mut memory = MEMORY.lock();
    memory.kernel = kernel;
    for region in regions.iter().filter(|r| r.is_usable() || r.kind == MEMORY_ACPI_RECLAIMABLE || r.kind == MEMORY_ACPI_NVS) {
        let at = memory.count;
        if at == MEMORY_MAX {
            memory.overflow = true;
            return;
        }
        memory.ranges[at] = range(region.base, region.length);
        memory.count += 1;
    }
}

/// tpm.rs: the TPM's registers, tpmd's.
pub fn note_tpm(start: u64, size: u64) {
    KEPT.lock().tpm.push(range(start, size));
}

/// The arch: an interrupt controller's frame (LAPIC, I/O APIC).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn note_controller(start: u64, size: u64) {
    KEPT.lock().controllers.push(range(start, size));
}

/// A tree's machine (AArch64, RISC-V): its controllers, the devices the
/// kernel drives, PCI windows, the virtio places' and serial port's
/// lines; and the nodes offered.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub fn note_tree(machine: &kernel64::devicetree::Machine, tree: Option<&kernel64::devicetree::Tree<'_>>) {
    let r = |x: kernel64::devicetree::Range| range(x.start, x.size);
    let mut kept = KEPT.lock();
    if let Some(gic) = machine.interrupt_controller {
        kept.controllers.push(r(gic.distributor));
        kept.controllers.push(r(gic.per_cpu));
    }
    kept.controllers.extend(machine.msi_frame.iter().chain(&machine.its).map(|&x| r(x)));
    kept.controllers.extend(machine.riscv.plic.iter().map(|p| r(p.registers)));
    kept.controllers.extend(machine.riscv.aplic.iter().map(|a| r(a.registers)));
    if let Some(serial) = machine.serial {
        kept.kernel_devices.push(r(serial.registers));
        kept.lines.extend(serial.interrupt.map(|(line, _)| line));
    }
    kept.kernel_devices.extend(machine.rtc.iter().chain(&machine.smmu).chain(&machine.riscv.rtc).chain(&machine.riscv.test_device).chain(&machine.riscv.iommu).map(|&x| r(x)));
    if let Some(fw_cfg) = tree.and_then(|t| t.compatible("qemu,fw-cfg-mmio")).and_then(|n| n.reg().next()) {
        kept.kernel_devices.push(r(fw_cfg));
    }
    if let Some(host) = &machine.pci {
        kept.kernel_devices.push(r(host.ecam));
        kept.windows.extend(host.windows().iter().filter(|w| w.space != kernel64::devicetree::PciSpace::Io).map(|w| range(w.cpu, w.size)));
    }
    kept.lines.extend(machine.virtio().iter().filter_map(|slot| slot.interrupt));
    drop(kept);
    if let Some(tree) = tree {
        NODES.lock().extend(tree.platform_nodes());
    }
}

/// Whether line `number` (a GSI on the PC) is a platform device's: a
/// PCI function's pin is then not wired to it (devices.rs).
pub fn holds_line(number: u32) -> bool {
    GRANTS.lock().iter().any(|grant| grant.line.is_some_and(|line| line.number == number))
}

// ---- The lines, by machine ------------------------------------------------

#[cfg(target_arch = "x86_64")]
fn line_exists(gsi: u32) -> bool {
    crate::arch::platform::gsi_exists(gsi)
}
#[cfg(target_arch = "x86_64")]
fn line_kernels(gsi: u32) -> bool {
    rules::pc_kernels(gsi, |irq| crate::arch::platform::isa_gsi(irq).unwrap_or(u32::MAX))
}
#[cfg(target_arch = "x86_64")]
fn line_held(gsi: u32) -> bool {
    crate::interrupts::wired_line(gsi + 1).is_some() || crate::devices::routed_to(gsi)
}

#[cfg(target_arch = "aarch64")]
fn line_exists(intid: u32) -> bool {
    intid < 32 || crate::arch::shared_line_exists(intid)
}
#[cfg(target_arch = "aarch64")]
fn line_kernels(intid: u32) -> bool {
    rules::gic_kernels(intid)
}

#[cfg(target_arch = "riscv64")]
fn line_exists(source: u32) -> bool {
    source != 0 && source < 1024
}
#[cfg(target_arch = "riscv64")]
fn line_kernels(_source: u32) -> bool {
    false
}

#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
fn line_held(number: u32) -> bool {
    crate::interrupts::wired_line(number).is_some() || KEPT.lock().lines.contains(&number)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_exists(_number: u32) -> bool {
    false
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_kernels(_number: u32) -> bool {
    true
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
fn line_held(_number: u32) -> bool {
    true
}

// ---- The check ------------------------------------------------------------

/// Everything `platform_check::check` is given, gathered now; `extra`
/// adds to it (the self-test's stand-ins for what a machine lacks).
struct Gathered {
    usable: Vec<Range<u64>>,
    kernel: Vec<Range<u64>>,
    bars: Vec<Range<u64>>,
    granted: Vec<Range<u64>>,
    tpm: Vec<Range<u64>>,
    opregion: Vec<Range<u64>>,
    controllers: Vec<Range<u64>>,
    kernel_devices: Vec<Range<u64>>,
    granted_lines: Vec<u32>,
}

/// The facts as they are, `grants` the grants made (held locked by the
/// caller). A memory map too long to keep counts as all memory.
fn gather(grants: &[Grant]) -> Gathered {
    let (usable, kernel) = {
        let memory = MEMORY.lock();
        let usable = if memory.overflow || memory.count == 0 { alloc::vec![0..u64::MAX] } else { memory.ranges[..memory.count].to_vec() };
        (usable, alloc::vec![memory.kernel.clone()])
    };
    let kept = KEPT.lock();
    let mut bars = crate::devices::bar_ranges();
    bars.extend(kept.windows.iter().cloned());
    Gathered {
        usable,
        kernel,
        bars,
        granted: grants.iter().map(|g| g.pages.clone()).collect(),
        tpm: kept.tpm.clone(),
        opregion: crate::devices::opregions(),
        controllers: kept.controllers.clone(),
        kernel_devices: kept.kernel_devices.clone(),
        granted_lines: grants.iter().filter_map(|g| g.line.map(|l| l.number)).collect(),
    }
}

fn check_with(ask: &Ask, g: &Gathered) -> Result<Range<u64>, Refusal> {
    let exists = |n: u32| line_exists(n);
    let kernels = |n: u32| line_kernels(n);
    let held = |n: u32| line_held(n);
    rules::check(
        ask,
        &Facts {
            page: PAGE,
            size_max: op::PLATFORM_SIZE_MAX,
            usable: &g.usable,
            kernel: &g.kernel,
            bars: &g.bars,
            granted: &g.granted,
            tpm: &g.tpm,
            opregion: &g.opregion,
            controllers: &g.controllers,
            kernel_devices: &g.kernel_devices,
            granted_lines: &g.granted_lines,
            line_exists: &exists,
            line_kernels: &kernels,
            line_held: &held,
        },
    )
}

/// A node's ask: its first range rounded out to whole pages (the
/// kernel's rounding: the tree's reg need not be), its first line.
fn node_ask(node: &PlatformNode) -> Ask {
    let start = node.registers.start & !(PAGE - 1);
    let end = node.registers.start.saturating_add(node.registers.size).saturating_add(PAGE - 1) & !(PAGE - 1);
    Ask {
        start,
        size: end.saturating_sub(start),
        line: node.interrupt.map(|(number, edge, active_low)| Line { number, level: !edge, active_low }),
    }
}

/// The ask: `argument` and, on a PC, the PlatformAsk read from `out`
/// (None if none could be read). The device, made or already given.
fn ask(argument: u64, acpi: Option<PlatformAsk>, who: &str) -> Result<Arc<Device>, Error> {
    let (key, asked, name) = if argument == op::PLATFORM_ACPI {
        // An address is power's word on a PC alone: a tree's machine
        // names nodes.
        if cfg!(not(target_arch = "x86_64")) {
            kprintln!("[platform] an address asked by {who}, on a machine whose tree names its devices: refused");
            return Err(Error::AccessDenied);
        }
        let acpi = acpi.ok_or(Error::BadAddress)?;
        let line = acpi.interrupt().map_err(|()| Error::InvalidArgument)?.map(|(number, level, active_low)| Line { number, level, active_low });
        (Key::Acpi(acpi), Ask { start: acpi.start, size: acpi.size, line }, String::from("ACPI's"))
    } else {
        let number = u32::try_from(argument).map_err(|_| Error::NotFound)?;
        let node = *NODES.lock().get(number as usize).ok_or(Error::NotFound)?;
        if node.kernels {
            kprintln!("[platform] node {number} ({}) asked by {who}: refused - {}", node.name(), Refusal::KernelDevice.why());
            return Err(Error::AccessDenied);
        }
        (Key::Node(number), node_ask(&node), alloc::format!("node {number} ({})", node.name()))
    };
    // Held throughout: two asks for one range at once make one grant.
    let mut grants = GRANTS.lock();
    if let Some(grant) = grants.iter().find(|g| g.key == key) {
        return Ok(Arc::clone(&grant.device));
    }
    let gathered = gather(&grants);
    match check_with(&asked, &gathered) {
        Ok(pages) => {
            grants.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            let device = Arc::new(Device::new(Bus::Fixed { start: pages.start, size: pages.end - pages.start, interrupt: asked.line }, true));
            let line = match asked.line {
                Some(l) => alloc::format!("line {} ({}, active {})", l.number, if l.level { "level" } else { "edge" }, if l.active_low { "low" } else { "high" }),
                None => String::from("no line"),
            };
            kprintln!("[platform] {name} granted to {who}: {:#x}-{:#x}, {line}; registers and its line only, no DMA", pages.start, pages.end - 1);
            grants.push(Grant { key, pages, line: asked.line, device: Arc::clone(&device) });
            Ok(device)
        }
        Err(refusal) => {
            kprintln!("[platform] {name} ({:#x}, {:#x} bytes) asked by {who}: refused - {}", asked.start, asked.size, refusal.why());
            Err(match refusal {
                Refusal::Malformed | Refusal::NoSuchLine => Error::InvalidArgument,
                _ => Error::AccessDenied,
            })
        }
    }
}

/// call::DEVICE on a platform handle: PLATFORM alone.
pub fn call(process: &crate::process::Process, which: u64, argument: u64, out: u64) -> Result<u64, Error> {
    if which != op::PLATFORM {
        return Err(Error::WrongType);
    }
    if process.handles.lock().room() == 0 {
        return Err(Error::TooManyHandles);
    }
    let acpi = if argument == op::PLATFORM_ACPI {
        let bytes = crate::process::copy_from_user(out, PlatformAsk::SIZE as u64)?;
        Some(PlatformAsk::from_bytes(&bytes).ok_or(Error::BadAddress)?)
    } else {
        None
    };
    let who = alloc::format!("{} ({})", process.name, process.pid);
    let device = ask(argument, acpi, &who)?;
    process.handles.lock().insert(Object::Device(device), Rights::ALL)
}

/// abi::device::INTERRUPT for a platform device: its line, wired with
/// the trigger and polarity it was granted with - on the PC through
/// ROUTE's own wiring (`arch::wire_pci`), on a GIC or PLIC as a tree's
/// line (neither can take an active-low line: NotFound, and its driver
/// polls).
pub fn interrupt(device: &Device, kind: u64, index: u16) -> Result<&'static crate::interrupts::InterruptLine, Error> {
    let Bus::Fixed { interrupt, start, .. } = device.bus else { return Err(Error::InvalidArgument) };
    if kind != op::WIRED {
        return Err(Error::NotFound);
    }
    let line = match (interrupt, index) {
        (Some(line), 0) => line,
        _ => return Err(Error::NotFound),
    };
    #[cfg(target_arch = "x86_64")]
    let wired = crate::arch::wire_pci(line.number, line.level, line.active_low);
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let wired = if line.active_low { None } else { crate::arch::interrupt_controller().wired(line.number, !line.level) };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
    let wired: Option<&'static crate::interrupts::InterruptLine> = None;
    match wired {
        Some(wired) => {
            kprintln!("[platform] {start:#x}: line {} set up for its driver, off until it waits", line.number);
            Ok(wired)
        }
        None => {
            kprintln!("[platform] {start:#x}: line {} could not be wired here: its driver polls", line.number);
            Err(Error::NotFound)
        }
    }
}

// ---- Offered to init ------------------------------------------------------

/// The platform handle, then each tree node, to init - after the
/// self-test, which needs every fact (PCI's BARs, the TPM) in place.
pub fn offer(to_init: &Object) {
    match selftest() {
        Ok(said) => kprintln!("[selftest] platform: {said}"),
        Err(why) => kprintln!("[selftest] platform: FAILED: {why}"),
    }
    let rights = Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER);
    if let Err(error) = ipc::kernel_send(to_init, b"platform", alloc::vec![(Object::Platform, rights)]) {
        kprintln!("[platform] could not hand the platform handle to init: {error:?}");
        return;
    }
    let nodes = NODES.lock().clone();
    for (number, node) in nodes.iter().enumerate() {
        let mut flags = 0;
        if let Some((_, edge, low)) = node.interrupt {
            flags |= abi::DT_INTERRUPT | if edge { abi::DT_EDGE } else { 0 } | if low { abi::DT_ACTIVE_LOW } else { 0 };
        }
        // The kernel's by name, or refused by the rules as things are:
        // said here, so that init does not ask in vain.
        let refused = node.kernels || {
            let grants = GRANTS.lock();
            check_with(&node_ask(node), &gather(&grants)).is_err()
        };
        if refused {
            flags |= abi::DT_KERNELS;
        }
        let info = DtNodeInfo {
            node: number as u32,
            flags,
            interrupt: node.interrupt.map_or(0, |(line, _, _)| line),
            registers: node.registers.start,
            registers_size: node.registers.size,
        };
        let mut message = b"dtnode".to_vec();
        message.extend_from_slice(&info.to_bytes());
        message.extend_from_slice(node.compatible());
        if let Err(error) = ipc::kernel_send(to_init, &message, alloc::vec![]) {
            kprintln!("[platform] node {number} could not be described to init: {error:?}");
        }
    }
    let kernels = nodes.iter().filter(|n| n.kernels).count();
    if !nodes.is_empty() {
        kprintln!("[platform] {} device-tree nodes described to init ({kernels} the kernel's own), and the platform handle", nodes.len());
    } else {
        kprintln!("[platform] the platform handle handed to init, for power's asks");
    }
}

// ---- The self-test --------------------------------------------------------

/// Every refusal, on this machine's own facts where it has the thing
/// refused (memory, the kernel, a BAR, a controller, a kept line), on a
/// stand-in added to them where it has not (a TPM, an OpRegion, a
/// grant): each ask must be refused for exactly its reason, a free page
/// must pass, and nothing may be granted meanwhile. On a tree's machine
/// also an address asked (refused) and a node of the kernel's (refused)
/// through `ask` itself.
fn selftest() -> Result<String, String> {
    let grants = GRANTS.lock();
    let before = grants.len();
    let mut g = gather(&grants);
    drop(grants);
    // A free stretch of 16 pages, below 2^39 (every machine here has
    // that much address): the lowest after the end of some fact that
    // touches none - a gap, not above everything (AArch64's virt has a
    // PCI window up to 1 TiB).
    let facts: Vec<Range<u64>> = g
        .usable
        .iter()
        .chain(&g.kernel)
        .chain(&g.bars)
        .chain(&g.granted)
        .chain(&g.tpm)
        .chain(&g.opregion)
        .chain(&g.controllers)
        .chain(&g.kernel_devices)
        .cloned()
        .collect();
    let stretch = 16 * PAGE;
    let mut candidates: Vec<u64> = facts.iter().filter_map(|r| r.end.checked_add(PAGE << 8)).map(|end| end.next_multiple_of(PAGE << 8)).collect();
    candidates.push(PAGE << 16);
    candidates.sort_unstable();
    let Some(free) = candidates.into_iter().find(|&at| at + stretch <= 1 << 39 && !facts.iter().any(|r| r.start < at + stretch && at < r.end)) else {
        return Err(String::from("no free 16 pages below 2^39 to test with"));
    };
    let mut stand_ins = 0;
    let mut stand_in = |list: &mut Vec<Range<u64>>, at: u64| -> u64 {
        if list.is_empty() {
            list.push(at..at + PAGE);
            stand_ins += 1;
        }
        list[0].start & !(PAGE - 1)
    };
    let tpm = stand_in(&mut g.tpm, free + 2 * PAGE);
    let opregion = stand_in(&mut g.opregion, free + 4 * PAGE);
    let granted = stand_in(&mut g.granted, free + 6 * PAGE);
    let bar = stand_in(&mut g.bars, free + 8 * PAGE);
    let kernel_device = stand_in(&mut g.kernel_devices, free + 10 * PAGE);
    let controller = stand_in(&mut g.controllers, free + 12 * PAGE);
    let usable = g.usable.iter().find(|r| r.end - r.start >= PAGE).map(|r| r.start.next_multiple_of(PAGE)).unwrap_or(0);
    let kernel = g.kernel[0].start & !(PAGE - 1);
    // Lines: a kept one, a held one (wired already, or a stand-in grant's).
    // A line the kernel keeps: none on RISC-V (the timer and the IPIs
    // are not the PLIC's), where KernelLine cannot be asked for.
    let kernel_line = (0..1024u32).find(|&n| line_exists(n) && line_kernels(n));
    let held_line = (0..crate::interrupts::DEVICE_LINES)
        .map(crate::interrupts::device_source)
        .filter(|&s| s != 0)
        .map(|s| if cfg!(target_arch = "x86_64") { s - 1 } else { s })
        .find(|&n| line_exists(n) && !line_kernels(n));
    let held_line = match held_line {
        Some(n) => n,
        None => {
            let n = (3..1020).find(|&n| line_exists(n) && !line_kernels(n) && !line_held(n)).ok_or_else(|| String::from("no line to stand in as held"))?;
            g.granted_lines.push(n);
            stand_ins += 1;
            n
        }
    };
    let free_line = (3..1020).find(|&n| line_exists(n) && !line_kernels(n) && !line_held(n) && !g.granted_lines.contains(&n));
    let page = |start: u64| Ask { start, size: PAGE, line: None };
    let on_free = |number: u32| Ask { start: free, size: PAGE, line: Some(Line { number, level: true, active_low: false }) };
    let mut cases: Vec<(Ask, Refusal)> = alloc::vec![
        (Ask { start: free, size: 0, line: None }, Refusal::Malformed),
        (Ask { start: free + 0x500, size: 0x400, line: None }, Refusal::Unaligned),
        (page(usable), Refusal::UsableMemory),
        (page(kernel), Refusal::KernelPages),
        (page(bar), Refusal::PciBar),
        (page(granted), Refusal::Granted),
        (page(tpm), Refusal::Tpm),
        (page(opregion), Refusal::OpRegion),
        (page(controller), Refusal::InterruptController),
        (page(kernel_device), Refusal::KernelDevice),
        (on_free(0xFFFF_FFF0), Refusal::NoSuchLine),
        (on_free(held_line), Refusal::LineHeld),
    ];
    match kernel_line {
        Some(n) => cases.push((on_free(n), Refusal::KernelLine)),
        None if (0..1024u32).any(line_kernels) => return Err(String::from("no kernel's line found to ask for")),
        None => {}
    }
    for (asked, refusal) in &cases {
        let got = check_with(asked, &g);
        if got != Err(*refusal) {
            return Err(alloc::format!("{:#x} ({:#x} bytes, {:?}) gave {got:x?}, not {refusal:?}", asked.start, asked.size, asked.line.map(|l| l.number)));
        }
    }
    let counted = cases.iter().map(|(_, r)| *r).collect::<Vec<_>>();
    if Refusal::ALL.iter().any(|r| !counted.contains(r) && !(*r == Refusal::KernelLine && kernel_line.is_none())) {
        return Err(String::from("a refusal is not tested"));
    }
    let pass = Ask { start: free, size: PAGE, line: free_line.map(|number| Line { number, level: true, active_low: false }) };
    if let Err(refusal) = check_with(&pass, &g) {
        return Err(alloc::format!("a free page at {free:#x} was refused: {}", refusal.why()));
    }
    // Through `ask` itself, where a tree names the nodes: an address
    // refused, a node of the kernel's refused, a number past the nodes
    // not found.
    #[cfg(not(target_arch = "x86_64"))]
    {
        let fake = PlatformAsk { start: free, size: PAGE, route: op::NO_ROUTE };
        if ask(op::PLATFORM_ACPI, Some(fake), "the self-test").err() != Some(Error::AccessDenied) {
            return Err(String::from("an address was not refused on a tree's machine"));
        }
        let kernels = NODES.lock().iter().position(|n| n.kernels);
        if let Some(number) = kernels {
            if ask(number as u64, None, "the self-test").err() != Some(Error::AccessDenied) {
                return Err(String::from("a node of the kernel's was not refused"));
            }
        }
        let past = NODES.lock().len() as u64;
        if ask(past, None, "the self-test").err() != Some(Error::NotFound) {
            return Err(String::from("a node past the list was found"));
        }
    }
    #[cfg(target_arch = "x86_64")]
    if ask(0, None, "the self-test").err() != Some(Error::NotFound) {
        return Err(String::from("a node was found on a PC"));
    }
    if GRANTS.lock().len() != before {
        return Err(String::from("something was granted by the self-test"));
    }
    Ok(alloc::format!(
        "{} refusals, each for its reason ({} stand-ins for what this machine lacks{}); a free page {}granted dry; nothing granted",
        cases.len(),
        stand_ins,
        if kernel_line.is_none() { "; no line is the kernel's here" } else { "" },
        if free_line.is_some() { "and line " } else { "" }
    ))
}
