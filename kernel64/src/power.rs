//! Switching the machine off and resetting it: what the kernel hands on.
//!
//! The kernel does not switch the machine off itself. It finds out how
//! this machine is switched off, and gives exactly that - and nothing
//! more - to init, which gives it to a program, `power`, that does it
//! when init asks. The same pattern as a disk: the kernel knows where
//! the controls are, a program in user space knows what to do with them.
//!
//! On a PC the controls are ACPI's: I/O ports, named by the FADT, and
//! values to write to them, in the DSDT. The values are AML - ACPI's
//! byte code, which the firmware writes and which may be anything - so
//! they are `power`'s to read, not the kernel's: a mistake in reading
//! them costs a crashed program, not a crashed kernel. The kernel reads
//! only the FADT (fixed fields, like the MADT it already reads), and
//! hands on: the DSDT as read-only memory, and a handle to each port
//! the FADT names for this - the PM1 control registers, the SMI command
//! port (which switches the chipset into ACPI mode), and the reset
//! register (or 0xCF9, the PC's reset control register, if the FADT
//! names none). `power` cannot touch any other port.
//!
//! On AArch64 the controls are PSCI calls, SYSTEM_OFF and SYSTEM_RESET,
//! and only exception level 1 can make them (`hvc` and `smc` are not
//! allowed at level 0). So the kernel hands on a power handle, which
//! lets its holder make those two calls and nothing else
//! (abi::call::POWER).

use abi::{power, PowerInfo};
use kernel64::cap::Rights;

use crate::ipc::{self, Object};

/// The PC's reset control register: writing 0x06 to it resets the
/// whole machine ("hard reset", CPU and chipset). Every PC chipset
/// since the 1990s has it.
#[cfg(target_arch = "x86_64")]
const RESET_CONTROL: (u16, u8) = (0xCF9, 0x06);

/// Reads the FADT and the DSDT, and sends init a "power" message with
/// their ports and memory. Says why not, if it cannot.
#[cfg(target_arch = "x86_64")]
pub fn offer(to_init: &Object, rsdp: u64) {
    use alloc::sync::Arc;
    use kernel64::acpi::{read_table, Acpi, Fadt};
    use kernel64::paging::Flags;

    use crate::memory_object::MemoryObject;

    let memory = crate::mm::DirectMap;
    let found = Acpi::new(&memory, rsdp)
        .and_then(|acpi| acpi.find(&memory, b"FACP"))
        .and_then(|table| Fadt::parse(&table))
        .and_then(|fadt| Ok((fadt, read_table(&memory, fadt.dsdt)?)));
    let (fadt, dsdt) = match found {
        Ok((fadt, dsdt)) if &dsdt.signature() == b"DSDT" => (fadt, dsdt),
        Ok(_) => return kprintln!("[acpi] power: the FADT's DSDT is not a DSDT - no power control"),
        Err(error) => return kprintln!("[acpi] power: {error} - no power control"),
    };
    let (reset_port, reset_value) = fadt.reset.unwrap_or(RESET_CONTROL);
    let info = PowerInfo {
        kind: power::ACPI,
        dsdt: dsdt.address,
        dsdt_length: dsdt.bytes.len() as u32,
        pm1a_control: fadt.pm1a_control,
        pm1b_control: fadt.pm1b_control,
        pm1_control_length: fadt.pm1_control_length,
        smi_command: if fadt.acpi_enable == 0 { 0 } else { fadt.smi_command },
        acpi_enable: fadt.acpi_enable,
        reset_port,
        reset_value,
        reset_from_fadt: fadt.reset.is_some(),
        pm1a_event: fadt.pm1a_event,
        pm1b_event: fadt.pm1b_event,
        pm1_event_length: fadt.pm1_event_length,
        sci: 0, // below, once its line is routed
        ssdts: 0, // below
        ec_data: 0, // below
        ec_command: 0,
    };
    // The SCI and the event registers (K15): the power button. Only
    // with an event block in I/O space and a line for the SCI.
    let sci = (fadt.pm1a_event != 0 && fadt.sci != 0 && fadt.sci < 16)
        .then(|| crate::arch::platform::wire_isa(fadt.sci as u8))
        .flatten();
    let info = PowerInfo { sci: if sci.is_some() { fadt.sci } else { 0 }, ..info };
    // The DSDT: firmware memory, ordinary RAM, read only - the handle
    // carries READ and not WRITE, so it can be mapped only so, by
    // whoever it is passed on to (init copies it for `power`: DUPLICATE
    // and TRANSFER, which copies keep no more of than this).
    let table = MemoryObject::device(dsdt.address, dsdt.bytes.len() as u64, Flags::NONE);
    let read = Rights(abi::rights::READ | abi::rights::DUPLICATE | abi::rights::TRANSFER);
    let mut handles = alloc::vec![(Object::Memory(Arc::new(table)), read)];
    // The SSDTs (thermal-1): the rest of the firmware's AML - thermal
    // zones, batteries, most of a laptop's devices. All copied into one
    // object, one table after another from its first byte, so `power`
    // needs no addresses and they cost one handle however many there
    // are: a message carries at most MESSAGE_HANDLES_MAX, and a handle
    // each overflowed it on any laptop (5 to 15 SSDTs). Read only.
    let ssdts: alloc::vec::Vec<_> = Acpi::new(&memory, rsdp).map(|acpi| acpi.find_all(&memory, b"SSDT")).unwrap_or_default();
    let ssdts = &ssdts[..ssdts.len().min(PowerInfo::SSDTS_MAX)];
    let total: usize = ssdts.iter().map(|t| t.bytes.len()).sum();
    let page = kernel64::memory::addr::PAGE_SIZE as usize;
    let mut count = 0u8;
    // Room for it: without the SSDTs the handles are at most the limit
    // (PM1b, SMI, the SCI and both event blocks: 8); a machine with all
    // of them gets its sleep and button, and no thermal zones.
    let room = PowerInfo { ssdts: 1, ..info }.handles() <= abi::MESSAGE_HANDLES_MAX as usize;
    if !ssdts.is_empty() && !room {
        kprintln!("[acpi] power: no handle left for the SSDTs - their thermal zones and batteries are not read");
    } else if let Some(copy) = (!ssdts.is_empty()).then(|| MemoryObject::new(total.div_ceil(page) as u64)).flatten() {
        let frames = copy.frames();
        let mut at = 0usize;
        for table in ssdts {
            for chunk in table.bytes.chunks(page) {
                // A chunk may cross into the next frame: copied in up
                // to two parts, each inside one frame.
                let mut done = 0;
                while done < chunk.len() {
                    let (frame, offset) = (frames[(at + done) / page], (at + done) % page);
                    let n = (page - offset).min(chunk.len() - done);
                    // SAFETY: the object's own new frame, through the
                    // direct map; `offset + n` is at most a page.
                    unsafe { core::ptr::copy_nonoverlapping(chunk[done..].as_ptr(), kernel64::memory::addr::phys_to_virt(frame).as_mut_ptr::<u8>().add(offset), n) };
                    done += n;
                }
                at += chunk.len();
            }
            count += 1;
        }
        handles.push((Object::Memory(Arc::new(copy)), read));
    }
    let info = PowerInfo { ssdts: count, ..info };
    // The embedded controller (ec-1): its two ports, so that `power`
    // can read the regions AML reads it through (most laptops' `_TMP`
    // and `_BST`). If there is room after the SSDTs.
    let (ec_data, ec_command, ec_from) = embedded_controller(&memory, rsdp, &dsdt.bytes, ssdts);
    let with_ec = PowerInfo { ec_data, ec_command, ..info };
    let info = match ec_from {
        Some(_) if with_ec.handles() <= abi::MESSAGE_HANDLES_MAX as usize => with_ec,
        Some(_) => {
            kprintln!("[acpi] power: no handle left for the embedded controller's ports - its regions are not read");
            info
        }
        None => info,
    };
    // The ports: ranges that touch are one handle (`port_ranges`), so
    // that a laptop's fit in a message.
    let (ranges, n) = info.port_ranges();
    for &(first, end) in &ranges[..n] {
        handles.push((Object::IoPorts(first..end), Rights::ALL));
    }
    if let Some(line) = sci {
        handles.push((Object::Interrupt(line), Rights::ALL));
    }
    debug_assert_eq!(handles.len(), info.handles());

    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, handles) {
        Ok(()) => kprintln!(
            "[acpi] power: PM1a control {:#x}{}, reset {:#x} <- {:#x}{}, DSDT {} bytes at {:#x}, {} SSDTs{}{} - handed to init",
            info.pm1a_control,
            if info.pm1b_control != 0 { alloc::format!(", PM1b control {:#x}", info.pm1b_control) } else { alloc::string::String::new() },
            info.reset_port,
            info.reset_value,
            if info.reset_from_fadt { "" } else { " (the PC's; the FADT names none)" },
            info.dsdt_length,
            info.dsdt,
            info.ssdts,
            match (info.ec_data, ec_from) {
                (0, _) | (_, None) => alloc::string::String::new(),
                (_, Some(from)) => alloc::format!(", EC {:#x}/{:#x} ({from})", info.ec_data, info.ec_command),
            },
            if info.sci != 0 { alloc::format!(", SCI on IRQ {}, PM1a events {:#x}", info.sci, info.pm1a_event) } else { alloc::string::String::new() },
        ),
        Err(error) => kprintln!("[acpi] power: could not hand it to init: {error:?}"),
    }
}

/// The embedded controller's data and command ports, and where they
/// came from: the ECDT's (its registers in I/O space), or - when a
/// table names a PNP0C09 device, as a laptop's DSDT does, and there is
/// no ECDT - the PC's 0x62 and 0x66, which `power` checks against the
/// device's `_CRS` before it uses them (the kernel runs no AML).
/// `(0, 0, None)` if there is no EC.
#[cfg(target_arch = "x86_64")]
fn embedded_controller(memory: &crate::mm::DirectMap, rsdp: u64, dsdt: &[u8], ssdts: &[kernel64::acpi::Table]) -> (u16, u16, Option<&'static str>) {
    use kernel64::acpi::Acpi;
    if let Ok(ecdt) = Acpi::new(memory, rsdp).and_then(|acpi| acpi.find(memory, b"ECDT")) {
        // EC_CONTROL and EC_DATA: generic addresses at 36 and 48; space
        // 1 is I/O, the port at 4.
        let gas = |at: usize| ecdt.bytes.get(at..at + 12).filter(|g| g[0] == 1).map(|g| u16::from_le_bytes([g[4], g[5]]));
        if let (Some(command), Some(data)) = (gas(36), gas(48)) {
            return (data, command, Some("the ECDT"));
        }
    }
    // `Name (_HID, EisaId ("PNP0C09"))`: a DWord, the id compressed;
    // or the id as a string.
    const EISA: [u8; 5] = [0x0C, 0x41, 0xD0, 0x0C, 0x09];
    let names_one = |t: &[u8]| t.windows(EISA.len()).any(|w| w == EISA) || t.windows(7).any(|w| w == b"PNP0C09");
    if names_one(dsdt) || ssdts.iter().any(|t| names_one(&t.bytes)) {
        return (0x62, 0x66, Some("a PNP0C09 device: the PC's ports"));
    }
    (0, 0, None)
}

/// The instruction the firmware is called with: 0 none yet, 1 hvc,
/// 2 smc. Set once, when the power handle is made.
#[cfg(target_arch = "aarch64")]
static CALL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Sends init a "power" message with a power handle, if the device tree
/// names a way to call the firmware.
#[cfg(target_arch = "aarch64")]
pub fn offer(to_init: &Object, call: Option<kernel64::devicetree::FirmwareCall>) {
    use core::sync::atomic::Ordering;
    use kernel64::devicetree::FirmwareCall;

    let Some(call) = call else {
        return kprintln!("[psci] power: the device tree names no firmware calls - no power control");
    };
    CALL.store(if call == FirmwareCall::Hvc { 1 } else { 2 }, Ordering::Relaxed);
    let info = PowerInfo { kind: power::PSCI, ..PowerInfo::default() };
    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, alloc::vec![(Object::Power, Rights::ALL)]) {
        Ok(()) => kprintln!("[psci] power: SYSTEM_OFF and SYSTEM_RESET - handed to init"),
        Err(error) => kprintln!("[psci] power: could not hand it to init: {error:?}"),
    }
}

/// The POWER system call: what the holder of a power handle asks. Only
/// returns if the firmware refused (or there is no firmware to ask).
pub fn system_power(handle: kernel64::cap::Handle, action: u64) -> Result<u64, abi::Error> {
    ipc::require_power(handle)?;
    let reset = match u8::try_from(action) {
        Ok(power::OFF) => false,
        Ok(power::RESET) => true,
        _ => return Err(abi::Error::InvalidArgument),
    };
    firmware_power(reset)
}

#[cfg(target_arch = "aarch64")]
fn firmware_power(reset: bool) -> Result<u64, abi::Error> {
    use core::sync::atomic::Ordering;
    use kernel64::devicetree::FirmwareCall;

    let call = match CALL.load(Ordering::Relaxed) {
        1 => FirmwareCall::Hvc,
        2 => FirmwareCall::Smc,
        _ => return Err(abi::Error::InvalidArgument),
    };
    kprintln!("[psci] {}", if reset { "SYSTEM_RESET" } else { "SYSTEM_OFF" });
    let answer = crate::arch::smp::system_power(call, reset);
    // Still here: the firmware said no.
    kprintln!("[psci] the firmware refused: {:?}", kernel64::psci::cpu_on_result(answer));
    Err(abi::Error::InvalidArgument)
}

/// A PC has no power handles: its power is ACPI's ports, in user space.
#[cfg(target_arch = "x86_64")]
fn firmware_power(_reset: bool) -> Result<u64, abi::Error> {
    Err(abi::Error::InvalidArgument)
}
