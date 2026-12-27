//! The CPU's thermal sensors (K243) on AArch64. The CPU itself has
//! none the kernel can read: a board says where its sensors are in the
//! device tree's thermal zones (`thermal-zones`, each with a sensor's
//! phandle and its trip points), and each sensor is a device of its own.
//!
//! The one read here (k243-sensors-1) is SCMI's: a zone whose sensor is
//! the tree's SCMI sensor protocol node is read through the system
//! control processor (kernel64::scmi), over the shared memory transport
//! rung by an SMC or HVC (`arm,scmi-smc`), once a second by a thread of
//! its own - a call is a firmware call and a wait, never made at a tick
//! or with interrupts off - into THERMAL_INFO (`thermals::board_reading`)
//! as x86's sensors are. A SoC's own sensor (Qualcomm's TSENS, Rockchip's
//! TSADC, Broadcom's on a Raspberry Pi 4) needs a driver each, still
//! to come. QEMU's `virt` has no SCMI platform: the protocol is tested
//! on the host against a simulated one (kernel64::scmi's tests), and
//! aarch64-test boots a tree with an SCMI node whose call the firmware
//! refuses (NOT_SUPPORTED), which must be said and left.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use kernel64::devicetree::{FirmwareCall, Tree};
use kernel64::dtthermal::Zone;
use kernel64::scmi::{self, Channel, Mailbox};

use crate::irqlock::IrqLock;

#[derive(Clone, Copy, Default)]
pub struct Sensors {
    pub core: bool,
    pub package: bool,
    pub tj_max: u8,
}

pub fn sensors() -> Sensors {
    Sensors::default()
}

pub fn core_status() -> u64 {
    0
}

pub fn package_status() -> u64 {
    0
}

/// The most of an SCMI shared memory area mapped: a page or two is
/// what firmware gives; a message never needs more.
const SHMEM_MAPPED_MAX: u64 = 0x1_0000;

/// An SCMI channel's shared memory, mapped as device memory, rung by
/// the firmware call PSCI uses with the channel's function id.
struct SmcMailbox {
    base: u64,
    size: usize,
    call: FirmwareCall,
    function: u32,
}

// SAFETY: the mapping is the kernel's, never unmapped, and only the one
// thread that owns the mailbox touches it.
unsafe impl Send for SmcMailbox {}

impl Mailbox for SmcMailbox {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&mut self, offset: usize) -> u32 {
        debug_assert!(offset % 4 == 0 && offset + 4 <= self.size);
        // SAFETY: inside the mapped area (`Channel` keeps its offsets
        // under `size`), word-aligned; device memory, so volatile.
        unsafe { core::ptr::read_volatile((self.base + offset as u64) as *const u32) }
    }

    fn write(&mut self, offset: usize, value: u32) {
        debug_assert!(offset % 4 == 0 && offset + 4 <= self.size);
        // SAFETY: as `read`.
        unsafe { core::ptr::write_volatile((self.base + offset as u64) as *mut u32, value) }
    }

    fn ring(&mut self) -> bool {
        // The writes to the area seen before the platform is told.
        // SAFETY: a barrier only.
        unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
        // SAFETY: `function` passed `scmi::smc_function_ok` (scmi::find
        // refuses any other): a fast call owned by the SiP, an OEM or a
        // vendor hypervisor, never a PSCI or architecture function -
        // what Linux's smc transport makes, with no arguments.
        let answer = unsafe { smccc_fast_call(self.call, self.function) };
        // NOT_SUPPORTED is -1, as 32 bits or 64 (SMCCC 1.0's SMC32
        // calls return it in w0).
        answer as u32 != u32::MAX
    }

    fn pause(&mut self) {
        super::smp::delay_us(10);
    }
}

/// An SMCCC fast call with no arguments, by the conduit PSCI uses,
/// returning x0 (k243-sensors-1): SCMI's doorbell. Not smp::firmware,
/// whose contract is PSCI's functions.
///
/// # Safety
/// `function` must be an SMCCC fast call the firmware may be asked with
/// no arguments, one owned by the SiP, an OEM or a vendor hypervisor
/// (`scmi::smc_function_ok`): the firmware does what it is asked.
unsafe fn smccc_fast_call(call: FirmwareCall, function: u32) -> u64 {
    let answer: u64;
    // SAFETY: the caller's promise. SMCCC lets the firmware change x0
    // to x17 and no more, which is no more than a C function may
    // ("clobber_abi"); x1-x3 are zero, as a call with no arguments has.
    unsafe {
        match call {
            FirmwareCall::Hvc => core::arch::asm!(
                "hvc #0",
                inout("x0") u64::from(function) => answer, inout("x1") 0u64 => _, inout("x2") 0u64 => _, inout("x3") 0u64 => _,
                clobber_abi("C"), options(nostack),
            ),
            FirmwareCall::Smc => core::arch::asm!(
                "smc #0",
                inout("x0") u64::from(function) => answer, inout("x1") 0u64 => _, inout("x2") 0u64 => _, inout("x3") 0u64 => _,
                clobber_abi("C"), options(nostack),
            ),
        }
    }
    answer
}

/// How many readings in a row may be missed before the board's reading
/// is taken back (`thermals::board_lost`): `temp` and `sysinfo` then say
/// it is not read rather than show the last one as now.
const MISSES_KEPT: u32 = 3;

/// A zone read through SCMI: its name, its sensor and the sensor's
/// name and scale, and its limit in °C (0: none).
struct Watched {
    zone: String,
    sensor: u32,
    name: String,
    scale: i8,
    limit: u8,
}

/// What the probe found, for the reader thread.
struct Reader {
    channel: Channel<SmcMailbox>,
    zones: Vec<Watched>,
}

static READER: IrqLock<Option<Reader>> = IrqLock::new(None);

/// At boot, after the memory manager (k243-sensors-1): the tree's SCMI
/// node found and asked what it has. Returns each line to say, and for
/// each zone whose sensor is the SCMI node its name and what is done
/// with it ("read through SCMI (sensor 0, soc-thermal)"), for
/// kernel_main's zone lines. No SCMI node: nothing at all.
pub fn probe(tree: &Tree, call: Option<FirmwareCall>, zones: &[Zone]) -> (Vec<String>, Vec<(String, String)>) {
    let mut lines = Vec::new();
    let mut read = Vec::new();
    let described = match scmi::find(tree) {
        None => return (lines, read),
        Some(Err(why)) => {
            lines.push(format!("[scmi] {why} - not used"));
            return (lines, read);
        }
        Some(Ok(d)) => d,
    };
    let (function, (start, size)) = match described.transport {
        scmi::Transport::Smc { function, shmem } => (function, shmem),
        scmi::Transport::Other(why) => {
            lines.push(format!("[scmi] {}: {why}", described.node));
            return (lines, read);
        }
    };
    let at = format!("{} (smc id {function:#x}, shared memory at {start:#x}, {size} bytes)", described.node);
    let Some(call) = call else {
        lines.push(format!("[scmi] {at}: no PSCI conduit (the tree's psci method) to ring it with - not used"));
        return (lines, read);
    };
    let mapped = size.min(SHMEM_MAPPED_MAX);
    let Some(base) = crate::mm::try_map_mmio(start, mapped) else {
        lines.push(format!("[scmi] {at}: past this machine's physical addresses - not used"));
        return (lines, read);
    };
    let mut channel = Channel::new(SmcMailbox { base, size: mapped as usize, call, function });
    let version = match channel.version(scmi::BASE) {
        Ok(v) => v,
        Err(error) => {
            lines.push(format!("[scmi] {at}: {} - no SCMI sensors", error.describe()));
            return (lines, read);
        }
    };
    let protocols = match channel.protocols() {
        Ok(p) => p,
        Err(error) => {
            lines.push(format!("[scmi] {at}: SCMI {}.{}, its protocols not listed: {}", version.0, version.1, error.describe()));
            return (lines, read);
        }
    };
    let listed: Vec<String> = protocols.iter().map(|p| format!("{p:#x}")).collect();
    lines.push(format!("[scmi] {at}: SCMI {}.{}, protocols {}", version.0, version.1, if listed.is_empty() { String::from("none") } else { listed.join(" ") }));
    if protocols.contains(&scmi::PERFORMANCE) {
        // Said for K157's policy, which owns the CPUs' speed: the
        // domains whose limits a thermal policy may set.
        match scmi::domains(&mut channel) {
            Ok(domains) => {
                let said: Vec<String> = domains.iter().map(|d| format!("{}{}", d.name, if d.limits { " (limits may be set)" } else { "" })).collect();
                lines.push(format!("[scmi] performance domains: {}", if said.is_empty() { String::from("none") } else { said.join(", ") }));
            }
            Err(error) => lines.push(format!("[scmi] performance domains: {}", error.describe())),
        }
    }
    if !protocols.contains(&scmi::SENSOR) {
        return (lines, read);
    }
    let sensors = match scmi::sensors(&mut channel) {
        Ok((v, sensors)) => {
            let said: Vec<String> = sensors.iter().map(|s| format!("{} ({}{})", s.name, s.id, if s.is_temperature() { ", °C" } else { "" })).collect();
            lines.push(format!("[scmi] sensor protocol {}.{}: {} sensors - {}", v.0, v.1, sensors.len(), said.join(", ")));
            sensors
        }
        Err(error) => {
            lines.push(format!("[scmi] sensors: {}", error.describe()));
            return (lines, read);
        }
    };
    let mut watched = Vec::new();
    for zone in zones {
        if zone.sensor_phandle.is_none() || zone.sensor_phandle != described.sensor_phandle {
            continue;
        }
        let id = zone.sensor.as_ref().and_then(|(_, _, channel)| *channel);
        match id.and_then(|id| sensors.iter().find(|s| s.id == id)) {
            Some(s) if s.is_temperature() => {
                let limit = zone.limit_millicelsius().map_or(0, |m| m.div_euclid(1000).clamp(0, 255) as u8);
                read.push((zone.name.clone(), format!("read through SCMI (sensor {}, {})", s.id, s.name)));
                watched.push(Watched { zone: zone.name.clone(), sensor: s.id, name: s.name.clone(), scale: s.scale, limit });
            }
            Some(s) => read.push((zone.name.clone(), format!("its SCMI sensor {} ({}) is not a temperature - not read", s.id, s.name))),
            None => read.push((zone.name.clone(), String::from("its SCMI sensor is not one the platform describes - not read"))),
        }
    }
    if !watched.is_empty() {
        *READER.lock() = Some(Reader { channel, zones: watched });
    }
    (lines, read)
}

/// Once threads run: the zones read through SCMI read once a second by
/// a thread of their own, the first zone's reading kept as the
/// package's (THERMAL_INFO). Each zone's first reading said; a failed
/// reading said once, and again when it reads again. A platform that
/// stops answering costs a call's whole wait (`scmi::POLLS`), so it is
/// asked every 10 s instead, until it answers again; after MISSES_KEPT
/// missed readings of the first zone its old reading is taken back. A
/// firmware that refuses the call (NOT_SUPPORTED) is not asked again.
pub fn start() {
    let Some(mut reader) = READER.lock().take() else { return };
    crate::threads::spawn("scmi sensors", move || {
        let mut said: Vec<Option<bool>> = reader.zones.iter().map(|_| None).collect();
        let mut missed = 0u32;
        loop {
            let mut silent = false;
            let mut refused = false;
            let mut first_read = false;
            for (n, zone) in reader.zones.iter().enumerate() {
                match scmi::read_sensor(&mut reader.channel, zone.sensor).map(|v| scmi::millicelsius(v, zone.scale)) {
                    Ok(Some(milli)) => {
                        first_read |= n == 0;
                        if said[n] != Some(true) {
                            kprintln!("[thermal] zone {}: {} °C (SCMI sensor {})", zone.zone, kernel64::dtthermal::degrees(milli), zone.name);
                            said[n] = Some(true);
                        }
                        if n == 0 {
                            crate::thermals::board_reading(milli, zone.limit, &format!("zone {}", zone.zone));
                        }
                    }
                    Ok(None) => {
                        if said[n] != Some(false) {
                            kprintln!("[thermal] zone {}: SCMI sensor {} gave a reading no sensor could (out of range) - not kept", zone.zone, zone.name);
                            said[n] = Some(false);
                        }
                    }
                    Err(error) => {
                        silent |= matches!(error, scmi::Error::NoAnswer | scmi::Error::Busy | scmi::Error::Unsupported);
                        refused |= error == scmi::Error::Unsupported;
                        if said[n] != Some(false) {
                            kprintln!("[thermal] zone {}: SCMI sensor {} not read: {}", zone.zone, zone.name, error.describe());
                            said[n] = Some(false);
                        }
                    }
                }
                if silent {
                    break;
                }
            }
            if first_read {
                missed = 0;
            } else {
                missed = missed.saturating_add(1);
                if missed == MISSES_KEPT || refused {
                    crate::thermals::board_lost();
                    kprintln!("[thermal] zone {}: {missed} SCMI readings missed in a row - its temperature is not read now", reader.zones[0].zone);
                }
            }
            if refused {
                kprintln!("[thermal] SCMI: the firmware refuses the channel's call - the sensors are not read again");
                return;
            }
            crate::threads::sleep(crate::interrupts::HZ * if silent { 10 } else { 1 });
        }
    });
}
