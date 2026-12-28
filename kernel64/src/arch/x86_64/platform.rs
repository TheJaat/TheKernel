//! Interrupt setup for a PC, and the first stop for every interrupt.
//!
//! Vectors (the IDT slot each source raises):
//!
//!   0x00-0x1F  CPU exceptions (idt.rs)
//!   0x20       COM1's transmitter has room (ISA IRQ 4)
//!   0x21       the PS/2 controller: keyboard (ISA IRQ 1) and mouse
//!              (ISA IRQ 12), both through the I/O APIC
//!   0x22       local APIC timer
//!   0x23       the IOMMU's faults
//!   0x30-0x3F  PCI devices' MSI-X messages, one vector per device line
//!   0xE0-0xEF  the disabled 8259 PICs - only ever spurious
//!   0xF0       "choose again": sent by one CPU to another (smp.rs)
//!   0xFF       local APIC spurious interrupt
//!
//! An interrupt's vector is also its priority. Its class (vector / 16)
//! says which may interrupt a handler; and of those waiting, the highest
//! vector goes first, within a class too. So COM1's is the lowest of
//! all: see `SERIAL_VECTOR`.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use kernel64::smp::{Padded, MAX_CPUS};

use kernel64::acpi::Madt;

use super::{apic, pic};
use crate::interrupts;
use crate::irqlock::IrqLock;
use crate::mm;

pub const TIMER_VECTOR: u8 = 0x22;
pub const KEYBOARD_VECTOR: u8 = 0x21;
/// COM1's transmitter has room (K22): the kernel's own, as the port is
/// its console - nothing in user space reads it on the PC.
///
/// The lowest vector there is. An emulated port has room again as soon
/// as it is filled, so in a flood of output this interrupt always waits
/// when its handler ends. Above the timer's (as it was, 0x22 over 0x20)
/// it went first every time: CPU 0 took no tick until the queue was
/// empty, 16.8 s once, and the watchdog reset the machine
/// (serial-tick-1).
pub const SERIAL_VECTOR: u8 = 0x20;
const _: () = assert!(SERIAL_VECTOR < KEYBOARD_VECTOR && SERIAL_VECTOR < TIMER_VECTOR);
/// The IOMMU refused a device's DMA (K27): its fault event.
pub const IOMMU_VECTOR: u8 = 0x23;
pub const SPURIOUS_VECTOR: u8 = 0xFF;
/// Raised on a CPU by another CPU, to say: there is a thread in the
/// queue for you. The interrupt carries nothing; arriving is all it
/// does, because every interrupt ends by asking the scheduler whether
/// to switch.
pub const RESCHEDULE_VECTOR: u8 = 0xF0;
/// Another CPU took away a translation this one may remember (tlb.rs).
pub const TLB_VECTOR: u8 = 0xF1;
/// The boot CPU is suspending the machine (suspend-2): this one saves
/// its state and stops (suspend.rs's `park_here`).
pub const PARK_VECTOR: u8 = 0xF2;
const DEVICE_VECTOR_BASE: u8 = 0x30;

/// The boot CPU's local APIC id: where the kernel's own interrupts go,
/// and every wired line (k256-offline-1: the boot CPU's, CPU 0's, kept
/// since `smp::start`; before it, the CPU this runs on, which is the
/// boot CPU then). It was the id of whichever CPU asked - a driver's
/// wired line, routed from its `device` call on CPU 2, went to CPU 2,
/// which may go offline; CPU 0 never does.
pub fn boot_apic_id() -> u8 {
    super::smp::apic_id_of(0).map_or_else(apic::local_id, |id| id) as u8
}

/// The vector device line `n` (interrupts::allocate_device_line) is
/// raised by, and the boot CPU's local APIC id (a message for another
/// CPU names that one's: controller.rs).
pub fn device_vector(n: usize) -> (u8, u8) {
    // An MSI message names 8 bits of id; the boot CPU, which takes the
    // devices' interrupts, is the first listed - 0 on every PC seen.
    (DEVICE_VECTOR_BASE + n as u8, boot_apic_id())
}

/// The device line vector `vector` raises, if it is one's.
pub fn device_line(vector: u8) -> Option<usize> {
    (DEVICE_VECTOR_BASE..DEVICE_VECTOR_BASE + interrupts::DEVICE_LINES as u8).contains(&vector).then(|| usize::from(vector - DEVICE_VECTOR_BASE))
}

/// Device interrupts taken, by CPU and by line (k256-offline-1): where
/// they arrive, for `cpuoff=cycle`'s check that none goes to a CPU
/// switched off and that its lines go on firing elsewhere.
pub static DEVICE_TAKEN: [AtomicU64; kernel64::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; kernel64::smp::MAX_CPUS];
pub static LINE_TAKEN: [AtomicU64; interrupts::DEVICE_LINES] = [const { AtomicU64::new(0) }; interrupts::DEVICE_LINES];
/// `cpuoff=cycle`'s interrupt left pending on a CPU as it goes off
/// (`smp::off_here`): its line + 1 while it is waited for, and the CPU
/// that then took it + 1.
pub static LEFT_LINE: AtomicUsize = AtomicUsize::new(0);
pub static LEFT_TAKEN_ON: AtomicUsize = AtomicUsize::new(0);

/// The I/O APICs' entries that would deliver to APIC `apic` (K256): how
/// many (`kernel64::irqmove::io_apic_entries_naming`).
pub fn io_apic_entries_naming(apic: u8) -> usize {
    IO_APICS.lock().iter().map(|io| kernel64::irqmove::io_apic_entries_naming(&io.entries(), apic)).sum()
}

/// What `init` found and set up, for the boot log.
pub struct Report {
    pub cpu_apic_id: u32,
    pub io_apics: Vec<(u8, u64, u32, u32)>, // id, physical address, first GSI, inputs
    pub timer_hz: u64,
    pub bus_hz: u64,
    pub tsc_hz: u64,
    /// When the frequencies were stated by a hypervisor: what the PIT
    /// measured (timer, TSC), for comparison.
    pub measured: Option<(u64, u64)>,
    /// Where the rates came from (tsc-1).
    pub source: kernel64::tscrate::Source,
    pub keyboard_gsi: Option<u32>,
    pub mouse_gsi: Option<u32>,
    pub serial_gsi: Option<u32>,
}

static IO_APICS: IrqLock<Vec<apic::IoApic>> = IrqLock::new(Vec::new());
/// Where each ISA interrupt arrives, from the MADT, kept for lines
/// routed after `init` (`wire_isa`).
static ISA_ROUTES: IrqLock<Vec<kernel64::acpi::IsaRoute>> = IrqLock::new(Vec::new());
static TSC_HZ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// How fast the local APIC's timer counts, measured once on the boot
/// CPU: the CPUs of one machine share the clock it counts.
static BUS_HZ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn tsc_hz() -> u64 {
    TSC_HZ.load(core::sync::atomic::Ordering::Relaxed)
}

/// What the kernel's command line asked of the APICs' mode: 0 nothing,
/// 1 `apic=x2apic`, 2 `apic=xapic` (sched-14, sched-27, K252).
static APIC_ASKED: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// The DMAR's X2APIC_OPT_OUT flag (sched-27): read before `init`.
static X2APIC_OPT_OUT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `apic=x2apic` (true) or `apic=xapic` (false) on the kernel's command
/// line: read before `init`.
pub fn ask_for_apic_mode(x2apic: bool) {
    APIC_ASKED.store(if x2apic { 1 } else { 2 }, core::sync::atomic::Ordering::Relaxed);
}

/// The firmware's DMAR asks for no x2APIC (sched-27): `rsdp`'s DMAR, if
/// there is one, read for its flags before the APICs are set up. A DMAR
/// that cannot be read says nothing here; the IOMMU's own reading of it
/// (`iommu::intel::find`) says why later.
pub fn read_x2apic_opt_out(rsdp: u64) {
    let memory = crate::mm::DirectMap;
    let Ok(table) = kernel64::acpi::Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"DMAR")) else { return };
    if kernel64::vtd::Dmar::parse(&table).is_ok_and(|dmar| dmar.x2apic_opt_out) {
        X2APIC_OPT_OUT.store(true, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Sets up every interrupt source the kernel uses. Interrupts stay
/// disabled; the caller enables them when it is ready.
///
/// # Safety
/// Once, on the boot CPU, interrupts disabled, after memory is set up.
pub unsafe fn init(madt: &Madt, hz: u64) -> Report {
    // Every PC has the 8259s, whatever the MADT's flag says: switch them
    // off unconditionally.
    pic::disable();

    let local = mm::map_mmio(madt.local_apic_address, 4096);
    // Never a platform device's (platform-dev-1): the controllers' frames.
    crate::platform_devices::note_controller(madt.local_apic_address & !0xFFF, 4096);
    // One mode for every CPU (`kernel64::smp::apic_mode`): the x2APIC
    // wherever the CPU has one (sched-27), with the ways back.
    use kernel64::smp::{ApicAsked, ApicMode, ApicWhy};
    let supported = apic::x2apic_supported();
    let firmware = supported && apic::firmware_chose_x2apic();
    let needs = kernel64::smp::needs_x2apic(&madt.processors);
    let asked = match APIC_ASKED.load(core::sync::atomic::Ordering::Relaxed) {
        1 => ApicAsked::X2apic,
        2 => ApicAsked::Xapic,
        _ if cfg!(feature = "x2apic") => ApicAsked::X2apic,
        _ if cfg!(feature = "xapic") => ApicAsked::Xapic,
        _ => ApicAsked::Nothing,
    };
    let opt_out = X2APIC_OPT_OUT.load(core::sync::atomic::Ordering::Relaxed);
    let (mode, why) = kernel64::smp::apic_mode(supported, firmware, needs, asked, opt_out);
    let why = match why {
        ApicWhy::NoX2apic if asked == ApicAsked::X2apic => "apic=x2apic asked for, and this CPU has none",
        ApicWhy::NoX2apic => "no x2APIC on this CPU",
        ApicWhy::Firmware => "left on by the firmware",
        ApicWhy::BigId => "a CPU's id needs it",
        ApicWhy::Asked if asked == ApicAsked::Xapic => "asked for (apic=xapic, or built with xapic)",
        ApicWhy::Asked => "asked for (apic=x2apic, or built with x2apic)",
        ApicWhy::OptOut => "the firmware's DMAR opts out of the x2APIC",
        ApicWhy::Default => "the CPU has one (apic=xapic for the xAPIC)",
    };
    match mode {
        ApicMode::X2apic => {
            apic::choose_x2apic();
            kprintln!("[apic] x2APIC mode: {why}");
        }
        ApicMode::Xapic { unreached } => {
            kprintln!("[apic] xAPIC mode: {why}");
            if unreached {
                kprintln!("[apic] CPUs with ids above {} and no x2APIC: they are not started", kernel64::smp::XAPIC_MAX_ID);
            }
        }
    }
    apic::init_local(local, SPURIOUS_VECTOR);
    let cpu = apic::local_id();

    let mut report = Report {
        cpu_apic_id: cpu,
        io_apics: Vec::new(),
        timer_hz: hz,
        bus_hz: 0,
        tsc_hz: 0,
        measured: None,
        source: kernel64::tscrate::Source::Pit,
        keyboard_gsi: None,
        mouse_gsi: None,
        serial_gsi: None,
    };

    {
        let mut io_apics = IO_APICS.lock();
        for io in &madt.io_apics {
            let base = mm::map_mmio(io.address, 4096);
            crate::platform_devices::note_controller(io.address & !0xFFF, 4096);
            let apic = apic::IoApic::new(base, io.id, io.gsi_base);
            report.io_apics.push((io.id, io.address, io.gsi_base, apic.inputs));
            io_apics.push(apic);
        }

        *ISA_ROUTES.lock() = (0..16).map(|irq| madt.isa_route(irq)).collect();

        // The keyboard: ISA IRQ 1, wherever the firmware wired it. The
        // kernel only routes it; the PS/2 controller itself is set up by
        // the user-mode driver (user/src/bin/kbd.rs).
        let route = madt.isa_route(1);
        if let Some(io) = io_apics.iter().find(|io| io.handles(route.gsi)) {
            io.route(route.gsi, KEYBOARD_VECTOR, route.polarity, route.trigger, cpu as u8); // the boot CPU: id 0 on every PC; 8 bits without interrupt remapping
            report.keyboard_gsi = Some(route.gsi);
        }
        // And the mouse: ISA IRQ 12, on the same controller - to the
        // same vector, and so the same interrupt line. Its driver is
        // the keyboard's: both devices' bytes arrive at port 0x60, and
        // the controller's status says whose each one is, so one wait
        // and one read serve both.
        let route = madt.isa_route(12);
        if let Some(io) = io_apics.iter().find(|io| io.handles(route.gsi)) {
            io.route(route.gsi, KEYBOARD_VECTOR, route.polarity, route.trigger, cpu as u8); // the boot CPU: id 0 on every PC; 8 bits without interrupt remapping
            report.mouse_gsi = Some(route.gsi);
        }
        // COM1: ISA IRQ 4, for its transmit interrupt (K22). The port
        // asks for it only while programs' output waits (console.rs).
        // Not on the 32-bit PC (K175, k175-5b-2): there COM1 is the
        // terminal, its IRQ 4 the serial driver's, as the PL011's
        // interrupt is on AArch64, and the kernel writes polling.
        let route = madt.isa_route(4);
        if let Some(io) = io_apics.iter().find(|io| io.handles(route.gsi)).filter(|_| kernel_isa(4)) {
            io.route(route.gsi, SERIAL_VECTOR, route.polarity, route.trigger, cpu as u8);
            report.serial_gsi = Some(route.gsi);
            crate::console::transmit_by_interrupt();
        }
    }

    // What the hypervisor or the CPU states, if either does; else
    // measured (tsc-1). The PIT is read either way, so the log can show
    // both - but in a quick boot (`selftest=quick`, K259), where its
    // ~100 ms are a check like the self-tests left out, only when
    // nothing is stated.
    let (bus_hz, tsc_hz, source, measured) = apic::calibrate(crate::selftest::full());
    report.source = source;
    report.measured = measured;
    report.bus_hz = bus_hz;
    report.tsc_hz = tsc_hz;
    TSC_HZ.store(tsc_hz, core::sync::atomic::Ordering::Relaxed);
    BUS_HZ.store(bus_hz, core::sync::atomic::Ordering::Relaxed);
    TICK_TSC.store((tsc_hz / hz).max(1), Ordering::Relaxed);
    start_timer_here();
    report
}

// ---- The timer, one-shot (K24, journal entry 128) -----------------------
//
// Each CPU's local APIC timer interrupts once, and is set again at every
// interrupt: for its next tick (every TICK_TSC of the time-stamp
// counter, stepped from the last so that ticks do not drift), or sooner
// if a thread that went to sleep on this CPU is due before that. All in
// time-stamp counter steps, the clock's own (`arch::clock`).


/// A tick, in time-stamp counter steps.
static TICK_TSC: AtomicU64 = AtomicU64::new(0);
/// Per CPU: when its next tick is due, and what its timer is set for
/// now (that tick, or a sleeper's time before it). Only that CPU writes
/// them, with interrupts off - on a cache line of their own
/// (k252-wake-2): in two arrays by CPU, every CPU's tick wrote lines its
/// neighbours' next switch read (`resume_ticks`).
struct Timer {
    next_tick: AtomicU64,
    armed: AtomicU64,
}
static TIMER: [Padded<Timer>; MAX_CPUS] = [const { Padded::new(Timer { next_tick: AtomicU64::new(0), armed: AtomicU64::new(0) }) }; MAX_CPUS];

/// Sets this CPU's timer to interrupt when the time-stamp counter reads
/// `at` (at once if that is past).
fn set_timer_at(at: u64) {
    let steps = at.saturating_sub(super::tsc());
    let tsc_hz = TSC_HZ.load(Ordering::Relaxed).max(1);
    let count = u128::from(steps) * u128::from(BUS_HZ.load(Ordering::Relaxed)) / u128::from(tsc_hz);
    apic::set_timer(u32::try_from(count).unwrap_or(u32::MAX));
}

/// Starts the timer of the CPU this runs on: its first tick a tick from
/// now. On the boot CPU from `init`, on every other once it is ready to
/// be interrupted.
/// What S3 loses of the interrupt controllers (suspend-1): every
/// IOAPIC's redirection entries.
pub fn save_for_sleep() -> Vec<Vec<(u32, u32)>> {
    IO_APICS.lock().iter().map(|io| io.entries()).collect()
}

/// Every IOAPIC entry sent to the CPU with APIC id `apic_id` (suspend-2:
/// the boot CPU, while the others are parked); `restore_routes` puts
/// back what `save_for_sleep` read.
pub fn route_all_to(apic_id: u32) {
    for io in IO_APICS.lock().iter() {
        let moved: Vec<(u32, u32)> = io.entries().iter().map(|&(low, _)| (low, apic_id << 24)).collect();
        io.restore(&moved);
    }
}

pub fn restore_routes(saved: &[Vec<(u32, u32)>]) {
    for (io, entries) in IO_APICS.lock().iter().zip(saved) {
        io.restore(entries);
    }
}

/// After S3 (suspend-1), on the CPU that woke: the 8259s off again,
/// this CPU's local APIC on (in x2APIC mode if it was: `enable_local`
/// switches it), and its timer started. The IOAPICs' entries are put
/// back by `restore_routes`, once the other CPUs are back too.
///
/// # Safety
/// Interrupts off, back from S3 with the kernel's tables.
pub unsafe fn rearm_after_sleep() {
    // SAFETY: the caller's word; as at boot (`init`).
    unsafe { pic::disable() };
    rearm_this_cpu();
}

/// This CPU's local APIC on and its timer started: every CPU after S3.
pub fn rearm_this_cpu() {
    apic::enable_local(SPURIOUS_VECTOR);
    start_timer_here();
}

pub fn start_timer_here() {
    let cpu = super::cpu();
    let first = super::tsc() + TICK_TSC.load(Ordering::Relaxed);
    TIMER[cpu].next_tick.store(first, Ordering::Relaxed);
    TIMER[cpu].armed.store(first, Ordering::Relaxed);
    apic::start_timer(TIMER_VECTOR);
    set_timer_at(first);
}

/// The timer interrupted: a tick, or (before the tick) a sleeper's time.
/// The timer is set for the next tick first; waking sleepers then sets
/// it sooner if one is due before (`timer_wake_by`).
fn on_timer() {
    let cpu = super::cpu();
    let (ticks, next) = kernel64::gic::after_interrupt(TIMER[cpu].next_tick.load(Ordering::Relaxed), super::tsc(), TICK_TSC.load(Ordering::Relaxed));
    TIMER[cpu].next_tick.store(next, Ordering::Relaxed);
    TIMER[cpu].armed.store(next, Ordering::Relaxed);
    if next == NO_TICK {
        apic::stop_timer(); // ticks stopped (K72): a sleeper's, no tick
    } else {
        set_timer_at(next);
    }
    if ticks == 0 {
        interrupts::timer_early();
    } else {
        // One call however late: the tick count follows the counter, and
        // a late interrupt catches up (interrupts.rs).
        interrupts::timer_tick();
    }
}

/// No tick is due: a stopped CPU's `next_tick` (K72). An interrupt then
/// is early - a sleeper's - and counts no tick.
const NO_TICK: u64 = u64::MAX;

/// Stops this CPU's ticks while it idles (K72). The timer is left set
/// for nothing; the caller then sets it for its first sleeper, if any.
/// A one-shot APIC timer given a count of 0 stops.
pub fn stop_ticks() {
    let cpu = super::cpu();
    TIMER[cpu].next_tick.store(NO_TICK, Ordering::Relaxed);
    TIMER[cpu].armed.store(NO_TICK, Ordering::Relaxed);
    apic::stop_timer();
}

/// How long until this CPU's timer interrupts, in microseconds: its
/// next tick, or its first sleeper's time (K72), whichever it is set
/// for; u64::MAX if neither (an idle CPU with no sleeper). For the idle
/// loop's choice of state (idle-loop-1). With interrupts off.
pub fn time_to_timer_us() -> u64 {
    let armed = TIMER[super::cpu()].armed.load(Ordering::Relaxed);
    if armed == NO_TICK {
        return u64::MAX;
    }
    let steps = armed.saturating_sub(super::tsc());
    let hz = TSC_HZ.load(Ordering::Relaxed).max(1);
    u64::try_from(u128::from(steps) * 1_000_000 / u128::from(hz)).unwrap_or(u64::MAX)
}

/// Starts them again, the next a tick from now, unless the timer is set
/// sooner for a sleeper.
pub fn resume_ticks() {
    let cpu = super::cpu();
    if TIMER[cpu].next_tick.load(Ordering::Relaxed) != NO_TICK {
        return;
    }
    let next = super::tsc() + TICK_TSC.load(Ordering::Relaxed);
    TIMER[cpu].next_tick.store(next, Ordering::Relaxed);
    if next < TIMER[cpu].armed.load(Ordering::Relaxed) {
        TIMER[cpu].armed.store(next, Ordering::Relaxed);
        set_timer_at(next);
    }
}

/// Makes this CPU's timer interrupt by the time the clock reads `at`
/// (counter steps, `clock::counter_at`), if it is set for later. With
/// interrupts off.
pub fn timer_wake_by(at: u64) {
    let cpu = super::cpu();
    if at < TIMER[cpu].armed.load(Ordering::Relaxed) {
        TIMER[cpu].armed.store(at, Ordering::Relaxed);
        set_timer_at(at);
    }
}

/// Called by the IDT stub for every vector from 32 up, with interrupts
/// disabled. Must acknowledge the interrupt (EOI) or the local APIC will
/// deliver nothing more at this priority.
pub fn handle_interrupt(vector: u8) {
    // Its time is the CPU's, not the interrupted thread's (irq-time-1):
    // timed until just before `interrupt_done`, in every arm - and given
    // to the vector's kind (irq-time-3).
    interrupts::handler_entered_for(source_of(vector));
    // An idle CPU polling before its halt stops (k252-wake-1): this
    // interrupt's end may switch it to another thread, which must not
    // look polling to a CPU asking it to choose.
    crate::threads::end_poll();
    crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(vector));
    match vector {
        // EOI before `interrupt_done`, which may switch threads: the
        // APIC must be ready for the next interrupt even if this thread
        // does not run again for a while.
        TIMER_VECTOR => {
            on_timer();
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        KEYBOARD_VECTOR => {
            // Not even reading the device: that is the driver's job. The
            // kernel only tells it something happened.
            interrupts::KEYBOARD.fire();
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        SERIAL_VECTOR => {
            crate::console::transmit_ready();
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        IOMMU_VECTOR => {
            crate::iommu::faults();
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        v if (DEVICE_VECTOR_BASE..DEVICE_VECTOR_BASE + interrupts::DEVICE_LINES as u8).contains(&v) => {
            let n = usize::from(v - DEVICE_VECTOR_BASE);
            // A wired line (`wire_isa`) is switched off before the end
            // of the interrupt: a level-triggered one would otherwise
            // fire again at once, its device still asking.
            let source = interrupts::device_source(n);
            if source != 0 {
                set_masked(source - 1, true);
            }
            DEVICE_TAKEN[super::cpu()].fetch_add(1, Ordering::Relaxed);
            LINE_TAKEN[n].fetch_add(1, Ordering::Relaxed);
            if LEFT_LINE.compare_exchange(n + 1, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                LEFT_TAKEN_ON.store(super::cpu() + 1, Ordering::Release);
            }
            interrupts::device_fired(n);
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        RESCHEDULE_VECTOR => {
            interrupts::poked();
            apic::end_of_interrupt();
            interrupts::handler_left();
            interrupts::interrupt_done();
        }
        // No `interrupt_done`: nothing was made ready, and the CPU that
        // asked is waiting for this one with its interrupts off.
        TLB_VECTOR => {
            crate::tlb::answer();
            apic::end_of_interrupt();
            interrupts::handler_left();
        }
        // Returns once the machine is back from S3 and this CPU started
        // again; then the thread it interrupted goes on.
        // (Not on i686, which has no S3 yet: there unexpected.)
        #[cfg(target_arch = "x86_64")]
        PARK_VECTOR => {
            apic::end_of_interrupt();
            // Not timed: the machine's sleep is nobody's interrupt time.
            interrupts::handler_left();
            super::suspend::park_here();
        }
        // Spurious: nothing happened. Neither the APIC nor the masked
        // PICs expect an EOI for these.
        SPURIOUS_VECTOR => interrupts::handler_left(),
        v if (pic::VECTOR_BASE..pic::VECTOR_BASE + 16).contains(&v) => interrupts::handler_left(),
        _ => {
            kprintln!("[irq] unexpected interrupt {vector:#x}");
            apic::end_of_interrupt();
            interrupts::handler_left();
        }
    }
}

/// The kind of interrupt a vector is, for its time (irq-time-3): the
/// arms of `handle_interrupt`, in the same words.
fn source_of(vector: u8) -> kernel64::irqtime::Source {
    use kernel64::irqtime::Source;
    match vector {
        TIMER_VECTOR => Source::Timer,
        KEYBOARD_VECTOR => Source::Keyboard,
        SERIAL_VECTOR => Source::Serial,
        v if (DEVICE_VECTOR_BASE..DEVICE_VECTOR_BASE + interrupts::DEVICE_LINES as u8).contains(&v) => Source::Device,
        RESCHEDULE_VECTOR => Source::Reschedule,
        TLB_VECTOR => Source::Tlb,
        _ => Source::Other,
    }
}

/// The ISA interrupts the kernel keeps: the keyboard's (1), the mouse's
/// (12) and COM1's (4, K22) - but COM1's not on the 32-bit PC, where the
/// serial driver has it (K175, k175-5b-2).
fn kernel_isa(irq: u8) -> bool {
    matches!(irq, 1 | 12) || (irq == 4 && cfg!(target_arch = "x86_64"))
}

/// A line for ISA interrupt `irq`, wherever the MADT says it arrives,
/// with its polarity and trigger (K15: the SCI, which is level-
/// triggered and active low on most PCs, high on QEMU's). Switched off
/// until its program first waits, and after each time it fires until
/// the program waits again (`InterruptLine::rearm`): the program has
/// then dealt with the device. None if no I/O APIC has the input, or no
/// line is left.
pub fn wire_isa(irq: u8) -> Option<&'static interrupts::InterruptLine> {
    // The keyboard's, the mouse's and COM1's (K22) are the kernel's.
    if kernel_isa(irq) {
        return None;
    }
    let route = *ISA_ROUTES.lock().get(usize::from(irq))?;
    // One way to wire a GSI (k165-1): a GSI already wired - a PCI pin's
    // on the same input - gives the line it has, as `wire_gsi` does.
    wire_gsi(route.gsi, route.trigger == kernel64::acpi::Trigger::Level, route.polarity == kernel64::acpi::Polarity::ActiveLow)
}

/// A line for global system interrupt `gsi` asked for by number alone
/// (`InterruptController::wired`, K165, k165-1): signalled as the MADT
/// says where an ISA IRQ was overridden to it, else as `edge` says,
/// with the polarity that goes with it (`acpi::wired_signal`). Then as
/// `wire_gsi`.
pub fn wire_described(gsi: u32, edge: bool) -> Option<&'static interrupts::InterruptLine> {
    use kernel64::acpi::{Polarity, Trigger};
    let (trigger, polarity) = kernel64::acpi::wired_signal(&ISA_ROUTES.lock(), gsi, edge);
    wire_gsi(gsi, trigger == Trigger::Level, polarity == Polarity::ActiveLow)
}

/// Interrupt remapping (K27), at boot: every input routed so far given
/// an entry in the IOMMU's table, then - inputs masked meanwhile - the
/// unit's remapping switched on and the inputs rewritten to name their
/// entries, masked or not as they were. Before any device has been
/// given a message (devices.rs comes later): from then on `message`
/// asks the IOMMU for an entry too. Everything stays as it was, and
/// the reason is returned, if any part cannot be done before the switch.
/// How many inputs were remapped.
pub fn remap_interrupts() -> Result<usize, &'static str> {
    let io_apics = IO_APICS.lock();
    let ids: Vec<u8> = io_apics.iter().map(|io| io.id).collect();
    // Every PCI function's source: its own requester id, or the alias a
    // bridge to conventional PCI on its way up gives its messages. One
    // the walk cannot decide, and remapping stays off for the whole
    // machine: with a wrong source its interrupts would be refused, and
    // the device would silently stop working.
    let mut config = super::pci::Config;
    let devices = super::pci::scan(&mut config);
    let mut sources = Vec::new();
    for device in &devices {
        match kernel64::pci::interrupt_source(&mut config, &devices, device.address, 0) {
            Ok(source) => {
                if source != kernel64::vtd::Source::Exact(device.address.requester()) {
                    kprintln!("[iommu] {}: behind a bridge to conventional PCI - its interrupts from {source:?}", device.address);
                }
                sources.push((device.address.requester(), source));
            }
            Err(why) => {
                kprintln!("[iommu] {}: where its messages come from is not known - {why}", device.address);
                return Err("a device's interrupt source could not be worked out");
            }
        }
    }
    // Failed part way (a unit's table given, its first invalidation not
    // done), what was prepared is given up too.
    if let Err(why) = crate::iommu::prepare_remapping(&ids, sources) {
        crate::iommu::abandon_remapping();
        return Err(why);
    }
    let mut planned = Vec::new();
    for io in io_apics.iter() {
        let Some(source) = crate::iommu::io_apic_source(io.id) else {
            crate::iommu::abandon_remapping();
            return Err("the firmware does not name an I/O APIC");
        };
        for routed in io.routed() {
            let Some(index) = crate::iommu::interrupt_entry(Some(io.id), source, routed.cpu, routed.vector, routed.level) else {
                crate::iommu::abandon_remapping();
                return Err("an I/O APIC input could not be given an entry");
            };
            planned.push((io, routed, index));
        }
    }
    if !crate::iommu::rewrites_io_apics() {
        // AMD-Vi: the inputs stay as they are (their vectors are their
        // entries' indices); nothing to mask or rewrite.
        return if crate::iommu::start_remapping() {
            Ok(planned.len())
        } else {
            crate::iommu::abandon_remapping();
            Err("it did not switch remapping on")
        };
    }
    for (io, routed, _) in &planned {
        io.mask_input(routed.input);
    }
    if !crate::iommu::start_remapping() {
        // Still the old format: back as they were, and the entries
        // given up (k221-rest-2's seventh review, as AMD-Vi's).
        for (io, routed, _) in &planned {
            io.set_masked(io.gsi_base + routed.input, routed.masked);
        }
        crate::iommu::abandon_remapping();
        return Err("it did not switch remapping on");
    }
    for (io, routed, index) in &planned {
        io.write_remapped(*routed, *index);
    }
    Ok(planned.len())
}

/// A line for a PCI pin wired to global system interrupt `gsi` (K14),
/// with the trigger and polarity the firmware's routing gave. Pins share
/// lines - a board has a few for all its slots - so a GSI already wired
/// gives the line it has: each of its drivers waits on it, and each looks
/// at its own device when it fires. Switched off until a driver waits,
/// and after each time it fires (as `wire_isa`'s). None if no I/O APIC
/// has the input, the GSI is one of the kernel's own (an ISA line it
/// keeps), or no line is left.
pub fn wire_gsi(gsi: u32, level: bool, active_low: bool) -> Option<&'static interrupts::InterruptLine> {
    use kernel64::acpi::{Polarity, Trigger};
    // Held throughout: two drivers asking for one GSI at once get one
    // line, not two with the I/O APIC pointing at the second only.
    let io_apics = IO_APICS.lock();
    if let Some(line) = interrupts::wired_line(gsi + 1) {
        return Some(line);
    }
    // The keyboard's, the mouse's and COM1's GSIs are the kernel's.
    let kept = ISA_ROUTES.lock().iter().enumerate().any(|(irq, route)| kernel_isa(irq as u8) && route.gsi == gsi);
    if kept {
        return None;
    }
    let io = io_apics.iter().find(|io| io.handles(gsi))?;
    let (n, line) = interrupts::allocate_wired_line(gsi + 1)?;
    let (vector, cpu) = device_vector(n);
    let polarity = if active_low { Polarity::ActiveLow } else { Polarity::ActiveHigh };
    let trigger = if level { Trigger::Level } else { Trigger::Edge };
    io.route(gsi, vector, polarity, trigger, cpu);
    io.set_masked(gsi, true);
    Some(line)
}

/// Whether an I/O APIC has input `gsi` (platform-dev-1: a platform
/// device's line must be one).
pub fn gsi_exists(gsi: u32) -> bool {
    IO_APICS.lock().iter().any(|io| io.handles(gsi))
}

/// Where the MADT routes ISA IRQ `irq` (platform-dev-1: the timer's,
/// the keyboard's, COM1's and the mouse's GSIs are the kernel's).
pub fn isa_gsi(irq: u8) -> Option<u32> {
    ISA_ROUTES.lock().get(usize::from(irq)).map(|route| route.gsi)
}

/// Switches I/O APIC input `gsi` off or on.
pub fn set_masked(gsi: u32, masked: bool) {
    if let Some(io) = IO_APICS.lock().iter().find(|io| io.handles(gsi)) {
        io.set_masked(gsi, masked);
    }
}

// ---- The rate refined (tsc-2) -------------------------------------------
//
// When nobody states the TSC's rate, the PIT's windows give it to about
// 100 ppm under KVM (tsc-1): 8.6 seconds a day. The CMOS clock's seconds,
// over a few of them, give it to a few ppm: their edges are seen to a few
// microseconds, and 4 seconds between them make that a few millionths.

/// Seconds between the two edges.
const REFINE_SECONDS: u64 = 4;
/// The most a refined rate may differ from the PIT's: more than this is a
/// CMOS clock that is not keeping time, not a better answer.
const REFINE_MOST_PPM: i64 = 2000;
/// The most an edge's window may be, in microseconds; more, and the edge
/// is looked for again at the next second.
const EDGE_WORST_US: u64 = 50;
/// How sure the answer must be to be used, in ppm.
const REFINE_SURE_PPM: u64 = 20;

/// The TSC's rate refined against the CMOS clock (tsc-2), for a kernel
/// thread a few seconds after boot: two edges of its seconds, REFINE_SECONDS
/// apart, each found by sleeping until just before it and then reading
/// back to back. On success the clock counts on at the new rate from now
/// (`clock::refine_rate`, no jump), and the APIC timer's tick with it.
/// Returns what to log.
pub fn refine_tsc_rate() -> alloc::string::String {
    use alloc::format;
    use kernel64::tscrate;
    let old = TSC_HZ.load(Ordering::Relaxed).max(1);
    let us = |n: u64| old / 1_000_000 * n;
    let worst = us(EDGE_WORST_US);
    // An edge: first any edge, by sleeping a tick at a time - within a
    // tick (10 ms) of it; then the next one, a second on, closely.
    let edge_after = |coarse: u64, seconds: u64| -> Option<tscrate::Edge> {
        for extra in 0..4 {
            let due = coarse + old * (seconds + extra);
            let wake = due.saturating_sub(us(30_000));
            while super::tsc() < wake {
                crate::threads::sleep(1);
            }
            if let Some(edge) = super::cmos::second_edge(us(60_000), worst) {
                return Some(edge);
            }
        }
        None
    };
    // The first edge only roughly: a look each tick, asleep between.
    let Some(first) = super::cmos::second_changed_within(150) else {
        return format!("[clock] the TSC's rate not refined: the CMOS clock's seconds did not change");
    };
    let Some(a) = edge_after(first, 1) else {
        return format!("[clock] the TSC's rate not refined: no clear edge of the CMOS clock's seconds");
    };
    let Some(b) = edge_after(a.high, REFINE_SECONDS) else {
        return format!("[clock] the TSC's rate not refined: no clear second edge of the CMOS clock's seconds");
    };
    let seconds = tscrate::seconds_between(a, b, old);
    let Some((hz, sure)) = tscrate::from_edges(a, b, seconds) else {
        return format!("[clock] the TSC's rate not refined: the edges were out of order");
    };
    let off = tscrate::ppm(old, hz);
    if off.abs() > REFINE_MOST_PPM || sure > REFINE_SURE_PPM {
        return format!("[clock] the TSC's rate not refined: the CMOS clock gave {hz} Hz to within {sure} ppm, {off:+} ppm from the PIT's");
    }
    // The APIC timer's input clock was measured as a ratio to the TSC:
    // it keeps that ratio.
    let bus = BUS_HZ.load(Ordering::Relaxed);
    let bus = (u128::from(bus) * u128::from(hz) / u128::from(old)) as u64;
    let were_enabled = super::disable_interrupts();
    if !crate::clock::refine_rate(hz) {
        super::restore_interrupts(were_enabled);
        return format!("[clock] the TSC's rate not refined: the clock was refined already");
    }
    TSC_HZ.store(hz, Ordering::Relaxed);
    BUS_HZ.store(bus, Ordering::Relaxed);
    let tick = TICK_TSC.load(Ordering::Relaxed);
    TICK_TSC.store((u128::from(tick) * u128::from(hz) / u128::from(old)).max(1) as u64, Ordering::Relaxed);
    super::restore_interrupts(were_enabled);
    format!("[clock] the TSC's rate refined against the CMOS clock over {seconds} s: {hz} Hz, to within {sure} ppm; the PIT's was {off:+} ppm")
}

/// Whether kvmclock, when it gave the rate, said the TSC is stable on
/// every vCPU (tsc-2).
pub fn kvmclock_stable() -> bool {
    apic::kvmclock_stable()
}

/// The PIT windows the calibration took and kept, and their spread
/// (tsc-3): (taken of each length, short kept, long kept, spread ppm,
/// rough, how closely the windows used agreed).
pub fn pit_windows() -> (u64, u64, u64, u64, bool, Option<u64>) {
    apic::windows_kept()
}

/// The first physical address past this machine's (the review of
/// platform-dev-1): MAXPHYADDR, less AMD's C-bit and the bits SME/SEV
/// take, less TME-MK's key-id bits - `platform_check::x86_address_limit`
/// on what the CPU says.
pub fn address_limit() -> u64 {
    // core::arch::x86's on i686, which builds this file too by path (K175:
    // platform-dev-1's x86_64 name broke its build); the same instructions.
    #[cfg(target_arch = "x86")]
    use core::arch::x86::{__cpuid, __cpuid_count};
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    // CPUID is on every x86_64 CPU; leaves past the highest one the CPU
    // reports are not read.
    let extended = __cpuid(0x8000_0000).eax;
    let maxphyaddr = if extended >= 0x8000_0008 { (__cpuid(0x8000_0008).eax & 0xFF) as u8 } else { 0 };
    // AMD's encryption, only where it is on (the fourth review). SYSCFG
    // is read on a machine of its own only (a hypervisor need not have
    // it); SEV_STATUS is there wherever the leaf says SEV.
    let leaf = (extended >= 0x8000_001F).then(|| __cpuid(0x8000_001F)).map(|leaf| (leaf.eax, leaf.ebx));
    let guest = __cpuid(1).ecx & (1 << 31) != 0;
    // SAFETY: SYSCFG is there on an AMD CPU whose leaf says SME.
    let syscfg = leaf.filter(|&(eax, _)| eax & 1 != 0 && !guest).map(|_| unsafe { super::mmu::read_msr(0xC001_0010) });
    // SAFETY: SEV_STATUS is there where the leaf says SEV.
    let sev_status = leaf.filter(|&(eax, _)| eax & 2 != 0).map(|_| unsafe { super::mmu::read_msr(0xC001_0131) });
    let encryption = kernel64::platform_check::amd_encryption(leaf, syscfg, sev_status);
    let basic = __cpuid(0).eax;
    let tme = basic >= 7 && __cpuid_count(7, 0).ecx & (1 << 13) != 0;
    // IA32_TME_ACTIVATE (0x982), there when CPUID says TME: its key-id
    // bits [35:32], used once enabled (bit 1).
    let keyid_bits = if tme {
        // SAFETY: the MSR exists where CPUID.7.0:ECX[13] says TME.
        let activate = unsafe { super::mmu::read_msr(0x982) };
        if activate & 0b10 != 0 { ((activate >> 32) & 0xF) as u8 } else { 0 }
    } else {
        0
    };
    kernel64::platform_check::x86_address_limit(maxphyaddr, encryption, keyid_bits)
}
