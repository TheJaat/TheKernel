//! RISC-V's Advanced Interrupt Architecture (K169, rv-aia-1), where the
//! machine has one in place of a PLIC (QEMU `virt,aia=aplic-imsic`):
//!
//! - **each hart's IMSIC file**: a device interrupts a hart by writing a
//!   number, an *identity*, to the file's page - an MSI. PCI devices
//!   are given such an address and identity (`message`), as x86's local
//!   APIC gives them a vector.
//! - **the APLIC**, in MSI mode: each wired line (the serial port, the
//!   virtio-mmio devices) becomes an MSI to the boot hart's file, with
//!   an identity of its own (`wired`). Only the lines the device tree
//!   names are ever switched on: every source starts inactive, and a
//!   source is given a mode only when a driver is set up for it.
//!
//! **Identities are handed out like the PC's vectors:** each to one
//! device line, which only its device's handle reaches; never taken
//! back, as device lines never are (interrupts.rs), so never reused. A
//! hart's file lets every identity through. An identity no line holds
//! is counted and dropped: there is nothing to wake.
//!
//! **Masking:** a wired line is switched off at the APLIC when it fires
//! and on again when its driver waits (`rearm`), as the PLIC's are; a
//! level that is still raised is sent again then (`setipnum`, the
//! specification's 4.9.2). Messages are edges and are never masked, as
//! on the PC.
//!
//! The pure parts - registers, encodings, the files' addresses - are in
//! `kernel64::riscv64::aia`, host-tested.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};

use kernel64::devicetree::{Aplic, Imsic};
use kernel64::riscv64::aia::{aplic, csr, imsic, Files};
use kernel64::smp::MAX_CPUS;

use crate::interrupts::{self, InterruptLine};

static ON: AtomicBool = AtomicBool::new(false);
/// The APLIC's registers, mapped; and how many sources it has.
static APLIC: AtomicU64 = AtomicU64::new(0);
static SOURCES: AtomicU32 = AtomicU32::new(0);
/// The files, as `Files` says; kept in pieces, set once by `init`.
static FILES_BASE: AtomicU64 = AtomicU64::new(0);
static FILES_SHAPE: AtomicU64 = AtomicU64::new(0);
/// How many identities each file has.
static IDS: AtomicU32 = AtomicU32::new(0);
/// Each CPU's file index, by the kernel's number for the CPU.
static FILE_OF: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(u32::MAX) }; MAX_CPUS];
/// The next identity to hand out; never one handed out before.
static NEXT_IDENTITY: AtomicU32 = AtomicU32::new(1);

const IDENTITIES: usize = imsic::IDS_MAX as usize + 1;
/// What each identity was handed out for: a device line (its number +
/// 1) for a message; an APLIC source for a wired line. 0: neither.
static LINE_OF: [AtomicU16; IDENTITIES] = [const { AtomicU16::new(0) }; IDENTITIES];
static SOURCE_OF: [AtomicU16; IDENTITIES] = [const { AtomicU16::new(0) }; IDENTITIES];
/// Which APLIC sources are levels: sent again on `rearm` if still raised.
static LEVEL: [AtomicBool; aplic::SOURCES_MAX as usize + 1] = [const { AtomicBool::new(false) }; aplic::SOURCES_MAX as usize + 1];

/// Wired lines all go to the boot hart, as the PLIC's do (plic.rs).
const DEVICES_ON: usize = 0;

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// The AIA drives this machine's interrupts.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Identities that arrived with no line to wake.
pub fn unexpected() -> u64 {
    UNEXPECTED.load(Ordering::Relaxed)
}

fn files() -> Files {
    let shape = FILES_SHAPE.load(Ordering::Relaxed);
    Files {
        base: FILES_BASE.load(Ordering::Relaxed),
        guest_bits: (shape & 0xFF) as u32,
        hart_bits: (shape >> 8 & 0xFF) as u32,
        group_bits: (shape >> 16 & 0xFF) as u32,
        group_shift: (shape >> 24 & 0xFF) as u32,
    }
}

fn aplic_write(offset: u64, value: u32) {
    // SAFETY: a register of the APLIC, mapped by `init` as device memory.
    unsafe { ((APLIC.load(Ordering::Relaxed) + offset) as *mut u32).write_volatile(value) }
}

fn aplic_read(offset: u64) -> u32 {
    // SAFETY: as `aplic_write`.
    unsafe { ((APLIC.load(Ordering::Relaxed) + offset) as *const u32).read_volatile() }
}

/// Writes one of this hart's IMSIC registers, through `siselect`.
fn file_write(register: u64, value: u64) {
    // SAFETY: the indirect registers of this hart's own supervisor
    // file; interrupts are masked wherever this is called, so nothing
    // changes `siselect` between the two instructions.
    unsafe {
        asm!(
            "csrw {select}, {register}",
            "csrw {data}, {value}",
            select = const csr::SISELECT,
            data = const csr::SIREG,
            register = in(reg) register as usize,
            value = in(reg) value as usize,
            options(nomem, nostack),
        )
    }
}

/// Takes the AIA in hand: the APLIC in MSI mode with every source
/// inactive, and the boot hart's file. `place` is the boot hart's place
/// in the tree's list (as the PLIC's `init` takes it). Returns the
/// number of wired sources; None if the boot hart has no file.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init(imsic: &Imsic, aplic: &Aplic, place: usize) -> Option<u32> {
    let file = imsic.file(place)?;
    let f = imsic.files;
    FILES_BASE.store(f.base, Ordering::Relaxed);
    FILES_SHAPE.store(
        u64::from(f.guest_bits) | u64::from(f.hart_bits) << 8 | u64::from(f.group_bits) << 16 | u64::from(f.group_shift) << 24,
        Ordering::Relaxed,
    );
    IDS.store(imsic.ids, Ordering::Relaxed);
    APLIC.store(crate::mm::map_mmio(aplic.registers.start, aplic.registers.size), Ordering::Relaxed);
    SOURCES.store(aplic.sources, Ordering::Relaxed);
    // Off while it is set up; every source inactive - whatever the
    // firmware left - until a driver is set up for it (`wired`).
    aplic_write(aplic::DOMAINCFG, 0);
    for source in 1..=aplic.sources {
        aplic_write(aplic::sourcecfg(source), aplic::INACTIVE);
    }
    aplic_write(aplic::DOMAINCFG, aplic::DOMAIN_ENABLED | aplic::DOMAIN_MSI);
    // SAFETY: the caller's promise.
    unsafe { init_here(0, file) };
    ON.store(true, Ordering::Release);
    Some(aplic.sources)
}

/// Sets up `cpu`'s file: nothing pending, every identity let through,
/// delivering. An identity no line holds is dropped when it comes.
///
/// # Safety
/// After `init`; once per CPU, on that CPU, interrupts masked.
pub unsafe fn init_here(cpu: usize, file: u32) {
    let ids = IDS.load(Ordering::Relaxed);
    let registers = ids / 64 + 1;
    for n in 0..u64::from(registers) {
        file_write(imsic::EIP0 + 2 * n, 0);
        // Every identity up to `ids` (identity 0 is none).
        let first = n * 64;
        let mut mask = u64::MAX;
        if first == 0 {
            mask &= !1;
        }
        if first + 64 > u64::from(ids) + 1 {
            mask &= (1u64 << (u64::from(ids) + 1 - first)) - 1;
        }
        file_write(imsic::EIE0 + 2 * n, mask);
    }
    file_write(imsic::EITHRESHOLD, 0);
    file_write(imsic::EIDELIVERY, 1);
    FILE_OF[cpu].store(file, Ordering::Release);
}

fn identity() -> Option<u32> {
    let ids = IDS.load(Ordering::Relaxed);
    let n = NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed);
    (n <= ids).then_some(n)
}

fn file_of(cpu: usize) -> u32 {
    match FILE_OF.get(cpu).map(|file| file.load(Ordering::Acquire)) {
        Some(u32::MAX) | None => FILE_OF[DEVICES_ON].load(Ordering::Relaxed),
        Some(file) => file,
    }
}

/// A wired line through the APLIC: an identity for it, its mode set,
/// sent to the boot hart's file - and off until its driver waits. None
/// if the APLIC has no such source, the firmware did not hand it to
/// this domain (its mode does not stay), or no identity or line is left.
pub fn wired(source: u32, edge: bool) -> Option<&'static InterruptLine> {
    if source == 0 || source > SOURCES.load(Ordering::Relaxed) {
        return None;
    }
    let mode = aplic::mode(edge);
    aplic_write(aplic::sourcecfg(source), mode);
    if aplic_read(aplic::sourcecfg(source)) != mode {
        kprintln!("[irq] APLIC source {source} is not this domain's (the firmware kept it): not used");
        return None;
    }
    let identity = identity()?;
    let line = interrupts::allocate_device_line_for(source)?;
    aplic_write(aplic::CLRIENUM, source);
    LEVEL[source as usize].store(!edge, Ordering::Relaxed);
    SOURCE_OF[identity as usize].store(source as u16, Ordering::Relaxed);
    aplic_write(aplic::target(source), aplic::msi_target(file_of(DEVICES_ON), identity));
    Some(line)
}

/// The address of `cpu`'s file: where a device's message to it is
/// written (for the IOMMU's MSI page table, before `message`).
pub fn file_address(cpu: usize) -> u64 {
    files().address(file_of(cpu))
}

/// A line for a device's message, on `cpu`'s file: the line, and the
/// address and data (the identity) the device writes.
pub fn message(cpu: usize) -> Option<(&'static InterruptLine, u64, u32)> {
    let identity = identity()?;
    let (n, line) = interrupts::allocate_device_line()?;
    LINE_OF[identity as usize].store(n as u16 + 1, Ordering::Relaxed);
    Some((line, files().address(file_of(cpu)), identity))
}

/// A wired line's driver waits: the source on again, and a level that
/// is still raised made pending again, so that it comes.
pub fn rearm(source: u32) {
    aplic_write(aplic::SETIENUM, source);
    if LEVEL.get(source as usize).is_some_and(|level| level.load(Ordering::Relaxed)) {
        aplic_write(aplic::SETIPNUM_LE, source);
    }
}

/// The external interrupt: every identity waiting in this hart's file,
/// claimed and counted on its line - a wired line's source switched off
/// first. Returns how many were a device's.
pub fn claim_all() -> u64 {
    let mut taken = 0;
    loop {
        let topei: usize;
        // SAFETY: reads and claims the highest identity waiting in this
        // hart's own file (a write of anything to stopei claims it).
        unsafe { asm!("csrrw {}, {stopei}, zero", out(reg) topei, stopei = const csr::STOPEI, options(nomem, nostack)) };
        let identity = imsic::topei_identity(topei as u64) as usize;
        if identity == 0 {
            return taken;
        }
        let line = LINE_OF.get(identity).map_or(0, |line| line.load(Ordering::Relaxed));
        let source = SOURCE_OF.get(identity).map_or(0, |source| source.load(Ordering::Relaxed));
        if line != 0 {
            interrupts::device_fired(usize::from(line) - 1);
            taken += 1;
        } else if source != 0 {
            aplic_write(aplic::CLRIENUM, u32::from(source));
            if interrupts::source_fired(u32::from(source)) {
                taken += 1;
            }
        } else if UNEXPECTED.fetch_add(1, Ordering::Relaxed) < 8 {
            kprintln!("[irq] identity {identity} arrived, handed to no line: dropped");
        }
    }
}
