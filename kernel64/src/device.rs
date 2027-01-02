//! A device handle: one device the kernel found, which its holder may
//! ask for the device's resources (call::DEVICE, abi::device; K75,
//! TheTaaJ entry 171).
//!
//! The kernel hands every device it finds - each PCI function
//! (devices.rs), each occupied virtio place in memory (mmio_devices.rs)
//! - to init the same way: a description, and one of these. It knows no
//! kind of device: not which BAR a controller's registers are in, not
//! which kind of interrupt suits it, not how much DMA memory its driver
//! wants. The driver asks for those, and init for the DMA memory, which
//! it keeps across the driver's restarts. A new driver is a new
//! program and a row in init's table, and no change here.
//!
//! What stays the kernel's is what would let a driver reach past its
//! own device: the PCI command register and BARs (where the device
//! decodes, whether it may DMA), the MSI and MSI-X structures (an
//! interrupt message is a memory write the device makes), and which
//! physical memory is the device's to DMA to. Each is set up here, on
//! request, the same way for every device.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use abi::device::{self as op, Bar};
use abi::Error;
use kernel64::cap::Rights;

use crate::interrupts::InterruptLine;
use crate::ipc::Object;
use crate::memory_object::{MemoryObject, OnFree};
use kernel64::sync::SpinLock;

/// Where a device is.
#[derive(Debug, Clone, Copy)]
pub enum Bus {
    /// A PCI function (on AArch64 too, K167).
    Pci(kernel64::pci::Address),
    /// A place in memory the device tree describes: its registers, and
    /// the interrupt the tree names for it, if any. `mapped`: where the
    /// kernel sees its registers (mapped once, when the places were
    /// looked at), for the reset at its driver's end (virtio-reset-1).
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
    Mmio { start: u64, size: u64, interrupt: Option<u32>, edge: bool, mapped: u64 },
    /// A place in memory a firmware table describes, its registers and
    /// nothing else (tpmd-1: the TPM's TIS page, or its CRB page with
    /// the buffers in it (tpm-crb-1), from ACPI's TPM2 - kernel64::tpm2
    /// checks it is the PC's TPM range): one BAR, no DMA, no bus
    /// mastering, no configuration space. A platform device
    /// (abi::device::PLATFORM, platform-dev-1: an ACPI-only controller,
    /// a tree's node; platform_devices.rs) is one too, with the wired
    /// line it was granted with, if any: INTERRUPT(WIRED, 0) gives it.
    /// The TPM's has none (its driver polls).
    Fixed { start: u64, size: u64, interrupt: Option<kernel64::platform_check::Line> },
    /// A subchannel of s390x's channel subsystem (k172-3): no registers,
    /// no configuration space - its driver starts channel commands
    /// through the handle (arch/s390x/css.rs). `id`: the subchannel's id.
    #[cfg(target_arch = "s390x")]
    Subchannel { id: u32 },
    /// The SCLP's VT220 console's input (s390x, k172-3): bytes typed,
    /// kept by the kernel (arch/s390x/sclp.rs) until its driver reads
    /// them (abi::device::CONSOLE_READ); its line fires when some come.
    /// For init's terminal, as a serial port's registers are elsewhere.
    /// PowerPC64's vty the same way (k171-2, arch/powerpc64/vty.rs).
    #[cfg(any(target_arch = "s390x", target_arch = "powerpc64"))]
    Console,
}

/// One device, as handed out.
pub struct Device {
    pub bus: Bus,
    /// Its interrupts, as asked for: the kind (one for all), and each
    /// entry's line (K79: an MSI-X device may have several). For good -
    /// a restarted driver is given the same ones again.
    interrupts: SpinLock<Vec<(u64, u16, &'static InterruptLine)>>,
    /// DMA pages given for it and alive now, at most
    /// op::DMA_DEVICE_PAGES_MAX: each memory object gives its pages back
    /// as it goes (`DmaGrant`, k221-rest-1; before, never - a driver that
    /// asked again at each restart ran the budget out).
    dma_pages: Arc<AtomicU64>,
    /// The most `dma_pages` may reach: op::DMA_DEVICE_PAGES_MAX, or less
    /// once a holder lowered it (ddk-1, op::DMA_LIMIT: the packaged
    /// drivers' manager, to what it asked itself - so a third party's
    /// driver cannot pin more). Only ever lowered.
    dma_limit: AtomicU64,
    /// A program has taken something of it - its BARs, interrupt, DMA
    /// memory, bus mastering, a configuration window or its OpRegion
    /// (ddk-2): set under `CLAIMS`, never cleared. A function claimed
    /// shares no group with a packaged driver's device beside it.
    claimed: core::sync::atomic::AtomicBool,
    /// A display controller's screens' pages alive now (K232,
    /// DMA_PIECES), at most op::SCREENS_PAGES_MAX: each memory object
    /// gives its pages back when it is freed (`ScreensGrant`), so a
    /// restarted driver - or one that lays its screens out again - has
    /// the whole budget, not what earlier ones left.
    screen_pages: Arc<AtomicU64>,
    /// Whether its decoding is on (PCI).
    decoding: AtomicBool,
    /// Whether its DMA sees the CPUs' caches (K164): if not, its driver
    /// calls DMA_SYNC around each transfer.
    coherent: bool,
    /// The bus-master object its driver holds, if one is alive (K77):
    /// bus mastering is on exactly while one is.
    master: SpinLock<Weak<BusMaster>>,
    /// The program that last asked for one of its BARs or its interrupt
    /// - its driver (K227, for `machine_info`'s list): its id and name.
    /// Only noted, never used to decide anything.
    driver: SpinLock<Option<(u64, alloc::string::String)>>,
    /// Where its wired interrupt arrives, once told (K14, abi::device::
    /// ROUTE): the argument as given, with bit 63 set; 0 until then.
    route: AtomicU64,
    /// Its drivers, counted by bus mastering on and off (k221-rest-2).
    sessions: Arc<Sessions>,
}

/// A display controller's screens' hold on its device (K232): the
/// pages counted in its budget, and the runs mapped for it in the
/// IOMMU. Kept by the screens' memory object, and given back when the
/// object is freed - the last handle closed, its maps gone - so that a
/// driver restarted any number of times has its whole budget.
struct ScreensGrant {
    budget: Arc<AtomicU64>,
    pages: u64,
    address: kernel64::pci::Address,
    runs: Vec<(u64, u64)>,
    /// The device's drivers when it was made (k221-rest-2).
    made: (Arc<Sessions>, (u64, u64)),
    /// A run's mapping refused part way, unconfirmed (`Own::Stuck`): its
    /// frames are never freed (k221-rest-2's third review).
    stuck: bool,
}

impl OnFree for ScreensGrant {
    fn free(&mut self) -> bool {
        // The device's view first (it reaches the frames no more once
        // this returns), then the budget. On every architecture with an
        // IOMMU (k221-rest-1: this was the PC's only, from before the
        // SMMU and RISC-V's units shared `iommu`).
        // (The counts read for each run after its flush, under the
        // IOMMU's lock: `unmap_own`.) A run its unit did not confirm
        // keeps the frames from being freed (k221-rest-2's third review).
        let mut confirmed = !self.stuck;
        for &(physical, run) in &self.runs {
            confirmed &= crate::iommu::unmap_own(self.address, physical, run, || self.made.0.held_until(self.made.1));
        }
        self.budget.fetch_sub(self.pages, Ordering::AcqRel);
        confirmed
    }
}

/// A PCI function's DMA memory (`Device::dma`) as it goes (k221-rest-1):
/// taken out of the device's IOMMU domain before its frames go back to
/// the system, and its pages given back to the device's budget.
///
/// Why: the memory is mapped for the device one to one when it is made.
/// Left mapped after it is freed, the frames - soon another program's,
/// or the kernel's - would stay in reach of the device, and of whichever
/// driver holds it next: exactly what the IOMMU is there to stop. init
/// keeps its drivers' DMA memory for good (a restarted driver is given
/// the same), so this is for memory a driver asks for itself and drops,
/// as a restarted driver does when it asks again.
struct DmaGrant {
    budget: Arc<AtomicU64>,
    pages: u64,
    /// Its function, if `map_own` mapped it there (`Own::Mapped` only,
    /// k221-rest-2: not when nothing translated it).
    address: Option<kernel64::pci::Address>,
    physical: u64,
    /// The device's drivers when it was made (k221-rest-2).
    made: (Arc<Sessions>, (u64, u64)),
    /// Its mapping refused part way, unconfirmed (`Own::Stuck`): its
    /// frames are never freed (k221-rest-2's third review).
    stuck: bool,
}

/// How many times a device's bus mastering was switched on and off
/// (k221-rest-2): its drivers, counted, for `iommu::Held` - how long its
/// freed DMA memory's addresses stay out of its window.
///
/// Both under one lock (k221-rest-2 review: two atomics, read one after
/// the other, could give a pair that never was).
pub struct Sessions {
    counts: SpinLock<(u64, u64)>,
}

impl Sessions {
    fn new() -> Sessions {
        Sessions { counts: SpinLock::new((0, 0)) }
    }

    /// (on, off): the drivers started and ended.
    fn now(&self) -> (u64, u64) {
        *self.counts.lock()
    }

    fn started(&self) {
        self.counts.lock().0 += 1;
    }

    /// A start pretended (`held_selftest`), taken back.
    fn unstarted(&self) {
        self.counts.lock().0 -= 1;
    }

    /// A driver ended: the driver-end count now.
    fn ended(&self) -> u64 {
        let mut counts = self.counts.lock();
        counts.1 += 1;
        counts.1
    }

    /// For memory made when the counts were `made`, freed now: None if
    /// the device could never reach it (bus mastering off when it was
    /// made and not switched on since) - its addresses go back to the
    /// window at once; else the count of driver ends at which they may:
    /// the one after next. The driver running now (or the next one, if
    /// none runs) may still have the device hold them until it resets
    /// it; the one after that has reset it, and ended.
    fn held_until(&self, made: (u64, u64)) -> Option<u64> {
        let now = self.now();
        (made.0 != made.1 || now != made).then_some(now.1 + 2)
    }
}

impl OnFree for DmaGrant {
    fn free(&mut self) -> bool {
        // The device's view first, as for the screens: once `unmap`
        // returns (the unit's cached translations flushed) it reaches
        // the frames no more, and only then are they freed - never, if
        // its unit did not confirm (k221-rest-2's third review).
        let mut confirmed = !self.stuck;
        if let Some(address) = self.address {
            confirmed &= crate::iommu::unmap_own(address, self.physical, self.pages, || self.made.0.held_until(self.made.1));
        }
        self.budget.fetch_sub(self.pages, Ordering::AcqRel);
        confirmed
    }
}

/// While one of these is alive - a driver's handle to it, or a copy -
/// the device may do DMA (K77, TheTaaJ entry 172). Every handle shares
/// one; the last closed, as when its driver ends whatever the way, the
/// kernel switches bus mastering off, and the device can write memory
/// no more until a new driver asks again. Until K77 it stayed on from
/// the first BAR until the machine was switched off.
pub struct BusMaster {
    device: Arc<Device>,
}

impl Drop for BusMaster {
    fn drop(&mut self) {
        // Under the device's lock, which `bus_master` holds while it
        // makes a new one and switches DMA on: a new driver's, made just
        // as the old one's last handle closed, is then either seen here
        // (alive: DMA stays on) or made after (and switches it on again).
        let held = self.device.master.lock();
        if held.strong_count() == 0 {
            switch_bus_master(&self.device, false);
            // A driver ended (k221-rest-2): freed DMA memory held for
            // this long goes back to the window.
            let ends = self.device.sessions.ended();
            if let Bus::Pci(address) = self.device.bus {
                crate::iommu::release_held(address, ends);
            }
        }
    }
}

/// The device's bus-master object: the one alive, or a new one, with
/// bus mastering switched on - once the IOMMU that will translate it is
/// ready (devices::may_master: waited for, where the kernel keeps an
/// IOMMU that is itself a PCI function).
#[allow(irrefutable_let_patterns)] // a PC's devices are all on PCI
fn bus_master(device: &Arc<Device>) -> Result<Arc<BusMaster>, Error> {
    match device.bus {
        Bus::Pci(address) => crate::devices::may_master(address)?,
        // Registers only: it does no DMA (tpmd-1).
        Bus::Fixed { .. } => return Err(Error::NotFound),
        #[allow(unreachable_patterns)]
        _ => {}
    }
    let mut held = device.master.lock();
    if let Some(alive) = held.upgrade() {
        return Ok(alive);
    }
    let made = Arc::new(BusMaster { device: Arc::clone(device) });
    *held = Arc::downgrade(&made);
    device.sessions.started();
    switch_bus_master(device, true);
    Ok(made)
}

fn switch_bus_master(device: &Device, on: bool) {
    match device.bus {
        Bus::Pci(address) => crate::devices::bus_master(address, on),
        // A virtio place in memory has no such switch: its DMA is the
        // driver's queues. On, nothing - the driver sets the device up.
        // Off - its driver's last handle closed, whatever the way it
        // ended - the device is reset (virtio-reset-1): it forgets its
        // queues and reads and writes memory no more. Left running, it
        // kept rings in memory that may be freed (the kernel's
        // self-test's blk), and QEMU looks at a running device's queues
        // when another device starts: the system disk read a ring that
        // was no longer one (m5-boot-1 bug 11). Under the device's
        // master lock (`BusMaster::drop`), so a new driver's claim waits
        // for it - a reset never lands on a device a new driver has set
        // up.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
        Bus::Mmio { start, mapped, .. } => {
            if on {
                // Nothing to switch: the new driver sets its queues up.
                kprintln!("[virtio] {start:#x}: its DMA allowed, for its driver");
            } else {
                crate::mmio_devices::reset(mapped);
                // Said as the PCI switch says it (K77), so a test sees each
                // kill's DMA stopped on either kind (k168-5: AArch64's
                // kill-test, whose blk is a virtio place, not a function).
                kprintln!("[virtio] {start:#x}: reset, its DMA stopped - its driver's last handle for it closed");
            }
        }
        Bus::Fixed { .. } => {}
        // As a virtio place in memory: reset when its driver has ended.
        #[cfg(target_arch = "s390x")]
        Bus::Subchannel { id } => {
            if !on {
                crate::arch::css::reset(id);
            }
        }
        #[cfg(any(target_arch = "s390x", target_arch = "powerpc64"))]
        Bus::Console => {}
    }
}

impl Device {
    pub fn new(bus: Bus, coherent: bool) -> Device {
        Device {
            bus,
            coherent,
            interrupts: SpinLock::new(Vec::new()),
            dma_pages: Arc::new(AtomicU64::new(0)),
            dma_limit: AtomicU64::new(op::DMA_DEVICE_PAGES_MAX),
            claimed: core::sync::atomic::AtomicBool::new(false),
            screen_pages: Arc::new(AtomicU64::new(0)),
            decoding: AtomicBool::new(false),
            master: SpinLock::new(Weak::new()),
            driver: SpinLock::new(None),
            route: AtomicU64::new(0),
            sessions: Arc::new(Sessions::new()),
        }
    }

    /// `f`, told whether a driver holds its bus mastering (a `BusMaster`
    /// alive), under the lock `bus_master` and `BusMaster::drop` take to
    /// switch it (k221-rest-2's eighth review): a driver's handle made or
    /// closed meanwhile then waits, and what `f` writes is not undone by
    /// it, nor undoes it.
    pub fn with_mastering<R>(&self, f: impl FnOnce(bool) -> R) -> R {
        let held = self.master.lock();
        f(held.strong_count() > 0)
    }

    /// Records where its wired interrupt arrives (K14): once, and not
    /// after an interrupt was given.
    pub fn set_route(&self, argument: u64) -> Result<(), Error> {
        abi::device::route_of(argument).ok_or(Error::InvalidArgument)?;
        let interrupts = self.interrupts.lock();
        if !interrupts.is_empty() {
            return Err(Error::AccessDenied);
        }
        self.route
            .compare_exchange(0, argument | 1 << 63, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::AccessDenied)
    }

    /// Where its wired interrupt arrives, if told: (gsi, level, active_low).
    pub fn route(&self) -> Option<(u32, bool, bool)> {
        match self.route.load(Ordering::Acquire) {
            0 => None,
            value => abi::device::route_of(value & !(1 << 63)),
        }
    }

    /// Its driver, if one has asked for its BARs or interrupt: the
    /// process's id and name, whether or not it still runs.
    pub fn driver(&self) -> Option<(u64, alloc::string::String)> {
        self.driver.lock().clone()
    }

    /// Whether `drivers` lowered its DMA budget (DMA_LIMIT): a packaged
    /// driver's device (ddk-2). Only `drivers` holds DUPLICATE on one.
    pub fn packaged(&self) -> bool {
        self.dma_limit.load(Ordering::Acquire) < op::DMA_DEVICE_PAGES_MAX
    }

    /// Whether DMA memory is given to it now (by init or its driver):
    /// its IOMMU domain maps something.
    pub fn holds_dma(&self) -> bool {
        self.dma_pages.load(Ordering::Acquire) > 0
    }

    /// Its driver's process id alone (no allocation: asked under
    /// devices.rs's OFFERED lock).
    pub fn driver_pid(&self) -> Option<u64> {
        self.driver.lock().as_ref().map(|(pid, _)| *pid)
    }

    /// Whether a program has taken something of it (`claimed`).
    pub fn claimed(&self) -> bool {
        self.claimed.load(Ordering::Acquire)
    }

    /// The kind of interrupt it was given, if any.
    pub fn interrupt_kind(&self) -> Option<u64> {
        self.interrupts.lock().first().map(|&(kind, _, _)| kind)
    }

    /// Turns its decoding on, the first time (PCI).
    pub fn decode(&self, set_up: impl FnOnce()) {
        if !self.decoding.swap(true, Ordering::AcqRel) {
            set_up();
        }
    }

    /// The device's interrupt `index` of `kind`: the one it has, or a
    /// new one from `make` if it has none yet.
    fn interrupt(&self, kind: u64, index: u16, make: impl FnOnce() -> Result<&'static InterruptLine, Error>) -> Result<&'static InterruptLine, Error> {
        let mut given = self.interrupts.lock();
        if let Some(&(_, _, line)) = given.iter().find(|&&(had, n, _)| had == kind && n == index) {
            return Ok(line);
        }
        // It has interrupts, for good, of another kind: none of this
        // one. NotFound, as for a device without it - so that a
        // restarted driver trying its kinds in order (MSI-X, then MSI)
        // comes to the one it had (TheTaaJ entry 171, bug 2).
        if given.first().is_some_and(|&(had, _, _)| had != kind) {
            return Err(Error::NotFound);
        }
        given.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        let line = make()?;
        given.push((kind, index, line));
        Ok(line)
    }

    /// A display controller's screens (K232, DMA_PIECES): `pages` in
    /// runs of at most DMA_PAGES_MAX, each mapped for it as `dma` maps
    /// its one. Only a display controller (PCI class 3): no other device
    /// needs a buffer bigger than DMA_PAGES_MAX.
    fn dma_pieces(&self, pages: u64) -> Result<(MemoryObject, Vec<(u64, u64)>), Error> {
        self.dma_pieces_with(pages, |address, physical, run| {
            let mapped = crate::iommu::map_own(address, physical, run);
            if matches!(mapped, crate::iommu::Own::Refused | crate::iommu::Own::Stuck) {
                kprintln!("[iommu] {address}: its screens' memory could not be mapped for it - not given");
            }
            mapped
        })
    }

    /// `dma_pieces`, each run mapped by `map` (`iommu::map_own`, a refusal
    /// said; the selftest's refuses one, k221-rest-2).
    fn dma_pieces_with(&self, pages: u64, mut map: impl FnMut(kernel64::pci::Address, u64, u64) -> crate::iommu::Own) -> Result<(MemoryObject, Vec<(u64, u64)>), Error> {
        let address = match self.bus {
            Bus::Pci(address) => address,
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
            Bus::Mmio { .. } => return Err(Error::NotFound),
            Bus::Fixed { .. } => return Err(Error::NotFound),
            #[cfg(target_arch = "s390x")]
            Bus::Subchannel { .. } | Bus::Console => return Err(Error::NotFound),
            #[cfg(target_arch = "powerpc64")]
            Bus::Console => return Err(Error::NotFound),
        };
        if crate::devices::config_read(address, 0x0B, 1) != Ok(3) {
            return Err(Error::NotFound);
        }
        if pages == 0 || pages > op::SCREENS_PAGES_MAX {
            return Err(Error::InvalidArgument);
        }
        // The runs' list's room first (k221-rest-2): asked for after the
        // budget was counted, a refusal left the pages counted for good.
        let mut held = Vec::new();
        held.try_reserve_exact(op::PIECES_MAX).map_err(|_| Error::OutOfMemory)?;
        let before = self.screen_pages.fetch_add(pages, Ordering::AcqRel);
        if before + pages > op::SCREENS_PAGES_MAX {
            self.screen_pages.fetch_sub(pages, Ordering::AcqRel);
            return Err(Error::InvalidArgument);
        }
        let (mut memory, runs) = MemoryObject::pieces(pages, op::DMA_PAGES_MAX, op::PIECES_MAX).ok_or_else(|| {
            self.screen_pages.fetch_sub(pages, Ordering::AcqRel);
            Error::OutOfMemory
        })?;
        #[cfg(target_arch = "x86")]
        if !runs.iter().all(|&(physical, run)| kernel64::i686::dma::reachable(physical, run)) {
            self.screen_pages.fetch_sub(pages, Ordering::AcqRel);
            return Err(Error::OutOfMemory);
        }
        if !self.coherent {
            // (Every frame of it, whatever the run.)
            uncached_for_device(&mut memory, runs[0].0, pages);
        }
        // In the device's IOMMU domain on every architecture that has
        // one (k221-rest-1: the SMMU and RISC-V's too, as `dma` does -
        // before, a GPU behind them could not reach its screens).
        // Only the runs mapped are taken back when the memory goes: one
        // `map_own` refused (k221-rest-1) left nothing of its own there.
        // And one refused fails the whole ask (k221-rest-2): its device
        // addresses are then another mapping's - a client's page lent
        // there by DMA_MAP, whose window is in physical memory's
        // addresses - or nothing, and a driver handed the run would
        // point the device at them. The runs mapped are taken back and
        // the budget given back by the grant, as the memory goes here.
        // (Only runs mapped for real are kept: with nothing translating
        // the device there is nothing to take back, k221-rest-2.)
        let made = (Arc::clone(&self.sessions), self.sessions.now());
        let (mut refused, mut stuck) = (false, false);
        for &(physical, run) in &runs {
            match if refused { crate::iommu::Own::Refused } else { map(address, physical, run) } {
                crate::iommu::Own::Mapped => held.push((physical, run)),
                crate::iommu::Own::Untranslated | crate::iommu::Own::Blocked => {}
                crate::iommu::Own::Refused => refused = true,
                crate::iommu::Own::Stuck => (refused, stuck) = (true, true),
            }
        }
        memory.hold_until_freed(alloc::boxed::Box::new(ScreensGrant { budget: Arc::clone(&self.screen_pages), pages, address, runs: held, made, stuck }));
        if refused {
            drop(memory);
            return Err(Error::OutOfMemory);
        }
        Ok((memory, runs))
    }

    /// A device's DMA memory in its IOMMU domain (k221-rest-2): mapped
    /// for it one to one, writable, while the memory lives; out of the
    /// domain, and its pages back in the budget, once freed
    /// (`DmaGrant`); a refused mapping gives no memory and keeps no
    /// budget; and its addresses held out of the window as long as the
    /// device may remember them (`held_selftest`). Run once per PCI function a unit translates, before its
    /// driver has anything. Ok(false) if nothing translates it.
    pub fn dma_selftest(&self) -> Result<bool, &'static str> {
        let Bus::Pci(address) = self.bus else { return Ok(false) };
        if crate::iommu::translate(address, 0).is_none() {
            return Ok(false);
        }
        let before = self.dma_pages.load(Ordering::Acquire);
        let (memory, physical) = self.dma(1).map_err(|_| "a page could not be had")?;
        if crate::iommu::translate(address, physical) != Some(Some((physical, true))) {
            return Err("its memory was not mapped for it, one to one and writable");
        }
        if self.dma_pages.load(Ordering::Acquire) != before + 1 {
            return Err("its page was not counted in the budget");
        }
        drop(memory);
        if crate::iommu::translate(address, physical) != Some(None) {
            return Err("its memory was still mapped for it after it was freed");
        }
        if self.dma_pages.load(Ordering::Acquire) != before {
            return Err("its page was still counted after it was freed");
        }
        if self.dma_with(1, |_, _, _| crate::iommu::Own::Refused).is_ok() {
            return Err("memory was given though its mapping was refused");
        }
        if self.dma_pages.load(Ordering::Acquire) != before {
            return Err("a refused mapping's page was still counted");
        }
        // Refused, and its unit not confirming that it forgot what was
        // mapped part way (k221-rest-2's third review): not given, its
        // budget back - and its frames never freed.
        let kept = crate::memory_object::KEPT_FRAMES.load(Ordering::Acquire);
        crate::memory_object::QUIET_KEEPS.fetch_add(1, Ordering::AcqRel);
        let mut stuck = None;
        let given = self.dma_with(1, |_, physical, _| {
            stuck = Some(physical);
            crate::iommu::Own::Stuck
        })
        .is_ok();
        // Its drop done (or never coming): no keep after this is quiet.
        crate::memory_object::QUIET_KEEPS.store(0, Ordering::Release);
        if given {
            return Err("memory was given though its mapping was refused");
        }
        let stuck = kernel64::memory::addr::PhysAddr::new(stuck.ok_or("a page could not be had")?);
        if crate::mm::with_frames(|frames| frames.is_free(stuck)) {
            return Err("memory its unit may still reach was freed");
        }
        if crate::memory_object::KEPT_FRAMES.load(Ordering::Acquire) != kept + 1 {
            return Err("memory its unit may still reach was not counted as kept");
        }
        // (The test's own page, which nothing reaches: freed by hand, and
        // no more counted.)
        crate::mm::with_frames(|frames| frames.free(stuck));
        crate::memory_object::KEPT_FRAMES.fetch_sub(1, Ordering::AcqRel);
        if self.dma_pages.load(Ordering::Acquire) != before {
            return Err("a stuck mapping's page was still counted");
        }
        // A client's memory DMA_MAP refused part way, unconfirmed
        // (k221-rest-2's fourth review): not mapped, and its frames
        // never freed when the client lets it go.
        let client = Arc::new(MemoryObject::new(1).ok_or("a page could not be had")?);
        crate::memory_object::QUIET_KEEPS.fetch_add(1, Ordering::AcqRel);
        let lent = client.frames()[0];
        let mapped = dma_map_with(self, Arc::clone(&client), 0, true, |_, _, _, _| Err(crate::iommu::Unmapped::Stuck)).is_ok();
        drop(client);
        crate::memory_object::QUIET_KEEPS.store(0, Ordering::Release);
        if mapped {
            return Err("a client's memory was mapped though its mapping was refused");
        }
        if crate::mm::with_frames(|frames| frames.is_free(lent)) {
            return Err("a client's memory its unit may still reach was freed");
        }
        if crate::memory_object::KEPT_FRAMES.load(Ordering::Acquire) != kept + 1 {
            return Err("a client's memory its unit may still reach was not counted as kept");
        }
        crate::mm::with_frames(|frames| frames.free(lent));
        crate::memory_object::KEPT_FRAMES.fetch_sub(1, Ordering::AcqRel);
        self.held_selftest(address)?;
        Ok(true)
    }

    /// Freed DMA memory's addresses kept out of the window while the
    /// device may remember them (k221-rest-2, `iommu::Held`): back at
    /// once if no driver ever ran while it was mapped; else only at the
    /// second driver end after the free. A driver's run is pretended by
    /// the counts alone - the device is not yet handed out, so nothing
    /// else reads or moves them.
    fn held_selftest(&self, address: kernel64::pci::Address) -> Result<(), &'static str> {
        let at_start = crate::iommu::held_and_free(address).ok_or("its domain went")?;
        let (memory, _) = self.dma(1).map_err(|_| "a page could not be had")?;
        drop(memory);
        if crate::iommu::held_and_free(address) != Some(at_start) {
            return Err("memory no driver could reach was not given back to the window at once");
        }
        // A driver running (bus mastering on) when it is made and freed.
        let (_, ends) = self.sessions.now();
        self.sessions.started();
        let memory = self.dma(1);
        let result = (|| {
            let (memory, _) = memory.map_err(|_| "a page could not be had")?;
            drop(memory);
            let held = crate::iommu::held_and_free(address).ok_or("its domain went")?;
            if held.0 != at_start.0 + 4096 {
                return Err("memory a driver's device could reach was not held out of the window");
            }
            crate::iommu::release_held(address, ends + 1);
            if crate::iommu::held_and_free(address) != Some(held) {
                return Err("held memory went back at the next driver end, before a whole driver had run");
            }
            crate::iommu::release_held(address, ends + 2);
            if crate::iommu::held_and_free(address) != Some(at_start) {
                return Err("held memory did not go back to the window at the second driver end");
            }
            Ok(())
        })();
        self.sessions.unstarted();
        result
    }

    /// Asks for a quarter of the screens' budget nine times, freeing
    /// each before the next: with the budget given back (ScreensGrant)
    /// every ask succeeds and nothing is counted after; without it the
    /// fifth fails. Run once per display controller, before its driver
    /// has anything. How many asks succeeded, or what went wrong.
    pub fn screens_selftest(&self) -> Result<u32, &'static str> {
        const TIMES: u32 = 9;
        for _ in 0..TIMES {
            let (memory, runs) = self.dma_pieces(op::SCREENS_PAGES_MAX / 4).map_err(|_| "an ask was refused: the budget was not given back")?;
            if runs.iter().map(|r| r.1).sum::<u64>() != op::SCREENS_PAGES_MAX / 4 {
                return Err("its runs do not add up to what was asked");
            }
            drop(memory);
        }
        if self.screen_pages.load(Ordering::Acquire) != 0 {
            return Err("pages still counted after every object was freed");
        }
        // A run refused (k221-rest-2): the second, the first mapped - the
        // whole ask fails, the first run is taken back and nothing is
        // counted. (A quarter of the budget is four runs or more.)
        let mut calls = 0;
        let mut first = None;
        let refused = self.dma_pieces_with(op::SCREENS_PAGES_MAX / 4, |address, physical, run| {
            calls += 1;
            if calls > 1 {
                return crate::iommu::Own::Refused;
            }
            first = Some(physical);
            crate::iommu::map_own(address, physical, run)
        });
        if refused.is_ok() {
            return Err("screens were given though a run's mapping was refused");
        }
        if self.screen_pages.load(Ordering::Acquire) != 0 {
            return Err("a refused ask's pages were still counted");
        }
        if let (Bus::Pci(address), Some(physical)) = (self.bus, first) {
            if crate::iommu::translate(address, physical).is_some_and(|to| to.is_some()) {
                return Err("a refused ask's first run was still mapped for it");
            }
        }
        Ok(TIMES)
    }

    /// Contiguous memory for it to DMA to, and where it is - mapped for
    /// it, one to one, in the IOMMU if there is one (K27).
    fn dma(&self, pages: u64) -> Result<(MemoryObject, u64), Error> {
        self.dma_with(pages, |address, physical, pages| {
            let mapped = crate::iommu::map_own(address, physical, pages);
            if matches!(mapped, crate::iommu::Own::Refused | crate::iommu::Own::Stuck) {
                kprintln!("[iommu] {address}: its DMA memory could not be mapped for it - not given");
            }
            mapped
        })
    }

    /// `dma`, mapped by `map` (`iommu::map_own`, a refusal said; the
    /// selftest's refuses, k221-rest-2).
    fn dma_with(&self, pages: u64, map: impl FnOnce(kernel64::pci::Address, u64, u64) -> crate::iommu::Own) -> Result<(MemoryObject, u64), Error> {
        if pages == 0 || pages > op::DMA_PAGES_MAX {
            return Err(Error::InvalidArgument);
        }
        // Registers only (tpmd-1): no memory for a device that does no DMA.
        if let Bus::Fixed { .. } = self.bus {
            return Err(Error::NotFound);
        }
        let before = self.dma_pages.fetch_add(pages, Ordering::AcqRel);
        if before + pages > op::DMA_DEVICE_PAGES_MAX.min(self.dma_limit.load(Ordering::Acquire)) {
            self.dma_pages.fetch_sub(pages, Ordering::AcqRel);
            return Err(Error::InvalidArgument);
        }
        let (mut memory, physical) = MemoryObject::contiguous(pages).ok_or_else(|| {
            self.dma_pages.fetch_sub(pages, Ordering::AcqRel);
            Error::OutOfMemory
        })?;
        // The 32-bit PC (k175-7): a run a device's 32-bit address cannot
        // reach is refused, not handed out (kernel64::i686::dma).
        #[cfg(target_arch = "x86")]
        if !kernel64::i686::dma::reachable(physical, pages) {
            self.dma_pages.fetch_sub(pages, Ordering::AcqRel);
            return Err(Error::OutOfMemory);
        }
        if !self.coherent {
            uncached_for_device(&mut memory, physical, pages);
        }
        // A PCI function's, in its IOMMU domain if it has one (K27,
        // K221). (A device the tree describes is behind no IOMMU here.)
        let function = match self.bus {
            Bus::Pci(address) => Some(address),
            #[allow(unreachable_patterns)] // the PC has no other kind
            _ => None,
        };
        // Taken back as it goes only if mapped (k221-rest-1): a refused
        // `map_own` left nothing of its own in the domain.
        // Kept for taking back only if mapped for real (k221-rest-2: not
        // when nothing translates the device).
        let made = (Arc::clone(&self.sessions), self.sessions.now());
        let own = function.map(|address| (address, map(address, physical, pages)));
        let refused = own.filter(|o| matches!(o.1, crate::iommu::Own::Refused | crate::iommu::Own::Stuck));
        let stuck = own.is_some_and(|o| o.1 == crate::iommu::Own::Stuck);
        let mapped = own.filter(|o| o.1 == crate::iommu::Own::Mapped).map(|o| o.0);
        memory.hold_until_freed(alloc::boxed::Box::new(DmaGrant { budget: Arc::clone(&self.dma_pages), pages, address: mapped, physical, made, stuck }));
        // Refused, the memory is not given (k221-rest-2): the device's
        // addresses `physical..` are then another mapping's - a client's
        // page lent there by DMA_MAP, whose window is in physical
        // memory's addresses - or nothing, and the driver would point
        // the device at them. Freed here, its budget given back by the
        // grant.
        if refused.is_some() {
            drop(memory);
            return Err(Error::OutOfMemory);
        }
        Ok((memory, physical))
    }
}

/// DMA memory for a device that does not see the CPUs' caches (K206):
/// every mapping of it - its driver's, and any other process's it is
/// handed to - is ordinary memory that is not cached (AArch64's memory
/// kind 2, what `WRITE_THROUGH` maps to there), so what the CPU writes
/// reaches memory and what it reads comes from memory, with no syncs.
///
/// Why not syncs around each transfer, as virtio's queues do (K164):
/// a sync works on whole cache lines, and the drivers' structures share
/// lines between what the CPU writes and what the device writes - four
/// 16-byte e1000 descriptors to a 64-byte line, the CPU handing one
/// back while the card writes its neighbour. Writing back that line
/// (`dc civac`, needed for the CPU's half) would put the neighbour's
/// old bytes over the card's. Uncached memory has no lines to write
/// back. It is what Linux's `dma_alloc_coherent` gives a device like
/// this on arm64. Copies through it are slower; no board here needs it
/// yet, and correctness comes first.
///
/// The frames were just zeroed through the kernel's direct map, which
/// is cached: those zeros are written back and the lines forgotten
/// now, or a dirty line could be written back later, over what the
/// device wrote. Nothing of the kernel's writes the memory through the
/// direct map after this (`DMA_SYNC` only cleans and forgets lines).
///
/// Never on the PC: every device there sees the caches.
fn uncached_for_device(memory: &mut MemoryObject, physical: u64, pages: u64) {
    memory.cache = kernel64::paging::Flags::WRITE_THROUGH;
    let page = kernel64::memory::addr::PAGE_SIZE;
    for &frame in memory.frames() {
        let virt = kernel64::memory::addr::phys_to_virt(frame).as_u64();
        crate::arch::dma_sync(virt, page, false);
    }
    if DMA_UNCACHED.fetch_add(1, Ordering::Relaxed) == 0 {
        let how = kernel64::paging::noncoherent_how(kernel64::paging::uncached_possible(), caches_written_back());
        kprintln!("[dma] {pages} pages at {physical:#x} for a device that does not see the caches: {how} (K206)");
    }
}

/// Whether `arch::dma_sync` writes the caches back - not only orders:
/// a RISC-V CPU does with Zicbom only (k206-1). AArch64's always does;
/// the PC never gets here.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
fn caches_written_back() -> bool {
    kernel64::riscv64::cbom::block() != 0
}
#[cfg(not(any(target_arch = "riscv64", target_arch = "riscv32")))]
fn caches_written_back() -> bool {
    true
}


/// DMA memories mapped uncached for devices that do not see the caches
/// (K206); the first is told in the log.
pub static DMA_UNCACHED: AtomicU64 = AtomicU64::new(0);

/// Memory of a program's mapped for its device (K80): the device reaches
/// it, at `at`, while this is alive - a driver's handle, or a copy. The
/// object is held, so its frames stay its own and stay put; and, if the
/// device may write it, counted as a writable mapping, so it cannot be
/// sealed meanwhile. Dropped, the mapping goes, and the device's cached
/// translations with it.
pub struct DmaMapping {
    address: kernel64::pci::Address,
    memory: Arc<MemoryObject>,
    at: u64,
    write: bool,
}

impl Drop for DmaMapping {
    fn drop(&mut self) {
        // Its unit not confirming, the device may still reach the frames:
        // never freed (k221-rest-2's third review).
        if !crate::iommu::unmap(self.address, self.at, self.memory.frames().len() as u64) {
            self.memory.keep_frames();
        }
        if self.write {
            self.memory.writable_unmapped();
        }
    }
}

/// abi::device::DMA_MAP: memory object `handle` mapped for `device`,
/// below 2^`bits` in its addresses; for the device to write too if
/// `write` (the handle held WRITE), else only to read (K221: a client's
/// memory lent read-only, a disk write's data).
fn dma_map(device: &Device, memory: Arc<MemoryObject>, bits: u64, write: bool) -> Result<DmaMapping, Error> {
    dma_map_with(device, memory, bits, write, crate::iommu::map)
}

/// `dma_map`, mapped by `map` (`iommu::map`; the selftest's refuses,
/// k221-rest-2's fourth review).
fn dma_map_with(
    device: &Device,
    memory: Arc<MemoryObject>,
    bits: u64,
    write: bool,
    map: impl FnOnce(kernel64::pci::Address, &[kernel64::memory::addr::PhysAddr], u64, bool) -> Result<u64, crate::iommu::Unmapped>,
) -> Result<DmaMapping, Error> {
    let limit = match bits {
        0 | 64 => u64::MAX,
        // A device that cannot reach a page's worth of addresses is none.
        13..=63 => 1 << bits,
        _ => return Err(Error::InvalidArgument),
    };
    // Plain memory: a pager's pages come and go, a device's are not the
    // program's, and a sealed object is written by nobody.
    if memory.pager().is_some() || !memory.owned() || memory.frames().is_empty() {
        return Err(Error::InvalidArgument);
    }
    let address = match device.bus {
        Bus::Pci(address) => address,
        #[allow(unreachable_patterns)] // the PC has no other kind
        _ => return Err(Error::NotFound),
    };
    // A device that does not see the caches (k206-1): the program's
    // memory is mapped cached in the program, and the kernel cannot
    // make that mapping uncached as `uncached_for_device` does for DMA
    // memory it hands out. Answered as for no IOMMU, which every driver
    // already takes as "use the device's DMA memory" (or copy) - so a
    // driver that forgot to ask `COHERENT` first is still right.
    if !device.coherent {
        return Err(Error::NotFound);
    }
    if write && !memory.writable_mapped() {
        return Err(Error::AccessDenied); // sealed
    }
    let at = map(address, memory.frames(), limit, write);
    match at {
        Ok(at) => Ok(DmaMapping { address, memory, at, write }),
        Err(unmapped) => {
            // Refused part way, its unit not confirming that it forgot
            // what was mapped (k221-rest-2's fourth review): the device
            // may still reach some of the client's frames - never freed.
            if unmapped == crate::iommu::Unmapped::Stuck {
                memory.keep_frames();
            }
            if write {
                memory.writable_unmapped();
            }
            // No IOMMU (or no room in the device's addresses).
            Err(Error::NotFound)
        }
    }
}

impl Device {
}

/// A window on a PCI function's configuration space (abi::device::
/// CONFIG_WINDOW, prt-2, K14): its holder may read the function's space,
/// as a device handle's may, and write `[start, end)` of it - nothing
/// else. Made by whoever holds the device (init), for power, whose AML
/// sets interrupt links by writing a chipset's own registers. The range
/// was checked once, when it was made (kernel64::pci::window_allowed):
/// past the header, clear of the capabilities the kernel keeps.
pub struct ConfigWindow {
    address: kernel64::pci::Address,
    start: u16,
    end: u16,
}

/// call::DEVICE on a configuration window.
fn window_call(process: &crate::process::Process, window: &ConfigWindow, which: u64, argument: u64) -> Result<u64, Error> {
    match which {
        op::CONFIG_READ => crate::devices::config_read(window.address, argument & 0xFFFF, argument >> 16),
        op::CONFIG_WRITE => {
            let (offset, width, value) = op::config_write_of(argument).ok_or(Error::InvalidArgument)?;
            if offset < window.start || u32::from(offset) + u32::from(width) > u32::from(window.end) {
                return Err(Error::AccessDenied);
            }
            crate::devices::config_write(window.address, offset, width, value)?;
            // Said every time: AML writes configuration space only to
            // set a link (_SRS), a handful of times a boot - and a write
            // to a chipset's register is worth finding in the log.
            kprintln!("[device] {}: configuration +{offset:#x} = {value:#x} ({width} bytes), by {} ({})", window.address, process.name, process.pid);
            Ok(0)
        }
        // The window gives nothing else of the device.
        _ => Err(Error::WrongType),
    }
}

/// abi::device::CONFINED (ddk-1): whether an IOMMU confines `device`
/// now - its DMA (a translating unit claims it, and it has a domain),
/// and the machine's interrupt messages (remapped, as the hardware
/// confirmed: VT-d's only, the PC's only). A device not on PCI has no
/// requester ID for a unit to know it by: 0.
///
/// Only a device alone in its IOMMU group counts (ddk-1's first review;
/// ddk-2: kernel64::acs::alone, the rules in docs/design/ddk.md,
/// "Isolation behind bridges"): on the root bus with one function, or
/// behind PCI Express ports whose ACS keeps its writes from reaching a
/// neighbour peer to peer without the unit seeing them, no bridge to
/// conventional PCI (whose devices share one requester ID) on the way,
/// and no other function of its device without ACS between them. One
/// the unit translates but not alone: why, and which function is at
/// fault, in the bits above (abi::device::confined_not_alone), so
/// `drivers` can say it; bits 0-1 stay 0.
fn confined(device: &Device) -> u64 {
    let Bus::Pci(address) = device.bus else { return 0 };
    if !crate::iommu::confines(address) {
        return 0;
    }
    if let Err(not) = crate::devices::alone(address) {
        return op::confined_not_alone(not.why as u64, not.at.requester());
    }
    #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))] // (only the PC adds the interrupts bit)
    let mut bits = op::CONFINED_DMA;
    #[cfg(target_arch = "x86_64")]
    if crate::iommu::remapping_confirmed() {
        bits |= op::CONFINED_INTERRUPTS;
    }
    bits
}

/// Serialises a claim of a function (its check beside packaged
/// devices, then `Device::claimed` set) with DMA_LIMIT's lowering
/// (ddk-2, code round 2's B1).
static CLAIMS: kernel64::sync::SpinLock<()> = kernel64::sync::SpinLock::new(());

/// call::DEVICE.
pub fn call(handle: u64, which: u64, argument: u64, out: u64) -> Result<u64, Error> {
    let process = crate::process::current().ok_or(Error::InvalidHandle)?;
    // The handle table's lock is let go of before any call below takes
    // it again (a platform grant inserts the new handle): held through
    // the match, it would wait on itself.
    let target = {
        let handles = process.handles.lock();
        match handles.get(handle, Rights(0))? {
            Object::Device(device) => Ok(Arc::clone(device)),
            Object::ConfigWindow(window) => Err(Some(Arc::clone(window))),
            // The platform handle (platform-dev-1): PLATFORM alone.
            Object::Platform => Err(None),
            _ => return Err(Error::WrongType),
        }
    };
    let device = match target {
        Ok(device) => device,
        Err(Some(window)) => return window_call(&process, &window, which, argument),
        Err(None) => return crate::platform_devices::call(&process, which, argument, out),
    };
    if process.handles.lock().room() == 0
        && matches!(which, op::BAR | op::INTERRUPT | op::DMA | op::BUS_MASTER | op::DMA_MAP | op::DMA_PIECES | op::CONFIG_WINDOW | op::OPREGION)
    {
        return Err(Error::TooManyHandles);
    }
    // The two ops that reach past the device's own registers - which
    // line its pin is wired to (a GSI named there is shared with that
    // line's devices), and a writable window on its configuration space
    // - need the handle's WRITE right (ddk-1). init's own handles have
    // it, and usb's (`grant usb$n.device write`: EHCI's hand-off from the
    // firmware writes through a window); every other driver's is granted
    // with no rights (`grant NAME.device none`), hid's and i2chid's
    // copies are made without it, and a packaged driver's copy, through
    // the packaged drivers' manager, never has it.
    if matches!(which, op::ROUTE | op::CONFIG_WINDOW) && !process.handles.lock().rights(handle)?.contains(Rights(abi::rights::WRITE)) {
        return Err(Error::AccessDenied);
    }
    // Lowering the device's DMA budget needs DUPLICATE (ddk-1, the design's
    // fourth review): the packaged drivers' manager's copy has it, its
    // driver's copy not - else a driver could lower it to nothing, and the
    // next declaration's driver could never be given its memory.
    if which == op::DMA_LIMIT && !process.handles.lock().rights(handle)?.contains(Rights(abi::rights::DUPLICATE)) {
        return Err(Error::AccessDenied);
    }
    // A packaged driver's device (its DMA budget lowered by `drivers`,
    // DMA_LIMIT) is asked again whether it is alone before its DMA may
    // start (ddk-2, the design's review S2): a reset the kernel did not
    // make (ACPI's, in power) or one raced with (S1) may have cleared
    // ACS since `drivers` asked CONFINED. At BUS_MASTER only - once a
    // start: `alone` reads a few hundred registers behind a switch, too
    // many for every DMA_MAP (the code review's S-3).
    if which == op::BUS_MASTER && device.packaged() {
        if let Bus::Pci(address) = device.bus {
            if let Err(not) = crate::devices::alone(address) {
                kprintln!("[device] {address}: bus mastering refused - not alone in its IOMMU group now: {} ({})", not.why.words(), not.at);
                return Err(Error::AccessDenied);
            }
        }
    }
    // And the other way (the code review's B-1): no program takes a
    // function beside a packaged driver's device - its registers,
    // interrupt, DMA memory, bus mastering, a configuration window, its
    // OpRegion, memory mapped for it (DMA_MAP: the final review's B-1 -
    // its domain would map it, and the packaged device can send with its
    // requester ID) - but that driver itself: the packaged device's firmware,
    // which its driver may load, could reach it inside the device or
    // send with its requester ID. The check and the claim are one step
    // under CLAIMS, as DMA_LIMIT's lowering is (code round 2's B1): a
    // sibling claimed before the limit is lowered is seen by the
    // CONFINED `drivers` asks after lowering it; one claimed after sees
    // the device packaged.
    // A function claimed already is not asked again (the final review's
    // S-1): a claim made before a neighbour became packaged keeps that
    // neighbour from ever being alone - `drivers`' CONFINED after the
    // limit, and at every start, refuse its driver - so refusing the
    // claimant's later asks would only leave its own driver dead.
    if matches!(which, op::BAR | op::INTERRUPT | op::DMA | op::DMA_PIECES | op::DMA_MAP | op::BUS_MASTER | op::CONFIG_WINDOW | op::OPREGION) {
        if let Bus::Pci(address) = device.bus {
            let _claims = CLAIMS.lock();
            if device.claimed() {
                // Claimed before: nothing to check.
            } else if let Some(packaged) = crate::devices::packaged_beside(address, process.pid) {
                kprintln!("[device] {address}: refused to {} ({}) - {packaged}, beside it, is a packaged driver's device", process.name, process.pid);
                return Err(Error::AccessDenied);
            }
            device.claimed.store(true, Ordering::Release);
        }
    }
    let insert = |object: Object| process.handles.lock().insert(object, Rights::ALL);
    // Its driver is who asks for its registers or its interrupt: init,
    // which hands it out and keeps its DMA memory, asks for neither.
    if matches!(which, op::BAR | op::INTERRUPT) {
        *device.driver.lock() = Some((process.pid, process.name.clone()));
    }
    match which {
        op::CONFIG_READ => config_read(&device, argument),
        op::BAR => {
            let (object, bar) = bar(&device, argument)?;
            crate::process::copy_to_user(out, &bar.to_bytes())?;
            insert(object)
        }
        op::INTERRUPT => {
            // The kind, and which of its entries (K79).
            let (kind, index) = (argument & 0xFFFF, (argument >> 16) as u16);
            if argument >> 32 != 0 {
                return Err(Error::InvalidArgument);
            }
            let line = device.interrupt(kind, index, || new_interrupt(&device, kind, index))?;
            // A holder of its own (irq-share-1): a wired line may be
            // shared with other devices' drivers; full at irqshare::SHARERS.
            insert(Object::Interrupt(line.hold().ok_or(Error::OutOfMemory)?))
        }
        op::DMA => {
            crate::process::check_writable(out, 8)?;
            let (memory, physical) = device.dma(argument)?;
            crate::process::copy_to_user(out, &physical.to_ne_bytes())?;
            insert(Object::Memory(Arc::new(memory)))
        }
        op::DMA_PIECES => {
            // How many runs, then each run's address and pages.
            let room = 8 * (1 + 2 * op::PIECES_MAX) as u64;
            crate::process::check_writable(out, room)?;
            let (memory, runs) = device.dma_pieces(argument)?;
            let mut words: Vec<u8> = Vec::new();
            words.try_reserve_exact(room as usize).map_err(|_| Error::OutOfMemory)?;
            words.extend_from_slice(&(runs.len() as u64).to_ne_bytes());
            for (physical, pages) in runs {
                words.extend_from_slice(&physical.to_ne_bytes());
                words.extend_from_slice(&pages.to_ne_bytes());
            }
            crate::process::copy_to_user(out, &words)?;
            insert(Object::Memory(Arc::new(memory)))
        }
        op::BUS_MASTER => insert(Object::BusMaster(bus_master(&device)?)),
        op::DMA_MAP => {
            let bits = crate::process::copy_from_user(out, 8)?;
            let bits = u64::from_ne_bytes(bits[..8].try_into().map_err(|_| Error::BadAddress)?);
            let write = process.handles.lock().rights(argument)?.contains(Rights(abi::rights::WRITE));
            let memory = match process.handles.lock().get(argument, Rights(abi::rights::READ))? {
                Object::Memory(memory) => Arc::clone(memory),
                _ => return Err(Error::WrongType),
            };
            let mapping = dma_map(&device, memory, bits, write)?;
            // Bit 0 of the (page-aligned) address: the device may only
            // read - the driver must not hand it memory to fill.
            crate::process::copy_to_user(out, &(mapping.at | u64::from(!write)).to_ne_bytes())?;
            insert(Object::DmaMapping(Arc::new(mapping)))
        }
        op::COHERENT => Ok(u64::from(device.coherent)),
        op::CONFINED => Ok(confined(&device)),
        // Lowers the device's DMA budget to `argument` pages, never raises
        // it (ddk-1; DUPLICATE checked above).
        op::DMA_LIMIT => {
            let _claims = CLAIMS.lock();
            device.dma_limit.fetch_min(argument, Ordering::AcqRel);
            Ok(0)
        }
        op::POWER => match device.bus {
            Bus::Pci(_) => crate::devices::set_power(&device, argument),
            // A place in memory has no power states the kernel knows.
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
            Bus::Mmio { .. } => Err(Error::NotFound),
            Bus::Fixed { .. } => Err(Error::NotFound),
            #[cfg(target_arch = "s390x")]
            Bus::Subchannel { .. } | Bus::Console => Err(Error::NotFound),
            #[cfg(target_arch = "powerpc64")]
            Bus::Console => Err(Error::NotFound),
        },
        op::PIN_AT_ROOT => crate::devices::pin_at_root(&device, argument),
        op::PCI_PATH => crate::devices::pci_path(&device),
        op::CONFIG_WINDOW => {
            let Bus::Pci(address) = device.bus else { return Err(Error::InvalidArgument) };
            let (start, end) = op::window_of(argument).ok_or(Error::InvalidArgument)?;
            // Empty, or past the 256 bytes every function has: malformed.
            // Below 0x40 or over a kept capability: not allowed (below).
            if end > 0x100 || u32::from(start) >= end {
                return Err(Error::InvalidArgument);
            }
            let end = end as u16;
            if !crate::devices::config_window_allowed(address, start, end) {
                return Err(Error::AccessDenied);
            }
            kprintln!("[device] {address}: configuration window {start:#x}-{:#x} made, by {} ({})", end - 1, process.name, process.pid);
            insert(Object::ConfigWindow(Arc::new(ConfigWindow { address, start, end })))
        }
        // A device's own handle writes no configuration space: only a
        // window does.
        op::CONFIG_WRITE => Err(Error::AccessDenied),
        // Intel's built-in graphics' OpRegion (k217-kms-1): the firmware's
        // memory its driver reads the VBT from - given with the device,
        // as its BARs are, and nothing else of the firmware's.
        op::OPREGION => match device.bus {
            Bus::Pci(_) => insert(crate::devices::opregion(&device)?),
            // Every CPU Bus::Mmio is built for (K175: ARMv7 and RV32 have
            // it too, which k217-kms-1's arm left out).
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
            Bus::Mmio { .. } => Err(Error::NotFound),
            Bus::Fixed { .. } => Err(Error::NotFound),
        },
        // Only a platform handle asks for platform devices: a device's
        // own handle never does (platform-dev-1).
        op::PLATFORM => Err(Error::AccessDenied),
        op::ROUTE => match device.bus {
            Bus::Pci(_) => device.set_route(argument).map(|()| 0),
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
            Bus::Mmio { .. } => Err(Error::InvalidArgument),
            Bus::Fixed { .. } => Err(Error::InvalidArgument),
            #[cfg(target_arch = "s390x")]
            Bus::Subchannel { .. } | Bus::Console => Err(Error::InvalidArgument),
            #[cfg(target_arch = "powerpc64")]
            Bus::Console => Err(Error::InvalidArgument),
        },
        #[cfg(target_arch = "s390x")]
        op::CHANNEL_START | op::CHANNEL_STATUS | op::CHANNEL_NOTIFY => channel_call(&process, &device, which, argument, out),
        #[cfg(any(target_arch = "s390x", target_arch = "powerpc64"))]
        op::CONSOLE_READ => {
            let Bus::Console = device.bus else { return Err(Error::InvalidArgument) };
            let mut bytes = [0u8; 256];
            let room = (argument as usize).min(bytes.len());
            crate::process::check_writable(out, room as u64)?;
            #[cfg(target_arch = "s390x")]
            let taken = crate::arch::sclp::read(&mut bytes[..room]);
            #[cfg(target_arch = "powerpc64")]
            let taken = crate::arch::vty::read(&mut bytes[..room]);
            crate::process::copy_to_user(out, &bytes[..taken])?;
            Ok(taken as u64)
        }
        _ => Err(Error::InvalidArgument),
    }
}

/// abi::device's CHANNEL_ calls, on a subchannel's handle (k172-3).
#[cfg(target_arch = "s390x")]
fn channel_call(process: &crate::process::Process, device: &Device, which: u64, argument: u64, out: u64) -> Result<u64, Error> {
    let Bus::Subchannel { id } = device.bus else { return Err(Error::InvalidArgument) };
    match which {
        op::CHANNEL_START => {
            let (memory, rights) = {
                let handles = process.handles.lock();
                let rights = handles.rights(argument)?;
                match handles.get(argument, Rights(0))? {
                    Object::Memory(memory) => (Arc::clone(memory), rights),
                    _ => return Err(Error::WrongType),
                }
            };
            crate::arch::css::channel_start(id, memory, rights, out)
        }
        op::CHANNEL_STATUS => crate::arch::css::channel_status(id),
        _ => crate::arch::css::channel_notify(id, argument),
    }
}

fn config_read(device: &Device, argument: u64) -> Result<u64, Error> {
    match device.bus {
        Bus::Pci(address) => crate::devices::config_read(address, argument & 0xFFFF, argument >> 16),
        // A place in memory has no configuration space: its registers are all.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
        Bus::Mmio { .. } => Err(Error::InvalidArgument),
        Bus::Fixed { .. } => Err(Error::InvalidArgument),
        #[cfg(target_arch = "s390x")]
        Bus::Subchannel { .. } | Bus::Console => Err(Error::InvalidArgument),
        #[cfg(target_arch = "powerpc64")]
        Bus::Console => Err(Error::InvalidArgument),
    }
}

fn bar(device: &Device, n: u64) -> Result<(Object, Bar), Error> {
    match device.bus {
        Bus::Pci(_) => crate::devices::bar(device, n),
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
        Bus::Mmio { .. } => crate::mmio_devices::bar(device, n),
        // Its registers, uncached: BAR 0 only.
        Bus::Fixed { start, size, .. } if n == 0 => {
            let registers = MemoryObject::device(start, size, kernel64::paging::Flags::NO_CACHE | kernel64::paging::Flags::WRITE_THROUGH);
            Ok((Object::Memory(Arc::new(registers)), Bar { base: start, size, io: false }))
        }
        Bus::Fixed { .. } => Err(Error::InvalidArgument),
        // No registers: its driver's commands go through the handle.
        #[cfg(target_arch = "s390x")]
        Bus::Subchannel { .. } | Bus::Console => Err(Error::NotFound),
        #[cfg(target_arch = "powerpc64")]
        Bus::Console => Err(Error::NotFound),
    }
}

fn new_interrupt(device: &Device, kind: u64, index: u16) -> Result<&'static InterruptLine, Error> {
    match device.bus {
        Bus::Pci(_) => crate::devices::interrupt(device, kind, index),
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
        Bus::Mmio { .. } => crate::mmio_devices::interrupt(device, kind, index),
        // A platform device's line; none for the TPM, whose driver
        // polls (tpm2::tis).
        Bus::Fixed { .. } => crate::platform_devices::interrupt(device, kind, index),
        #[cfg(target_arch = "s390x")]
        Bus::Subchannel { id } => crate::arch::css::line(id, kind, index),
        #[cfg(target_arch = "s390x")]
        Bus::Console if kind == op::WIRED && index == 0 => crate::arch::sclp::line().ok_or(Error::NotFound),
        #[cfg(target_arch = "powerpc64")]
        Bus::Console if kind == op::WIRED && index == 0 => crate::arch::vty::line().ok_or(Error::NotFound),
        #[cfg(target_arch = "powerpc64")]
        Bus::Console => Err(Error::InvalidArgument),
        #[cfg(target_arch = "s390x")]
        Bus::Console => Err(Error::InvalidArgument),
    }
}
