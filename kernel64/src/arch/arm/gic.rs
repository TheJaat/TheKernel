//! The interrupt controller on ARMv7-A (K175, k175-armv7-1): a GICv2,
//! the Cortex-A15's (QEMU's `virt` gives the A15 one). Its registers
//! are memory: the distributor, shared by all CPUs, and the CPU
//! interface, at one address at which each CPU sees its own. What they
//! mean is `kernel64::gic`'s, as for AArch64's driver (whose version 3
//! needs AArch64's system registers, so it is not shared by path).
//!
//! Set up as AArch64's: every interrupt off but those asked for, all at
//! one priority, all as IRQ (group 0 here: no security extension, so
//! everything is the one group), devices' sent to the boot CPU.

use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, Ordering};

use kernel64::devicetree::InterruptController;
use kernel64::gic::{self, cpu_interface, distributor, Kind};

use crate::mm;

static DISTRIBUTOR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static INTERFACE: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static LINES: AtomicU32 = AtomicU32::new(0);
/// The boot CPU's bit in TARGETS bytes and software interrupts' lists.
static TARGET: AtomicU8 = AtomicU8::new(0);

/// # Safety
/// `base + at` must be a register of the mapped controller.
unsafe fn read(base: *mut u8, at: usize) -> u32 {
    // SAFETY: the caller's promise; volatile, as for every device.
    unsafe { (base.add(at) as *const u32).read_volatile() }
}

/// # Safety
/// As `read`.
unsafe fn write(base: *mut u8, at: usize, value: u32) {
    // SAFETY: the caller's promise.
    unsafe { (base.add(at) as *mut u32).write_volatile(value) }
}

pub fn lines() -> u32 {
    LINES.load(Ordering::Relaxed)
}

/// Whether `id` is a shared interrupt this controller has.
pub fn has_shared(id: u32) -> bool {
    gic::kind(id) == Kind::Shared && id < lines()
}

/// Maps and sets up the controller the tree describes: None for one
/// that is not version 2.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init(found: &InterruptController) -> Option<u32> {
    if found.version != 2 {
        kprintln!("[irq] the tree's GIC is version {}: this kernel drives version 2 on ARMv7", found.version);
        return None;
    }
    let dist = mm::map_mmio(found.distributor.start, found.distributor.size.max(0x1000)) as *mut u8;
    let interface = mm::map_mmio(found.per_cpu.start, found.per_cpu.size.max(0x2000)) as *mut u8;
    DISTRIBUTOR.store(dist, Ordering::Relaxed);
    INTERFACE.store(interface, Ordering::Relaxed);
    // SAFETY: both mapped just now, as device memory.
    unsafe {
        write(dist, distributor::CONTROL, 0);
        let lines = gic::lines(read(dist, distributor::TYPE));
        LINES.store(lines, Ordering::Relaxed);
        // Every shared interrupt off, pending cleared, one priority,
        // level-triggered until a driver's says otherwise, to this CPU.
        for id in (32..lines).step_by(32) {
            write(dist, distributor::CLEAR_ENABLE + id as usize / 8, u32::MAX);
        }
        for id in (32..lines).step_by(4) {
            write(dist, distributor::PRIORITY + id as usize, u32::from_ne_bytes([gic::PRIORITY; 4]));
        }
        // This CPU's bit: TARGETS of an interrupt private to it reads as
        // its own (any of the first 32 - SGI 0's byte).
        let target = (read(dist, distributor::TARGETS) & 0xFF) as u8;
        TARGET.store(if target == 0 { 1 } else { target }, Ordering::Relaxed);
        for id in (32..lines).step_by(4) {
            write(dist, distributor::TARGETS + id as usize, u32::from_ne_bytes([TARGET.load(Ordering::Relaxed); 4]));
        }
        write(dist, distributor::CONTROL, distributor::ENABLE);
        init_here();
        Some(lines)
    }
}

/// This CPU's side: its private interrupts off but SGIs, at the one
/// priority; every priority let through; the interface on.
///
/// # Safety
/// After `init`, on this CPU, interrupts masked.
pub unsafe fn init_here() {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let interface = INTERFACE.load(Ordering::Relaxed);
    // SAFETY: mapped by `init`; this CPU's banked registers.
    unsafe {
        write(dist, distributor::CLEAR_ENABLE, 0xFFFF_0000);
        write(dist, distributor::SET_ENABLE, 0x0000_FFFF);
        for id in (0..32).step_by(4) {
            write(dist, distributor::PRIORITY + id, u32::from_ne_bytes([gic::PRIORITY; 4]));
        }
        write(interface, cpu_interface::PRIORITY_MASK, gic::ANY_PRIORITY);
        write(interface, cpu_interface::CONTROL, cpu_interface::ENABLE);
    }
}

/// Interrupt `id` on (or off).
pub fn enable(id: u32) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let (at, bit) = gic::bit(distributor::SET_ENABLE, id);
    // SAFETY: the distributor's enable register for `id`.
    unsafe { write(dist, at, bit) };
}

pub fn disable(id: u32) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let (at, bit) = gic::bit(distributor::CLEAR_ENABLE, id);
    // SAFETY: as `enable`.
    unsafe { write(dist, at, bit) };
}

/// A shared interrupt signalled by an edge (else a level): its two
/// configuration bits.
pub fn set_edge(id: u32, edge: bool) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let (at, bit) = gic::trigger(id);
    // SAFETY: the distributor's configuration register for `id`, read
    // and written with the interrupt off.
    unsafe {
        let value = read(dist, at);
        write(dist, at, if edge { value | bit } else { value & !bit });
    }
}

/// The next interrupt this CPU is to take, acknowledged: None when
/// there is none (a spurious id).
pub fn acknowledge() -> Option<u32> {
    let interface = INTERFACE.load(Ordering::Relaxed);
    // SAFETY: the CPU interface's acknowledge register.
    let value = unsafe { read(interface, cpu_interface::ACKNOWLEDGE) };
    gic::acknowledged(value, 2).map(|_| value)
}

/// The end of the interrupt acknowledged as `raw` (the whole register,
/// the source CPU of an SGI included).
pub fn end(raw: u32) {
    let interface = INTERFACE.load(Ordering::Relaxed);
    // SAFETY: the CPU interface's end register.
    unsafe { write(interface, cpu_interface::END, raw) };
}

/// Software interrupt `id` to this CPU (one CPU so far): the scheduler's
/// poke to itself.
pub fn send_software(id: u32) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    if dist.is_null() {
        return;
    }
    // SAFETY: the distributor's software interrupt register.
    unsafe { write(dist, distributor::SOFTWARE, gic::software_v2(TARGET.load(Ordering::Relaxed), id)) };
}
