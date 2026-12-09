//! UEFI's runtime services, after the loader has gone (K224): enough of
//! them for the kernel to write the firmware's `TaajCrash` variable -
//! the crash record the next boot's loader hands over (`crashvar`).
//!
//! The loader does not call SetVirtualAddressMap, so the firmware still
//! runs at its physical addresses, and its code expects to find itself,
//! its data and its devices (the flash that keeps the variables) there.
//! The kernel's own tables map nothing low, and map memory no-execute;
//! so the services get tables of their own: the kernel's upper half, as
//! every address space has it (this code, its stack, the name and data
//! handed over), and below it the runtime regions the loader listed,
//! each where it is - code executable, devices uncached. A call switches
//! to them with interrupts off, and back.
//!
//! On a PC with UEFI only; AArch64 hands the record over (`lastboot`)
//! but does not write it yet.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::bootinfo::{BootInfo, MemoryRegion, RUNTIME_CODE, RUNTIME_MMIO};
use kernel64::memory::addr::{PhysAddr, VirtAddr};
use kernel64::paging::{Flags, MapError, PageSize, PageTables};

use crate::{arch, mm};

const REGIONS_MAX: usize = 64;
/// x86_64's page, the one UEFI's map counts in.
const PAGE: u64 = kernel64::memory::addr::PAGE_SIZE;

/// The runtime services table, physical; 0 = none.
static TABLE: AtomicU64 = AtomicU64::new(0);
/// The root of the services' own tables; 0 = not made.
static ROOT: AtomicU64 = AtomicU64::new(0);
/// Taken by a call: one at a time, and none waits for another - the
/// panic path must not hang on a call that will never return.
static BUSY: AtomicBool = AtomicBool::new(false);

static REGIONS: crate::irqlock::IrqLock<([MemoryRegion; REGIONS_MAX], usize)> =
    crate::irqlock::IrqLock::new(([MemoryRegion::new(0, 0, 0); REGIONS_MAX], 0));
static MAPPED_PAGES: AtomicUsize = AtomicUsize::new(0);

/// Keeps what the loader said about the runtime services: called while
/// the boot info is still readable, before the loader's memory goes.
pub fn take(info: &BootInfo) {
    let Some(table) = info.runtime_services() else { return };
    let mut kept = REGIONS.lock();
    let given = info.runtime_regions();
    let count = given.len().min(REGIONS_MAX);
    kept.0[..count].copy_from_slice(&given[..count]);
    kept.1 = count;
    TABLE.store(table, Ordering::Relaxed);
}

/// Makes the services' tables. After `mm::init`; says what it did.
pub fn init() {
    if TABLE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let kept = REGIONS.lock();
    let (regions, count) = (&kept.0, kept.1);
    let made = mm::with_memory(|kernel, frames| {
        // SAFETY: frames from the kernel's allocator, reached through the
        // direct map; the kernel's half shared as for a process.
        let mut tables = unsafe { PageTables::new_user(frames, mm::DIRECT_MAP, kernel) }?;
        let mut pages = 0;
        for region in &regions[..count] {
            // Never GLOBAL: these must leave the TLB with the tables.
            let flags = match region.kind {
                RUNTIME_CODE => Flags::WRITABLE,
                RUNTIME_MMIO => Flags::WRITABLE | Flags::NO_CACHE | Flags::NO_EXECUTE,
                // Data: executable too. Firmware without a memory
                // attributes table may keep code in it.
                _ => Flags::WRITABLE,
            };
            let mut address = region.base & !(PAGE - 1);
            while address < region.base + region.length {
                // Two regions may share a page: the first one's flags stay.
                match tables.map(VirtAddr::new(address), PhysAddr::new(address), PageSize::Size4K, flags, frames) {
                    Ok(()) | Err(MapError::AlreadyMapped) => {}
                    Err(_) => return None,
                }
                address += PAGE;
                pages += 1;
            }
        }
        Some((tables.root().as_u64(), pages))
    });
    match made {
        Some((root, pages)) => {
            ROOT.store(root, Ordering::Release);
            MAPPED_PAGES.store(pages, Ordering::Relaxed);
            kprintln!(
                "[efi] runtime services at {:#x}: {count} regions, {pages} pages mapped where they are, in tables of their own",
                TABLE.load(Ordering::Relaxed)
            );
        }
        None => kprintln!("[efi] runtime services: no memory for their tables - the crash record will not be written"),
    }
}

/// Whether `set_variable` can be called: a UEFI boot, its tables made.
#[allow(dead_code)]
pub fn available() -> bool {
    ROOT.load(Ordering::Acquire) != 0
}

/// Why a call did not happen, or what the firmware said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Not a UEFI boot, or no tables.
    Unavailable,
    /// Another call is running (on another CPU, or the one this panic
    /// interrupted).
    Busy,
    /// The firmware's EFI_STATUS.
    Status(u64),
}

type SetVariable = unsafe extern "efiapi" fn(*const u16, *const [u8; 16], u32, usize, *const u8) -> u64;

/// UEFI's SetVariable: `name` NUL-ended UTF-16, `vendor` a GUID as UEFI
/// lays it out. An empty `data` deletes the variable. Safe to call from
/// the panic path: it never waits.
pub fn set_variable(name: &[u16], vendor: &[u8; 16], attributes: u32, data: &[u8]) -> Result<(), Error> {
    let root = ROOT.load(Ordering::Acquire);
    if root == 0 || name.last() != Some(&0) {
        return Err(Error::Unavailable);
    }
    if BUSY.swap(true, Ordering::Acquire) {
        return Err(Error::Busy);
    }
    // EFI_RUNTIME_SERVICES: a 24-byte header, then the pointers in the
    // order the specification lists them; SetVariable is the ninth.
    const SET_VARIABLE: u64 = 24 + 8 * 8;
    let table = TABLE.load(Ordering::Relaxed);
    // SAFETY: the table is runtime data, kept out of the allocator, and
    // below 4 GiB, in the direct map.
    let entry = unsafe {
        kernel64::memory::addr::phys_to_virt(PhysAddr::new(table + SET_VARIABLE)).as_ptr::<u64>().read_volatile()
    };
    // SAFETY: the firmware's own pointer, to its runtime code, which the
    // tables switched to below map where it is.
    let call: SetVariable = unsafe { core::mem::transmute::<u64, SetVariable>(entry) };
    let status = {
        let were_enabled = arch::disable_interrupts();
        // The vector registers: the firmware may use the ones the calling
        // convention lets it, and a thread's may be in them now.
        #[repr(C, align(16))]
        struct Fx([u8; 512]);
        let mut saved = Fx([0; 512]);
        // SAFETY: interrupts are off: nothing else runs on this CPU until
        // the old CR3 is back. The new tables share the kernel's half -
        // this code, this stack, `name` and `data` - and map the
        // firmware's runtime memory where it is.
        let status = unsafe {
            core::arch::asm!("fxsave64 [{}]", in(reg) saved.0.as_mut_ptr(), options(nostack));
            let old: u64;
            core::arch::asm!("mov {}, cr3", out(reg) old, options(nomem, nostack));
            core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack));
            let status = call(name.as_ptr(), vendor, attributes, data.len(), if data.is_empty() { core::ptr::null() } else { data.as_ptr() });
            core::arch::asm!("mov cr3, {}", in(reg) old, options(nostack));
            core::arch::asm!("fxrstor64 [{}]", in(reg) saved.0.as_ptr(), options(nostack));
            status
        };
        arch::restore_interrupts(were_enabled);
        status
    };
    BUSY.store(false, Ordering::Release);
    if status == 0 { Ok(()) } else { Err(Error::Status(status)) }
}

/// `crashrec=write` on the command line (crashrec-test.sh): at boot,
/// once the tables are made, the kernel writes a record as a panic
/// would - so that a test sees the whole way, kernel to firmware to the
/// next boot's loader and kernel, without crashing a kernel.
static TEST_WRITE: AtomicBool = AtomicBool::new(false);

pub fn ask_test_write() {
    TEST_WRITE.store(true, Ordering::Relaxed);
}

pub fn test_write() {
    if !TEST_WRITE.load(Ordering::Relaxed) {
        return;
    }
    let mut body = [0; kernel64::crashvar::MAX];
    let size = kernel64::crashvar::make(&mut body, b"KERNEL TEST: written through SetVariable (crashrec=write)\n", 7);
    match set_variable(&kernel64::crashvar::NAME, &kernel64::crashvar::GUID, kernel64::crashvar::ATTRIBUTES, &body[..size]) {
        Ok(()) => kprintln!("[efi] crashrec=write: a crash record of {size} bytes written with SetVariable"),
        Err(error) => kprintln!("[efi] crashrec=write: SetVariable failed: {error:x?}"),
    }
}
