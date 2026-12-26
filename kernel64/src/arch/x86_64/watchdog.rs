//! The PC's hardware watchdog (K223): the one the firmware's WDAT table
//! describes, whatever the chipset (watchdog-wdat-1; kernel64's `wdat`),
//! or else the ICH9's TCO timer, driven here.
//!
//! The TCO - q35's, and Intel PCs' since the ICH9 (2007) - counts down in 0.6 s
//! steps; reloaded (fed) it starts again; run out once it says so, run
//! out twice it resets the machine - unless GCS.NO_REBOOT is set, which
//! firmware leaves set, and QEMU's `-global ICH9-LPC.noreboot=on` (the
//! default is off) forces. The numbers: kernel64's `hangs::ich9`.
//!
//! Only the ICH9's LPC bridge (8086:2918) is used: other chipsets' TCO
//! is elsewhere, or not there, and a PC without one and without a WDAT
//! gets the first layer alone (`kernel/watchdog.rs`).

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicU32, AtomicU64, Ordering};
use kernel64::bootinfo::{BootInfo, MEMORY_LOADER, MEMORY_USABLE};
use kernel64::pci::{Address, ConfigSpace};
use kernel64::hangs::{ich9, pmu, tco_steps, HARDWARE_MS, TCO_STEP_MS};
use kernel64::smp::MAX_CPUS;
use kernel64::wdat::{Bad, Register, Registers, Space, Wdat};

use super::pci::Ports;
use super::port::{inb, inl, inw, outb, outl, outw};

// ---- the firmware's (WDAT) -------------------------------------------------

/// The firmware's watchdog: its instructions, and where each one's
/// register is mapped (0: a port).
struct Firmware {
    wdat: Wdat,
    mapped: Vec<u64>,
}

/// Set once, by `find`, never freed: read in the timer interrupt and by a
/// kernel that is stopping, where no lock may be taken.
static FIRMWARE: AtomicPtr<Firmware> = AtomicPtr::new(core::ptr::null_mut());
/// It runs, and is the one fed.
static FIRMWARE_ARMED: AtomicBool = AtomicBool::new(false);

/// The shortest time it may last: it is fed twice a second, and a host or
/// firmware may take a CPU away for longer than that.
const SHORTEST_MS: u64 = 4_000;

fn firmware() -> Option<&'static Firmware> {
    // SAFETY: null, or what `find` leaked.
    unsafe { FIRMWARE.load(Ordering::Acquire).as_ref() }
}

fn armed() -> Option<&'static Firmware> {
    firmware().filter(|_| FIRMWARE_ARMED.load(Ordering::Acquire))
}

impl Registers for Firmware {
    fn read(&self, n: usize, r: &Register) -> u32 {
        let port = r.address as u16;
        let at = self.mapped[n];
        // SAFETY: a register the firmware's table gives for the watchdog,
        // checked by `Wdat::parse`: a port, or device memory mapped by
        // `find`, aligned to its size.
        unsafe {
            match (r.space, r.bytes) {
                (Space::Port, 1) => u32::from(inb(port)),
                (Space::Port, 2) => u32::from(inw(port)),
                (Space::Port, _) => inl(port),
                (Space::Memory, 1) => u32::from((at as *const u8).read_volatile()),
                (Space::Memory, 2) => u32::from((at as *const u16).read_volatile()),
                (Space::Memory, _) => (at as *const u32).read_volatile(),
            }
        }
    }

    fn write(&self, n: usize, r: &Register, value: u32) {
        let port = r.address as u16;
        let at = self.mapped[n];
        // SAFETY: as in `read`.
        unsafe {
            match (r.space, r.bytes) {
                (Space::Port, 1) => outb(port, value as u8),
                (Space::Port, 2) => outw(port, value as u16),
                (Space::Port, _) => outl(port, value),
                (Space::Memory, 1) => (at as *mut u8).write_volatile(value as u8),
                (Space::Memory, 2) => (at as *mut u16).write_volatile(value as u16),
                (Space::Memory, _) => (at as *mut u32).write_volatile(value),
            }
        }
    }
}

/// Looks for the firmware's WDAT and reads it; arms nothing. Once, at
/// boot, where tables are read and memory is mapped.
pub fn find(info: &BootInfo) {
    use kernel64::acpi::Acpi;
    let memory = crate::mm::DirectMap;
    let Ok(table) = Acpi::new(&memory, info.acpi_rsdp).and_then(|acpi| acpi.find(&memory, b"WDAT")) else { return };
    let in_use = |at: u64, bytes: u64| {
        info.memory_map().iter().any(|r| matches!(r.kind, MEMORY_USABLE | MEMORY_LOADER) && at < r.base.saturating_add(r.length) && at + bytes > r.base)
    };
    let wdat = match Wdat::parse(&table.bytes, in_use) {
        Ok(wdat) => wdat,
        Err(Bad::Off) => {
            kprintln!("[watchdog] the firmware's watchdog (WDAT) is switched off by the firmware: not used");
            return;
        }
        Err(why) => {
            kprintln!("[watchdog] the firmware's watchdog (WDAT) is not used: {why:?}");
            return;
        }
    };
    if wdat.lasts(HARDWARE_MS) < SHORTEST_MS {
        kprintln!("[watchdog] the firmware's watchdog (WDAT) is not used: it lasts {} ms at most", wdat.lasts(HARDWARE_MS));
        return;
    }
    // A register past the machine's addresses: the watchdog is not
    // used (platform-dev-1: refused, not mapped somewhere else).
    let mapped: Option<Vec<u64>> = wdat
        .instructions
        .iter()
        .map(|i| match i.register.space {
            Space::Memory => crate::mm::try_map_mmio(i.register.address, u64::from(i.register.bytes)),
            Space::Port => Some(0),
        })
        .collect();
    let Some(mapped) = mapped else {
        kprintln!("[watchdog] the firmware's watchdog (WDAT) is not used: a register is past this machine's addresses");
        return;
    };
    FIRMWARE.store(Box::into_raw(Box::new(Firmware { wdat, mapped })), Ordering::Release);
}

/// Arms the PC's watchdog to reset the machine about `ms` after its last
/// feed: the firmware's, or the ICH9's TCO. What it is, and how long it
/// really lasts; None if there is none.
pub fn arm(ms: u64) -> Option<(&'static str, u64)> {
    if let Some(firmware) = firmware() {
        if firmware.wdat.did_reset(firmware) {
            kprintln!("[watchdog] the hardware watchdog reset the machine before this boot");
        }
        if firmware.wdat.start(firmware, ms) {
            FIRMWARE_ARMED.store(true, Ordering::Release);
            return Some(("the firmware's watchdog (ACPI's WDAT)", firmware.wdat.lasts(ms)));
        }
        kprintln!("[watchdog] the firmware's watchdog (WDAT) does not start, or would not reset the machine: not used");
    }
    arm_tco(ms).map(|what| (what, tco_ms(ms)))
}

/// Back from a sleep in which the chipset lost its power (S3): the one
/// that was armed, armed again. Before its next feed.
pub fn arm_again() {
    // Each CPU's counters were lost in the sleep: set again at each CPU's
    // next tick (nmi-watchdog-1).
    nmi_forget();
    let running = match armed() {
        Some(firmware) => {
            firmware.wdat.did_reset(firmware);
            let running = firmware.wdat.start(firmware, HARDWARE_MS);
            FIRMWARE_ARMED.store(running, Ordering::Release);
            HELD.store(false, Ordering::Relaxed);
            running
        }
        None if TCO.load(Ordering::Acquire) != 0 => arm_tco(HARDWARE_MS).is_some(),
        None => return,
    };
    match running {
        true => kprintln!("[watchdog] the hardware watchdog, held through the sleep, runs again"),
        false => kprintln!("[watchdog] the hardware watchdog did not start again after the sleep: from now on without"),
    }
}

// ---- the ICH9's TCO ----------------------------------------------------------

/// How long the TCO really lasts: two timeouts of its steps.
fn tco_ms(ms: u64) -> u64 {
    u64::from(tco_steps(ms)) * 2 * TCO_STEP_MS
}

/// The TCO's first port; 0 when there is none (or not armed).
static TCO: AtomicU16 = AtomicU16::new(0);
/// The chipset's GCS register, mapped the first time it is needed.
static GCS: AtomicU64 = AtomicU64::new(0);

fn lpc() -> Address {
    let (bus, device, function) = ich9::DEVICE;
    Address { bus, device, function }
}

/// Arms the TCO to reset the machine `ms` after its last feed. What it
/// is, or None if there is none here (or it could not be made to reset).
fn arm_tco(ms: u64) -> Option<&'static str> {
    let mut config = Ports;
    if config.read32(lpc(), 0) != ich9::ID {
        return None;
    }
    let tco = ich9::tco_ports(config.read32(lpc(), ich9::PMBASE as u8), config.read32(lpc(), ich9::ACPI_CNTL as u8))?;
    // SAFETY: each port access below: the ICH9's TCO registers, at the
    // ports its PMBASE places them; only this module touches them.
    unsafe {
        // Did the TCO reset the machine last time? (The bit is in the
        // chipset's always-on well on a PC; an emulator may clear it.)
        let second = inw(tco + ich9::TCO2_STS);
        if second & ich9::TCO2_SECOND_TO != 0 {
            kprintln!("[watchdog] the hardware watchdog reset the machine before this boot");
        }
        outw(tco + ich9::TCO2_STS, ich9::TCO2_SECOND_TO | ich9::TCO2_BOOT);
        outw(tco + ich9::TCO1_STS, ich9::TCO1_TIMEOUT);
        let steps = tco_steps(ms);
        outw(tco + ich9::TCO_TMR, steps);
        outw(tco + ich9::TCO_RLD, 1);
        let control = inw(tco + ich9::TCO1_CNT);
        outw(tco + ich9::TCO1_CNT, control & !ich9::TCO1_HALT);
    }
    TCO.store(tco, Ordering::Release);
    // Then NO_REBOOT off, in the chipset's registers: without that the
    // second timeout does nothing, and an armed TCO would be a lie. Not
    // before the timer is reloaded: it has run since the machine started
    // (firmware does not hold it), and one timeout may already be counted.
    let Some(registers) = ich9::chipset_registers(config.read32(lpc(), ich9::RCBA as u8)) else {
        hold();
        TCO.store(0, Ordering::Release);
        return None;
    };
    if GCS.load(Ordering::Relaxed) == 0 {
        GCS.store(crate::mm::map_mmio(registers + ich9::GCS, 4), Ordering::Relaxed);
    }
    let gcs = GCS.load(Ordering::Relaxed) as *mut u32;
    // SAFETY: the chipset's GCS register, just mapped (uncached); 32
    // bits, aligned.
    unsafe { gcs.write_volatile(gcs.read_volatile() & !ich9::GCS_NO_REBOOT) };
    // SAFETY: GCS read back: did it take?
    if unsafe { gcs.read_volatile() } & ich9::GCS_NO_REBOOT != 0 {
        kprintln!("[watchdog] the TCO's NO_REBOOT stays set: not used");
        hold();
        TCO.store(0, Ordering::Release);
        return None;
    }
    Some("the ICH9's TCO timer")
}

/// Fed: its count starts again (and a hold ends).
pub fn feed() {
    // The NMI watchdog's hold ends too (nmi-watchdog-1): one load a feed.
    if NMI_HELD.load(Ordering::Relaxed) {
        NMI_HELD.store(false, Ordering::Relaxed);
    }
    if let Some(firmware) = armed() {
        if HELD.swap(false, Ordering::Relaxed) {
            firmware.wdat.go_on(firmware);
        }
        firmware.wdat.feed(firmware);
        return;
    }
    let tco = TCO.load(Ordering::Acquire);
    if tco == 0 {
        return;
    }
    // SAFETY: the TCO's registers (as in `arm`).
    unsafe {
        let control = inw(tco + ich9::TCO1_CNT);
        if control & ich9::TCO1_HALT != 0 {
            outw(tco + ich9::TCO1_CNT, control & !ich9::TCO1_HALT);
        }
        // A first timeout already counted is forgotten too.
        outw(tco + ich9::TCO1_STS, ich9::TCO1_TIMEOUT);
        outw(tco + ich9::TCO_RLD, 1);
    }
}

/// The firmware's is held: its next feed lets it go on. (The TCO's own
/// register says it; the firmware's may have no way to ask.)
static HELD: AtomicBool = AtomicBool::new(false);

/// Held: its count stops (a kernel stopped in a debugger, a machine about
/// to sleep), until fed.
pub fn hold() {
    // The NMI watchdog held as well (nmi-watchdog-1): a kernel stopped in
    // gdb, or CPUs parked for a sleep with their interrupts off, have no
    // ticks and are not hung.
    NMI_HELD.store(true, Ordering::Relaxed);
    if let Some(firmware) = armed() {
        firmware.wdat.stop(firmware);
        HELD.store(true, Ordering::Relaxed);
        return;
    }
    let tco = TCO.load(Ordering::Acquire);
    if tco == 0 {
        return;
    }
    // SAFETY: the TCO's registers (as in `arm`).
    unsafe {
        let control = inw(tco + ich9::TCO1_CNT);
        outw(tco + ich9::TCO1_CNT, control | ich9::TCO1_HALT);
    }
}

/// The machine reset about `ms` from now by the hardware: in how long
/// really. None if there is none.
pub fn reset_soon(ms: u64) -> Option<u64> {
    if let Some(firmware) = armed() {
        firmware.wdat.set(firmware, ms);
        return Some(firmware.wdat.lasts(ms));
    }
    let tco = TCO.load(Ordering::Acquire);
    if tco == 0 {
        return None;
    }
    // SAFETY: the TCO's registers (as in `arm`).
    unsafe {
        outw(tco + ich9::TCO_TMR, tco_steps(ms));
        outw(tco + ich9::TCO1_STS, ich9::TCO1_TIMEOUT);
        outw(tco + ich9::TCO_RLD, 1);
    }
    Some(tco_ms(ms))
}

/// With no hardware watchdog: the machine reset at once, through the PC's reset
/// control register (0xCF9). With one: nothing - it does it.
pub fn reset_now_if_no_hardware() {
    if armed().is_some() || TCO.load(Ordering::Acquire) != 0 {
        return;
    }
    // SAFETY: the PC's reset control register, "full reset"; the kernel
    // has stopped, nothing runs after it.
    unsafe { outb(0xCF9, 0x06) };
}

// ---- the NMI watchdog (nmi-watchdog-1) -------------------------------------
//
// Each CPU's general counter 0 counts its unhalted cycles and raises an
// NMI when it overflows (kernel64's `hangs::pmu`): the kernel's
// `watchdog::on_nmi` then looks at that CPU's own beat. Set up on each
// CPU at its first tick once watching has begun (`nmi_arm_here`), and
// again after a sleep. Intel's architectural counters (CPUID leaf 0xA),
// or AMD's own (k223-arm-1: `pmu::amd`, chosen by CPUID); under TCG there
// are none.

/// How the counter NMI is named in the log (the kernel's `watchdog.rs`).
pub const NMI_WHAT: &str = "performance-counter NMI";
pub const NMI_EVERY: &str = "each CPU's performance counter raises an NMI";

/// Planned (`nmi_plan`): the counter below is there and used.
static NMI_PLANNED: AtomicBool = AtomicBool::new(false);
/// The counter `nmi_plan` chose (`pmu::Counter`), kept as atomics: read
/// in NMIs, where no lock may be taken.
static NMI_CONTROL: AtomicU32 = AtomicU32::new(0);
static NMI_COUNTER: AtomicU32 = AtomicU32::new(0);
static NMI_EVENT: AtomicU64 = AtomicU64::new(0);
static NMI_WIDTH: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// The global control and status-clear MSRs (`pmu::Global`), 0 if none.
static NMI_GLOBAL_CONTROL: AtomicU32 = AtomicU32::new(0);
static NMI_GLOBAL_CLEAR: AtomicU32 = AtomicU32::new(0);
static NMI_PRELOAD: AtomicU64 = AtomicU64::new(0);
/// Per CPU: its counter is set and its NMI on.
static NMI_ARMED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Held (`hold`): an NMI is taken and the counter set again, but no CPU
/// is judged.
static NMI_HELD: AtomicBool = AtomicBool::new(false);

/// The counter to use: Intel's architectural counter 0, or AMD's
/// (k223-arm-1) - or why there is none.
fn nmi_counter_choice() -> Result<pmu::Counter, &'static str> {
    use core::arch::x86_64::__cpuid;
    // CPUID is always there on x86_64 (and safe to call).
    let leaf0 = __cpuid(0);
    if pmu::amd::is_amd(leaf0.ebx, leaf0.edx, leaf0.ecx) {
        // AMD has no leaf 0xA: its core counters are always there (the
        // legacy four since the K7), the leaves say which MSRs.
        let max_extended = __cpuid(0x8000_0000).eax;
        let ext_ecx = if max_extended >= 0x8000_0001 { __cpuid(0x8000_0001).ecx } else { 0 };
        let perfmon_eax = if max_extended >= 0x8000_0022 { __cpuid(0x8000_0022).eax } else { 0 };
        let counter = pmu::amd::choose(max_extended, ext_ecx, perfmon_eax);
        // A hypervisor that offers no counters (KVM with its PMU off)
        // still answers the MSRs - reads 0, writes dropped - so the count
        // is written and read back, counting stopped, before it is used.
        // SAFETY: AMD's counter MSRs exist on every AMD x86_64 CPU (the
        // legacy ones since the K7; the core ones where 0x8000_0001 said
        // so); this CPU's, counting stopped first.
        let kept = unsafe {
            super::mmu::write_msr(counter.control, 0);
            super::mmu::write_msr(counter.counter, 0x5A5A);
            let kept = super::mmu::read_msr(counter.counter) == 0x5A5A;
            super::mmu::write_msr(counter.counter, 0);
            kept
        };
        return if kept { Ok(counter) } else { Err("AMD's performance counters keep nothing written to them (none offered by the hypervisor)") };
    }
    if leaf0.eax < 0xA {
        return Err("the CPU describes no performance counters (CPUID leaf 0xA)");
    }
    // Leaf 0xA is within the maximum leaf.
    let leaf = __cpuid(0xA);
    let arch = pmu::decode(leaf.eax, leaf.ebx).map_err(|missing| match missing {
        pmu::Missing::NoCounters => "no architectural performance counters (an emulated CPU, or none offered by the hypervisor)",
        pmu::Missing::NoGeneral => "no general performance counter",
        pmu::Missing::NoCycles => "the counters do not count cycles",
        pmu::Missing::Width => "the counters' width is not as described",
    })?;
    Ok(pmu::intel(arch))
}

/// Looks at the CPU's counters, once, on the first CPU: how often each
/// CPU's NMI will come, in ms, or why there will be none.
pub fn nmi_plan() -> Result<u64, &'static str> {
    let counter = nmi_counter_choice()?;
    let tsc_hz = super::platform::tsc_hz();
    if tsc_hz == 0 {
        return Err("the TSC's rate is not known");
    }
    let period = pmu::period_for(&counter, tsc_hz, pmu::NMI_MS);
    let (global_control, global_clear) = counter.global.registers().unwrap_or((0, 0));
    NMI_CONTROL.store(counter.control, Ordering::Relaxed);
    NMI_COUNTER.store(counter.counter, Ordering::Relaxed);
    NMI_EVENT.store(counter.event, Ordering::Relaxed);
    NMI_WIDTH.store(counter.width, Ordering::Relaxed);
    NMI_GLOBAL_CONTROL.store(global_control, Ordering::Relaxed);
    NMI_GLOBAL_CLEAR.store(global_clear, Ordering::Relaxed);
    NMI_PRELOAD.store(pmu::preload(period, counter.width), Ordering::Relaxed);
    NMI_PLANNED.store(true, Ordering::Release);
    Ok(pmu::period_ms(period, tsc_hz))
}

/// This CPU's counter set and its NMI on, if there is a plan and it is
/// not on yet: a load and nothing more at every later tick. In the timer
/// interrupt (interrupts off), on the CPU `cpu`.
pub fn nmi_arm_here(cpu: usize) {
    let Some(armed) = NMI_ARMED.get(cpu) else { return };
    if !NMI_PLANNED.load(Ordering::Acquire) || armed.load(Ordering::Relaxed) {
        return;
    }
    let (control, counter) = (NMI_CONTROL.load(Ordering::Relaxed), NMI_COUNTER.load(Ordering::Relaxed));
    let (global, clear) = (NMI_GLOBAL_CONTROL.load(Ordering::Relaxed), NMI_GLOBAL_CLEAR.load(Ordering::Relaxed));
    // SAFETY: the counter MSRs `nmi_plan` found (Intel's leaf 0xA said
    // version >= 1 with a general counter; AMD's are always there, and
    // kept what was written); this CPU's own, with its interrupts off.
    // Counter 0 is used by nothing else in the kernel. Stopped before it
    // is set, started last.
    unsafe {
        super::mmu::write_msr(control, 0);
        super::mmu::write_msr(counter, NMI_PRELOAD.load(Ordering::Relaxed));
        super::apic::performance_nmi();
        if global != 0 {
            super::mmu::write_msr(clear, 1);
            let now = super::mmu::read_msr(global);
            super::mmu::write_msr(global, now | 1);
        }
        super::mmu::write_msr(control, NMI_EVENT.load(Ordering::Relaxed));
    }
    armed.store(true, Ordering::Relaxed);
}

/// This CPU's counter stopped and its NMI masked, before a hibernation
/// image is restored over this kernel (nmi-watchdog-1's review): from
/// `enter` on, the restore's own tables map neither this kernel's IDT
/// nor its NMI handler, and `cli` does not hold an NMI back - a counter
/// overflowing while the image is copied (at most 2^31 cycles, about
/// 0.7 s, on Intel; 2 s of them on AMD) would fault on the IDT, then
/// double-fault, and reset the machine with the hibernated session lost.
/// Interrupts off, on the one CPU a restore runs on. Nothing if this
/// CPU's counter was never set.
pub fn nmi_off_here(cpu: usize) {
    let Some(armed) = NMI_ARMED.get(cpu) else { return };
    if !NMI_PLANNED.load(Ordering::Acquire) || !armed.load(Ordering::Relaxed) {
        return;
    }
    let (global, clear) = (NMI_GLOBAL_CONTROL.load(Ordering::Relaxed), NMI_GLOBAL_CLEAR.load(Ordering::Relaxed));
    // SAFETY: the counter MSRs and the APIC entry `nmi_arm_here` set on
    // this CPU; stopped first, so no overflow can come while the entry is
    // being masked.
    unsafe {
        super::mmu::write_msr(NMI_CONTROL.load(Ordering::Relaxed), 0);
        if global != 0 {
            let now = super::mmu::read_msr(global);
            super::mmu::write_msr(global, now & !1);
            super::mmu::write_msr(clear, 1);
        }
    }
    super::apic::performance_masked();
    armed.store(false, Ordering::Relaxed);
}

/// Every CPU's counter taken as not set (nmi-watchdog-1's review), so
/// each sets its own again at its next tick (`nmi_arm_here`): after a
/// hibernated image is resumed, whose `NMI_ARMED` says what the saving
/// boot had - the restoring boot stopped its counter before the copy
/// (`nmi_off_here`), or never had one (`nmi_watchdog=0`, no PMU), so a
/// `true` here would leave CPU 0 unwatched for good.
pub fn nmi_forget() {
    for armed in NMI_ARMED.iter() {
        armed.store(false, Ordering::Relaxed);
    }
}

/// CPU `cpu`'s counter taken as not set, so it sets it again at its next
/// tick: a parked CPU started again by INIT-SIPI (after S3, or a
/// hibernation's snapshot or resume - k245-smp-1), whose local APIC the
/// INIT reset, the counter's entry masked with it.
pub fn nmi_forget_cpu(cpu: usize) {
    if let Some(armed) = NMI_ARMED.get(cpu) {
        armed.store(false, Ordering::Relaxed);
    }
}

/// An NMI on `cpu`: true if its counter overflowed - it is set again and
/// its entry unmasked, and the NMI was the watchdog's. Lock-free: in an
/// NMI. A CPU whose counter is not set never claims one (an NMI from
/// QEMU's monitor, or the dump's, is not the counter's).
pub fn nmi_counter(cpu: usize) -> bool {
    if !NMI_ARMED.get(cpu).is_some_and(|armed| armed.load(Ordering::Relaxed)) {
        return false;
    }
    let counter = NMI_COUNTER.load(Ordering::Relaxed);
    // SAFETY: this CPU's counter, set by `nmi_arm_here` (as there).
    let value = unsafe { super::mmu::read_msr(counter) };
    if !pmu::overflowed(value, NMI_WIDTH.load(Ordering::Relaxed)) {
        return false;
    }
    let clear = NMI_GLOBAL_CLEAR.load(Ordering::Relaxed);
    // SAFETY: as in `nmi_arm_here`. Set again before the entry is
    // unmasked, so the next NMI is a whole period away.
    unsafe {
        super::mmu::write_msr(counter, NMI_PRELOAD.load(Ordering::Relaxed));
        if clear != 0 {
            super::mmu::write_msr(clear, 1);
        }
    }
    super::apic::performance_nmi();
    true
}

/// Held (`hold`): a kernel in gdb, or a machine about to sleep.
pub fn nmi_held() -> bool {
    NMI_HELD.load(Ordering::Relaxed)
}
