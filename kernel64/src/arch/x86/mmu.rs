//! The MMU on i686 (K175): PAE paging (k175-2's `Format::X86Pae`).
//!
//! What k175-5a has: the boot tables (entry.rs), the image where the
//! linker put it (nothing moves it), NX when the CPU has it, and the
//! TLB's own instructions (`invlpg`, a CR3 reload). The kernel's own
//! tables - built by mm.rs through these entry points, with the root
//! below 4 GiB - are k175-5b's: the entry points that need them say so.

use core::arch::asm;
use core::ops::Range;

use kernel64::i686::{early, KERNEL_WINDOW};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::PageTables;

use super::k175_5b;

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

/// # Safety
/// As on the other CPUs.
pub unsafe fn install_kernel_tables(_root: u64, _no_execute: bool) {
    k175_5b!("the kernel's own page tables (a PAE root below 4 GiB in CR3)")
}

/// # Safety
/// As on the other CPUs.
pub unsafe fn low_half_off() {
    k175_5b!("leaving the boot tables' identity map")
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

/// Separate tables for programs (K94): k175-5b's, if at all on i686.
pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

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

/// The CPU's own walk, to compare with paging.rs's: k175-5b's, with the
/// kernel's tables.
pub fn cpu_translate(_virt: u64, _write: bool) -> Option<u64> {
    k175_5b!("the MMU's self-test walk")
}

/// The kernel's tables checked against the CPU: k175-5b's.
pub fn selftest() {
    k175_5b!("the MMU's self-test")
}

/// No SMAP in k175-5a (CR4.SMAP: k175-5b).
pub fn pan_on() -> bool {
    false
}
