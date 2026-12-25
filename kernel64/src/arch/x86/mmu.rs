//! The MMU on i686 (K175): PAE paging (k175-2's `Format::X86Pae`).
//!
//! The boot tables (entry.rs) map the first GiB twice; mm.rs builds the
//! kernel's own tables from what the boot tables reach (so every table,
//! the root too, is a frame below 1 GiB: CR3 takes 32 bits) and
//! `install_kernel_tables` loads them (k175-5b-1). Theirs is the kernel's
//! half alone: the identity the first instructions ran in is gone with
//! the load. The image stays where the linker put it (nothing moves it),
//! NX where the CPU has it (`_start` turned EFER.NXE on, and CR0.WP).
//! Global pages are not used (CR4.PGE off): a CR3 reload forgets
//! everything, which `forget_all` counts on.

use core::arch::asm;
use core::ops::Range;

use kernel64::i686::{early, walk, KERNEL_WINDOW};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{PageSize, PageTables};

use crate::mm;


/// The image runs where it is linked: a multiboot loader puts each
/// segment at its physical address, and nothing moves it (no K135
/// relocation on i686).
pub fn image_slide() -> u64 {
    0
}

/// The physical address of a kernel virtual address in the image: the
/// direct map's rule, as the image is in it.
pub fn kernel_physical(virt: u64) -> u64 {
    virt - KERNEL_WINDOW
}

/// What the boot tables map (each at the identity and the window).
pub fn early_reach() -> Range<u64> {
    0..early::REACH
}

/// Whether the kernel's tables may write NX: only if `_start` turned
/// EFER.NXE on (without it bit 63 is reserved, k175-2).
pub fn supports_no_execute() -> bool {
    super::no_execute()
}

pub fn five_levels() -> bool {
    false
}

/// No device is mapped before the memory manager: COM1 is a port.
pub fn map_early_devices(_tables: &mut PageTables, _frames: &mut FrameAllocator) {}

/// Loads the kernel's own tables. EFER.NXE and CR0.WP are on already
/// (`_start`), and NX is written only where `supports_no_execute` said.
/// The root's two kernel entries were made with the tables
/// (`fill_kernel_slots`): the CPU reads all four at this load.
///
/// # Safety
/// As on the other CPUs: `root` maps everything the kernel uses now.
pub unsafe fn install_kernel_tables(root: u64, no_execute: bool) {
    assert!(!no_execute || super::no_execute(), "NX asked for, and EFER.NXE is off");
    // SAFETY: the caller's promise.
    unsafe { activate(root) };
    // The double fault's task loads these too: they map the heap and
    // every stack, which the boot tables do not.
    super::gdt::set_double_fault_root(root as u32);
}

/// Nothing to do: `install_kernel_tables` left the boot tables, and
/// their identity map with them.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// A model-specific register (i686 has rdmsr and wrmsr as x86_64 does:
/// the local APIC's code, by path, reads them through these names).
///
/// # Safety
/// `msr` must exist on this CPU.
pub(super) unsafe fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: the caller's promise.
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
}

/// # Safety
/// `msr` must exist on this CPU, and `value` be one it takes.
pub(super) unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags)) };
}

/// # Safety
/// `root` must be a well-formed PAE tree's root, below 4 GiB, which maps
/// the kernel as the current one does.
pub unsafe fn activate(root: u64) {
    let root = u32::try_from(root).expect("a PAE root above 4 GiB");
    // SAFETY: the caller's promise; the CPU reads the root's four
    // entries now (PAE caches them at the load).
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
}

/// No PCIDs: none in 32-bit mode.
pub fn tags_on() -> bool {
    false
}

/// # Safety
/// As `activate`.
pub unsafe fn activate_space(root: u64, _tag: u16, _forget: bool, _user_root: u64) {
    // SAFETY: the caller's promise.
    unsafe { activate(root) };
}

/// Separate tables for programs (K94): k175-5b-2's, if at all on i686.
pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

/// No separate tables for programs (K94) on i686: nothing goes stale
/// under a user-mode tag (tlb.rs asks).
pub fn user_tag_stale() {}

pub fn forget_tag(_tag: u16) {
    forget_all();
}

/// Forgets every translation: a CR3 reload (global pages are not used
/// yet: CR4.PGE stays off). Also reloads the PDPT's four entries, which
/// a PAE CPU caches at the load - so a new root entry takes effect.
fn forget_all() {
    // SAFETY: CR3 written with its own value: the same tree.
    unsafe { asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack, preserves_flags)) };
}

pub fn flush(virt: u64) {
    let Ok(virt) = u32::try_from(virt) else { return };
    // SAFETY: invlpg only drops a translation.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
}

pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// The PC keeps instruction fetches coherent with writes.
pub fn code_written(_start: *const u8, _length: usize) {}

/// A program's page added: a new PDPT entry is only seen after a CR3
/// reload (k175-2's notes), so reload - cheap, and nothing runs yet.
pub fn user_page_added(_page: u64) {
    forget_all();
}

pub fn commit_mappings() {
    forget_all();
}

pub fn forget_everywhere(start: u64, end: u64) {
    if end.saturating_sub(start) > 64 * 4096 {
        forget_all();
        return;
    }
    let mut page = start;
    while page < end {
        flush(page);
        page += 4096;
    }
}

/// What the CPU makes of `virt` through the tree in CR3 - by the
/// manual's walk (`kernel64::i686::walk`), not paging.rs's: the physical
/// address, None if unmapped or (with `write`) not writable by ring 0.
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    let virt = u32::try_from(virt).ok()?;
    let cr3: u32;
    // SAFETY: reading CR3 changes nothing.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    // SAFETY: the entries of the tree the CPU uses, read through the
    // direct map (where every table is: frames below low memory).
    let read = |physical: u64| unsafe { phys_to_virt(PhysAddr::new(physical)).as_ptr::<u64>().read_volatile() };
    let found = walk::translate(read, cr3, virt, super::no_execute())?;
    (!write || found.writable).then_some(found.physical)
}

/// An address nothing else uses: the second page past the temporary
/// mappings' slots (selftest.rs has the first; memory::windows's
/// TEST_PAGES_32, k175-9).
const TEST_PAGE: u64 = kernel64::memory::windows::TEST_PAGES_32 + PAGE_SIZE;
static READ_ONLY: u64 = 0x0063_6F6E_7374;
static VARIABLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The kernel's tables checked against the CPU (k175-5b-1), as on
/// RISC-V and LoongArch: paging.rs's reading of every kind of the
/// kernel's mappings is the manual's walk's; the parts' permissions are
/// what the CPU will enforce; the low half is empty; a mapping changed
/// and flushed reads the new page.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const VARIABLE as u64;
    let heap = &raw const *boxed as u64;
    let layout = mm::kernel_layout();
    let guard = layout.stack_guard;
    let below_image = KERNEL_WINDOW + 0x1000; // the direct map's own page
    let stack = mm::allocate_stack().expect("no stack for the MMU's test");
    let thread_stack = stack.top() - 8;
    let stack_guard = stack.top() - mm::STACK_SLOT;

    let addresses = [code, constant, variable, heap, guard, below_image, thread_stack, stack_guard, 0, KERNEL_WINDOW - PAGE_SIZE];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the walk at {address:#x}");
        }
    });
    drop(stack);
    assert_eq!(cpu_translate(guard, false), None, "the page under the boot stack is mapped");
    assert_eq!(cpu_translate(stack_guard, false), None, "a thread stack's guard page is mapped");
    assert_eq!(cpu_translate(constant, false), Some(kernel_physical(constant)), "the image is not where the direct map says");
    kprintln!("[paging] the kernel's own tables, read by paging.rs and by the CPU's walk: {} lookups, all the same", addresses.len());

    let cr3: u32;
    // SAFETY: as in cpu_translate.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    let read = |physical: u64| unsafe { phys_to_virt(PhysAddr::new(physical)).as_ptr::<u64>().read_volatile() };
    let nxe = super::no_execute();
    let at = |virt: u64| walk::translate(read, cr3, virt as u32, nxe).expect("mapped");
    let (c, r, v, h) = (at(code), at(constant), at(variable), at(heap));
    assert!(!c.writable && c.executable, "the kernel's code is {c:?}");
    assert!(!r.writable && r.executable != nxe, "the kernel's constants are {r:?}");
    assert!(v.writable && v.executable != nxe, "the kernel's variables are {v:?}");
    assert!(h.writable && h.executable != nxe, "the kernel's heap is {h:?}");
    assert!(!c.user && !r.user && !v.user && !h.user, "a kernel page is a program's");
    kprintln!(
        "[paging] code RX, constants R, variables and the heap RW{}, none a program's",
        if nxe { "; all but the code NX" } else { " (no NX on this CPU)" }
    );
    VARIABLE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);

    let low = kernel_physical(code);
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(low, false), None, "the identity the kernel started in is still there");
    kprintln!("[paging] the low half is empty: address 0 and {low:#x}, where this code really is, translate to nothing");

    // A mapping changed under an address the CPU has just read through:
    // after `flush`, it reads the new page.
    let (first, second) = mm::with_memory(|tables, frames| {
        let first = frames.allocate().expect("no free frame");
        let second = frames.allocate().expect("no free frame");
        let flags = mm::no_execute();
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

/// No SMAP yet (CR4.SMAP: k175-5b-2, with programs).
pub fn pan_on() -> bool {
    false
}
