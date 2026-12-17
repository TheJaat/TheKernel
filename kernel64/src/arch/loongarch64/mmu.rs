//! The MMU: what the memory manager (mm.rs) asks of this CPU, and the
//! way to reach a device before there is a memory manager.
//!
//! LoongArch has two roots, as AArch64 has: PGDH for the kernel's half
//! (bit 47 set), PGDL for a program's. Its TLB is filled by the
//! kernel's own refill (entry.rs), which walks paging.rs's tables. So a
//! change to a table needs only the TLB told: `invtlb`, which reaches
//! this CPU only (several CPUs are not started yet).
//!
//! There is no instruction that asks the CPU what an address translates
//! to: `cpu_translate` walks the tables the roots name, by the refill's
//! rules - its own few lines, not paging.rs's code, so the self-test
//! compares two readings.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::loongarch64::{csr, BLOCK_SIZE, DEVICE_SLOTS, DEVICE_WINDOW, KERNEL_WINDOW, TEXT_OFFSET};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};

use crate::mm;

extern "C" {
    /// The device window's table, in entry.rs: `DEVICE_SLOTS` entries.
    static mut boot_mib_device: [u64; DEVICE_SLOTS];
    /// An empty table, for PGDL when no program runs.
    static boot_empty: u8;
}

/// An entry's address (bits 47-12; paging.rs's `la`).
const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;
/// A 2 MiB page of a device in the boot tables: valid, writable,
/// strongly-ordered uncached (MAT 0), global, BIG, not executable.
const DEVICE_BIG: u64 = 1 | 1 << 1 | 1 << 6 | 1 << 7 | 1 << 62;

static NEXT: AtomicUsize = AtomicUsize::new(0);
static EARLY_OVER: AtomicBool = AtomicBool::new(false);

/// Every TLB entry of this CPU forgotten.
fn forget_all() {
    // SAFETY: only discards remembered translations.
    unsafe { asm!("dbar 0", "invtlb 0, $zero, $zero", options(nostack, preserves_flags)) };
}

/// Maps the 2 MiB that hold `physical` in the device window and returns
/// where `physical` now is. As RISC-V's: for the few devices needed
/// before the memory manager; `mm::map_mmio` after.
pub fn map_early_device(physical: u64) -> *mut u8 {
    assert!(!EARLY_OVER.load(Ordering::Relaxed), "map_early_device after the memory manager started");
    let step = physical & !(BLOCK_SIZE - 1);
    let table = (&raw mut boot_mib_device).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        // SAFETY: the table is in the kernel's .bss; `slot` is inside it.
        let entry = unsafe { table.add(slot).read_volatile() };
        if entry & ADDRESS == step {
            return (DEVICE_WINDOW + slot as u64 * BLOCK_SIZE + (physical - step)) as *mut u8;
        }
    }
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    assert!(slot < DEVICE_SLOTS, "no room left in the early device window");
    // SAFETY: an entry never used, in a table the refill walks; the TLB
    // may hold the address as invalid (a pair filled empty), so it is
    // told.
    unsafe { table.add(slot).write_volatile(step | DEVICE_BIG) };
    forget_all();
    (DEVICE_WINDOW + slot as u64 * BLOCK_SIZE + (physical - step)) as *mut u8
}

static IMAGE_DELTA: AtomicU64 = AtomicU64::new(0);
static LOADED_AT: AtomicU64 = AtomicU64::new(0);

pub fn set_load_address(loaded_at: u64) {
    LOADED_AT.store(loaded_at, Ordering::Relaxed);
    IMAGE_DELTA.store((KERNEL_WINDOW + TEXT_OFFSET).wrapping_sub(loaded_at), Ordering::Relaxed);
}

/// How far the loader moved the image's addresses from where they are
/// linked (K135): never here - only the PC's UEFI loader moves them.
pub fn image_slide() -> u64 {
    0
}

pub fn kernel_physical(virt: u64) -> u64 {
    virt.wrapping_sub(IMAGE_DELTA.load(Ordering::Relaxed))
}

/// What the boot window (DMW0) reaches: every low address is its
/// physical address. The memory manager reads the tree and writes its
/// first tables through it; it is asked for the GiB the image is in, as
/// RISC-V's boot tables give (QEMU's low memory is 256 MiB).
pub fn early_reach() -> Range<u64> {
    const GIB: u64 = 1 << 30;
    let start = LOADED_AT.load(Ordering::Relaxed) & !(GIB - 1);
    start..start + GIB
}

/// NX in every leaf.
pub fn supports_no_execute() -> bool {
    true
}

/// Four levels (48 bits): LoongArch's tables here have no fifth.
pub fn five_levels() -> bool {
    false
}

pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    EARLY_OVER.store(true, Ordering::Relaxed);
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE;
    let table = (&raw const boot_mib_device).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        // SAFETY: as in `map_early_device`; nothing writes to it any more.
        let entry = unsafe { table.add(slot).read_volatile() };
        let physical = PhysAddr::new(entry & ADDRESS);
        let virt = VirtAddr::new(DEVICE_WINDOW + slot as u64 * BLOCK_SIZE);
        tables
            .map(virt, physical, PageSize::Size2M, flags, frames)
            .unwrap_or_else(|error| panic!("mapping the early device at {physical:#x} again failed: {error:?}"));
    }
}

/// Makes the tree at physical `root` the kernel's half (PGDH), and
/// ends the low window: DMW0 off, PGDL an empty table. Every TLB entry
/// forgotten.
///
/// # Safety
/// The tree must map everything the kernel uses from here on, where it
/// is now. Nothing may use a low address any more.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    let empty = kernel_physical(&raw const boot_empty as u64);
    // SAFETY: the caller's promise.
    unsafe {
        asm!(
            "csrwr {root}, {pgdh}",
            "csrwr {empty}, {pgdl}",
            "csrwr $zero, {dmw0}",
            root = inout(reg) root => _,
            empty = inout(reg) empty => _,
            pgdh = const csr::PGDH,
            pgdl = const csr::PGDL,
            dmw0 = const csr::DMW0,
            options(nostack),
        )
    };
    forget_all();
}

/// Nothing to do: `install_kernel_tables` ended the low window.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree: PGDH.
///
/// # Safety
/// The caller must not be using a low address.
pub unsafe fn activate(root: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!("csrwr {root}, {pgdh}", root = inout(reg) root => _, pgdh = const csr::PGDH, options(nostack)) };
    forget_all();
}

/// No address-space tags (ASIDs) yet: every switch forgets everything.
/// QEMU's CPU has 10 bits of them; using them is for when programs run
/// (the port contract's step 6).
pub fn tags_on() -> bool {
    false
}

/// A process's tree, as its low half (PGDL); the kernel's half stays
/// in PGDH.
///
/// # Safety
/// The tree must be a process's. The caller must not be using a low
/// address.
pub unsafe fn activate_space(root: u64, _tag: u16, _forget: bool, _user_root: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!("csrwr {root}, {pgdl}", root = inout(reg) root => _, pgdl = const csr::PGDL, options(nostack)) };
    forget_all();
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

pub fn forget_tag(_tag: u16) {
    forget_all();
}

/// Each of `pages` forgotten (long-unmap-4): page by page here, where
/// each `flush` waits for nothing remote. Only AArch64 batches its
/// broadcasts' wait.
pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Instructions were written to memory: `ibar` makes this CPU's fetches
/// see them.
pub fn code_written(_start: *const u8, _length: usize) {
    // SAFETY: a barrier only.
    unsafe { asm!("ibar 0", options(nostack, preserves_flags)) };
}

/// A page added to a program's tables where there was none
/// (rv-fill-fence-1's hook): as any mapping - LoongArch's refill caches
/// a missing entry as an invalid pair, and step 1 has one CPU.
pub fn user_page_added(_page: u64) {
    commit_mappings();
}

/// Mappings were added: the TLB may hold their addresses as invalid
/// pairs (the refill fills one for a missing entry), so it forgets.
pub fn commit_mappings() {
    forget_all();
}

/// Beyond this many pages a range is forgotten whole.
const PAGE_BY_PAGE: u64 = 64;

/// This CPU forgets what it remembered of `start..end` (the only CPU
/// running, until several are started).
pub fn forget_everywhere(start: u64, end: u64) {
    if end.saturating_sub(start) / PAGE_SIZE > PAGE_BY_PAGE {
        forget_all();
        return;
    }
    let mut page = start;
    while page < end {
        flush(page);
        page += PAGE_SIZE;
    }
}

/// What `virt` translates to for the kernel, reading or writing: the
/// refill's walk, from PGDH or PGDL by bit 47, then the leaf's V (and D
/// for a write).
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    // Canonical: bits 63-48 copies of bit 47.
    if ((virt as i64) << 16 >> 16) as u64 != virt {
        return None;
    }
    let root: u64;
    // SAFETY: reading a register.
    unsafe {
        if virt >> 47 != 0 {
            asm!("csrrd {}, {pgdh}", out(reg) root, pgdh = const csr::PGDH, options(nomem, nostack, preserves_flags));
        } else {
            asm!("csrrd {}, {pgdl}", out(reg) root, pgdl = const csr::PGDL, options(nomem, nostack, preserves_flags));
        }
    }
    let mut table = root & ADDRESS;
    for level in (1..=4u32).rev() {
        let index = (virt >> (12 + 9 * (level - 1))) & 0x1FF;
        // SAFETY: a table of the tree the CPU uses, read through the
        // direct map (or, before it, the low window: offset 0).
        let entry = unsafe { phys_to_virt(PhysAddr::new(table + 8 * index)).as_ptr::<u64>().read_volatile() };
        if entry & 1 == 0 {
            return None;
        }
        let leaf = level == 1 || (level == 2 && entry & 0x80 != 0);
        if !leaf {
            table = entry & ADDRESS;
            continue;
        }
        // The kernel's: PLV 0. A write needs D.
        if entry & (3 << 2) != 0 || (write && entry & 2 == 0) {
            return None;
        }
        let span = 1u64 << (12 + 9 * (level - 1));
        return Some(entry & ADDRESS & !(span - 1) | virt & (span - 1));
    }
    None
}

/// Makes this CPU forget the translation of the page at `virt`, in
/// every address space (`invtlb` 6: global entries, or the current
/// ASID's, at that address).
pub fn flush(virt: u64) {
    // SAFETY: only discards remembered translations.
    unsafe { asm!("dbar 0", "invtlb 6, $zero, {}", in(reg) virt, options(nostack, preserves_flags)) };
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = 0xFFFF_D000_0020_0000;
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// RISC-V's checks (mmu.rs there), with the walk above for the CPU's
/// reading.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const IMAGE_DELTA as u64;
    let heap = &raw const *boxed as u64;
    let direct = mm::DIRECT_MAP + kernel_physical(constant);
    let guard = mm::kernel_layout().stack_guard;

    let addresses = [code, constant, variable, heap, direct, guard, KERNEL_WINDOW - PAGE_SIZE];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the walk at {address:#x}");
        }
    });
    assert_eq!(cpu_translate(direct, false), Some(kernel_physical(constant)), "the direct map is not direct");
    assert_eq!(cpu_translate(guard, false), None, "the page under the boot stack is mapped");
    // SAFETY: the direct map shows the image too.
    assert_eq!(unsafe { (direct as *const u64).read_volatile() }, READ_ONLY);
    kprintln!("[paging] the kernel's own tables, read by paging.rs and by the refill's rules: {} lookups, all the same", addresses.len());

    assert_eq!(cpu_translate(code, true), None, "the kernel's code is writable");
    assert_eq!(cpu_translate(constant, true), None, "the kernel's constants are writable");
    assert!(cpu_translate(variable, true).is_some(), "the kernel's variables are not writable");
    assert!(cpu_translate(heap, true).is_some(), "the kernel's heap is not writable");
    kprintln!("[paging] code and constants are read-only, variables and the heap writable");

    let low = kernel_physical(code);
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(low, false), None, "the low window the kernel started on is still there");
    kprintln!("[paging] the low half is empty: address 0 and {low:#x}, where this code really is, translate to nothing");

    // A mapping changed under an address the CPU has just read through:
    // after `flush`, it reads the new page.
    let (first, second) = mm::with_memory(|tables, frames| {
        let first = frames.allocate().expect("no free frame");
        let second = frames.allocate().expect("no free frame");
        let flags = Flags::GLOBAL | Flags::NO_EXECUTE;
        // SAFETY: both frames are fresh; written through the direct map
        // and read at TEST_PAGE, mapped to one of them each time.
        unsafe {
            phys_to_virt(first).as_mut_ptr::<u64>().write_volatile(0x0066_6972_7374);
            phys_to_virt(second).as_mut_ptr::<u64>().write_volatile(0x7365_636F_6E64);
            tables.map(VirtAddr::new(TEST_PAGE), first, PageSize::Size4K, flags, frames).expect("mapping the test page");
            commit_mappings();
            assert_eq!((TEST_PAGE as *const u64).read_volatile(), 0x0066_6972_7374);
            assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(first));
            flush(TEST_PAGE);
            tables.map(VirtAddr::new(TEST_PAGE), second, PageSize::Size4K, flags, frames).expect("mapping the test page");
            commit_mappings();
            let read = (TEST_PAGE as *const u64).read_volatile();
            assert_eq!(read, 0x7365_636F_6E64, "after being mapped to another page, the address still reads the old one");
            assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(second));
            flush(TEST_PAGE);
        }
        frames.free(first);
        frames.free(second);
        (first, second)
    });
    kprintln!(
        "[paging] one address mapped to the page at {:#x}, then to the one at {:#x}: the CPU reads the new page there",
        first.as_u64(),
        second.as_u64()
    );
}

/// The kernel touching programs' memory through their addresses is not
/// prevented on LoongArch (no PAN): it touches it only through its
/// copies (process.rs). Said as on RISC-V.
pub fn pan_on() -> bool {
    false
}
