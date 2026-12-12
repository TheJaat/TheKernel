//! The PC's hardware watchdog (K223): the ICH9's TCO timer - q35's,
//! and Intel PCs' since the ICH9 (2007). It counts down in 0.6 s
//! steps; reloaded (fed) it starts again; run out once it says so, run
//! out twice it resets the machine - unless GCS.NO_REBOOT is set, which
//! firmware leaves set, and QEMU's `-global ICH9-LPC.noreboot=on` (the
//! default is off) forces. The numbers: kernel64's `hangs::ich9`.
//!
//! Only the ICH9's LPC bridge (8086:2918) is used: other chipsets' TCO
//! is elsewhere, or not there, and a PC without one gets the first
//! layer alone (`kernel/watchdog.rs`).

use core::sync::atomic::{AtomicU16, Ordering};
use kernel64::pci::{Address, ConfigSpace};
use kernel64::hangs::{ich9, tco_steps};

use super::pci::Ports;
use super::port::{inw, outb, outw};

/// The TCO's first port; 0 when there is none (or not armed).
static TCO: AtomicU16 = AtomicU16::new(0);

fn lpc() -> Address {
    let (bus, device, function) = ich9::DEVICE;
    Address { bus, device, function }
}

/// Arms the TCO to reset the machine `ms` after its last feed. What it
/// is, or None if there is none here (or it could not be made to reset).
pub fn arm(ms: u64) -> Option<&'static str> {
    let mut config = Ports;
    if config.read32(lpc(), 0) != ich9::ID {
        return None;
    }
    let tco = ich9::tco_ports(config.read32(lpc(), ich9::PMBASE as u8), config.read32(lpc(), ich9::ACPI_CNTL as u8))?;
    // SAFETY (each port access below): the ICH9's TCO registers, at the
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
    let gcs = crate::mm::map_mmio(registers + ich9::GCS, 4) as *mut u32;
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

/// Held: its count stops (a kernel stopped in a debugger), until fed.
pub fn hold() {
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

/// The machine reset `ms` from now by the TCO; false if there is none.
pub fn reset_soon(ms: u64) -> bool {
    let tco = TCO.load(Ordering::Acquire);
    if tco == 0 {
        return false;
    }
    // SAFETY: the TCO's registers (as in `arm`).
    unsafe {
        outw(tco + ich9::TCO_TMR, tco_steps(ms));
        outw(tco + ich9::TCO1_STS, ich9::TCO1_TIMEOUT);
        outw(tco + ich9::TCO_RLD, 1);
    }
    true
}

/// With no TCO: the machine reset at once, through the PC's reset
/// control register (0xCF9). With one: nothing - it does it.
pub fn reset_now_if_no_hardware() {
    if TCO.load(Ordering::Acquire) != 0 {
        return;
    }
    // SAFETY: the PC's reset control register, "full reset"; the kernel
    // has stopped, nothing runs after it.
    unsafe { outb(0xCF9, 0x06) };
}
