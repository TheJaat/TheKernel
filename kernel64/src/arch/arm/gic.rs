//! The interrupt controller on ARMv7-A (K175, k175-armv7-1): a GICv2,
//! the Cortex-A15's (QEMU's `virt` gives the A15 one). Its registers
//! are memory: the distributor, shared by all CPUs, and the CPU
//! interface, at one address at which each CPU sees its own. What they
//! mean is `kernel64::gic`'s, as for AArch64's driver (whose version 3
//! needs AArch64's system registers, so it is not shared by path).
//!
//! Set up as AArch64's: every interrupt off but those asked for, all at
//! one priority, all as IRQ (group 0 here: no security extension, so
//! everything is the one group), devices' sent to the boot CPU. Each
//! CPU sets up its own side (`init_here`, k175-armv7-2) and notes its
//! bit for software interrupts, which name CPUs by those bits.

use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, Ordering};

use kernel64::smp::{CpuSet, MAX_CPUS};

use kernel64::devicetree::InterruptController;
use kernel64::gic::{self, cpu_interface, distributor, Kind};

use crate::mm;

static DISTRIBUTOR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static INTERFACE: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static LINES: AtomicU32 = AtomicU32::new(0);
/// Each CPU's bit in TARGETS bytes and software interrupts' lists, by
/// the kernel's number for it: what its banked GICD_ITARGETSR0 reads.
static TARGETS: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];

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
        init_here(super::cpu());
        let target = TARGETS[super::cpu()].load(Ordering::Relaxed);
        for id in (32..lines).step_by(4) {
            write(dist, distributor::TARGETS + id as usize, u32::from_ne_bytes([target; 4]));
        }
        write(dist, distributor::CONTROL, distributor::ENABLE);
        Some(lines)
    }
}

/// This CPU's side: its bit noted (TARGETS of an interrupt private to
/// it reads as its own - SGI 0's byte); its private interrupts off but
/// SGIs, at the one priority; every priority let through; the interface
/// on.
///
/// # Safety
/// After `init` maps the controller (the boot CPU's own call is from
/// `init`), on CPU `cpu`, interrupts masked.
pub unsafe fn init_here(cpu: usize) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let interface = INTERFACE.load(Ordering::Relaxed);
    // SAFETY: mapped by `init`; this CPU's banked registers.
    unsafe {
        let target = (read(dist, distributor::TARGETS) & 0xFF) as u8;
        // A uniprocessor GIC may read 0: then the one CPU is bit 0.
        TARGETS[cpu].store(if target == 0 { 1 } else { target }, Ordering::Relaxed);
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

/// Software interrupt `id` to the started CPUs in `cpus` (by the
/// kernel's numbers): the scheduler's poke, or the word to stop.
pub fn send_software(cpus: &CpuSet, id: u32) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let started = super::smp::started();
    let targets: [u8; MAX_CPUS] = core::array::from_fn(|cpu| if cpu < started { TARGETS[cpu].load(Ordering::Relaxed) } else { 0 });
    let list = kernel64::armv7::smp::target_list(&targets, cpus);
    if dist.is_null() || list == 0 {
        return;
    }
    // SAFETY: the distributor's software interrupt register. The
    // barrier: what the poke is about is written before it arrives.
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        write(dist, distributor::SOFTWARE, gic::software_v2(list, id));
    }
}
