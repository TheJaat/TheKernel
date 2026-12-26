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
//! On AArch64 the same, through the other root register: the services'
//! tables go in TTBR0 (the low half, a process's place) for the call,
//! the kernel stays in TTBR1. The loader says where the services are in
//! `/chosen`'s `taaj,efi-runtime` (`efiruntime`) instead of the TaajBoot
//! info. Everything but the call itself is the same code on both.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(target_arch = "x86_64")]
use kernel64::bootinfo::BootInfo;
use kernel64::bootinfo::{MemoryRegion, RUNTIME_CODE, RUNTIME_MMIO};
use kernel64::memory::addr::{PhysAddr, VirtAddr};
use kernel64::paging::{Flags, MapError, PageSize, PageTables};

use crate::{arch, mm};

pub const REGIONS_MAX: usize = 64;
/// The kernel's page. UEFI's map counts in 4 KiB; with bigger pages
/// (AArch64's `pages-16k`, `pages-64k`) a region is mapped in the whole
/// pages that hold it.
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
#[cfg(target_arch = "x86_64")]
pub fn take(info: &BootInfo) {
    if let Some(table) = info.runtime_services() {
        keep(table, info.runtime_regions().iter().copied());
    }
}

/// Keeps the runtime services table's physical address and the regions
/// to map for it (at most REGIONS_MAX; OVMF and AAVMF have 10 to 20).
pub fn keep(table: u64, regions: impl Iterator<Item = MemoryRegion>) {
    let mut kept = REGIONS.lock();
    let mut count = 0;
    for region in regions.take(REGIONS_MAX) {
        kept.0[count] = region;
        count += 1;
    }
    kept.1 = count;
    TABLE.store(table, Ordering::Relaxed);
}

/// The runtime regions kept: never a platform device's (platform-dev-1).
#[cfg(target_arch = "x86_64")]
pub fn regions() -> alloc::vec::Vec<MemoryRegion> {
    let kept = REGIONS.lock();
    kept.0[..kept.1].to_vec()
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

/// UEFI's SetVariable: `name` NUL-ended UTF-16, `vendor` a GUID as UEFI
/// lays it out. An empty `data` deletes the variable. Safe to call from
/// the panic path: it never waits.
pub fn set_variable(name: &[u16], vendor: &[u8; 16], attributes: u32, data: &[u8]) -> Result<(), Error> {
    if name.last() != Some(&0) {
        return Err(Error::Unavailable);
    }
    let (size, data) = (data.len(), if data.is_empty() { core::ptr::null() } else { data.as_ptr() });
    let status = service(SET_VARIABLE, [name.as_ptr() as u64, vendor.as_ptr() as u64, u64::from(attributes), size as u64, data as u64])?;
    if status == 0 { Ok(()) } else { Err(Error::Status(status)) }
}

/// UEFI's GetVariable (k225-rest-2): `name` NUL-ended UTF-16, `vendor`
/// a GUID as UEFI lays it out, into `data`. How many bytes the variable
/// has (more than `data` holds: EFI_BUFFER_TOO_SMALL, and that size).
#[cfg(feature = "gdb-stub")]
pub fn get_variable(name: &[u16], vendor: &[u8; 16], data: &mut [u8]) -> Result<usize, Error> {
    if name.last() != Some(&0) {
        return Err(Error::Unavailable);
    }
    let mut size = data.len();
    let status = service(
        GET_VARIABLE,
        [name.as_ptr() as u64, vendor.as_ptr() as u64, 0, &raw mut size as u64, data.as_mut_ptr() as u64],
    )?;
    match status {
        0 => Ok(size),
        BUFFER_TOO_SMALL => Ok(size.max(data.len() + 1)),
        _ => Err(Error::Status(status)),
    }
}

/// EFI_BUFFER_TOO_SMALL and EFI_NOT_FOUND.
#[cfg(feature = "gdb-stub")]
const BUFFER_TOO_SMALL: u64 = 1 << 63 | 5;
#[cfg(feature = "gdb-stub")]
const NOT_FOUND: u64 = 1 << 63 | 14;

/// Whether the boot was UEFI's (k225-rest-2's second review), for the
/// gdb stub's Secure Boot question: true until the boot says otherwise,
/// so a kernel that cannot tell is treated as booted by UEFI.
static UEFI_BOOT: AtomicBool = AtomicBool::new(true);

/// What the boot said of its firmware: a PC's loader, BIOS or UEFI
/// (the boot info's method); on AArch64, UEFI unless the tree is QEMU's
/// `virt` with no `taaj,uefi` (`efiruntime::booted_by_uefi`).
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn set_uefi_boot(uefi: bool) {
    UEFI_BOOT.store(uefi, Ordering::Relaxed);
}

/// Whether a kernel built with the gdb stub may wait for gdb here
/// (k225-rest-2): not on a machine that enforces Secure Boot, which
/// runs only kernels it trusts (`kernel64::gdbstub::stub_allowed` says
/// why). Said when not.
#[cfg(feature = "gdb-stub")]
pub fn gdb_stub_allowed() -> bool {
    use kernel64::gdbstub::{stub_allowed, SecureBoot, EFI_GLOBAL_VARIABLE, SECURE_BOOT_NAME};
    let mut value = [0u8; 1];
    let said = match get_variable(&SECURE_BOOT_NAME, &EFI_GLOBAL_VARIABLE, &mut value) {
        Ok(size) => SecureBoot::Value(value[0], size),
        Err(Error::Unavailable) => SecureBoot::NoFirmware,
        Err(Error::Status(NOT_FOUND)) => SecureBoot::NotFound,
        Err(_) => SecureBoot::Failed,
    };
    let uefi = UEFI_BOOT.load(Ordering::Relaxed);
    let allowed = stub_allowed(said, uefi);
    match said {
        _ if !allowed => kprintln!(
            "[gdb] Secure Boot is on, or the firmware would not say ({said:?}{}): a kernel built with the gdb stub does not wait for gdb here - it is for test machines, never a shared network",
            if uefi { ", a UEFI boot" } else { "" }
        ),
        SecureBoot::NoFirmware => kprintln!("[gdb] Secure Boot: no UEFI firmware to ask"),
        SecureBoot::NotFound => kprintln!("[gdb] Secure Boot: the firmware has none"),
        _ => kprintln!("[gdb] Secure Boot: off"),
    }
    allowed
}

/// One runtime service, its pointer `offset` bytes into the table, with
/// five arguments: what it answered, or why it was not called.
fn service(offset: u64, args: [u64; 5]) -> Result<u64, Error> {
    let root = ROOT.load(Ordering::Acquire);
    if root == 0 {
        return Err(Error::Unavailable);
    }
    if BUSY.swap(true, Ordering::Acquire) {
        return Err(Error::Busy);
    }
    let table = TABLE.load(Ordering::Relaxed);
    let were_enabled = arch::disable_interrupts();
    // SAFETY: interrupts are off: nothing else runs on this CPU until the
    // kernel's own tables are back. The services' tables map the
    // firmware's runtime memory where it is, and the kernel's half -
    // this code, this stack, and whatever the arguments point to, which
    // the callers keep there - as every address space.
    let status = unsafe { call(root, table + offset, args) };
    arch::restore_interrupts(were_enabled);
    BUSY.store(false, Ordering::Release);
    Ok(status)
}

/// EFI_RUNTIME_SERVICES: a 24-byte header, then the pointers in the
/// order the specification lists them; GetVariable is the seventh,
/// SetVariable the ninth.
#[cfg(feature = "gdb-stub")]
const GET_VARIABLE: u64 = 24 + 6 * 8;
const SET_VARIABLE: u64 = 24 + 8 * 8;

/// A service, on x86_64: its pointer (at `slot`, in the table) read
/// through the direct map (the table is runtime data, below 4 GiB, kept
/// out of the allocator), then CR3 switched to the services' tables for
/// the call, and back. The five arguments are each a register's or a
/// stack slot's 8 bytes in UEFI's calling convention (Microsoft's), so
/// one type serves SetVariable's and GetVariable's alike.
///
/// # Safety
/// Interrupts off; `root` the services' tables (`init`); the arguments
/// what the service takes.
#[cfg(target_arch = "x86_64")]
unsafe fn call(root: u64, slot: u64, args: [u64; 5]) -> u64 {
    type Service = unsafe extern "efiapi" fn(u64, u64, u64, u64, u64) -> u64;
    // SAFETY: the caller's promise; the table is in the direct map.
    let entry = unsafe { kernel64::memory::addr::phys_to_virt(PhysAddr::new(slot)).as_ptr::<u64>().read_volatile() };
    // SAFETY: the firmware's own pointer, to its runtime code, which the
    // tables switched to below map where it is.
    let call: Service = unsafe { core::mem::transmute::<u64, Service>(entry) };
    // The vector registers: the firmware may use the ones the calling
    // convention lets it, and a thread's may be in them now.
    #[repr(C, align(16))]
    struct Fx([u8; 512]);
    let mut saved = Fx([0; 512]);
    // SAFETY: the caller's promise. The new tables share the kernel's
    // half - this code, this stack, `name` and `data`.
    unsafe {
        core::arch::asm!("fxsave64 [{}]", in(reg) saved.0.as_mut_ptr(), options(nostack));
        let old: u64;
        core::arch::asm!("mov {}, cr3", out(reg) old, options(nomem, nostack));
        core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack));
        let status = call(args[0], args[1], args[2], args[3], args[4]);
        core::arch::asm!("mov cr3, {}", in(reg) old, options(nostack));
        core::arch::asm!("fxrstor64 [{}]", in(reg) saved.0.as_ptr(), options(nostack));
        status
    }
}

/// A service, on AArch64: `efi_set_variable_through` below, which calls
/// whichever pointer it is given with x0-x4 as they come.
///
/// RISC-V, LoongArch and i686: no runtime services are reached yet. `init`
/// is never given a table there, so `ROOT` stays 0 and `set_variable`
/// answers Unavailable before this: EFI_UNSUPPORTED, should it be.
///
/// # Safety
/// None needed: it does nothing.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64", target_arch = "x86", target_arch = "arm", target_arch = "s390x", target_arch = "powerpc64"))]
unsafe fn call(_root: u64, _slot: u64, _args: [u64; 5]) -> u64 {
    const UNSUPPORTED: u64 = 1 << 63 | 3;
    UNSUPPORTED
}

/// # Safety
/// Interrupts off; `root` the services' tables (`init`).
#[cfg(target_arch = "aarch64")]
unsafe fn call(root: u64, slot: u64, args: [u64; 5]) -> u64 {
    unsafe extern "C" {
        fn efi_set_variable_through(a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, root: u64, entry: u64, empty: u64) -> u64;
    }
    let empty = crate::arch::mmu::empty_root();
    // SAFETY: the caller's promise; the assembly below says what it does.
    unsafe { efi_set_variable_through(args[0], args[1], args[2], args[3], args[4], root & 0x0000_FFFF_FFFF_FFFF, slot, empty) }
}

// The call on AArch64, in assembly: every register the firmware may
// change and the kernel cannot tell Rust about is saved here.
//
// 1. The vector registers (q0-q31, FPCR, FPSR): the firmware may use
//    them (UEFI runs with FP on), and a thread's may be in them now. The
//    kernel's own code uses none (its target is soft-float); these lines
//    are allowed them, as `switch_context`'s are.
// 2. x18: the platform register, which AArch64 UEFI firmware need not
//    keep.
// 3. TTBR0, TTBR1's ASID and TCR: the low half switched to the
//    services' tables, ASID 0, and turned on (EPD0 clear); after the
//    call all put back as they were. The ASID is TTBR1's (TCR_EL1.A1,
//    K94): TTBR1 keeps its tree - the kernel's - and changes only its
//    ASID. TTBR0 holds the empty table (mmu.rs, `EMPTY`) while the ASID
//    changes, both ways, so that neither ASID walks the other's low
//    half. The TLB's ASID 0 entries are dropped before (another tree may
//    have left some) and after (these must not outlive the call). A
//    process with an ASID of its own keeps its entries. On the way back
//    TCR comes back before TTBR0 (k94-a64-2, bug 4): with the low half
//    off, the caller's TTBR0 may be the boot's identity tables, whose
//    blocks are global - EPD0 clear with them in TTBR0, for even a
//    moment, would let the CPU walk and keep them, and no `tlbi aside1`
//    would ever drop them.
// 4. The service's pointer (SetVariable's, or GetVariable's since
//    k225-rest-2) is read from the table through the new tables
//    (the table is runtime data, mapped where it is), then called with
//    x0-x4 as the caller gave them.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text
    .arch_extension fp
    .arch_extension simd
    .global efi_set_variable_through
efi_set_variable_through:  // (x0-x4 SetVariable's, x5 root, x6 &table.SetVariable, x7 the empty table)
    sub     sp, sp, #640
    stp     x29, x30, [sp]
    stp     x18, x19, [sp, #16]
    stp     x20, x21, [sp, #32]
    str     x22, [sp, #576]         // beyond the reach of stp, as below
    str     x7, [sp, #584]          // x7: the firmware may change it
    mov     x29, sp
    stp     q0, q1, [sp, #48]
    stp     q2, q3, [sp, #80]
    stp     q4, q5, [sp, #112]
    stp     q6, q7, [sp, #144]
    stp     q8, q9, [sp, #176]
    stp     q10, q11, [sp, #208]
    stp     q12, q13, [sp, #240]
    stp     q14, q15, [sp, #272]
    stp     q16, q17, [sp, #304]
    stp     q18, q19, [sp, #336]
    stp     q20, q21, [sp, #368]
    stp     q22, q23, [sp, #400]
    stp     q24, q25, [sp, #432]
    stp     q26, q27, [sp, #464]
    stp     q28, q29, [sp, #496]
    stp     q30, q31, [sp, #528]
    mrs     x9, fpcr
    mrs     x10, fpsr
    str     x9, [sp, #560]          // beyond the reach of stp for x registers
    str     x10, [sp, #568]
    mrs     x19, ttbr0_el1
    mrs     x20, tcr_el1
    mrs     x22, ttbr1_el1
    msr     ttbr0_el1, x7           // nothing below, while the ASID changes
    isb
    and     x9, x22, #0x0000ffffffffffff
    msr     ttbr1_el1, x9           // the kernel's tree, ASID 0
    isb
    tlbi    aside1, xzr
    dsb     nsh
    isb
    msr     ttbr0_el1, x5           // the services' tables
    isb
    bic     x9, x20, #(1 << 7)      // EPD0 clear: the low half on
    msr     tcr_el1, x9
    isb
    ldr     x9, [x6]                // the service
    blr     x9
    mov     x21, x0
    ldr     x7, [sp, #584]
    msr     ttbr0_el1, x7           // nothing below, while the ASID changes
    isb
    tlbi    aside1, xzr             // the services' entries gone
    dsb     nsh
    isb
    msr     ttbr1_el1, x22          // the ASID as it was
    isb
    msr     tcr_el1, x20            // EPD0 as it was, before TTBR0 is
    isb
    msr     ttbr0_el1, x19          // the caller's low half, walked only if it was on
    isb
    ldr     x9, [sp, #560]
    ldr     x10, [sp, #568]
    msr     fpcr, x9
    msr     fpsr, x10
    ldp     q0, q1, [sp, #48]
    ldp     q2, q3, [sp, #80]
    ldp     q4, q5, [sp, #112]
    ldp     q6, q7, [sp, #144]
    ldp     q8, q9, [sp, #176]
    ldp     q10, q11, [sp, #208]
    ldp     q12, q13, [sp, #240]
    ldp     q14, q15, [sp, #272]
    ldp     q16, q17, [sp, #304]
    ldp     q18, q19, [sp, #336]
    ldp     q20, q21, [sp, #368]
    ldp     q22, q23, [sp, #400]
    ldp     q24, q25, [sp, #432]
    ldp     q26, q27, [sp, #464]
    ldp     q28, q29, [sp, #496]
    ldp     q30, q31, [sp, #528]
    mov     x0, x21
    ldr     x22, [sp, #576]
    ldp     x20, x21, [sp, #32]
    ldp     x18, x19, [sp, #16]
    ldp     x29, x30, [sp]
    add     sp, sp, #640
    ret
"#
);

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
