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
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
const RESET_CONTROL: (u16, u8) = (0xCF9, 0x06);

/// Reads the FADT and the DSDT, and sends init a "power" message with
/// their ports and memory. Says why not, if it cannot.
#[cfg(target_arch = "x86_64")]
pub fn offer(to_init: &Object, rsdp: u64) {
    offer_acpi(to_init, rsdp, &crate::mm::DirectMap);
}

/// The same on the 32-bit PC (k175-7), the firmware's tables read
/// through `memory`: boot_i686.rs's reader, the direct map where it
/// reaches and mappings of their own above low memory (with more than
/// 1.25 GiB the tables are above it). S3 is x86_64's only, so no
/// "sleep" message.
#[cfg(target_arch = "x86")]
pub fn offer(to_init: &Object, rsdp: u64, memory: &impl kernel64::acpi::PhysicalMemory) {
    offer_acpi(to_init, rsdp, memory);
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
fn offer_acpi(to_init: &Object, rsdp: u64, memory: &impl kernel64::acpi::PhysicalMemory) {
    use alloc::sync::Arc;
    use kernel64::acpi::{read_table, Acpi, Fadt};

    use crate::memory_object::MemoryObject;

    let found = Acpi::new(memory, rsdp)
        .and_then(|acpi| acpi.find(memory, b"FACP"))
        .and_then(|table| Fadt::parse(&table))
        .and_then(|fadt| Ok((fadt, read_table(memory, fadt.dsdt)?)));
    let (fadt, dsdt) = match found {
        Ok((fadt, dsdt)) if &dsdt.signature() == b"DSDT" => (fadt, dsdt),
        Ok(_) => return kprintln!("[acpi] power: the FADT's DSDT is not a DSDT - no power control"),
        Err(error) => return kprintln!("[acpi] power: {error} - no power control"),
    };
    let (reset_port, reset_value) = fadt.reset.unwrap_or(RESET_CONTROL);
    // For SUSPEND (suspend-1): the PM1 control ports and the FACS.
    #[cfg(target_arch = "x86_64")]
    {
        use core::sync::atomic::Ordering;
        SLEEP_PM1A.store(fadt.pm1a_control, Ordering::Relaxed);
        SLEEP_PM1B.store(fadt.pm1b_control, Ordering::Relaxed);
        SLEEP_FACS.store(fadt.facs, Ordering::Relaxed);
    }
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
        gpe0_block: 0, // below
        gpe0_length: 0,
        gpe1_block: 0,
        gpe1_length: 0,
        gpe1_base: 0,
    };
    // The SCI and the event registers (K15): the power button. Only
    // with an event block in I/O space and a line for the SCI.
    let sci = (fadt.pm1a_event != 0 && fadt.sci != 0 && fadt.sci < 16)
        .then(|| crate::arch::platform::wire_isa(fadt.sci as u8))
        .flatten();
    let info = PowerInfo { sci: if sci.is_some() { fadt.sci } else { 0 }, ..info };
    // The firmware's AML, read only, in one object (gpe-1): the DSDT
    // from its first byte, then the SSDTs (thermal-1) - thermal zones,
    // batteries, most of a laptop's devices - one after another. Copied,
    // so `power` needs no addresses, and one handle however many tables:
    // a message carries at most MESSAGE_HANDLES_MAX, and a handle each
    // overflowed it on any laptop (5 to 15 SSDTs). The handle carries
    // READ and not WRITE (init's copy for `power` keeps no more).
    let read = Rights(abi::rights::READ | abi::rights::DUPLICATE | abi::rights::TRANSFER);
    let ssdts: alloc::vec::Vec<_> = Acpi::new(memory, rsdp).map(|acpi| acpi.find_all(memory, b"SSDT")).unwrap_or_default();
    let ssdts = &ssdts[..ssdts.len().min(PowerInfo::SSDTS_MAX)];
    let total: usize = dsdt.bytes.len() + ssdts.iter().map(|t| t.bytes.len()).sum::<usize>();
    let page = kernel64::memory::addr::PAGE_SIZE as usize;
    let Some(copy) = MemoryObject::new(total.div_ceil(page) as u64) else {
        return kprintln!("[acpi] power: no memory for a copy of the AML ({total} bytes) - no power control");
    };
    let frames = copy.frames();
    let mut at = 0usize;
    for table in core::iter::once(&dsdt).chain(ssdts) {
        let mut done = 0;
        while done < table.bytes.len() {
            // Up to the end of the frame `at + done` is in.
            let (frame, offset) = (frames[(at + done) / page], (at + done) % page);
            let n = (page - offset).min(table.bytes.len() - done);
            // SAFETY: the object's own new frame, through the direct
            // map; `offset + n` is at most a page.
            unsafe { core::ptr::copy_nonoverlapping(table.bytes[done..].as_ptr(), kernel64::memory::addr::phys_to_virt(frame).as_mut_ptr::<u8>().add(offset), n) };
            done += n;
        }
        at += table.bytes.len();
    }
    let mut handles = alloc::vec![(Object::Memory(Arc::new(copy)), read)];
    let info = PowerInfo { ssdts: ssdts.len() as u8, ..info };
    // What is not needed to switch off, each if it still fits in a
    // message (with the ports merged where they touch: `port_ranges`),
    // in this order: the embedded controller's two ports (ec-1: the
    // regions most laptops' `_TMP` and `_BST` read), then the GPE
    // blocks (gpe-1: the EC's and the firmware's events, by the SCI;
    // without them, polled). A typical laptop has room for all (8).
    let fits = |i: &PowerInfo| i.handles() <= abi::MESSAGE_HANDLES_MAX as usize;
    let (ec_data, ec_command, ec_from) = embedded_controller(memory, rsdp, &dsdt.bytes, ssdts);
    let info = match ec_from {
        Some(_) if fits(&PowerInfo { ec_data, ec_command, ..info }) => PowerInfo { ec_data, ec_command, ..info },
        Some(_) => {
            kprintln!("[acpi] power: no handle left for the embedded controller's ports - its regions are not read");
            info
        }
        None => info,
    };
    let gpe = |block: u16, length: u8| block != 0 && length != 0 && info.sci != 0;
    let info = match gpe(fadt.gpe0_block, fadt.gpe0_length) {
        true if fits(&PowerInfo { gpe0_block: fadt.gpe0_block, gpe0_length: fadt.gpe0_length, ..info }) => {
            PowerInfo { gpe0_block: fadt.gpe0_block, gpe0_length: fadt.gpe0_length, ..info }
        }
        true => {
            kprintln!("[acpi] power: no handle left for GPE0 - its events are polled");
            info
        }
        false => info,
    };
    let info = match gpe(fadt.gpe1_block, fadt.gpe1_length) {
        true if fits(&PowerInfo { gpe1_block: fadt.gpe1_block, gpe1_length: fadt.gpe1_length, gpe1_base: fadt.gpe1_base, ..info }) => {
            PowerInfo { gpe1_block: fadt.gpe1_block, gpe1_length: fadt.gpe1_length, gpe1_base: fadt.gpe1_base, ..info }
        }
        true => {
            kprintln!("[acpi] power: no handle left for GPE1 - its events are not seen");
            info
        }
        false => info,
    };
    // The ports: ranges that touch are one handle (`port_ranges`), so
    // that a laptop's fit in a message.
    let (ranges, n) = info.port_ranges();
    for &(first, end) in &ranges[..n] {
        handles.push((Object::IoPorts(first..end), Rights::ALL));
    }
    if let Some(line) = sci {
        // Its holder (irq-share-1); the SCI's line is new, so it has room.
        handles.push((Object::Interrupt(line.hold().expect("a new line has room for a holder")), Rights::ALL));
    }
    debug_assert_eq!(handles.len(), info.handles());

    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, handles) {
        Ok(()) => kprintln!(
            "[acpi] power: PM1a control {:#x}{}, reset {:#x} <- {:#x}{}, DSDT {} bytes at {:#x}, {} SSDTs{}{}{} - handed to init",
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
            match (info.gpe0_block, info.gpe1_block) {
                (0, 0) => alloc::string::String::new(),
                (g0, 0) => alloc::format!(", GPE0 {g0:#x} ({} bytes)", info.gpe0_length),
                (g0, g1) => alloc::format!(", GPE0 {g0:#x} ({} bytes), GPE1 {g1:#x} ({} bytes, from {})", info.gpe0_length, info.gpe1_length, info.gpe1_base),
            },
        ),
        Err(error) => kprintln!("[acpi] power: could not hand it to init: {error:?}"),
    }
    // S3 (suspend-1): a power handle, for SUSPEND, in a message of its
    // own - the description's 8 handles are full on a laptop (gpe-1).
    // Only with a FACS: without one there is no waking vector. Not on
    // the 32-bit PC (k175-7): its SUSPEND is not written.
    #[cfg(target_arch = "x86_64")]
    if fadt.facs != 0 {
        match ipc::kernel_send(to_init, b"sleep", alloc::vec![(Object::Power, Rights::ALL)]) {
            Ok(()) => kprintln!("[acpi] power: S3 through the FACS at {:#x} - handed to init", fadt.facs),
            Err(error) => kprintln!("[acpi] power: could not hand S3 to init: {error:?}"),
        }
    }
}

/// The embedded controller's data and command ports, and where they
/// came from: the ECDT's (its registers in I/O space), or - when a
/// table names a PNP0C09 device, as a laptop's DSDT does, and there is
/// no ECDT - the PC's 0x62 and 0x66, which `power` checks against the
/// device's `_CRS` before it uses them (the kernel runs no AML).
/// `(0, 0, None)` if there is no EC.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
fn embedded_controller(memory: &impl kernel64::acpi::PhysicalMemory, rsdp: u64, dsdt: &[u8], ssdts: &[kernel64::acpi::Table]) -> (u16, u16, Option<&'static str>) {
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
    // Whether this firmware could suspend the machine (suspend-1):
    // PSCI_FEATURES(SYSTEM_SUSPEND), a PSCI 1.0 call - said, not used.
    let suspend = crate::arch::smp::psci_has(call, kernel64::psci::SYSTEM_SUSPEND);
    kprintln!("[psci] SYSTEM_SUSPEND: {}", if suspend { "offered (not used yet)" } else { "not offered" });
    let info = PowerInfo { kind: power::PSCI, ..PowerInfo::default() };
    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, alloc::vec![(Object::Power, Rights::ALL)]) {
        Ok(()) => kprintln!("[psci] power: SYSTEM_OFF and SYSTEM_RESET - handed to init"),
        Err(error) => kprintln!("[psci] power: could not hand it to init: {error:?}"),
    }
}

/// ARMv7-A (K175, k175-armv7-1): AArch64's power handle - PSCI's
/// SYSTEM_OFF and SYSTEM_RESET, by the conduit the tree names (kept by
/// arch/arm/smp.rs) - if the tree names one.
#[cfg(target_arch = "arm")]
pub fn offer(to_init: &Object, call: Option<kernel64::devicetree::FirmwareCall>) {
    if call.is_none() {
        return kprintln!("[psci] power: the device tree names no firmware calls - no power control");
    }
    let info = PowerInfo { kind: power::PSCI, ..PowerInfo::default() };
    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, alloc::vec![(Object::Power, Rights::ALL)]) {
        Ok(()) => kprintln!("[psci] power: SYSTEM_OFF and SYSTEM_RESET - handed to init"),
        Err(error) => kprintln!("[psci] power: could not hand it to init: {error:?}"),
    }
}

/// Only returns if PSCI is not there: `system_power` halts then.
#[cfg(target_arch = "arm")]
fn firmware_power(reset: bool) -> Result<u64, abi::Error> {
    kprintln!("[psci] {}", if reset { "SYSTEM_RESET" } else { "SYSTEM_OFF" });
    crate::console::drain();
    crate::arch::smp::system_power(reset)
}

/// What S3 needs from the FADT (suspend-1), kept by `offer`.
#[cfg(target_arch = "x86_64")]
static SLEEP_PM1A: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
#[cfg(target_arch = "x86_64")]
static SLEEP_PM1B: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
#[cfg(target_arch = "x86_64")]
static SLEEP_FACS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// SUSPEND (K18, suspend-1): on the power handle, the machine to S3
/// with `types` (abi's call::SUSPEND), the power service having run
/// `\_PTS(3)`. Returns RESUMED once it is back, the seconds slept
/// written to `out`.
pub fn suspend(handle: kernel64::cap::Handle, types: u64, out: u64) -> Result<u64, abi::Error> {
    ipc::require_power(handle)?;
    #[cfg(target_arch = "x86_64")]
    {
        use core::sync::atomic::Ordering;
        let facs = SLEEP_FACS.load(Ordering::Relaxed);
        let pm1a = SLEEP_PM1A.load(Ordering::Relaxed);
        if facs == 0 || pm1a == 0 {
            return Err(abi::Error::NotFound);
        }
        let types = (types as u8, (types >> 8) as u8);
        kprintln!("[acpi] suspend: to S3 (SLP_TYP {}/{}), the waking vector in the FACS at {facs:#x}", types.0, types.1);
        // The firmware wakes the boot CPU, and the state it goes on
        // from must be that CPU's own (suspend-2): this thread moves
        // to CPU 0 for the call, and back to its CPUs after.
        let me = crate::threads::current();
        let affinity = crate::threads::scheduling(me).map_or(kernel64::sched::ANY_CPU, |(_, a)| a);
        crate::threads::set_affinity(me, 1);
        for _ in 0..100 {
            if crate::arch::cpu() == 0 {
                break;
            }
            crate::threads::yield_now();
        }
        // SAFETY: called from this thread with interrupts on; `sleep`
        // checks it is on the boot CPU.
        let result = unsafe { crate::arch::suspend::sleep(types, pm1a, SLEEP_PM1B.load(Ordering::Relaxed), facs) };
        crate::threads::set_affinity(me, affinity);
        match result {
            Ok(slept) => {
                kprintln!("[acpi] suspend: awake after {slept} s; interrupts, timer and PCI put back");
                crate::process::copy_to_user(out, &slept.to_ne_bytes())?;
                Ok(abi::hibernate::RESUMED)
            }
            Err(why) => {
                kprintln!("[acpi] suspend: {why}");
                Err(if why.contains("FACS") { abi::Error::NotFound } else { abi::Error::InvalidArgument })
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        // PSCI's SYSTEM_SUSPEND is not used yet: `offer` logs whether
        // the firmware has it (suspend-1's journal).
        let _ = (types, out);
        Err(abi::Error::UnknownCall)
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
    // Sent before the machine goes: queued for the port's interrupt, the
    // line came out as "[p" (aarch64-power-test, night-b19).
    crate::console::drain();
    let answer = crate::arch::smp::system_power(call, reset);
    // Still here: the firmware said no.
    kprintln!("[psci] the firmware refused: {:?}", kernel64::psci::cpu_on_result(answer));
    Err(abi::Error::InvalidArgument)
}

/// A PC has no power handles: its power is ACPI's ports, in user space.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
fn firmware_power(_reset: bool) -> Result<u64, abi::Error> {
    Err(abi::Error::InvalidArgument)
}

/// RISC-V (K169, rv-screen-1): init gets a power handle, kind SBI - the
/// machine's own switch (SiFive's test device on QEMU's `virt`), else
/// the SBI's SRST call (arch/riscv64/smp.rs, `system_power`).
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
pub fn offer(to_init: &Object) {
    let info = PowerInfo { kind: power::SBI, ..PowerInfo::default() };
    let mut message = b"power".to_vec();
    message.extend_from_slice(&info.to_bytes());
    match ipc::kernel_send(to_init, &message, alloc::vec![(Object::Power, Rights::ALL)]) {
        Ok(()) => kprintln!("[sbi] power: off and reset - handed to init"),
        Err(error) => kprintln!("[sbi] power: could not hand it to init: {error:?}"),
    }
}

/// Only returns if nothing switched the machine off: `system_power`
/// halts this hart then. LoongArch (K170) the same, though nothing
/// hands out a power handle there yet.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64", target_arch = "s390x", target_arch = "powerpc64"))]
fn firmware_power(reset: bool) -> Result<u64, abi::Error> {
    kprintln!("[sbi] {}", if reset { "reset" } else { "off" });
    crate::console::drain(); // as above
    crate::arch::smp::system_power(reset)
}
