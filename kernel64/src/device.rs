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
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use abi::device::{self as op, Bar};
use abi::Error;
use kernel64::cap::Rights;

use crate::interrupts::InterruptLine;
use crate::ipc::Object;
use crate::memory_object::MemoryObject;
use kernel64::sync::SpinLock;

/// Where a device is.
#[derive(Debug, Clone, Copy)]
pub enum Bus {
    /// A PCI function (on AArch64 too, K167).
    Pci(kernel64::pci::Address),
    /// A place in memory the device tree describes: its registers, and
    /// the interrupt the tree names for it, if any.
    #[cfg(target_arch = "aarch64")]
    Mmio { start: u64, size: u64, interrupt: Option<u32>, edge: bool },
}

/// One device, as handed out.
pub struct Device {
    pub bus: Bus,
    /// Its interrupt, once asked for: the kind, and the line. For good -
    /// a restarted driver is given the same one again.
    interrupt: SpinLock<Option<(u64, &'static InterruptLine)>>,
    /// DMA pages given for it so far, at most op::DMA_PAGES_MAX.
    dma_pages: AtomicU64,
    /// Whether its decoding is on (PCI).
    decoding: AtomicBool,
    /// Whether its DMA sees the CPUs' caches (K164): if not, its driver
    /// calls DMA_SYNC around each transfer.
    coherent: bool,
    /// The bus-master object its driver holds, if one is alive (K77):
    /// bus mastering is on exactly while one is.
    master: SpinLock<Weak<BusMaster>>,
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
        }
    }
}

/// The device's bus-master object: the one alive, or a new one, with
/// bus mastering switched on.
fn bus_master(device: &Arc<Device>) -> Arc<BusMaster> {
    let mut held = device.master.lock();
    if let Some(alive) = held.upgrade() {
        return alive;
    }
    let made = Arc::new(BusMaster { device: Arc::clone(device) });
    *held = Arc::downgrade(&made);
    switch_bus_master(device, true);
    made
}

fn switch_bus_master(device: &Device, on: bool) {
    match device.bus {
        Bus::Pci(address) => crate::devices::bus_master(address, on),
        // A virtio place in memory has no such switch: its DMA is the
        // driver's queues, which the next driver resets.
        #[cfg(target_arch = "aarch64")]
        Bus::Mmio { .. } => {}
    }
}

impl Device {
    pub fn new(bus: Bus, coherent: bool) -> Device {
        Device {
            bus,
            coherent,
            interrupt: SpinLock::new(None),
            dma_pages: AtomicU64::new(0),
            decoding: AtomicBool::new(false),
            master: SpinLock::new(Weak::new()),
        }
    }

    /// The kind of interrupt it was given, if any.
    pub fn interrupt_kind(&self) -> Option<u64> {
        self.interrupt.lock().map(|(kind, _)| kind)
    }

    /// Turns its decoding on, the first time (PCI).
    pub fn decode(&self, set_up: impl FnOnce()) {
        if !self.decoding.swap(true, Ordering::AcqRel) {
            set_up();
        }
    }

    /// The device's interrupt of `kind`: the one it has, or a new one
    /// from `make` if it has none yet.
    fn interrupt(&self, kind: u64, make: impl FnOnce() -> Result<&'static InterruptLine, Error>) -> Result<&'static InterruptLine, Error> {
        let mut given = self.interrupt.lock();
        match *given {
            Some((had, line)) if had == kind => Ok(line),
            // It has one interrupt, for good, of another kind: none of
            // this one. NotFound, as for a device without it - so that
            // a restarted driver trying its kinds in order (MSI-X, then
            // MSI) comes to the one it had (TheTaaJ entry 171, bug 2).
            Some(_) => Err(Error::NotFound),
            None => {
                let line = make()?;
                *given = Some((kind, line));
                Ok(line)
            }
        }
    }

    /// Contiguous memory for it to DMA to, and where it is.
    fn dma(&self, pages: u64) -> Result<(MemoryObject, u64), Error> {
        if pages == 0 || pages > op::DMA_PAGES_MAX {
            return Err(Error::InvalidArgument);
        }
        let before = self.dma_pages.fetch_add(pages, Ordering::AcqRel);
        if before + pages > op::DMA_PAGES_MAX {
            self.dma_pages.fetch_sub(pages, Ordering::AcqRel);
            return Err(Error::InvalidArgument);
        }
        MemoryObject::contiguous(pages).ok_or_else(|| {
            self.dma_pages.fetch_sub(pages, Ordering::AcqRel);
            Error::OutOfMemory
        })
    }
}

/// call::DEVICE.
pub fn call(handle: u64, which: u64, argument: u64, out: u64) -> Result<u64, Error> {
    let process = crate::process::current().ok_or(Error::InvalidHandle)?;
    let device = match process.handles.lock().get(handle, Rights(0))? {
        Object::Device(device) => Arc::clone(device),
        _ => return Err(Error::WrongType),
    };
    if process.handles.lock().room() == 0 && matches!(which, op::BAR | op::INTERRUPT | op::DMA | op::BUS_MASTER) {
        return Err(Error::TooManyHandles);
    }
    let insert = |object: Object| process.handles.lock().insert(object, Rights::ALL);
    match which {
        op::CONFIG_READ => config_read(&device, argument),
        op::BAR => {
            let (object, bar) = bar(&device, argument)?;
            crate::process::copy_to_user(out, &bar.to_bytes())?;
            insert(object)
        }
        op::INTERRUPT => {
            let line = device.interrupt(argument, || new_interrupt(&device, argument))?;
            insert(Object::Interrupt(line))
        }
        op::DMA => {
            crate::process::check_writable(out, 8)?;
            let (memory, physical) = device.dma(argument)?;
            crate::process::copy_to_user(out, &physical.to_le_bytes())?;
            insert(Object::Memory(Arc::new(memory)))
        }
        op::BUS_MASTER => insert(Object::BusMaster(bus_master(&device))),
        op::COHERENT => Ok(u64::from(device.coherent)),
        _ => Err(Error::InvalidArgument),
    }
}

fn config_read(device: &Device, argument: u64) -> Result<u64, Error> {
    match device.bus {
        Bus::Pci(address) => crate::devices::config_read(address, argument & 0xFFFF, argument >> 16),
        // A place in memory has no configuration space: its registers are all.
        #[cfg(target_arch = "aarch64")]
        Bus::Mmio { .. } => Err(Error::InvalidArgument),
    }
}

fn bar(device: &Device, n: u64) -> Result<(Object, Bar), Error> {
    match device.bus {
        Bus::Pci(_) => crate::devices::bar(device, n),
        #[cfg(target_arch = "aarch64")]
        Bus::Mmio { .. } => crate::mmio_devices::bar(device, n),
    }
}

fn new_interrupt(device: &Device, kind: u64) -> Result<&'static InterruptLine, Error> {
    match device.bus {
        Bus::Pci(_) => crate::devices::interrupt(device, kind),
        #[cfg(target_arch = "aarch64")]
        Bus::Mmio { .. } => crate::mmio_devices::interrupt(device, kind),
    }
}
