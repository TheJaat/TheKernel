//! Devices on the PCI bus: found by the kernel, driven from user space.
//! On a PC, and on AArch64 where the device tree has a PCI Express
//! bridge (K167): the bus is reached differently (`arch::pci`), and on
//! AArch64 the kernel places the BARs itself; the rest is the same.
//!
//! The kernel's part is mechanism, the same for every device (K75,
//! TheTaaJ entry 171). It scans the bus, logs what is there, sizes each
//! function's BARs while nothing is using them, and hands every function
//! to init: its description (where it is, its vendor, device and class)
//! and a device handle (device.rs). Which program drives it is init's
//! business; that program asks through the handle for what its device
//! needs, and the kernel sets each up the same way whatever the device:
//!
//!   - a BAR: an IoPorts object for an I/O BAR's range, or a memory
//!     object of a memory BAR, mapped uncached - short of any MSI-X
//!     structure in it (`bar`)
//!   - its interrupt: MSI-X message 0, or MSI's one message, as the
//!     driver asks, pointed at a fresh vector (`interrupt`)
//!   - memory it can DMA to (device.rs): asked for by init, which keeps
//!     it across the driver's restarts
//!
//! Until K75 the kernel decided which devices were handed out - AHCI,
//! NVMe and xHCI by their class, Intel's e1000 cards by their numbers,
//! virtio's by theirs - and knew each one's BAR, interrupt and DMA size:
//! every new driver was a kernel change. Those choices are the drivers'
//! now (`user/src/device.rs` and each driver's start).
//!
//! DMA: a device does DMA to whatever address its driver tells it, so a
//! malicious disk driver could have the disk overwrite the kernel. With
//! an IOMMU (Intel VT-d, iommu.rs, K27) each device handed out gets a
//! domain of its own and reaches only its DMA memory and what its driver
//! maps for it; anything else is refused and logged. Without one (or
//! with more than one remapping unit, which iommu.rs does not handle) a
//! user-space driver is confined by the CPU but not by the bus, and the
//! boot log says so.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::fmt::Write;
use alloc::vec::Vec;

use abi::device::{self as op, Bar as BarInfo};
use abi::{Error, PciDeviceInfo};
use kernel64::cap::Rights;
use kernel64::paging::Flags;
use kernel64::pci::{self, Address, Bar, ConfigSpace};

use crate::arch::pci::{self as bus, Config};
use crate::device::{Bus, Device};
use crate::ipc::{self, Object};
use crate::memory_object::MemoryObject;
use crate::{interrupts, mm};

/// The most memory a BAR handed out may cover: 256 MiB, the biggest a
/// PC's 32-bit PCI hole commonly gives one device (a display's).
const BAR_MAX: u64 = 256 << 20;

/// The BARs of each function found, sized at boot (device.rs: sizing
/// switches decoding off for a moment, which a device in use must never
/// see - so it is done once, before any driver runs).
static BARS: kernel64::sync::SpinLock<Vec<(Address, [Option<Bar>; 6])>> = kernel64::sync::SpinLock::new(Vec::new());

/// What else on the buses answers memory cycles, enumerated but not a
/// BAR of a function handed out: PCI-to-PCI bridges' windows and
/// expansion ROMs (platform-dev-1: no platform device may be given
/// them). CPU addresses.
static OTHER_RANGES: kernel64::sync::SpinLock<Vec<core::ops::Range<u64>>> = kernel64::sync::SpinLock::new(Vec::new());

/// Every function handed out, as found, with its device - for
/// `machine_info`'s list of them and their drivers (K227).
static OFFERED: kernel64::sync::SpinLock<Vec<(PciDeviceInfo, Arc<Device>)>> = kernel64::sync::SpinLock::new(Vec::new());

/// The PCI-to-PCI bridges the boot scan found (`offer`): where
/// PIN_AT_ROOT and PCI_PATH look for the bridge above a bus, rather
/// than every slot of every bus again (boot-12).
static BRIDGES: kernel64::sync::SpinLock<Vec<Address>> = kernel64::sync::SpinLock::new(Vec::new());

/// What may be handed out and when its bus mastering may go on, where
/// the kernel keeps an IOMMU that is a PCI function (`keep_iommu`,
/// rv-iommu-2; kernel64::pci::Gate has the rules and their tests).
static GATE: kernel64::sync::SpinLock<pci::Gate> = kernel64::sync::SpinLock::new(pci::Gate::new());

/// The IOMMU at `address` is the kernel's: never handed to init, its
/// BARs placed now - before any driver runs, and so never again, since
/// sizing switches decoding off for a moment - and its decoding and bus
/// mastering switched on here, for its own reads of its tables and
/// queues. Until the IOMMU is decided (iommu.rs), no other function's
/// bus mastering goes on. Returns where its registers (BAR 0) are, if
/// that BAR is a memory one of at least `size` bytes.
#[cfg_attr(not(any(target_arch = "riscv64", target_arch = "riscv32")), allow(dead_code))] // (an IOMMU kept is RISC-V's only, so far)
pub fn keep_iommu(device: &pci::Device, size: u64) -> Option<u64> {
    GATE.lock().keep_iommu(device.address);
    let mut config = Config;
    // Its ROM (and a bridge's windows) among the ranges no platform
    // device is given, as a function handed out has (the fifth review).
    note_other_ranges(&mut config, device);
    let bars = size_bars(&mut config, device);
    BARS.lock().push((device.address, bars));
    let registers = match bars[kernel64::riscviommu::PCI_REGISTERS_BAR] {
        Some(Bar::Memory { base, size: found, .. }) if found >= size => base,
        _ => return None,
    };
    let command = pci::command(&mut config, device.address);
    pci::set_command(&mut config, device.address, command | pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER | pci::COMMAND_INTX_DISABLE);
    Some(registers)
}

/// The kernel keeps `device` for itself (K225: the network card for
/// debugging): never handed to init, never a driver's bus master. Its
/// decoding - memory, and ports if it has any - and bus mastering on, for the kernel's
/// own use, its pin interrupt off (it is polled); its BARs, each as the
/// CPU reaches it: on AArch64 a BAR no firmware placed is placed here,
/// as for a driver (`size_bars`). Every BAR, not only BAR 0
/// (k225-netdebug-1): an RTL8139's registers are in BAR 1, a modern
/// virtio card's wherever its capabilities say, a legacy one's are
/// ports.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub fn keep(device: &pci::Device) -> [Option<Bar>; 6] {
    GATE.lock().keep(device.address);
    let mut config = Config;
    note_other_ranges(&mut config, device);
    let bars = size_bars(&mut config, device);
    BARS.lock().push((device.address, bars));
    // Ports decoded only where a port BAR has a place (size_bars gives
    // None for one it could not place): never at an address nobody gave.
    let ports = if bars.iter().any(|bar| matches!(bar, Some(Bar::Io { .. }))) { pci::COMMAND_IO } else { 0 };
    let command = pci::command(&mut config, device.address);
    pci::set_command(&mut config, device.address, command | ports | pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER | pci::COMMAND_INTX_DISABLE);
    bars
}

/// The kernel lets go of `device`, kept by `keep` (k225-rest-2: its
/// card for debugging, whose start failed): its bus mastering off first,
/// so that nothing it was given can be reached by it once the caller
/// frees that, then given back to init as any other function. Its BARs
/// stay where `keep` placed them; init's list sizes them again.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub fn release(device: &pci::Device) {
    let mut config = Config;
    let command = pci::command(&mut config, device.address);
    pci::set_command(&mut config, device.address, command & !(pci::COMMAND_BUS_MASTER | pci::COMMAND_INTX_DISABLE));
    // Read back: the write has reached the function before the caller
    // frees its memory.
    let _ = pci::command(&mut config, device.address);
    // Its transactions waited for, and reset if it can be alone
    // (k225-rest-2's second review): nothing it started reaches memory
    // the caller frees next.
    match pci::quiesce(&mut config, device.address, |ms| crate::arch::delay_us(u64::from(ms) * 1000)) {
        pci::Quiesced::Busy => kprintln!("[pci] {}: still had transactions pending after {} ms", device.address, pci::QUIESCE_POLLS),
        pci::Quiesced::Reset => {
            kprintln!("[pci] {}: reset (FLR) as it was given back", device.address);
            acs_on(device.address, false);
        }
        _ => {}
    }
    BARS.lock().retain(|(at, _)| *at != device.address);
    GATE.lock().release(device.address);
}

/// The IOMMU is set up and translating, or will not be used: drivers'
/// bus mastering may go on (iommu.rs).
pub fn iommu_decided() {
    GATE.lock().decided();
}

/// Whether a driver may turn `address`'s bus mastering on: never for a
/// function the kernel keeps, nor one behind an IOMMU unit that does
/// not translate (`iommu::may_master`); and, while the IOMMU it keeps is being
/// set up, not yet - the driver waits (the boot's next steps are that
/// setup, on the boot CPU), rather than reach memory untranslated.
pub fn may_master(address: Address) -> Result<(), Error> {
    loop {
        // The gate's lock let go before the IOMMU's is taken.
        let gate = GATE.lock().may_master(address);
        match gate {
            // And never behind a unit that does not translate
            // (k221-rest-2's sixth review: one whose `enable` failed
            // left its devices' DMA untranslated).
            Ok(()) if !crate::iommu::may_master(address) => {
                kprintln!("[pci] {address}: bus mastering refused - the IOMMU unit that claims it does not translate, and its DMA would reach all of memory");
                return Err(Error::AccessDenied);
            }
            Ok(()) => return Ok(()),
            Err(pci::Refusal::Kept) => return Err(Error::AccessDenied),
            Err(pci::Refusal::IommuNotReady) => {}
        }
        crate::threads::yield_now();
    }
}

/// Scans the bus and hands every function to init - but one the kernel
/// keeps (its IOMMU), which is not sized again either.
pub fn offer(to_init: &Object, framebuffer: Option<u64>) {
    let mut config = Config;
    let devices = bus::scan(&mut config);
    let bridges = pci::bridges(&devices);
    *BRIDGES.lock() = bridges.clone();
    // The last bus found, for the ECAM a BAR may not overlap (ddk-2's
    // final review, S-2): the functions', and every bridge's subordinate.
    #[cfg(target_arch = "x86_64")]
    bus::note_buses(
        devices
            .iter()
            .map(|d| d.address.bus)
            .chain(bridges.iter().map(|&b| config.read8(b, 0x1A)))
            .max()
            .unwrap_or(0),
    );
    // Each function's extended configuration space mapped, and ACS on
    // wherever a function has it (ddk-2), before any is handed out.
    #[cfg(target_arch = "x86_64")]
    if crate::iommu::has_units() {
        let addresses: Vec<Address> = devices.iter().map(|d| d.address).collect();
        let mapped = bus::map_extended(&addresses);
        kprintln!("[pci] the extended configuration space of {mapped} of {} functions mapped (ACS)", devices.len());
    }
    for d in &devices {
        acs_on(d.address, true);
    }
    let mut handed = 0;
    let mut checked = 0;
    for d in &devices {
        kprintln!(
            "[pci] {} {:04x}:{:04x} class {:02x}.{:02x}.{:02x}",
            d.address, d.vendor, d.device, d.class, d.subclass, d.prog_if
        );
        if !GATE.lock().may_hand_out(d.address) {
            kprintln!("[pci] {}: kept by the kernel (its IOMMU, or its card for debugging), not handed to init", d.address);
            continue;
        }
        // Bus mastering the firmware left on (a USB controller's legacy
        // emulation, a network card's PXE, a disk controller) off until
        // a driver asks for it (`BusMaster`; k221-rest-2's seventh and
        // ninth reviews): every endpoint's, whatever the IOMMU - a
        // function whose `attach` failed for want of a domain id or
        // memory is behind no context entry, and would DMA untranslated
        // all boot. Before its BARs are sized and moved, so its DMA does
        // not run meanwhile - but a display controller's, which is
        // decided once its BARs are known, below (the one showing the
        // boot framebuffer keeps it; it is sized with the firmware's bit
        // still on). Not a bridge's: it carries its devices' DMA.
        let endpoint = d.header_type & 0x7F == 0 && d.class != 0x06;
        if endpoint && d.class != 0x03 {
            firmware_master_off(d.address);
        }
        note_other_ranges(&mut config, d);
        let bars = size_bars(&mut config, d);
        if d.class == 0x03 {
            say_display(&mut config, d, &bars);
            if endpoint {
                let shows = framebuffer.filter(|&at| pci::shows_framebuffer(&mut config, &bridges, d.address, &bars, at));
                // The first that shows it is the one (k221-rest-2's tenth
                // review: the last won); a second is a firmware's mistake,
                // said, and gets no exemption.
                let first = shows.is_some() && {
                    let mut display = BOOT_DISPLAY.lock();
                    let first = display.is_none();
                    if first {
                        *display = Some(d.address);
                    }
                    first
                };
                match shows {
                    Some(at) if first => {
                        if pci::command(&mut config, d.address) & pci::COMMAND_BUS_MASTER != 0 {
                            kprintln!("[pci] {}: shows the boot framebuffer (at {at:#x}) - the bus mastering the firmware left on is kept, for its screen", d.address);
                        }
                    }
                    Some(at) => {
                        kprintln!("[pci] {}: also claims the boot framebuffer (at {at:#x}), which another function shows - not kept", d.address);
                        firmware_master_off(d.address);
                    }
                    None => firmware_master_off(d.address),
                }
            }
        }
        BARS.lock().push((d.address, bars));
        let info = PciDeviceInfo {
            bus: d.address.bus,
            device: d.address.device,
            function: d.address.function,
            vendor_id: d.vendor,
            device_id: d.device,
            class: d.class,
            subclass: d.subclass,
            interface: d.prog_if,
            ..PciDeviceInfo::default()
        };
        let mut message = b"pci".to_vec();
        message.extend_from_slice(&info.to_bytes());
        // Its own domain in the IOMMU, empty until memory is given to it
        // (K27, K221); nothing to do without one.
        if !crate::iommu::attach(d.address) {
            kprintln!("[iommu] {}: no domain (none left, or its unit is not working) - it will reach nothing", d.address);
        }
        let device = Arc::new(Device::new(Bus::Pci(d.address), bus::coherent()));
        // A bus with no firmware tables to say where a pin arrives
        // (Malta's, sun4u's; k173-6): the kernel knows the board's
        // wiring, and routes the pin itself, as the power service does
        // from ACPI.
        #[cfg(any(target_arch = "mips64", target_arch = "sparc64"))]
        if let Some((gsi, level, active_low)) = bus::route(&mut config, d.address) {
            let _ = device.set_route(abi::device::route(gsi, level, active_low));
        }
        // A display controller's screens' budget comes back when their
        // memory is freed (K232): checked here, before its driver asks.
        if d.class == 3 {
            match device.screens_selftest() {
                Ok(times) => kprintln!(
                    "[selftest] {}: its screens' memory, a quarter of the budget {times} times, each given back when freed; an ask with a run's mapping refused given nothing",
                    d.address
                ),
                Err(why) => kprintln!("[selftest] {}: FAILED: its screens' memory: {why}", d.address),
            }
        }
        // Its DMA memory in its IOMMU domain while it lives, out of it
        // once freed, and none given when its mapping is refused
        // (k221-rest-2): checked here, before its driver asks. Said once
        // for all (below), and for each that fails.
        match device.dma_selftest() {
            Ok(true) => checked += 1,
            Ok(false) => {}
            Err(why) => kprintln!("[selftest] {}: FAILED: its DMA memory in the IOMMU: {why}", d.address),
        }
        OFFERED.lock().push((info, Arc::clone(&device)));
        let handle = Object::Device(device);
        match ipc::kernel_send(to_init, &message, alloc::vec![(handle, Rights::ALL)]) {
            Ok(()) => handed += 1,
            Err(error) => kprintln!("[pci] {}: could not hand it to init: {error:?}", d.address),
        }
    }
    if checked > 0 {
        let kept = crate::memory_object::KEPT_FRAMES.load(core::sync::atomic::Ordering::Acquire);
        kprintln!("[selftest] DMA memory of {checked} function(s) mapped in each one's IOMMU domain, taken out when freed, none given when refused, kept when not confirmed ({kept} page(s) kept now)");
    }
    kprintln!("[pci] {handed} of {} functions handed to init, each with a handle to ask for its BARs, interrupt and DMA memory", devices.len());
}

/// A `pci=` line of `machine_info` for each function handed out
/// (`abi::machine`): its address, numbers, class, and its driver if that
/// program still runs ("- 0" if none).
pub fn describe(text: &mut alloc::string::String) {
    use core::fmt::Write;
    let running: Vec<u64> = crate::process::all().iter().filter(|p| p.exit_code().is_none()).map(|p| p.pid).collect();
    for (info, device) in OFFERED.lock().iter() {
        let driver = device.driver().filter(|(pid, _)| running.contains(pid));
        let (name, pid) = match &driver {
            Some((pid, name)) => (name.as_str(), *pid),
            None => ("-", 0),
        };
        // A name is one word in the line: a space would end it early.
        let name = name.replace(' ', "_");
        let _ = writeln!(
            text,
            "pci={:02x}:{:02x}.{} {:04x}:{:04x} {:02x}.{:02x}.{:02x} {name} {pid}",
            info.bus, info.device, info.function, info.vendor_id, info.device_id, info.class, info.subclass, info.interface
        );
    }
}

/// A display controller (class 03): which, and what the firmware left it
/// (K217's first step) - its BARs, and on Intel's built-in graphics the
/// stolen memory and the GTT. Configuration reads only; the screen stays
/// the firmware's framebuffer.
fn say_display(config: &mut Config, d: &pci::Device, bars: &[Option<Bar>; 6]) {
    use kernel64::display::{self, Size};
    let card = display::identify(d.vendor, d.device);
    let mut memory = String::new();
    for (n, bar) in bars.iter().enumerate() {
        if let Some(Bar::Memory { size, prefetchable, .. }) = bar {
            let _ = write!(memory, ", BAR {n} {}{}", Size(*size), if *prefetchable { " prefetchable" } else { "" });
        }
    }
    let generation = card.generation.map_or(String::new(), |g| format!(" (generation {g})"));
    let mut stolen = String::new();
    if let (true, Some(generation)) = (card.gmch, card.generation) {
        let gmch = config.read16(d.address, display::GMCH_CONTROL);
        let (bytes, gtt) = display::intel_memory(generation, gmch);
        let base = if generation >= 11 {
            u64::from(config.read32(d.address, display::BDSM_64)) | u64::from(config.read32(d.address, display::BDSM_64 + 4)) << 32
        } else {
            u64::from(config.read32(d.address, display::BDSM))
        } & !0xF_FFFF;
        let _ = write!(stolen, "; stolen memory {} at {base:#x}, GTT {}", Size(bytes), Size(gtt));
    }
    kprintln!(
        "[gpu] {} {:04x}:{:04x}: {}{generation}{memory}{stolen} - the firmware's framebuffer is used until a driver sets a mode",
        d.address, d.vendor, d.device, card.family
    );
}

/// A bridge's windows and a function's expansion ROM, as the CPU sees
/// them, into OTHER_RANGES. A range the CPU cannot reach is left out:
/// nothing a platform device could be given answers there.
fn note_other_ranges(config: &mut Config, device: &pci::Device) {
    let mut found = Vec::new();
    if device.header_type & 0x7F == 1 {
        found.extend(pci::bridge_windows(config, device.address));
    }
    found.extend(pci::rom_bar(config, device.address, device.header_type));
    let cpu = found.into_iter().filter_map(|r| {
        let start = bus::to_cpu(r.start)?;
        Some(start..start.saturating_add(r.end - r.start))
    });
    OTHER_RANGES.lock().extend(cpu);
}

/// `believed` has said the RAM list is cut short: said once.
static RAM_CUT_SAID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// A memory BAR the kernel will not believe (`pci::bar_lie`): said, and
/// dropped - its driver is not given it, so never the memory it names.
/// Against all RAM the firmware's map names (followups-1: usable, the
/// loader's, ACPI's reclaimable and NVS, ...; `platform_devices::bar_lie`),
/// not memory it calls reserved, where firmware puts devices' registers.
fn believed(device: &pci::Device, index: u8, bar: Bar) -> Option<Bar> {
    if let Bar::Memory { base, size, .. } = bar {
        let range = base..base.wrapping_add(size);
        if let Some(gap) = crate::platform_devices::ram_joined() {
            if !RAM_CUT_SAID.swap(true, core::sync::atomic::Ordering::Relaxed) {
                kprintln!("[pci] the firmware's map has more RAM ranges than kept: the closest joined, over gaps of at most {gap:#x} bytes, where a BAR is refused");
            }
        }
        if let Some(why) = crate::platform_devices::bar_lie(&range) {
            kprintln!("[pci] {}: BAR {index} at {base:#x} ({size:#x} bytes) is {why}: not believed, not given", device.address);
            return None;
        }
        // Over the ECAM, as MCFG names it, whether or not `note_pc`
        // could read every table (the code review's S-2: fail closed).
        #[cfg(target_arch = "x86_64")]
        if bus::in_ecam(&range) {
            kprintln!("[pci] {}: BAR {index} at {base:#x} ({size:#x} bytes) is over the ECAM (ACPI's MCFG): not believed, not given", device.address);
            return None;
        }
        // (The ECAM as `note_pc` noted it is MCFG's whole window: checked
        // above, trimmed to the buses found.)
        #[cfg(target_arch = "x86_64")]
        if let Some(over) = crate::platform_devices::kernel_device(&range).filter(|over| !bus::is_ecam(over)) {
            kprintln!("[pci] {}: BAR {index} at {base:#x} ({size:#x} bytes) is over the kernel's own device at {:#x}-{:#x} (ACPI's: the ECAM, an IOMMU unit, ...): not believed, not given", device.address, over.start, over.end - 1);
            return None;
        }
    }
    Some(bar)
}

/// Every BAR of an ordinary device (header type 0); a bridge's are the
/// bus's, not a driver's, and it gets none. A 64-bit memory BAR takes
/// two slots: the second is not one of its own. A memory BAR's base is
/// the CPU's address for it; one no firmware placed is placed now, in
/// the bridge's windows (K167, `arch::pci::place_bar`), or dropped.
fn size_bars(config: &mut Config, device: &pci::Device) -> [Option<Bar>; 6] {
    let mut bars = [None; 6];
    if device.header_type & 0x7F != 0 {
        return bars;
    }
    let mut index = 0;
    while index < 6 {
        let raw = config.read32(device.address, 0x10 + 4 * index);
        let wide = raw & 1 == 0 && (raw >> 1) & 0x3 == 0x2;
        bars[usize::from(index)] = match pci::bar(config, device.address, index) {
            Some(Bar::Memory { base, size, prefetchable }) => match bus::to_cpu(base).filter(|_| base != 0) {
                Some(cpu) => Some(Bar::Memory { base: cpu, size, prefetchable }),
                None => bus::place_bar(size, wide).map(|(at, cpu)| {
                    pci::set_bar(config, device.address, index, at, wide);
                    Bar::Memory { base: cpu, size, prefetchable }
                }),
            },
            // Ports. A PC's stay where firmware put them. Elsewhere they are
            // memory, in the host bridge's I/O window: each BAR is given
            // a page of its own there (K207), as its driver is given its
            // ports by the page. None if there is no window, or no room.
            Some(Bar::Io { base, size }) => bus::place_io_bar(device.address.bus, u64::from(base), size).map(|at| {
                if at != u64::from(base) {
                    pci::set_bar(config, device.address, index, at, false);
                }
                Bar::Io { base: at as _, size }
            }),
            other => other,
        }
        .and_then(|bar| believed(device, index, bar));
        index += if wide { 2 } else { 1 };
    }
    bars
}

/// A PCI device's address on the bus; None for any other device.
/// Every memory BAR of every function handed out (platform-dev-1: a
/// platform device's pages may overlap none).
pub fn bar_ranges() -> Vec<core::ops::Range<u64>> {
    let mut ranges: Vec<core::ops::Range<u64>> = BARS.lock()
        .iter()
        .flat_map(|(_, bars)| bars.iter().filter_map(|bar| match *bar {
            Some(Bar::Memory { base, size, .. }) if size > 0 => Some(base..base.saturating_add(size)),
            _ => None,
        }))
        .collect();
    ranges.extend(OTHER_RANGES.lock().iter().cloned());
    ranges
}

/// Each Intel display controller's OpRegion, the whole pages its ASLS
/// (configuration 0xFC) points at - its driver's, never a platform
/// device's (platform-dev-1; MaK-WSL's k217 OPREGION hands them out).
/// None for an ASLS of 0 or all ones.
pub fn opregions() -> Vec<core::ops::Range<u64>> {
    const ASLS: u64 = 0xFC;
    const SIZE: u64 = 0x2000;
    let page = kernel64::memory::addr::PAGE_SIZE;
    OFFERED
        .lock()
        .iter()
        .filter(|(info, _)| info.vendor_id == kernel64::display::INTEL && info.class == 3)
        .filter_map(|(info, _)| {
            let address = Address { bus: info.bus, device: info.device, function: info.function };
            match config_read(address, ASLS, 4) {
                Ok(asls) if asls != 0 && asls != 0xFFFF_FFFF => Some((asls & !(page - 1))..(asls + SIZE).next_multiple_of(page)),
                _ => None,
            }
        })
        .collect()
}

/// Whether a function's pin was told to arrive at GSI `gsi` (ROUTE):
/// that line is its, even before its driver asks (platform-dev-1).
pub fn routed_to(gsi: u32) -> bool {
    OFFERED.lock().iter().any(|(_, device)| device.route().is_some_and(|(at, _, _)| at == gsi))
}

fn pci_address(device: &Device) -> Option<Address> {
    #[allow(unreachable_patterns)] // a PC has no other kind
    match device.bus {
        Bus::Pci(address) => Some(address),
        _ => None,
    }
}

/// Functions put in a lower power state by their drivers (K83), each
/// with its configuration as it was in D0: written back when it comes
/// out, if the change reset it.
static ASLEEP: kernel64::sync::SpinLock<Vec<(Address, [u32; 64])>> = kernel64::sync::SpinLock::new(Vec::new());

/// Each function's time in each D-state (K247, small-power-1): noted at
/// each change `power` makes, said by ENERGY_INFO's devices part.
static D_TIMES: kernel64::sync::SpinLock<kernel64::dtime::Times> = kernel64::sync::SpinLock::new(kernel64::dtime::Times::new());

/// ENERGY_INFO's devices part (K247): kernel64::dtime's words, now.
pub fn d_state_words() -> Vec<u64> {
    // Allocated before the lock: none while it is held.
    let mut words = Vec::with_capacity(kernel64::dtime::Times::WORDS_MAX);
    let now = crate::threads::now_ns();
    D_TIMES.lock().words(now, &mut words);
    words
}

/// abi::device::POWER (K83, devpower-1): the function to D-state
/// `state` (D0 or D3hot; D1/D2 where it has them). Its state before.
/// Waits as long as the change needs (10 ms around D3hot), so the
/// driver may use the device as soon as this returns; going back to
/// D0, a function the change reset gets its configuration back (its
/// BARs, command register and MSI). NotFound for a function without
/// power management.
pub fn set_power(device: &Device, state: u64) -> Result<u64, Error> {
    let address = pci_address(device).ok_or(Error::NotFound)?;
    let state = u8::try_from(state).map_err(|_| Error::InvalidArgument)?;
    power(address, state).map(u64::from)
}

fn power(address: Address, state: u8) -> Result<u8, Error> {
    let mut config = Config;
    // Never a bridge's (ddk-2, the review's S2): a port back from D3hot
    // is reset, its ACS with it, and perhaps what is below it.
    if config.read8(address, 0x0E) & 0x7F != 0 {
        return Err(Error::AccessDenied);
    }
    let pm = pci::power_management(&mut config, address).ok_or(Error::NotFound)?;
    let from = pci::power_state(&mut config, address, &pm);
    if from == state {
        return Ok(from);
    }
    if from == pci::D0 {
        let saved = pci::save_config(&mut config, address);
        let mut asleep = ASLEEP.lock();
        asleep.retain(|(at, _)| *at != address);
        asleep.push((address, saved));
    }
    if !pci::set_power_state(&mut config, address, &pm, state) {
        return Err(Error::InvalidArgument);
    }
    D_TIMES.lock().changed(address.requester(), from, state, crate::threads::now_ns());
    let wait = pci::transition_wait_us(from, state);
    if wait > 0 {
        // Ticks of 10 ms: one more than the wait, so never less.
        crate::threads::sleep(wait.div_ceil(10_000) + 1);
    }
    if state == pci::D0 {
        // Its ACS on again, whatever the function says of No_Soft_Reset
        // (a device may lie) and whether or not a copy was saved: a reset
        // on the way back clears it (ddk-2, A2 and the review's S1) - before
        // `restore_config` can put bus mastering back.
        acs_on(address, false);
        let saved = {
            let mut asleep = ASLEEP.lock();
            let at = asleep.iter().position(|(at, _)| *at == address);
            at.map(|n| asleep.swap_remove(n).1)
        };
        if let (Some(saved), false) = (saved, pm.no_soft_reset) {
            // Bus mastering back only for a driver that holds it, and
            // may (k221-rest-2's seventh review) - decided and written
            // under the device's master lock (the eighth review: a
            // driver's last handle closing in between switched it off,
            // and this on again).
            match offered(address) {
                Some(device) => {
                    // A packaged driver's device gets it back only if it
                    // is still alone (ddk-2, the code review's B-1 part
                    // 3) - asked before the master lock is taken.
                    let confined = !device.packaged() || alone(address).is_ok();
                    device.with_mastering(|held| {
                        let master = held && confined && crate::iommu::may_master(address);
                        pci::restore_config(&mut config, address, &saved, master);
                    })
                }
                None => pci::restore_config(&mut config, address, &saved, false),
            }
            // Its MSI-X table is in its BAR's memory, which the reset
            // emptied and the configuration does not hold (as after S3,
            // `restore_msix`): its entries written again, now that its
            // memory decodes. A driver running on (big-pm-1: runtime
            // power management) keeps the lines it had.
            let rewritten = restore_msix_of(address);
            if rewritten > 0 {
                kprintln!("[pci] {address}: {rewritten} MSI-X entries written again after D3hot");
            }
            // And its MSI message as it is now, not as it was saved: a
            // CPU taken offline meanwhile moved it (retarget_messages
            // wrote the configuration in D3hot), and the restore above
            // just put the old destination back.
            if restore_msi_of(address) {
                kprintln!("[pci] {address}: its MSI message written again after D3hot");
            }
        }
    }
    kprintln!("[pci] {address}: D{from} -> D{state}, for its driver");
    Ok(from)
}

/// A function its driver left asleep (it ended, or was restarted) is
/// woken before its BARs are handed again: a new driver finds it on.
fn wake_if_asleep(address: Address) {
    if ASLEEP.lock().iter().any(|(at, _)| *at == address) {
        let _ = power(address, pci::D0);
    }
}

/// abi::device::CONFIG_READ.
pub fn config_read(address: Address, offset: u64, width: u64) -> Result<u64, Error> {
    if !matches!(width, 1 | 2 | 4) || offset % width != 0 || offset + width > 256 {
        return Err(Error::InvalidArgument);
    }
    let word = Config.read32(address, (offset & !3) as u8);
    let shift = 8 * (offset & 3);
    let mask = if width == 4 { u64::from(u32::MAX) } else { (1 << (8 * width)) - 1 };
    Ok((u64::from(word) >> shift) & mask)
}

/// abi::device::CONFIG_WRITE (prt-2): `value` written to the register
/// at `offset`, as an access of `width` bytes - only through a window,
/// whose range device.rs has checked it against.
pub fn config_write(address: Address, offset: u16, width: u8, value: u32) -> Result<(), Error> {
    if !matches!(width, 1 | 2 | 4) || offset % u16::from(width) != 0 || offset + u16::from(width) > 256 {
        return Err(Error::InvalidArgument);
    }
    let offset = offset as u8;
    match width {
        1 => Config.write8(address, offset, value as u8),
        2 => Config.write16(address, offset, value as u16),
        _ => Config.write32(address, offset, value),
    }
    Ok(())
}

/// Whether a configuration window over `[start, end)` may be given
/// (abi::device::CONFIG_WINDOW): kernel64::pci::window_allowed.
/// And, for an EHCI controller, exactly its USB legacy support
/// capability, found through HCCPARAMS' EECP (big-usb-fault-1:
/// kernel64::pci::ehci_legacy_window), for its driver to take the
/// controller from the firmware.
pub fn config_window_allowed(address: Address, start: u16, end: u16) -> bool {
    kernel64::pci::window_allowed(&mut Config, address, start, end)
        || ehci_eecp(address).is_some_and(|eecp| kernel64::pci::ehci_legacy_window(&mut Config, address, eecp, start, end))
}

/// EHCI controllers' capability registers the kernel has mapped, one
/// per function and recorded BAR 0 (`pci::EhciMappings`).
static EHCI_MAPPINGS: kernel64::sync::SpinLock<pci::EhciMappings> = kernel64::sync::SpinLock::new(pci::EhciMappings::new());

/// An EHCI controller's EECP (HCCPARAMS bits 15:8), or None.
///
/// Read only through BAR 0 as the boot scan recorded it, while the live
/// register agrees and the function is awake and decodes memory
/// (`pci::ehci_registers`): a BAR moved since, by a driver or a device
/// that lies, is never followed - it could name any page, RAM included.
/// Mapped through `try_map_mmio`, which fails rather than panics, once
/// per function and recorded BAR, whatever its ids say later; the lock
/// is held from the lookup to the insert, so two callers never map it
/// twice. All ones (no answer) is not kept.
fn ehci_eecp(address: Address) -> Option<u8> {
    let mut config = Config;
    if config.read32(address, 0x08) >> 8 != pci::EHCI_CLASS {
        return None;
    }
    if ASLEEP.lock().iter().any(|(at, _)| *at == address) {
        return None;
    }
    let recorded = BARS.lock().iter().find(|(at, _)| *at == address).and_then(|(_, bars)| bars[0]);
    let base = pci::ehci_registers(&mut config, address, recorded)?;
    let ids = pci::ids(&mut config, address);
    EHCI_MAPPINGS.lock().eecp(
        address,
        base,
        ids,
        |base| mm::try_map_mmio(base, 0x10),
        // SAFETY: HCCPARAMS, a read-only capability register at +8 of
        // the controller's recorded BAR 0 (at least 0x10 bytes), mapped
        // uncached by `try_map_mmio`; volatile, as any device register.
        |mapped| u32::from_le(unsafe { ((mapped + 8) as *const u32).read_volatile() }),
    )
}

/// abi::device::PIN_AT_ROOT (K14): the function's pin `pin` (1-4)
/// followed up through the bridges above it to a root bus.
pub fn pin_at_root(device: &Device, pin: u64) -> Result<u64, Error> {
    let address = pci_address(device).ok_or(Error::InvalidArgument)?;
    let pin = u8::try_from(pin).map_err(|_| Error::InvalidArgument)?;
    let known = BRIDGES.lock().clone();
    let (bus, slot, pin, bridges) = kernel64::pci::pin_at_root(&mut Config, &known, address, pin).ok_or(Error::InvalidArgument)?;
    Ok(abi::device::at_root(bus, slot, pin, bridges))
}

/// abi::device::PCI_PATH (K14's bridges): the bridges above the
/// function, from the root down, for power's `RoutePath`.
pub fn pci_path(device: &Device) -> Result<u64, Error> {
    let address = pci_address(device).ok_or(Error::InvalidArgument)?;
    let known = BRIDGES.lock().clone();
    let (bus, bridges) = kernel64::pci::path_to_root(&mut Config, &known, address).ok_or(Error::InvalidArgument)?;
    let bytes: Vec<u8> = bridges.iter().map(|b| b.device << 3 | b.function).collect();
    abi::device::path(bus, &bytes).ok_or(Error::InvalidArgument)
}

/// abi::device::BAR.
pub fn bar(device: &Device, n: u64) -> Result<(Object, BarInfo), Error> {
    let address = pci_address(device).ok_or(Error::InvalidArgument)?;
    wake_if_asleep(address);
    let found = BARS.lock().iter().find(|(at, _)| *at == address).map(|(_, bars)| kernel64::nospec::get(bars, n as usize).copied().flatten());
    let Some(Some(found)) = found else {
        return Err(Error::InvalidArgument);
    };
    let mut config = Config;
    let handed = match found {
        Bar::Io { base, size } => {
            if base == 0 || base + size > 0x1_0000 {
                return Err(Error::InvalidArgument);
            }
            (Object::IoPorts(base..base + size), BarInfo { base: u64::from(base), size: u64::from(size), io: true })
        }
        Bar::Memory { base, mut size, prefetchable } => {
            if base == 0 || size > BAR_MAX {
                return Err(Error::InvalidArgument);
            }
            // An MSI-X table in this BAR (NVMe controllers often put it
            // after the doorbells) is the kernel's: a driver that could
            // write it could make the device write any memory it likes
            // - an interrupt message is a memory write. So the driver
            // gets the BAR up to the first MSI-X structure in it, whole
            // pages only (the page is what a mapping protects) - unless
            // the device's interrupt is MSI, given before: MSI-X then
            // stays off for good, and its table is inert (writing it
            // makes no interrupt and no memory write). An xHCI
            // controller's table is usually among its registers.
            let msi_for_good = device.interrupt_kind() == Some(op::MSI);
            if let Some(start) = pci::msix(&mut config, address).and_then(|msix| msix.first_in(n as u8)).filter(|_| !msi_for_good) {
                // Whole pages of the kernel's size: the mapping is.
                size = size.min(u64::from(start) & !(kernel64::memory::addr::PAGE_SIZE - 1));
            }
            if size == 0 {
                return Err(Error::AccessDenied); // all of it the kernel's
            }
            // Device registers: never cached - every read must reach
            // the device, every write leave at once and in order. But a
            // display controller's video memory is pixels (K283): mapped
            // as the firmware's framebuffer is (main.rs), write-combining
            // on the PC - uncached, each pixel would be a bus write of
            // its own, and a screen drawn after a mode change (`bochs`,
            // K217's drivers) as slow as the firmware's was before
            // fb-wc-1.
            // (Prefetchable as well: memory whose reads have no side
            // effects and whose writes may be merged, as the PCI spec
            // says of the bit - a second check of the table.)
            let (vendor, id) = pci::ids(&mut config, address);
            let video = prefetchable && kernel64::display::video_memory_bar(vendor, id) == Some(n as usize);
            let flags = if video { Flags::WRITE_THROUGH } else { Flags::NO_CACHE | Flags::WRITE_THROUGH };
            if video {
                kprintln!("[pci] {address}: BAR {n}, {} of video memory, for its driver write-combining (K283)", kernel64::display::Size(size));
            }
            let memory = MemoryObject::device(base, size, flags);
            (Object::Memory(Arc::new(memory)), BarInfo { base, size, io: false })
        }
    };
    decode(device, &mut config, address);
    Ok(handed)
}

/// abi::device::OPREGION (k217-kms-1): Intel's built-in graphics' IGD
/// OpRegion, the firmware's memory its driver reads the VBT from - the
/// pages ASLS (configuration 0xFC) points at, if the firmware's map
/// keeps them (`mm::firmware_owns`). Mapped cached: memory, not
/// registers (the firmware and the driver take turns through its
/// mailboxes, never at once).
pub fn opregion(device: &Device) -> Result<Object, Error> {
    let address = pci_address(device).ok_or(Error::NotFound)?;
    let mut config = Config;
    let (vendor, _) = pci::ids(&mut config, address);
    // Class 3 (display controller): the byte at 0x0B.
    let class = config.read8(address, 0x0B);
    if vendor != kernel64::display::INTEL || class != 0x03 {
        return Err(Error::NotFound);
    }
    let asls = config.read32(address, ASLS);
    let pages = kernel64::display::opregion_pages(asls, op::OPREGION_SIZE, kernel64::memory::addr::PAGE_SIZE).ok_or(Error::NotFound)?;
    if !mm::firmware_owns(pages.clone()) {
        kprintln!("[gpu] {address}: the OpRegion at {asls:#x} is not memory the firmware keeps - not given");
        return Err(Error::AccessDenied);
    }
    kprintln!("[gpu] {address}: its OpRegion ({asls:#x}, {} KiB) given to its driver", op::OPREGION_SIZE >> 10);
    let memory = MemoryObject::device(pages.start, pages.end - pages.start, Flags::NONE);
    Ok(Object::Memory(Arc::new(memory)))
}

/// Intel's ASLS register (configuration 0xFC): the OpRegion's physical
/// address, written by the firmware (Intel's "IGD OpRegion / Software
/// SCI" specification).
const ASLS: u8 = 0xFC;

/// Decoding of its registers on, no pin interrupts - the first time a
/// BAR or an interrupt is asked for. Not DMA: that is `bus_master`'s,
/// while its driver holds a handle for it (K77).
fn decode(device: &Device, config: &mut Config, address: Address) {
    device.decode(|| {
        let command = pci::command(config, address);
        pci::set_command(config, address, command | pci::COMMAND_IO | pci::COMMAND_MEMORY | pci::COMMAND_INTX_DISABLE);
    });
}

/// The function's bus mastering off, if it was on: whether it was.
pub fn clear_bus_master(address: Address) -> bool {
    let mut config = Config;
    let command = pci::command(&mut config, address);
    if command & pci::COMMAND_BUS_MASTER == 0 {
        return false;
    }
    pci::set_command(&mut config, address, command & !pci::COMMAND_BUS_MASTER);
    true
}

/// The bus mastering the firmware left on switched off, and said
/// (k221-rest-2's seventh review).
fn firmware_master_off(address: Address) {
    if clear_bus_master(address) {
        kprintln!("[pci] {address}: bus mastering left on by the firmware - off until its driver asks");
    }
}

/// The function showing the boot framebuffer, found by `offer`: its
/// bus mastering is the only one the firmware's is kept for.
static BOOT_DISPLAY: kernel64::sync::SpinLock<Option<Address>> = kernel64::sync::SpinLock::new(None);

/// Whether `address` shows the boot framebuffer (`offer`'s finding).
pub fn boot_display(address: Address) -> bool {
    *BOOT_DISPLAY.lock() == Some(address)
}

/// Whether the kernel keeps `address` (its IOMMU, its card for
/// debugging).
pub fn kept(address: Address) -> bool {
    GATE.lock().kept(address)
}

/// The device offered to init at `address`, if any.
fn offered(address: Address) -> Option<Arc<Device>> {
    OFFERED.lock().iter().find(|(_, device)| matches!(device.bus, Bus::Pci(at) if at == address)).map(|(_, device)| Arc::clone(device))
}

/// Configuration space with its extended part (ddk-2, kernel64::acs):
/// the first 256 bytes as `Config` reaches them, the rest through the
/// ECAM where this CPU's code maps it (the PC's only, so far: elsewhere
/// it cannot be read, and a function that needs it is not alone).
struct Full;

impl ConfigSpace for Full {
    fn read32(&mut self, address: Address, offset: u8) -> u32 {
        Config.read32(address, offset)
    }
    fn write32(&mut self, address: Address, offset: u8, value: u32) {
        Config.write32(address, offset, value)
    }
    fn write8(&mut self, address: Address, offset: u8, value: u8) {
        Config.write8(address, offset, value)
    }
    fn write16(&mut self, address: Address, offset: u8, value: u16) {
        Config.write16(address, offset, value)
    }
}

impl kernel64::acs::Extended for Full {
    #[cfg(target_arch = "x86_64")]
    fn read_extended(&mut self, address: Address, offset: u16) -> Option<u32> {
        bus::read_extended(address, offset)
    }
    #[cfg(target_arch = "x86_64")]
    fn write_extended16(&mut self, address: Address, offset: u16, value: u16) -> bool {
        bus::write_extended16(address, offset, value)
    }
    #[cfg(not(target_arch = "x86_64"))]
    fn read_extended(&mut self, _: Address, _: u16) -> Option<u32> {
        None
    }
    #[cfg(not(target_arch = "x86_64"))]
    fn write_extended16(&mut self, _: Address, _: u16, _: u16) -> bool {
        false
    }
}

/// Whether the function is alone in its IOMMU group now (ddk-2,
/// device.rs's CONFINED): kernel64::acs::alone over the boot scan's
/// bridges and the live registers.
pub fn alone(address: Address) -> Result<(), kernel64::acs::NotAlone> {
    // The list copied, its lock let go before the reads.
    let bridges = BRIDGES.lock().clone();
    // A sibling is claimed if a program drives it (asked for its BARs or
    // interrupt) or it masters the bus: a driver that loads its device's
    // firmware can make it ignore its own ACS (the review's B2), so a
    // function shares no device with another program's.
    // So is one whose IOMMU domain maps anything - DMA memory given to
    // it, or firmware's memory (an RMRR) - which a device sending with
    // its requester ID would reach (the code review's B-1).
    let claimed = |function: Address| {
        offered(function).is_some_and(|device| device.claimed() || device.driver().is_some() || device.holds_dma())
            || pci::command(&mut Config, function) & pci::COMMAND_BUS_MASTER != 0
            || crate::iommu::reserves(function)
    };
    kernel64::acs::alone(&mut Full, &bridges, address, &claimed)
}

/// The functions that share a device or a bus with `address` as
/// kernel64::acs counts siblings - its slot's on bus 0, its bus's
/// behind a bridge - that are a packaged driver's device (`drivers`
/// lowered its budget) whose driver is not process `pid`: the first, if
/// any (ddk-2, the code review's B-1).
pub fn packaged_beside(address: Address, pid: u64) -> Option<Address> {
    let offered = OFFERED.lock();
    offered.iter().find_map(|(_, device)| {
        let Bus::Pci(at) = device.bus else { return None };
        let beside = at != address && at.bus == address.bus && (address.bus != 0 || at.device == address.device);
        (beside && device.packaged() && device.driver_pid().is_none_or(|driver| driver != pid)).then_some(at)
    })
}

/// ACS switched on for the function (kernel64::acs::enable), where it
/// has the capability: at enumeration (`say`: on the log), and again
/// after a reset the kernel made clears it (back from D3hot, an FLR -
/// the ddk-2 design's adversarial round, A2), before bus mastering can
/// be on again. Only on a machine with an IOMMU, as Linux asks for ACS
/// only with one: without a unit nothing confines the devices anyway.
fn acs_on(address: Address, say: bool) {
    if !crate::iommu::has_units() {
        return;
    }
    let Some((before, now)) = kernel64::acs::enable(&mut Full, address) else { return };
    let lacks = kernel64::acs::ENABLED & !before.capability;
    if say || now != before.control {
        kprintln!(
            "[pci] {address}: ACS {} on{}{}",
            kernel64::acs::names(now & kernel64::acs::ENABLED),
            if lacks == 0 { alloc::string::String::new() } else { alloc::format!(" (it has no {})", kernel64::acs::names(lacks)) },
            if now & before.capability & kernel64::acs::ENABLED != before.capability & kernel64::acs::ENABLED { " - but it did not keep all it was given" } else { "" }
        );
    }
}

/// Switches the function's bus mastering - whether it may read and
/// write memory on its own - on or off (device.rs, BusMaster; K77).
pub fn bus_master(address: Address, on: bool) {
    let mut config = Config;
    let command = pci::command(&mut config, address);
    let command = if on { command | pci::COMMAND_BUS_MASTER } else { command & !pci::COMMAND_BUS_MASTER };
    pci::set_command(&mut config, address, command);
    if on {
        kprintln!("[pci] {address}: bus mastering on, for its driver");
    } else {
        kprintln!("[pci] {address}: bus mastering off - its driver's last handle for it closed");
    }
}

/// abi::device::INTERRUPT, the first time: a new line, and the device's
/// message pointed at it.
pub fn interrupt(device: &Device, kind: u64, index: u16) -> Result<&'static interrupts::InterruptLine, Error> {
    let address = pci_address(device).ok_or(Error::InvalidArgument)?;
    let mut config = Config;
    // Its MSI-X table is in a BAR, which must decode for the table to
    // be written.
    decode(device, &mut config, address);
    let line = match kind {
        op::MSIX => msix_to_new_line(&mut config, address, index),
        op::MSI if index == 0 => msi_to_new_line(&mut config, address),
        // MSI's several messages share one address and differ in their
        // low data bits, all to one CPU: not worth having. One line.
        op::MSI => return Err(Error::NotFound),
        // Its pin (K14): where the firmware's routing says it arrives,
        // told by the power service (abi::device::ROUTE). Not told, or a
        // function with no pin: NotFound, as for a kind it lacks.
        op::WIRED if index == 0 => {
            let pin = config.read8(address, pci::INTERRUPT_PIN);
            match (device.route(), pin) {
                // A platform device's line (platform-dev-1) is its alone.
                (Some((gsi, _, _)), _) if crate::platform_devices::holds_line(gsi) => {
                    kprintln!("[pci] {address}: GSI {gsi} is a platform device's - not wired");
                    None
                }
                (Some((gsi, level, active_low)), 1..=4) => {
                    let line = crate::arch::wire_pci(gsi, level, active_low);
                    if line.is_some() {
                        // The pin may now raise its line: INTx on.
                        let command = pci::command(&mut config, address);
                        pci::set_command(&mut config, address, command & !pci::COMMAND_INTX_DISABLE);
                        kprintln!("[pci] {address}: pin INT{}# wired to GSI {gsi} ({}, active {})", (b'A' + pin - 1) as char, if level { "level" } else { "edge" }, if active_low { "low" } else { "high" });
                    }
                    line
                }
                _ => None,
            }
        }
        _ => return Err(Error::InvalidArgument),
    };
    line.ok_or(Error::NotFound)
}

/// Points the device's MSI-X message `index` at a new device line,
/// raised on CPU `index` (K79), and turns MSI-X on. None if it has no
/// MSI-X, no such entry, or no line is left.
fn msix_to_new_line(config: &mut Config, address: Address, index: u16) -> Option<&'static interrupts::InterruptLine> {
    let msix = pci::msix(config, address)?;
    if index >= msix.entries {
        return None;
    }
    let entry = u64::from(index) * pci::MSIX_ENTRY_SIZE;
    let table_bar = BARS.lock().iter().find(|(at, _)| *at == address).and_then(|(_, bars)| bars[usize::from(msix.table_bar)]);
    let Some(Bar::Memory { base, size, .. }) = table_bar else {
        return None;
    };
    if u64::from(msix.table_offset) + entry + pci::MSIX_ENTRY_SIZE > size {
        return None;
    }
    // Made and written under PLACING (k256-offline-1): a CPU going
    // offline meanwhile either is known to the message, or finds it
    // written and moves it. (The making and writing are in
    // msix_entry_to_new_line, stack-night-1.)
    let placing = PLACING.lock();
    let (line, message_address) = msix_entry_to_new_line(address, index, msix.entries, base + u64::from(msix.table_offset) + entry)?;
    drop(placing);
    // (Turning MSI-X on again for a second entry changes nothing.)
    pci::enable_msix(config, address, &msix);
    if index > 0 {
        // The more entries (K79) said once each, with where their
        // message goes: on the PC, 0xFEE0_0000 | the CPU's APIC id << 12.
        kprintln!("[pci] {address}: MSI-X entry {index}, a line of its own, message to {message_address:#x}");
    }
    Some(line)
}

/// Entry `index` of a function's MSI-X table, at physical `at`: a new
/// line from the interrupt controller, its message written into the
/// entry (and kept, for `restore_msix`), the entry unmasked. The line,
/// and where its message goes.
#[cfg(not(target_arch = "powerpc64"))]
fn msix_entry_to_new_line(address: Address, index: u16, _entries: u16, at: u64) -> Option<(&'static interrupts::InterruptLine, u64)> {
    let (line, message_address, message_data) = crate::arch::interrupt_controller().message(usize::from(index), address.requester())?;
    // The table: in the BAR's memory, device registers, uncached.
    let table = mm::try_map_mmio(at, pci::MSIX_ENTRY_SIZE)? as *mut u32;
    let entry = MsixEntry { function: address, table: table as u64, address: message_address, data: message_data };
    // SAFETY: entry `index` of the table, just mapped; volatile, as for
    // any device register. The vector control word last: it unmasks.
    unsafe { entry.write() };
    MSIX_WRITTEN.lock().push(entry);
    Some((line, message_address))
}

/// PAPR's (k171-3): the partition may not write a message itself - the
/// hypervisor gives the function its messages (RTAS's `ibm,change-msi`,
/// arch/powerpc64/pci.rs, which also routes each one's XICS source to a
/// new line) and writes them into the table. The kernel only unmasks
/// the entry. (No `restore_msix` either: pseries has no sleep.)
#[cfg(target_arch = "powerpc64")]
fn msix_entry_to_new_line(address: Address, index: u16, entries: u16, at: u64) -> Option<(&'static interrupts::InterruptLine, u64)> {
    let (line, source) = bus::msix_line(address, index, entries)?;
    let table = mm::try_map_mmio(at, pci::MSIX_ENTRY_SIZE)? as *mut u32;
    // SAFETY: entry `index` of the table, just mapped; its vector control
    // word, volatile: unmasked.
    unsafe { table.add(3).write_volatile(0) };
    Some((line, u64::from(source)))
}

/// One MSI-X table entry the kernel wrote: whose, where (its mapping,
/// kept for good, as the line is) and what.
struct MsixEntry {
    #[cfg_attr(target_arch = "powerpc64", allow(dead_code))]
    function: Address,
    table: u64,
    address: u64,
    data: u32,
}

impl MsixEntry {
    /// Writes it: address, data, then the vector control word, which
    /// unmasks it.
    ///
    /// # Safety
    /// `table` must be the entry's mapping, as `msix_to_new_line` made it.
    unsafe fn write(&self) {
        let table = self.table as *mut u32;
        // SAFETY: the caller's promise; volatile, as for any device
        // register. The vector control word last: it unmasks.
        unsafe {
            table.write_volatile(self.address as u32);
            table.add(1).write_volatile((self.address >> 32) as u32);
            table.add(2).write_volatile(self.data);
            table.add(3).write_volatile(0);
        }
    }
}

impl MsixEntry {
    /// Points it at `address` instead (k256-offline-1: another CPU):
    /// masked first - a message the device would send meanwhile is held
    /// pending (its PBA bit) and sent when it is unmasked, to the new
    /// address (PCI 3.0, 6.8.2.9) - the address written, read back, so
    /// that the writes reached the device and every message it sent to
    /// the old address before them has been delivered (a read's answer
    /// does not pass the device's earlier writes), then unmasked.
    ///
    /// # Safety
    /// As for `write`.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    unsafe fn retarget(&mut self, address: u64) {
        let table = self.table as *mut u32;
        // SAFETY: the caller's promise; volatile, as for any device register.
        unsafe {
            table.add(3).write_volatile(1);
            table.write_volatile(address as u32);
            table.add(1).write_volatile((address >> 32) as u32);
            let _ = table.read_volatile();
            table.add(3).write_volatile(0);
        }
        self.address = address;
    }
}

/// Every MSI-X entry written (each once: a line, once given, is the
/// device's for good).
static MSIX_WRITTEN: kernel64::sync::SpinLock<Vec<MsixEntry>> = kernel64::sync::SpinLock::new(Vec::new());

/// Every MSI message written: the function, its capability, and the
/// address it was given (k256-offline-1, for moving it).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
struct MsiWritten {
    function: Address,
    msi: pci::Msi,
    address: u64,
    data: u32,
}

static MSI_WRITTEN: kernel64::sync::SpinLock<Vec<MsiWritten>> = kernel64::sync::SpinLock::new(Vec::new());

/// Held while a device message is made and written into its device, and
/// while messages are moved off a CPU going offline or home again
/// (k256-offline-1, the PC's `controller::leaving`): either the message
/// is made knowing where to go, or it is written before the move and
/// moved with the rest. Lock order: this, then the IOMMU's, then
/// `MSIX_WRITTEN` and `MSI_WRITTEN`.
pub static PLACING: kernel64::sync::SpinLock<()> = kernel64::sync::SpinLock::new(());

/// Moves the messages the kernel wrote into devices (MSI-X entries and
/// MSI capabilities, the compatibility format: interrupt remapping off)
/// where `plan` says (`kernel64::irqmove::plan`, given each one's vector
/// and destination): each MSI-X entry masked meanwhile and read back
/// (`MsixEntry::retarget`); an MSI message, where it can be masked, the
/// same; where it cannot, its address's low word - the only word that
/// changes, the destination in it - written in one configuration write,
/// so the device sends either the old message or the new one, never a
/// mix, and read back. The caller holds `PLACING`. How many moved.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn retarget_messages(plan: &mut dyn FnMut(&[kernel64::irqmove::Found]) -> Vec<(usize, u8)>) -> usize {
    use kernel64::irqmove::{self, Found};
    let mut moved = 0;
    {
        let mut written = MSIX_WRITTEN.lock();
        // Index into `found` -> index into `written`.
        let (found, at): (Vec<Found>, Vec<usize>) =
            written.iter().enumerate().filter_map(|(n, e)| Some((Found { vector: e.data as u8, apic: irqmove::msi_destination(e.address)? }, n))).unzip();
        for (index, apic) in plan(&found) {
            let entry = &mut written[at[index]];
            if let Some(address) = irqmove::msi_with_destination(entry.address, apic) {
                // SAFETY: made by `msix_to_new_line`, its mapping kept.
                unsafe { entry.retarget(address) };
                moved += 1;
            }
        }
    }
    let mut written = MSI_WRITTEN.lock();
    let (found, at): (Vec<Found>, Vec<usize>) =
        written.iter().enumerate().filter_map(|(n, m)| Some((Found { vector: m.data as u8, apic: irqmove::msi_destination(m.address)? }, n))).unzip();
    let mut config = Config;
    for (index, apic) in plan(&found) {
        let message = &mut written[at[index]];
        let Some(address) = irqmove::msi_with_destination(message.address, apic) else { continue };
        let at = message.msi.capability;
        let mask_at = if message.msi.wide { at + 16 } else { at + 12 };
        if message.msi.maskable {
            config.write32(message.function, mask_at, 1);
        }
        config.write32(message.function, at + 4, address as u32);
        let _ = config.read32(message.function, at + 4);
        if message.msi.maskable {
            config.write32(message.function, mask_at, 0);
        }
        message.address = address;
        moved += 1;
    }
    moved
}

/// Writes every MSI-X entry the kernel set up again, after a sleep
/// (S3) reset the devices. An MSI-X table is in a BAR's memory, not in
/// the configuration space the sleep code saves and writes back
/// (`restore_config`), so after the reset every entry is masked and
/// empty - and nothing writes them again: a driver started again after
/// the wake is given the line it had, not a new one. Its device then
/// never interrupts (found with suspend64-test: blk after the wake on
/// MSI-X, its reads given up on and its writes failed). As Linux's
/// pci_restore_msi_state. Call after the configuration is written back
/// (memory decoding on); one CPU, interrupts off.
pub fn restore_msix() -> usize {
    let written = MSIX_WRITTEN.lock();
    for entry in written.iter() {
        // SAFETY: each was made by `msix_to_new_line`, its mapping kept.
        unsafe { entry.write() };
    }
    written.len()
}

/// `restore_msix` for one function (K83, big-pm-1: back in D0 from
/// D3hot, reset): its entries written again. How many.
fn restore_msix_of(function: Address) -> usize {
    let _placing = PLACING.lock();
    let written = MSIX_WRITTEN.lock();
    let mut count = 0;
    for entry in written.iter().filter(|entry| entry.function == function) {
        // SAFETY: each was made by `msix_to_new_line`, its mapping kept.
        unsafe { entry.write() };
        count += 1;
    }
    count
}

/// The function's MSI message written again as the kernel keeps it now
/// (big-pm-1, the review: out of D3hot, after `restore_config` wrote
/// back the copy saved going there, which a retarget meanwhile made
/// stale). Whether it has one.
fn restore_msi_of(function: Address) -> bool {
    let _placing = PLACING.lock();
    let written = MSI_WRITTEN.lock();
    let mut config = Config;
    let mut any = false;
    for message in written.iter().filter(|message| message.function == function) {
        pci::enable_msi(&mut config, function, &message.msi, message.address, message.data);
        any = true;
    }
    any
}

/// Points the device's MSI message at a new device line, and turns MSI
/// on. None if it has no MSI, or no line is left.
fn msi_to_new_line(config: &mut Config, address: Address) -> Option<&'static interrupts::InterruptLine> {
    let msi = pci::msi(config, address)?;
    let _placing = PLACING.lock();
    let (line, message_address, message_data) = crate::arch::interrupt_controller().message(0, address.requester())?;
    pci::enable_msi(config, address, &msi, message_address, message_data);
    MSI_WRITTEN.lock().push(MsiWritten { function: address, msi, address: message_address, data: message_data });
    Some(line)
}
