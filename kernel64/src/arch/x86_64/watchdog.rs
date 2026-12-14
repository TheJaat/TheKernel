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
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicU64, Ordering};
use kernel64::bootinfo::{BootInfo, MEMORY_LOADER, MEMORY_USABLE};
use kernel64::pci::{Address, ConfigSpace};
use kernel64::hangs::{ich9, tco_steps, HARDWARE_MS, TCO_STEP_MS};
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
    let mapped = wdat
        .instructions
        .iter()
        .map(|i| match i.register.space {
            Space::Memory => crate::mm::map_mmio(i.register.address, u64::from(i.register.bytes)),
            Space::Port => 0,
        })
        .collect();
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
