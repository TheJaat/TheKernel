//! The interrupt controller, touched. What the registers are and mean
//! is in `kernel64::gic`; this file reads and writes them.
//!
//! Both versions are set up to do the same thing: every interrupt off
//! except those `enable` is called for, all at one priority, all
//! arriving as the CPU's ordinary interrupt ("IRQ").

use core::arch::asm;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use kernel64::devicetree::InterruptController;
use kernel64::gic::{self, cpu_interface, distributor, redistributor, Kind};
use kernel64::smp::MAX_CPUS;

use crate::mm;

/// 2 or 3, once `init` has run; 0 before.
static VERSION: AtomicU8 = AtomicU8::new(0);
/// How many interrupt numbers the controller has.
static LINES: AtomicU32 = AtomicU32::new(0);

/// 2 or 3: which GIC `init` found (0 before it ran).
pub fn version() -> u8 {
    VERSION.load(Ordering::Relaxed)
}

/// Whether `id` is a shared interrupt this controller really has.
pub fn has_shared(id: u32) -> bool {
    gic::kind(id) == Kind::Shared && id < LINES.load(Ordering::Relaxed)
}
/// The distributor's registers.
static DISTRIBUTOR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
/// Each CPU's own part of the controller, by the kernel's number for
/// the CPU. Version 2: the CPU interface - one address for all, at
/// which each CPU sees its own registers. Version 3: the CPU's
/// redistributor, which is a different place for each.
static PER_CPU: [AtomicPtr<u8>; MAX_CPUS] = [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];
/// Version 3: where the redistributors are, all of them, and how many
/// bytes of them there are - so that a CPU started later can find its.
static FRAMES: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static FRAMES_SIZE: AtomicUsize = AtomicUsize::new(0);
/// Version 2: the bit that stands for each CPU in a TARGETS byte and
/// in a software interrupt's list. The controller numbers CPUs its own
/// way; each CPU reads its bit from the controller when it starts.
static TARGET: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
/// The boot CPU's `MPIDR_EL1`: where devices' interrupts are sent,
/// whichever CPU happens to run the code that sets one up.
static BOOT_MPIDR: AtomicU64 = AtomicU64::new(0);

/// K79: where each shared interrupt goes - its home CPU (a device's
/// MSI-X entry n on CPU n, round the CPUs), and which CPUs take
/// interrupts now (`kernel64::gic::homes`, host-tested). A line whose
/// home is not online goes to the boot CPU, and back home when it is.
static HOMES: kernel64::gic::homes::Homes = kernel64::gic::homes::Homes::new();

/// The controller's own bit for CPU `cpu` (version 2), or the boot
/// CPU's if it has none yet.
fn target_bit(cpu: usize) -> u8 {
    match TARGET[cpu].load(Ordering::Relaxed) {
        0 => TARGET[0].load(Ordering::Relaxed),
        target => target,
    }
}

/// Points shared interrupt `id` where `HOMES` says it goes now: version
/// 2's TARGETS byte (the CPU's bit), version 3's route (the CPU's
/// affinity). A CPU the controller has no bit or name for: the boot
/// CPU.
fn route(id: u32) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let cpu = HOMES.now_at(id);
    if VERSION.load(Ordering::Relaxed) == 2 {
        // SAFETY: the distributor, mapped by `init`; the interrupt's own
        // TARGETS byte (a shared one: below the lines there are).
        unsafe { dist.add(gic::byte(distributor::TARGETS, id)).write_volatile(target_bit(cpu)) };
    } else {
        let mpidr = if cpu == 0 { None } else { super::smp::mpidr_of(cpu) };
        let route = gic::route(mpidr.unwrap_or(BOOT_MPIDR.load(Ordering::Relaxed)));
        let at = distributor::ROUTE + 8 * id as usize;
        // An enabled interrupt is disabled around the change, and the
        // distributor waited for (GICD_CTLR.RWP) before the route is
        // written: the GICv3 architecture leaves the routing of an
        // interrupt changed while it is enabled unpredictable - Linux's
        // gic_set_affinity does the same. Disabling keeps its pending
        // state; enabled again, a pending one is forwarded to the new
        // CPU (k256-offline-1: a line moved off a CPU going offline
        // loses nothing). Version 2 needs none of it: a TARGETS byte
        // changed moves a pending interrupt to the new CPU by itself.
        let (set, mask) = gic::bit(distributor::SET_ENABLE, id);
        let (clear, _) = gic::bit(distributor::CLEAR_ENABLE, id);
        // SAFETY: as above; the interrupt's own enable bits and route
        // register; CONTROL's RWP bit only read.
        unsafe {
            let enabled = read(dist, set) & mask != 0;
            if enabled {
                write(dist, clear, mask);
                while read(dist, distributor::CONTROL) & distributor::WRITE_PENDING != 0 {
                    core::hint::spin_loop();
                }
            }
            write(dist, at, route as u32);
            write(dist, at + 4, (route >> 32) as u32);
            if enabled {
                write(dist, set, mask);
            }
        }
    }
}

/// K79: shared interrupt `id`'s home is CPU `cpu` from now on; routed
/// where it goes now - that CPU if online, else the boot CPU, which is
/// returned.
pub fn place(id: u32, cpu: usize) -> usize {
    if !has_shared(id) {
        return 0;
    }
    let at = HOMES.place(id, cpu);
    route(id);
    at
}

/// CPU `cpu` takes interrupts (started, or back after being offline):
/// the lines whose home it is go there.
pub fn cpu_back(cpu: usize) {
    let mut rerouted = 0u32;
    HOMES.back(cpu, LINES.load(Ordering::Relaxed), &mut |id| {
        rerouted += 1;
        route(id)
    });
    let moved = its_rehome();
    // Said when something moved (K79): not at boot, when no device has
    // a line yet.
    if rerouted + moved > 0 {
        kprintln!("[irq] CPU {cpu} back: {rerouted} shared interrupt(s) routed home, {moved} ITS event(s) moved home (K79)");
    }
}

/// Before CPU `cpu` stops taking interrupts (it goes offline): the
/// lines whose home it is go to the boot CPU. Called by
/// `threads::cpu_offline` (K256), before the CPU switches itself off.
pub fn cpu_leaving(cpu: usize) {
    let mut rerouted = 0u32;
    HOMES.leaving(cpu, LINES.load(Ordering::Relaxed), &mut |id| {
        rerouted += 1;
        route(id)
    });
    let moved = its_rehome();
    if rerouted + moved > 0 {
        kprintln!("[irq] CPU {cpu} leaving: {rerouted} shared interrupt(s) rerouted to the boot CPU, {moved} ITS event(s) moved (MOVI) (K79)");
    }
}

/// This CPU's side of the controller off, or on again (K256): around a
/// CPU_OFF, so that nothing is signalled to a CPU on its way off; on
/// again only if the firmware refused (a CPU started again sets its
/// side up from the start, `init_here`). Interrupts masked.
pub fn interface_off() {
    interface(false);
}

pub fn interface_on() {
    interface(true);
}

fn interface(on: bool) {
    if VERSION.load(Ordering::Relaxed) == 2 {
        let interface = PER_CPU[super::cpu()].load(Ordering::Relaxed);
        // SAFETY: the CPU interface mapped by `init`, its control register.
        unsafe { write(interface, cpu_interface::CONTROL, if on { cpu_interface::ENABLE } else { 0 }) };
    } else {
        // SAFETY: group 1 on or off at this CPU's own interface (set up
        // by `wake_v3`); nothing else changes.
        unsafe { asm!("msr icc_igrpen1_el1, {}", "isb", in(reg) u64::from(on), options(nomem, nostack, preserves_flags)) };
    }
}

/// Before the machine suspends: every line to the boot CPU. After it
/// resumes (its CPUs started again): home. For AArch64's suspend, when
/// there is one (x86's is suspend-1..3's; this machine has none yet).
pub fn before_suspend() {
    HOMES.before_suspend(LINES.load(Ordering::Relaxed), &mut route);
    its_rehome();
}

pub fn after_resume() {
    HOMES.after_resume(LINES.load(Ordering::Relaxed), &mut route);
    its_rehome();
}

/// The GICv2m frame (K167): a device's message - a write of a shared
/// interrupt's number to its SETSPI register - raises that interrupt.
/// Its physical address (what devices write to), the first of its
/// interrupts, how many, and how many are given out.
static V2M_FRAME: AtomicU64 = AtomicU64::new(0);
static V2M_FIRST: AtomicU32 = AtomicU32::new(0);
static V2M_COUNT: AtomicU32 = AtomicU32::new(0);
static V2M_GIVEN: AtomicU32 = AtomicU32::new(0);
/// The frame's registers: its interrupts [MSI_TYPER], and the one a
/// message is written to [MSI_SETSPI_NS].
const V2M_TYPER: usize = 0x008;
const V2M_SETSPI: u64 = 0x040;

/// Sets up the v2m frame at `frame` (physical), after `init`: the
/// interrupts it raises, (first, count). None if it says it has none.
pub fn init_v2m(frame: kernel64::devicetree::Range) -> Option<(u32, u32)> {
    let registers = mm::map_mmio(frame.start, frame.size.max(0x1000)) as *mut u8;
    // SAFETY: the frame's registers, just mapped uncached; reading its
    // type has no side effect.
    let typer = unsafe { read(registers, V2M_TYPER) };
    let (first, count) = ((typer >> 16) & 0x3FF, typer & 0x3FF);
    if count == 0 || !has_shared(first) {
        return None;
    }
    V2M_FIRST.store(first, Ordering::Relaxed);
    V2M_COUNT.store(count, Ordering::Relaxed);
    V2M_FRAME.store(frame.start, Ordering::Release);
    Some((first, count))
}

/// A shared interrupt of the v2m frame's not given out yet, and the
/// address a device writes its number to, to raise it. None without a
/// frame, or when all are given.
pub fn v2m_message() -> Option<(u32, u64)> {
    let frame = V2M_FRAME.load(Ordering::Acquire);
    if frame == 0 {
        return None;
    }
    let n = V2M_GIVEN.fetch_add(1, Ordering::Relaxed);
    if n >= V2M_COUNT.load(Ordering::Relaxed) {
        return None;
    }
    Some((V2M_FIRST.load(Ordering::Relaxed) + n, frame + V2M_SETSPI))
}

/// This CPU's own part of the controller.
fn per_cpu() -> *mut u8 {
    PER_CPU[super::cpu()].load(Ordering::Relaxed)
}

fn mpidr() -> u64 {
    let value: u64;
    // SAFETY: reading this CPU's name changes nothing.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Version 2: this CPU's bit, asked of the controller. The TARGETS
/// bytes of the first interrupts - private ones, which can go nowhere
/// else - read as the CPU that is reading them. A controller built
/// for one CPU answers 0 there: then there is only bit 0.
///
/// # Safety
/// `dist` is the mapped distributor.
unsafe fn own_target(dist: *mut u8) -> u8 {
    // SAFETY: the caller's promise; a byte of a register that exists.
    match unsafe { dist.add(distributor::TARGETS).read_volatile() } {
        0 => 1,
        bit => bit,
    }
}

/// A 32-bit register at `base + offset`.
///
/// # Safety
/// `base` must be device registers mapped by `mm::map_mmio`, and
/// `offset` inside them.
unsafe fn read(base: *mut u8, offset: usize) -> u32 {
    // SAFETY: the caller's promise; `read_volatile` because reading a
    // device register is an action, never to be skipped or repeated.
    unsafe { base.add(offset).cast::<u32>().read_volatile() }
}

/// # Safety
/// As for `read`.
unsafe fn write(base: *mut u8, offset: usize, value: u32) {
    // SAFETY: as for `read`.
    unsafe { base.add(offset).cast::<u32>().write_volatile(value) }
}

/// What `init` found.
pub struct Info {
    pub version: u8,
    /// How many interrupt numbers the controller has.
    pub lines: u32,
}

/// Sets the controller up, with every interrupt disabled, and this
/// CPU ready to be interrupted by any that is enabled later.
///
/// # Safety
/// Once, on the boot CPU, with interrupts masked, after `mm::init`;
/// `controller` must describe the machine's controller.
pub unsafe fn init(controller: InterruptController) -> Info {
    let dist = mm::map_mmio(controller.distributor.start, controller.distributor.size.max(0x1_0000)) as *mut u8;
    let version = controller.version;

    // SAFETY: (this block is the whole of the set-up) the registers were
    // mapped a moment ago from the addresses the machine gave, and every
    // offset is one the controller's manual defines.
    let lines = unsafe {
        // Off while it is set up.
        write(dist, distributor::CONTROL, 0);
        let lines = gic::lines(read(dist, distributor::TYPE));
        // Nothing enabled: whatever a loader left on is not ours.
        for id in (32..lines).step_by(32) {
            write(dist, gic::bit(distributor::CLEAR_ENABLE, id).0, u32::MAX);
        }
        lines
    };

    let per_cpu = if version == 2 {
        let cpu = mm::map_mmio(controller.per_cpu.start, controller.per_cpu.size.max(0x1000)) as *mut u8;
        // SAFETY: as above.
        unsafe {
            // This CPU's private interrupts (0-31) off too; they are
            // in the distributor, which shows each CPU its own.
            write(dist, distributor::CLEAR_ENABLE, u32::MAX);
            write(cpu, cpu_interface::PRIORITY_MASK, gic::ANY_PRIORITY);
            write(cpu, cpu_interface::CONTROL, cpu_interface::ENABLE);
            write(dist, distributor::CONTROL, distributor::ENABLE);
            TARGET[0].store(own_target(dist), Ordering::Relaxed);
        }
        cpu
    } else {
        // SAFETY: as above; the system registers are described where
        // they are written.
        unsafe { init_v3(dist, controller) }
    };

    DISTRIBUTOR.store(dist, Ordering::Relaxed);
    PER_CPU[0].store(per_cpu, Ordering::Relaxed);
    BOOT_MPIDR.store(mpidr(), Ordering::Relaxed);
    VERSION.store(version, Ordering::Relaxed);
    LINES.store(lines, Ordering::Relaxed);
    cpu_back(0);
    Info { version, lines }
}

/// The distributor's control register (GICD_CTLR), as read: whether the
/// GIC has one security state (k223-arm-1's pseudo-NMIs ask). After `init`.
pub fn distributor_control() -> u32 {
    // SAFETY: the distributor, mapped by `init`; reading it changes nothing.
    unsafe { read(DISTRIBUTOR.load(Ordering::Relaxed), distributor::CONTROL) }
}

/// Version 3's share of `init`. Returns this CPU's redistributor.
///
/// # Safety
/// As for `init`.
unsafe fn init_v3(dist: *mut u8, controller: InterruptController) -> *mut u8 {
    let frames = mm::map_mmio(controller.per_cpu.start, controller.per_cpu.size) as *mut u8;
    FRAMES.store(frames, Ordering::Relaxed);
    FRAMES_SIZE.store(controller.per_cpu.size as usize, Ordering::Relaxed);
    // SAFETY: mapped a moment ago, all of it.
    let mine = unsafe { own_redistributor() };

    // SAFETY: as for `init`.
    unsafe {
        // The distributor: version 3's own way of naming CPUs, and
        // group 1 on. Then wait: this register says when it has taken.
        write(dist, distributor::CONTROL, distributor::AFFINITY_ROUTING | distributor::ENABLE_GROUP_1);
        while read(dist, distributor::CONTROL) & distributor::WRITE_PENDING != 0 {
            core::hint::spin_loop();
        }

    }
    // SAFETY: this CPU's redistributor, found above.
    unsafe { wake_v3(mine) };
    mine
}

/// Version 3: finds this CPU's redistributor. They lie one after
/// another, each naming its CPU, the last one marked.
///
/// # Safety
/// After `FRAMES` and `FRAMES_SIZE` are set, by `init_v3`.
unsafe fn own_redistributor() -> *mut u8 {
    let frames = FRAMES.load(Ordering::Relaxed);
    let size = FRAMES_SIZE.load(Ordering::Relaxed);
    let mpidr = mpidr();
    let mut offset = 0;
    loop {
        assert!(
            offset + redistributor::STRIDE <= size,
            "no redistributor for this CPU ({mpidr:#x}) in the range the device tree gives"
        );
        // SAFETY: inside the mapped range, checked above. TYPE is 64
        // bits, read as two halves.
        let (low, high) = unsafe {
            let frame = frames.add(offset);
            (read(frame, redistributor::TYPE), read(frame, redistributor::TYPE + 4))
        };
        let type_register = u64::from(high) << 32 | u64::from(low);
        if gic::is_redistributor_of(type_register, mpidr) {
            // SAFETY: inside the mapped range.
            return unsafe { frames.add(offset) };
        }
        assert!(type_register & redistributor::LAST == 0, "no redistributor names this CPU ({mpidr:#x})");
        offset += redistributor::STRIDE;
    }
}

/// Version 3, on each CPU: its redistributor woken, its private
/// interrupts off, and the CPU's own registers set to take interrupts.
///
/// # Safety
/// `mine` is this CPU's redistributor; interrupts masked.
unsafe fn wake_v3(mine: *mut u8) {
    // SAFETY: the caller's promise; every offset is one the manual defines.
    unsafe {
        // Tell the controller this CPU is awake, and wait until it
        // agrees.
        write(mine, redistributor::WAKE, read(mine, redistributor::WAKE) & !redistributor::PROCESSOR_SLEEP);
        while read(mine, redistributor::WAKE) & redistributor::CHILDREN_ASLEEP != 0 {
            core::hint::spin_loop();
        }

        // This CPU's private interrupts: all off, all in group 1 (the
        // group an ordinary kernel is allowed; group 0 is firmware's).
        let private = mine.add(redistributor::PRIVATE);
        write(private, distributor::CLEAR_ENABLE, u32::MAX);
        write(private, distributor::GROUP, u32::MAX);
        // A dump's request sent as this CPU was being switched off
        // (K256) is still pending here: forgotten, not answered when the
        // dump's interrupt is enabled again (k223-arm-2).
        write(private, distributor::CLEAR_PENDING, gic::CLEARED_AT_START);

        // The CPU's side, in its own registers. First ask for those
        // registers at all (SRE); then let every priority through, and
        // switch group 1 on.
        asm!(
            "mrs {t}, icc_sre_el1",
            "orr {t}, {t}, #1",
            "msr icc_sre_el1, {t}",
            "isb",
            "mov {t}, #0xff",
            "msr icc_pmr_el1, {t}",
            "mov {t}, #1",
            "msr icc_igrpen1_el1, {t}",
            "isb",
            t = out(reg) _,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Sets up the part of the controller that belongs to this CPU - one
/// started after the first, whose number for the kernel is `cpu`. The
/// part all CPUs share was set up by `init`.
///
/// # Safety
/// Once on each such CPU, interrupts masked, after `init` on the boot
/// CPU and after this CPU's number is what `super::cpu()` returns.
pub unsafe fn init_here(cpu: usize) {
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    if VERSION.load(Ordering::Relaxed) == 2 {
        let interface = PER_CPU[0].load(Ordering::Relaxed);
        PER_CPU[cpu].store(interface, Ordering::Relaxed);
        // SAFETY: mapped by `init`. The first registers of the
        // distributor and the whole CPU interface show each CPU its
        // own: this is the same code as the boot CPU's, and other
        // registers.
        unsafe {
            write(dist, distributor::CLEAR_ENABLE, u32::MAX);
            write(interface, cpu_interface::PRIORITY_MASK, gic::ANY_PRIORITY);
            write(interface, cpu_interface::CONTROL, cpu_interface::ENABLE);
            TARGET[cpu].store(own_target(dist), Ordering::Relaxed);
        }
        cpu_back(cpu);
    } else {
        // SAFETY: `init_v3` ran on the boot CPU.
        unsafe {
            let mine = own_redistributor();
            PER_CPU[cpu].store(mine, Ordering::Relaxed);
            wake_v3(mine);
        }
        // Pseudo-NMIs (k223-arm-1), decided on the boot CPU: this CPU's
        // binary point and mask, as there. `wake_v3` opened the mask.
        super::pnmi::setup_here();
        its_cpu_up(cpu);
        cpu_back(cpu);
    }
}

/// Sends software interrupt `id` to the CPU the kernel numbers `cpu`,
/// whose `MPIDR_EL1` is `mpidr`. Returns at once: the other CPU takes
/// it when it next can.
pub fn send(cpu: usize, mpidr: u64, id: u32) {
    // What this CPU wrote before - a thread queued, the other CPU's
    // `reschedule` set - must be seen by the other CPU when it takes the
    // interrupt (K?-cpu2-idle). Atomics order memory, not the writing of
    // a system register (version 3) nor, by themselves, a device's
    // register (version 2): without this the other CPU could take the
    // interrupt, find no request yet, and halt again - and, its
    // `reschedule` set by then, be passed over by every later offer.
    // Linux has the same barrier in both drivers.
    // SAFETY: a barrier; touches nothing.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
    if VERSION.load(Ordering::Relaxed) == 2 {
        let target = TARGET[cpu].load(Ordering::Relaxed);
        // SAFETY: the distributor, mapped by `init`; one write sends.
        unsafe { write(DISTRIBUTOR.load(Ordering::Relaxed), distributor::SOFTWARE, gic::software_v2(target, id)) };
    } else if let Some(value) = gic::software_v3(mpidr, id) {
        // SAFETY: writing the register is how the interrupt is sent.
        unsafe { asm!("msr icc_sgi1r_el1, {}", "isb", in(reg) value, options(nomem, nostack, preserves_flags)) };
    }
}

/// Lets interrupt `id` through to this CPU.
pub fn enable(id: u32) {
    let version = VERSION.load(Ordering::Relaxed);
    assert!(version != 0, "gic::enable before gic::init");
    if gic::is_lpi(id) {
        // An LPI is on from when it is given out (`its_message`) and
        // stays on: a message is one event, never a level held.
        return;
    }
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    // Where the interrupt's registers are: a shared one's in the
    // distributor; a private one's too in version 2, but in this CPU's
    // redistributor in version 3.
    let base = if version == 3 && gic::kind(id) != Kind::Shared {
        // SAFETY: the redistributor's second frame is part of what was mapped.
        unsafe { per_cpu().add(redistributor::PRIVATE) }
    } else {
        dist
    };
    let (enable, mask) = gic::bit(distributor::SET_ENABLE, id);
    // SAFETY: registers mapped by `init`; the offsets are the
    // interrupt's own priority byte, group bit and enable bit.
    unsafe {
        // The stop, the dump and the watchdog's timer above the rest when
        // pseudo-NMIs are on (k223-arm-1); every other, and all of them
        // without, at `gic::PRIORITY`. A private interrupt's priority is
        // in this CPU's own redistributor, set as each CPU enables it.
        base.add(gic::byte(distributor::PRIORITY, id)).write_volatile(kernel64::pnmi::priority_for(id, super::pnmi::nmis()));
        if version == 2 && gic::kind(id) == Kind::Shared {
            // To its home CPU if online, else the boot CPU (K79) -
            // whoever is asking.
            base.add(gic::byte(distributor::TARGETS, id)).write_volatile(target_bit(HOMES.now_at(id)));
        }
        if version == 3 {
            let (group, bit) = gic::bit(distributor::GROUP, id);
            write(base, group, read(base, group) | bit);
        }
        write(base, enable, mask);
    }
}

/// Lets a device's interrupt - a shared one, `id` 32 or more -
/// through, to this CPU, read as the machine's description says
/// (`edge` or level).
///
/// The order: off first, since how a line is read may only be changed
/// while it is off; then how, and to whom; then on.
pub fn enable_shared(id: u32, edge: bool) {
    assert!(has_shared(id), "interrupt {id} is not a shared one this controller has");
    disable(id);
    let version = VERSION.load(Ordering::Relaxed);
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let (config, edge_bit) = gic::trigger(id);
    // SAFETY: the distributor, mapped by `init`; `id` is below the
    // number of lines it has (checked above).
    unsafe {
        let now = read(dist, config);
        write(dist, config, if edge { now | edge_bit } else { now & !edge_bit });
    }
    if version == 3 {
        // To its home CPU if online, else the boot CPU (K79).
        route(id);
    }
    enable(id);
}

/// "Which interrupt?" Taking the answer tells the controller this CPU
/// has it, so each `Some` must be followed by `end`.
pub fn acknowledge() -> Option<(u32, u32)> {
    let version = VERSION.load(Ordering::Relaxed);
    let raw = if version == 2 {
        // SAFETY: the CPU interface, mapped by `init`.
        unsafe { read(per_cpu(), cpu_interface::ACKNOWLEDGE) }
    } else {
        let value: u64;
        // SAFETY: reading the register acknowledges, which is the point.
        unsafe { asm!("mrs {}, icc_iar1_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
        value as u32
    };
    gic::acknowledged(raw, version).map(|id| (id, raw))
}

/// "Done": `raw` is what `acknowledge` returned beside the number.
pub fn end(raw: u32) {
    if VERSION.load(Ordering::Relaxed) == 2 {
        // SAFETY: the CPU interface, mapped by `init`.
        unsafe { write(per_cpu(), cpu_interface::END, raw) };
    } else {
        // SAFETY: writing the number back is how an interrupt is ended.
        unsafe { asm!("msr icc_eoir1_el1, {}", in(reg) u64::from(raw), options(nomem, nostack, preserves_flags)) };
    }
}

/// Stops interrupt `id` reaching any CPU - for one that arrived and
/// that nothing here knows how to handle: left enabled, a device that
/// keeps its line raised would interrupt for ever.
pub fn disable(id: u32) {
    if gic::is_lpi(id) {
        disable_lpi(id);
        return;
    }
    let version = VERSION.load(Ordering::Relaxed);
    let base = if version == 3 && gic::kind(id) != Kind::Shared {
        // SAFETY: as in `enable`.
        unsafe { per_cpu().add(redistributor::PRIVATE) }
    } else {
        DISTRIBUTOR.load(Ordering::Relaxed)
    };
    let (offset, mask) = gic::bit(distributor::CLEAR_ENABLE, id);
    // SAFETY: as in `enable`.
    unsafe { write(base, offset, mask) };
}

// ---- GICv3's ITS: device messages as LPIs (K207) ---------------------------
//
// A GICv3 machine has no v2m frame: a device's message is written to
// the ITS, as (who the device is, an event number). The ITS looks the
// pair up in tables the kernel gives it and raises an LPI - an
// interrupt that is not a line but a byte in a table in memory (its
// priority, and enabled) and a bit in another (pending). The ITS is
// told what to put in its tables by commands in a queue, also in
// memory.
//
// Here (K79-its): a collection per CPU, the first `its::COLLECTIONS`
// of them, each mapped to its CPU's redistributor as the CPU starts
// (`its_cpu_up`; every redistributor's LPI tables set up then too).
// An event goes to its home CPU's collection - a device's MSI-X entry
// n is homed on CPU n, round the CPUs - while that CPU is online and
// its collection mapped, else to collection 0, the boot CPU's; when a
// CPU leaves or returns, or the machine suspends or resumes, events
// move (MOVI, a SYNC for each redistributor). Each device gets a translation table of
// `ITS_EVENTS` events, each message of it one event and one LPI. An
// LPI is never switched off and on as a shared line is: a message is
// one event, not a level that stays raised, so it cannot interrupt for
// ever; a second one while the first is handled is counted.

use crate::irqlock::IrqLock;

/// Events (messages) each device may have: MSI-X entries, one per CPU
/// at most (K79), or MSI's one.
const ITS_EVENTS: u32 = 32;
/// Devices the ITS is told of; a machine with more PCI functions that
/// interrupt is not one this kernel meets.
const ITS_DEVICES: usize = 64;
/// How long to wait for the ITS to read a command: in spins. QEMU's is
/// done before the write returns; a real one in microseconds.
const ITS_PATIENCE: u32 = 50_000_000;

struct Its {
    registers: *mut u8,
    /// Physical: what a device's message is written to.
    translater: u64,
    /// The command queue (direct map) and its size; where the next
    /// command goes.
    queue: *mut u64,
    queue_size: usize,
    next: usize,
    /// The LPIs' configuration bytes (direct map), one for each from
    /// `FIRST_LPI`.
    properties: *mut u8,
    /// Each collection's redistributor, as commands name it (collection
    /// n is CPU n's); which of them are mapped, a bit each.
    targets: [u64; kernel64::gic::its::COLLECTIONS],
    mapped: u32,
    /// Whether collections name redistributors by address (PTA).
    physical_target: bool,
    /// The redistributors' physical base, to name one by address.
    redistributors: u64,
    /// The LPIs' configuration table, which every redistributor shares.
    properties_physical: u64,
    /// LPIs given out so far.
    lpis: u32,
    device_bits: u32,
    itt_entry: u64,
    /// Each device told of: (its ID, the events given out).
    devices: [(u32, u32); ITS_DEVICES],
    device_count: usize,
    /// Each device's events: (its home CPU, the collection it is in).
    /// A byte each, to keep this small (it is built on the boot stack):
    /// a home past 255 is kept as 255, which goes to collection 0 as
    /// any past `its::COLLECTIONS` does.
    places: [[(u8, u8); ITS_EVENTS as usize]; ITS_DEVICES],
    /// The PCI bus's msi-map (`PciHost::device_id`).
    pci: kernel64::devicetree::PciHost,
}

// SAFETY: the pointers are to device registers and the direct map,
// the same for every CPU; the lock is what makes using them safe.
unsafe impl Send for Its {}

static ITS: IrqLock<Option<Its>> = IrqLock::new(None);

/// A 64-bit register, read as one access (GICv3's registers allow it).
///
/// # Safety
/// As for `read`.
unsafe fn read64(base: *mut u8, offset: usize) -> u64 {
    // SAFETY: the caller's promise.
    unsafe { base.add(offset).cast::<u64>().read_volatile() }
}

/// # Safety
/// As for `read`.
unsafe fn write64(base: *mut u8, offset: usize, value: u64) {
    // SAFETY: the caller's promise.
    unsafe { base.add(offset).cast::<u64>().write_volatile(value) }
}

/// Memory for the ITS or the redistributor: 2^`order` pages of 4 KiB -
/// the GIC's unit, whatever the kernel's page (K205) - zeroed, written
/// back to memory in case they read it past the caches. On its own size's
/// boundary, as a block of frames is. Its physical address and where the
/// kernel sees it.
fn its_memory(order: usize) -> Option<(u64, *mut u8)> {
    // The same bytes in the kernel's pages: fewer of them, at least one.
    let page_order = (kernel64::memory::addr::PAGE_SIZE.trailing_zeros() - 12) as usize;
    let kernel_order = order.saturating_sub(page_order);
    let physical = mm::with_frames(|frames| frames.allocate_block(kernel_order))?.as_u64();
    let virt = mm::DIRECT_MAP + physical;
    let bytes = kernel64::memory::addr::PAGE_SIZE << kernel_order;
    // SAFETY: frames just given to the kernel alone, in the direct map.
    unsafe { core::ptr::write_bytes(virt as *mut u8, 0, bytes as usize) };
    super::dma_sync(virt, bytes, true);
    Some((physical, virt as *mut u8))
}

/// Why the ITS was not set up, for the boot log.
pub type ItsRefusal = &'static str;

/// Sets up the ITS at `range` (physical) for the PCI bus `pci`, after
/// `init` on a GICv3: its tables and command queue; the LPIs' tables in
/// the boot CPU's redistributor, LPIs let in there; collection 0 pointed
/// at it. Returns how many LPIs there are, or why there are none.
///
/// # Safety
/// Once, on the boot CPU, interrupts masked, after `init` found a
/// version 3 controller; `range` must be the machine's ITS.
pub unsafe fn init_its(range: kernel64::devicetree::Range, pci: kernel64::devicetree::PciHost, redistributors: u64) -> Result<u32, ItsRefusal> {
    use kernel64::gic::{its, lpi};
    if VERSION.load(Ordering::Relaxed) != 3 {
        return Err("not a GICv3");
    }
    let dist = DISTRIBUTOR.load(Ordering::Relaxed);
    let mine = PER_CPU[0].load(Ordering::Relaxed);
    // SAFETY: (this block is the whole of the set-up) the distributor
    // and redistributor were mapped by `init`; the ITS is mapped here;
    // every offset is one the architecture defines.
    unsafe {
        if read(dist, distributor::TYPE) & lpi::DISTRIBUTOR_HAS_LPIS == 0 {
            return Err("the GIC has no LPIs");
        }
        if read64(mine, redistributor::TYPE) & lpi::PHYSICAL_LPIS == 0 {
            return Err("the redistributor takes no LPIs");
        }
        // Once let in, LPIs cannot be let out again, nor the tables
        // moved: a loader that did so has tables we do not know.
        if read(mine, lpi::CONTROL) & lpi::ENABLE_LPIS != 0 {
            return Err("LPIs already on (a loader's tables)");
        }
        let registers = mm::map_mmio(range.start, range.size.max(0x2_0000)) as *mut u8;
        // Off, and quiet, while it is set up.
        write(registers, its::CONTROL, 0);
        let mut spins = 0;
        while read(registers, its::CONTROL) & (1 << 31) == 0 {
            spins += 1;
            if spins > ITS_PATIENCE {
                return Err("the ITS never went quiet");
            }
            core::hint::spin_loop();
        }
        let kind = its::typer(read64(registers, its::TYPE));

        // Its tables: one for devices, one for collections. Flat, of
        // 4 KiB pages: enough for every requester ID (16 bits), and at
        // most 256 pages, what one register can say.
        for n in 0..8 {
            let at = its::TABLES + 8 * n;
            let old = read64(registers, at);
            let (table, entry) = its::table_kind(old);
            let bytes = match table {
                its::TABLE_DEVICES => entry << kind.device_bits.min(16),
                its::TABLE_COLLECTIONS => entry * its::COLLECTIONS as u64,
                _ => continue,
            };
            let pages = bytes.div_ceil(4096).next_power_of_two();
            if pages > 256 {
                return Err("an ITS table would need more than 1 MiB");
            }
            let Some((physical, _)) = its_memory(pages.trailing_zeros() as usize) else {
                return Err("no memory for the ITS's tables");
            };
            write64(registers, at, its::table(old, physical, pages));
            // A register that does not keep what it was told - another
            // page size, or no valid bit - is an ITS this does not know.
            let now = read64(registers, at);
            if now >> 63 == 0 || now & 0x0000_FFFF_FFFF_F000 != physical || (now >> 8) & 3 != 0 {
                return Err("an ITS table register did not take a flat table of 4 KiB pages");
            }
        }

        // The command queue: one page, 128 commands.
        let Some((queue_physical, queue)) = its_memory(0) else {
            return Err("no memory for the ITS's command queue");
        };
        write64(registers, its::COMMANDS, its::queue(queue_physical, 1));
        write64(registers, its::WRITE, 0);

        // The LPIs' configuration table (a byte each from 8192: 8 KiB),
        // which every redistributor shares; each has pending bits of
        // its own (`lpis_on`).
        let Some((properties_physical, properties)) = its_memory(1) else {
            return Err("no memory for the LPIs' tables");
        };
        lpis_on(mine, properties_physical)?;

        write(registers, its::CONTROL, its::ENABLED);

        let mut state = Its {
            registers,
            translater: range.start + its::TRANSLATER,
            queue: queue.cast(),
            queue_size: 4096,
            next: 0,
            properties,
            targets: [0; its::COLLECTIONS],
            mapped: 0,
            physical_target: kind.physical_target,
            redistributors,
            properties_physical,
            lpis: 0,
            device_bits: kind.device_bits,
            itt_entry: kind.itt_entry,
            devices: [(0, 0); ITS_DEVICES],
            device_count: 0,
            places: [[(0, 0); ITS_EVENTS as usize]; ITS_DEVICES],
            pci,
        };
        // Collection 0: the boot CPU's redistributor.
        state.map_collection(0, mine)?;
        *ITS.lock() = Some(state);
    }
    Ok(lpi::COUNT)
}

impl Its {
    /// Puts `command` on the queue and waits until the ITS has read it.
    fn command(&mut self, command: kernel64::gic::its::Command) -> Result<(), ItsRefusal> {
        use kernel64::gic::its;
        // SAFETY: slot `next` of the queue, which the ITS has read past
        // (every command is waited for), in the direct map.
        unsafe {
            let slot = self.queue.add(self.next / 8);
            for (n, word) in command.iter().enumerate() {
                slot.add(n).write_volatile(*word);
            }
        }
        super::dma_sync(self.queue as u64 + self.next as u64, its::COMMAND_SIZE as u64, true);
        self.next = its::advance(self.next, self.queue_size);
        // SAFETY: the ITS's registers, mapped by `init_its`.
        unsafe {
            write64(self.registers, its::WRITE, self.next as u64);
            let mut spins = 0;
            loop {
                match its::progress(read64(self.registers, its::READ), self.next) {
                    its::Progress::Stalled => return Err("the ITS stopped at a command"),
                    its::Progress::Done => return Ok(()),
                    its::Progress::Waiting => {}
                }
                spins += 1;
                if spins > ITS_PATIENCE {
                    return Err("the ITS did not read a command");
                }
                core::hint::spin_loop();
            }
        }
    }

    /// A new LPI for the next event of device `device`, which is told of
    /// first if it is new: (the LPI, the event).
    fn map(&mut self, device: u32, home: usize) -> Result<(u32, u32, u16), ItsRefusal> {
        use kernel64::gic::{its, lpi, FIRST_LPI};
        if device >> self.device_bits != 0 {
            return Err("a device ID the ITS has no room for");
        }
        if self.lpis >= lpi::COUNT {
            return Err("no LPI left");
        }
        let index = match self.devices[..self.device_count].iter().position(|&(id, _)| id == device) {
            Some(index) => index,
            None => {
                if self.device_count == ITS_DEVICES {
                    return Err("too many devices for the ITS");
                }
                // Its translation table: ITS_EVENTS entries, 256-byte
                // aligned (a page is). One page holds 32 of up to 16
                // bytes each.
                let bytes = u64::from(ITS_EVENTS) * self.itt_entry;
                if bytes > 4096 {
                    return Err("the ITS's translation entries are too big");
                }
                let (itt, _) = its_memory(0).ok_or("no memory for a translation table")?;
                self.command(its::map_device(device, itt, ITS_EVENTS.trailing_zeros()))?;
                self.devices[self.device_count] = (device, 0);
                self.device_count += 1;
                self.device_count - 1
            }
        };
        let event = self.devices[index].1;
        if event >= ITS_EVENTS {
            return Err("the device has no event left");
        }
        let id = FIRST_LPI + self.lpis;
        // Its configuration first: priority, and enabled. Bit 1 must be 0.
        let byte = (kernel64::gic::PRIORITY & 0xFC) | lpi::ENABLED;
        let at = (id - FIRST_LPI) as usize;
        // SAFETY: inside the 8 KiB table (`id` is below 2^ID_BITS).
        unsafe { self.properties.add(at).write_volatile(byte) };
        super::dma_sync(self.properties as u64 + at as u64, 1, true);
        let collection = self.collection_for(home);
        self.command(its::map_event(device, event, id, collection))?;
        // The redistributor may have read the byte before: read again.
        self.command(its::invalidate(device, event))?;
        self.command(its::sync(self.targets[usize::from(collection)]))?;
        self.places[index][event as usize] = (home.min(255) as u8, collection as u8);
        self.devices[index].1 += 1;
        self.lpis += 1;
        Ok((id, event, collection))
    }

    /// The collection an event homed on `home` goes to now.
    fn collection_for(&self, home: usize) -> u16 {
        use kernel64::gic::its;
        let mapped = home < its::COLLECTIONS && self.mapped & 1 << home != 0;
        its::collection_for(home, HOMES.is_online(home), mapped)
    }

    /// Collection `cpu` mapped to the redistributor at `redistributor`
    /// (mapped, in the kernel's view): named by its address or its
    /// processor number, as the ITS asks; then a SYNC.
    fn map_collection(&mut self, cpu: usize, redistributor: *mut u8) -> Result<(), ItsRefusal> {
        use kernel64::gic::its;
        if cpu >= its::COLLECTIONS {
            return Err("a CPU past the collections kept");
        }
        let physical = self.redistributors + (redistributor as u64 - FRAMES.load(Ordering::Relaxed) as u64);
        // SAFETY: a redistributor's registers, mapped by `init`.
        let processor = (unsafe { read64(redistributor, redistributor::TYPE) } >> 8) & 0xFFFF;
        let target = its::target(self.physical_target, physical, processor);
        self.command(its::map_collection(cpu as u16, target))?;
        self.command(its::sync(target))?;
        self.targets[cpu] = target;
        self.mapped |= 1 << cpu;
        Ok(())
    }

    /// Every event not in the collection it should be in now - its
    /// home's, or the boot CPU's - moved there.
    fn rehome(&mut self) -> Result<u32, ItsRefusal> {
        let mut moved = 0;
        for index in 0..self.device_count {
            let (device, events) = self.devices[index];
            for event in 0..events {
                let (home, now) = self.places[index][event as usize];
                let (home, now) = (usize::from(home), u16::from(now));
                let want = self.collection_for(home);
                if want != now {
                    let (old, new) = (self.targets[usize::from(now)], self.targets[usize::from(want)]);
                    for command in kernel64::gic::its::move_sequence(device, event, want, old, new) {
                        self.command(command)?;
                    }
                    self.places[index][event as usize].1 = want as u8;
                    moved += 1;
                }
            }
        }
        Ok(moved)
    }
}

/// LPIs let in at the redistributor `redistributor`: the shared
/// configuration table at `properties` (physical), pending bits of its
/// own (a bit for every number below 2^ID_BITS, on a 64 KiB boundary -
/// a block of 16 pages is on one).
///
/// # Safety
/// `redistributor` must be a redistributor's registers, mapped.
unsafe fn lpis_on(redistributor: *mut u8, properties: u64) -> Result<(), ItsRefusal> {
    use kernel64::gic::lpi;
    // SAFETY: the caller's promise; the offsets are the architecture's.
    unsafe {
        if read64(redistributor, redistributor::TYPE) & lpi::PHYSICAL_LPIS == 0 {
            return Err("the redistributor takes no LPIs");
        }
        // Once let in, LPIs cannot be let out again, nor the tables
        // moved: a loader that did so has tables we do not know.
        if read(redistributor, lpi::CONTROL) & lpi::ENABLE_LPIS != 0 {
            return Err("LPIs already on (a loader's tables)");
        }
        let Some((pending, _)) = its_memory(4) else {
            return Err("no memory for the LPIs' pending table");
        };
        write64(redistributor, lpi::PROPERTIES, lpi::properties(properties));
        write64(redistributor, lpi::PENDING, lpi::pending(pending));
        write(redistributor, lpi::CONTROL, read(redistributor, lpi::CONTROL) | lpi::ENABLE_LPIS);
    }
    Ok(())
}

/// K79-its: CPU `cpu`, just started (version 3, an ITS set up), takes
/// LPIs: its redistributor's tables, and its collection mapped to it.
/// Its events (none yet, unless it is back) go there by `cpu_back`.
fn its_cpu_up(cpu: usize) {
    use kernel64::gic::its::COLLECTIONS;
    /// Whether a CPU past the collections kept has been said - once, so
    /// a machine of many CPUs says it and does not repeat it for each.
    static PAST_SAID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if ITS.lock().is_none() {
        return;
    }
    if cpu >= COLLECTIONS {
        // Not quietly: on a machine of more CPUs every event homed past
        // them lands on the boot CPU, which the log must show. (Said
        // outside the lock, which keeps interrupts off.)
        if !PAST_SAID.swap(true, Ordering::Relaxed) {
            kprintln!("[irq] ITS: CPU {cpu} and those after it have no collection (only {COLLECTIONS} are kept): messages homed on them go to the boot CPU");
        }
        return;
    }
    let mine = PER_CPU[cpu].load(Ordering::Relaxed);
    let answer = {
        let mut its = ITS.lock();
        let Some(its) = its.as_mut() else { return };
        if its.mapped & 1 << cpu != 0 {
            return;
        }
        // SAFETY: this CPU's redistributor, found and mapped by `init_here`.
        unsafe { lpis_on(mine, its.properties_physical) }.and_then(|()| its.map_collection(cpu, mine))
    };
    if let Err(why) = answer {
        kprintln!("[irq] ITS: CPU {cpu} takes no LPIs ({why}): its devices' messages go to the boot CPU");
    }
}

/// K79-its: every event moved to where it should be now. How many were
/// (0 without an ITS, or if the ITS refused - said).
fn its_rehome() -> u32 {
    let answer = {
        let mut its = ITS.lock();
        let Some(its) = its.as_mut() else { return 0 };
        its.rehome()
    };
    answer.unwrap_or_else(|why| {
        kprintln!("[irq] ITS: events not moved: {why}");
        0
    })
}

/// An LPI for a message of the PCI function whose requester ID (bus,
/// device, function) is `requester`, and the address and data it must
/// write. None without an ITS, or with no LPI left.
/// Its home is CPU `home` (K79-its); the collection it went to - the
/// CPU it is raised on - is the last of the answer.
pub fn its_message(requester: u16, home: usize) -> Option<(u32, u64, u32, u16)> {
    let (device, answer) = {
        let mut its = ITS.lock();
        let its = its.as_mut()?;
        let device = its.pci.device_id(requester)?;
        (device, its.map(device, home).map(|(id, event, collection)| (id, its.translater, event, collection)))
    };
    // Said outside the lock, which keeps interrupts off.
    answer.map_err(|why| kprintln!("[irq] ITS: no message for device {device:#x}: {why}")).ok()
}

/// Switches LPI `id` off, for one that arrived and nothing handles:
/// its configuration byte, then every LPI's read again.
fn disable_lpi(id: u32) {
    use kernel64::gic::{its, FIRST_LPI};
    let mut its = ITS.lock();
    let Some(its) = its.as_mut() else { return };
    let at = (id - FIRST_LPI) as usize;
    if at >= kernel64::gic::lpi::COUNT as usize {
        return;
    }
    // SAFETY: inside the table, checked above.
    unsafe { its.properties.add(at).write_volatile(0) };
    super::dma_sync(its.properties as u64 + at as u64, 1, true);
    // Every collection's LPIs read again: the LPI may be in any.
    for cpu in 0..its::COLLECTIONS {
        if its.mapped & 1 << cpu != 0 {
            let _ = its.command(its::invalidate_all(cpu as u16));
            let _ = its.command(its::sync(its.targets[cpu]));
        }
    }
}
