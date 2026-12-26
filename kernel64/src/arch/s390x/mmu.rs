//! The MMU: what the memory manager (mm.rs) asks of this CPU.
//!
//! s390x translates through the address space the PSW names: the kernel
//! runs in the home space (control register 13: the kernel's tree), a
//! program in the primary space (control register 1: its process's
//! tree). Two roots, as AArch64's TTBR1 and TTBR0 - but the kernel's
//! tree maps no program, and a program's no part of the kernel: the
//! kernel reaches a program's memory through its frames (process.rs),
//! never its addresses. The kernel's tree has one thing in its low half,
//! the lowcore at virtual 0 (traps.rs says why), which no program's tree
//! has.
//!
//! The TLB keeps only valid translations, each tagged with the tree it
//! came from; a change to a valid entry needs a purge, which here is
//! the whole TLB: this CPU's (`ptlb`) while it runs alone, every CPU's
//! once others run (k172-4: `csp` with its purge bit, which returns once
//! all have purged, as Linux's `__tlb_flush_global`).

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::s390x::{asce, cr0, facilities, BOOT_REACH, KERNEL_WINDOW, LOWCORE_SIZE, TEXT_OFFSET};

use crate::mm;

static IMAGE_DELTA: AtomicU64 = AtomicU64::new(KERNEL_WINDOW);
static NO_EXECUTE: AtomicBool = AtomicBool::new(false);

pub fn set_load_address(loaded_at: u64) {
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

/// What the boot tables reach at its physical address: the first 2 GiB
/// (entry.rs).
pub fn early_reach() -> Range<u64> {
    0..BOOT_REACH
}

/// NX where the machine has instruction-execution protection (facility
/// 130), turned on here, in control register 0, before the kernel's
/// tables are made.
pub fn supports_no_execute() -> bool {
    let on = super::has_facility(facilities::EXECUTE_PROTECTION);
    kernel64::paging::set_s390_no_execute(on);
    NO_EXECUTE.store(on, Ordering::Relaxed);
    on
}

/// Not x86's LA57: s390x's trees are always five levels (paging.rs).
pub fn five_levels() -> bool {
    false
}

/// The lowcore, at virtual 0 in the kernel's tree: this CPU's prefix
/// area (real 0-8 KiB, which prefixing turns into the CPU's own).
pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    let flags = Flags::WRITABLE | Flags::GLOBAL | Flags::NO_EXECUTE;
    for page in (0..LOWCORE_SIZE).step_by(PAGE_SIZE as usize) {
        tables
            .map(VirtAddr::new(page), PhysAddr::new(page), PageSize::Size4K, flags, frames)
            .unwrap_or_else(|error| panic!("mapping the lowcore at {page:#x} failed: {error:?}"));
    }
}

fn load_control(register: u32, value: u64) {
    // SAFETY: the callers load only the address-space registers, with
    // elements of well-formed trees, and purge the TLB after.
    unsafe {
        match register {
            1 => asm!("lctlg %c1, %c1, 0({})", in(reg_addr) &raw const value, options(nostack)),
            7 => asm!("lctlg %c7, %c7, 0({})", in(reg_addr) &raw const value, options(nostack)),
            13 => asm!("lctlg %c13, %c13, 0({})", in(reg_addr) &raw const value, options(nostack)),
            _ => unreachable!("not an address-space register"),
        }
    }
}

/// This CPU forgets every translation.
fn purge() {
    // SAFETY: only discards remembered translations.
    unsafe { asm!("ptlb", options(nostack, preserves_flags)) };
}

/// Every running CPU forgets every translation: this one alone while no
/// other runs.
fn purge_everywhere() {
    if !super::smp::others_running() {
        purge();
        return;
    }
    let word = core::sync::atomic::AtomicU32::new(0);
    // SAFETY: compares the word (0) with r2's low half and swaps in r3's
    // (0): unchanged; the address's low bit asks every CPU's TLB purged.
    unsafe {
        asm!(
            "csp %r2, {address}",
            address = in(reg) word.as_ptr() as u64 | 1,
            inout("r2") 0u64 => _,
            in("r3") 0u64,
            options(nostack),
        )
    };
}

/// The kernel's tree's element, for a CPU being started (smp.rs).
pub fn kernel_asce() -> u64 {
    KERNEL_ASCE.load(Ordering::Relaxed)
}

/// The kernel's tree, for the primary space when no program runs: the
/// kernel's root, its element.
static KERNEL_ASCE: AtomicU64 = AtomicU64::new(0);

/// Makes the tree at physical `root` the kernel's (the home space, and
/// the primary and secondary while no program runs), and turns on
/// low-address protection and, if the machine has it, execute
/// protection. The boot tables' low map ends with them.
///
/// # Safety
/// The tree must map everything the kernel uses from here on, where it
/// is now, and the lowcore at 0. Nothing may use a low address but the
/// lowcore any more.
pub unsafe fn install_kernel_tables(root: u64, no_execute: bool) {
    let element = asce::for_root(root);
    KERNEL_ASCE.store(element, Ordering::Relaxed);
    load_control(13, element);
    load_control(7, element);
    load_control(1, element);
    purge();
    let mut on = cr0::LOW_ADDRESS_PROTECTION;
    if no_execute {
        on |= cr0::EXECUTE_PROTECTION;
    }
    super::control_set(0, on);
}

/// Nothing to do: `install_kernel_tables` ended the low map.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree: the home space's.
///
/// # Safety
/// The tree must be the kernel's.
pub unsafe fn activate(root: u64) {
    let element = asce::for_root(root);
    KERNEL_ASCE.store(element, Ordering::Relaxed);
    load_control(13, element);
    purge();
}

/// No address-space tags here: every switch purges.
pub fn tags_on() -> bool {
    false
}

/// A process's tree, as the primary space a program runs in; the
/// kernel's stays the home space's. A root 0 (a kernel thread's) leaves
/// the kernel's tree there.
///
/// # Safety
/// The tree must be a process's.
pub unsafe fn activate_space(root: u64, _tag: u16, _forget: bool, _user_root: u64) {
    let element = if root == 0 { KERNEL_ASCE.load(Ordering::Relaxed) } else { asce::for_root(root) };
    load_control(1, element);
    purge();
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

pub fn forget_tag(_tag: u16) {
    purge();
}

/// Each of `pages` forgotten (long-unmap-4): the TLB once, whole, on
/// every CPU.
pub fn flush_pages(_pages: &[u64]) {
    purge_everywhere();
}

/// Instructions were written to memory: a serializing instruction makes
/// this CPU's fetches see them (s390x's caches are coherent with its
/// own stores).
pub fn code_written(_start: *const u8, _length: usize) {
    // SAFETY: a barrier only.
    unsafe { asm!("bcr 15, 0", options(nostack, preserves_flags)) };
}

/// A page added where there was none: the TLB keeps no invalid entries,
/// so there is nothing to forget.
pub fn user_page_added(_page: u64) {}

/// Mappings were added: nothing, as `user_page_added`.
pub fn commit_mappings() {}

/// Every CPU forgets what it remembered of `start..end`: all of it.
pub fn forget_everywhere(_start: u64, _end: u64) {
    purge_everywhere();
}

/// What `virt` translates to for the kernel, as the CPU says (`lrag`,
/// through the home space). None if it does not translate.
pub fn cpu_translate(virt: u64) -> Option<u64> {
    let (real, cc): (u64, u64);
    // SAFETY: only asks for a translation; an address that has none sets
    // a condition code (or stores the exception's code), nothing more.
    unsafe {
        asm!(
            "lrag {real}, 0({virt})",
            "ipm {cc}",
            "srlg {cc}, {cc}, 28",
            real = out(reg) real,
            cc = out(reg) cc,
            virt = in(reg_addr) virt,
            options(nostack),
        )
    };
    (cc & 3 == 0).then_some(real)
}

/// Whether the kernel's tree lets `virt` be written: its own walk - not
/// paging.rs's code, so the self-test compares two readings - of the
/// tree control register 13 names, for the leaf's protect bit (and the
/// CPU's `lrag` for whether it translates at all).
fn writable(virt: u64) -> Option<bool> {
    let element: u64;
    let mut stored = 0u64;
    // SAFETY: reads control register 13 into `stored`.
    unsafe { asm!("stctg %c13, %c13, 0({})", in(reg_addr) &raw mut stored, options(nostack)) };
    element = stored;
    let mut table = asce::root(element);
    let mut protect = false;
    for level in (1..=5u32).rev() {
        let (shift, mask) = if level == 1 { (12, 0xFF) } else { (20 + 11 * (level - 2), 0x7FF) };
        let index = (virt >> shift) & mask;
        // SAFETY: a table of the tree the CPU uses, read through the
        // direct map.
        let entry = unsafe { phys_to_virt(PhysAddr::new(table + 8 * index)).as_ptr::<u64>().read_volatile() };
        let invalid = if level == 1 { 0x400 } else { 0x20 };
        if entry & invalid != 0 {
            return None;
        }
        protect |= entry & 0x200 != 0;
        if level == 1 || (level == 2 && entry & 0x400 != 0) {
            return Some(!protect);
        }
        table = if level == 2 { entry & !0x7FF } else { entry & !0xFFF };
    }
    None
}

/// Makes the CPUs forget the translation of the page at `virt`: the
/// whole TLB, every CPU's (`ipte` would need the entry still valid).
pub fn flush(_virt: u64) {
    purge_everywhere();
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = 0xFFFF_D000_0020_0000;
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// RISC-V's checks (mmu.rs there), with the CPU's own reading (`lrag`)
/// against paging.rs's.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const IMAGE_DELTA as u64;
    let heap = &raw const *boxed as u64;
    let direct = mm::DIRECT_MAP + kernel_physical(constant);
    let guard = mm::kernel_layout().stack_guard;

    let addresses = [code, constant, variable, heap, direct, guard, KERNEL_WINDOW - PAGE_SIZE, 0x200, 0x1000];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address), "the tables read differently by the CPU at {address:#x}");
        }
    });
    assert_eq!(cpu_translate(direct), Some(kernel_physical(constant)), "the direct map is not direct");
    assert_eq!(cpu_translate(guard), None, "the page under the boot stack is mapped");
    assert_eq!(cpu_translate(0x200), Some(0x200), "the lowcore is not at 0");
    // SAFETY: the direct map shows the image too.
    assert_eq!(unsafe { (direct as *const u64).read_volatile() }, READ_ONLY);
    kprintln!("[paging] the kernel's own tables, read by paging.rs and by the CPU (lrag): {} lookups, all the same", addresses.len());

    assert_eq!(writable(code), Some(false), "the kernel's code is writable");
    assert_eq!(writable(constant), Some(false), "the kernel's constants are writable");
    assert_eq!(writable(variable), Some(true), "the kernel's variables are not writable");
    assert_eq!(writable(heap), Some(true), "the kernel's heap is not writable");
    kprintln!(
        "[paging] code and constants are read-only, variables and the heap writable; execute protection {}",
        if NO_EXECUTE.load(Ordering::Relaxed) { "on" } else { "not on this machine" }
    );

    let low = kernel_physical(code);
    assert_eq!(cpu_translate(low), None, "the low map the kernel started on is still there");
    assert_eq!(cpu_translate(LOWCORE_SIZE), None, "more than the lowcore is mapped low");
    kprintln!("[paging] the low half holds only the lowcore: {:#x} and {low:#x}, where this code really is, translate to nothing", LOWCORE_SIZE);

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
            assert_eq!(cpu_translate(TEST_PAGE), None, "an unmapped page still translates");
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

/// The kernel cannot touch a program's memory through its addresses at
/// all on s390x (the home space maps none of it): said as "on".
pub fn pan_on() -> bool {
    true
}
