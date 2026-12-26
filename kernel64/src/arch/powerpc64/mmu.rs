//! The MMU: what the memory manager (mm.rs) asks of this CPU - radix
//! trees (paging.rs's `Format::Radix`, kernel64::ppc64 says why radix).
//!
//! The CPU finds a tree through the process table, registered with the
//! hypervisor at boot (H_REGISTER_PROC_TBL, `register`): entry 0 is the
//! kernel's tree, for quadrant 3 (0xC000...); entry PIDR a program's,
//! for quadrant 0. Each CPU has its own PID (k171-3: 1 + its number,
//! kernel64::ppc64::smp::user_pid), and its entry is rewritten at every
//! switch of address space on that CPU - no tags yet: the CPU forgets
//! its PID's translations each time, with `tlbiel`, as only it ever
//! runs under that PID. With no program, the entry is an empty tree
//! (`EMPTY_ROOT`), so that the kernel's low addresses - address 0 among
//! them - translate to nothing.
//!
//! A program's mapping taken away is forgotten by `tlbie` under every
//! running CPU's PID: `tlbie` reaches every CPU of the partition (GTSE),
//! and `tlbsync; ptesync` waits until all have done it - so no IPI is
//! needed for a TLB shootdown here, as on AArch64 (tlb.rs).
//!
//! Before the kernel's tree, the CPU runs with translation off, where an
//! address's top four bits are ignored: so the first tables and the
//! frame bitmap are written at their physical addresses (`early_reach`:
//! all of memory), and the image runs at its linked address throughout.
//! `install_kernel_tables` fills the process table and turns
//! translation on.
//!
//! The TLB keeps only valid translations, tagged with their PID; a
//! change to a valid entry needs `tlbie` (the guest may use it: GTSE,
//! asked for in `cas`) with `ptesync` before and `tlbsync; ptesync`
//! after. An added entry needs only `ptesync`.

use core::arch::{asm, global_asm};
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, BIG_PAGE_SIZE, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::ppc64::{hcall, index, leaf, msr, process_entry, tlbie, tlbiel, translatable, KERNEL_BASE, LEVEL_BITS, RELOCATED_VECTORS, ROOT_BITS};

use crate::mm;

/// The PID this CPU's programs run under (k171-3: each CPU its own,
/// its entry rewritten per space).
fn user_pid() -> u64 {
    kernel64::ppc64::smp::user_pid(super::cpu())
}

/// The process table: 4 KiB (the smallest, 256 entries of two
/// doublewords), big-endian like the trees.
#[repr(C, align(4096))]
struct ProcessTable([AtomicU64; 512]);
static PROCESS_TABLE: ProcessTable = ProcessTable([const { AtomicU64::new(0) }; 512]);

/// A root with nothing in it: quadrant 0 when no program runs.
#[repr(C, align(65536))]
struct EmptyRoot([u64; 1 << ROOT_BITS]);
static EMPTY_ROOT: EmptyRoot = EmptyRoot([0; 1 << ROOT_BITS]);

global_asm!(
    r#"
    .section .text
    // void translation_to(u64 msr /* r3 */): returns to the caller with
    // this MSR - translation on or off - through rfid, which changes
    // the MSR and the instruction address at once.
    .global translation_to
translation_to:
    mflr    4
    mtsrr0  4
    mtsrr1  3
    rfid
"#
);

extern "C" {
    fn translation_to(msr: u64);
}

fn physical<T: ?Sized>(thing: *const T) -> u64 {
    (thing as *const u8 as u64).wrapping_sub(KERNEL_BASE)
}

/// Registers the process table with the hypervisor (radix trees, the
/// guest's tlbie allowed). Once, at boot, after `cas` chose radix.
pub fn register() -> i64 {
    let (result, _) = super::hv::call(hcall::REGISTER_PROC_TBL, [hcall::TABLE_FLAGS, physical(&raw const PROCESS_TABLE), 0, 0, 0, 0]);
    result
}

fn set_entry(pid: u64, root: u64) {
    PROCESS_TABLE.0[2 * pid as usize].store(process_entry(root, ROOT_BITS).to_be(), Ordering::Relaxed);
    PROCESS_TABLE.0[2 * pid as usize + 1].store(0, Ordering::Relaxed);
}

fn entry_root(pid: u64) -> u64 {
    u64::from_be(PROCESS_TABLE.0[2 * pid as usize].load(Ordering::Relaxed)) & 0x0FFF_FFFF_FFFF_FF00
}

fn ptesync() {
    // SAFETY: a barrier only.
    unsafe { asm!("ptesync", options(nostack, preserves_flags)) };
}

/// `tlbie` with RB and RS as given (kernel64::ppc64's encoding), then
/// the barriers that make it done everywhere.
fn invalidate(rb: u64, rs: u64, ric: u32) {
    ptesync();
    // SAFETY: only discards remembered translations.
    unsafe {
        match ric {
            0 => asm!(".long {i}", "eieio", "tlbsync", "ptesync", i = const tlbie(4, 5, 0, 1, 1), in("r4") rb, in("r5") rs, options(nostack, preserves_flags)),
            _ => asm!(".long {i}", "eieio", "tlbsync", "ptesync", i = const tlbie(4, 5, 2, 1, 1), in("r4") rb, in("r5") rs, options(nostack, preserves_flags)),
        }
    }
}

/// Everything of `pid` forgotten, on every CPU: its translations and
/// the walk's cache.
fn forget_pid(pid: u64) {
    let (rb, rs) = kernel64::ppc64::tlbiel_pid(pid);
    invalidate(rb, rs, 2);
}

/// Everything of `pid` forgotten on this CPU only (`tlbiel`): a CPU's
/// own PID, which no other CPU runs under.
fn forget_pid_here(pid: u64) {
    let (rb, rs) = kernel64::ppc64::tlbiel_pid(pid);
    ptesync();
    // SAFETY: only discards remembered translations.
    unsafe { asm!(".long {i}", "ptesync", i = const tlbiel(4, 5, 2, 1, 1), in("r4") rb, in("r5") rs, options(nostack, preserves_flags)) };
}

/// The PIDs a translation of `virt` may be remembered under: 0 for
/// quadrant 3 (the kernel's, the same on every CPU), and for quadrant 0
/// every started CPU's own - a program's threads may run on any of them.
fn pids_of(virt: u64) -> core::ops::Range<u64> {
    if virt >> 62 == 3 {
        0..1
    } else {
        kernel64::ppc64::smp::user_pids(super::smp::running())
    }
}

/// The PID whose tree translates `virt` on this CPU.
fn pid_here(virt: u64) -> u64 {
    if virt >> 62 == 3 { 0 } else { user_pid() }
}

static LOADED_AT: AtomicU64 = AtomicU64::new(0);

pub fn set_load_address(loaded_at: u64) {
    LOADED_AT.store(loaded_at, Ordering::Relaxed);
}

/// How far the loader moved the image's addresses (K135): never here.
pub fn image_slide() -> u64 {
    0
}

/// The image is in the direct map: its physical address is the low
/// bits.
pub fn kernel_physical(virt: u64) -> u64 {
    virt.wrapping_sub(KERNEL_BASE)
}

/// With translation off, every physical address is reachable (the top
/// four bits of the linked address are ignored).
pub fn early_reach() -> Range<u64> {
    0..(1 << 48)
}

/// The radix leaf's execute bit: always.
pub fn supports_no_execute() -> bool {
    true
}

/// Four levels (paging.rs's radix tree), no LA57.
pub fn five_levels() -> bool {
    false
}

/// The vectors' page at physical 0x4000, where interrupts go with
/// translation on (0xC000_0000_0000_4000: AIL 3): the direct map has it
/// as data, so its big page is split and the page made code (read and
/// run, not written).
pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    let vectors = VirtAddr::new(RELOCATED_VECTORS);
    tables.split(vectors, frames).unwrap_or_else(|error| panic!("splitting the direct map at the vectors failed: {error:?}"));
    tables.unmap(vectors);
    tables
        .map(vectors, PhysAddr::new(kernel_physical(RELOCATED_VECTORS)), PageSize::Size4K, Flags::GLOBAL, frames)
        .unwrap_or_else(|error| panic!("mapping the vectors failed: {error:?}"));
}

/// Makes the tree at physical `root` the kernel's (process table entry
/// 0), an empty one this CPU's PID's, and turns translation on.
///
/// # Safety
/// The tree must map everything the kernel uses from here on, where it
/// is now - the image, the boot stack, the direct map, the vectors.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    set_entry(0, root);
    set_entry(user_pid(), physical(&raw const EMPTY_ROOT));
    ptesync();
    // SAFETY: PIDR names the entry quadrant 0 uses; nothing translates
    // yet.
    unsafe { asm!("mtspr 48, {}", "isync", in(reg) user_pid(), options(nostack, preserves_flags)) };
    forget_pid(0);
    forget_pid(user_pid());
    let now: u64;
    // SAFETY: reads the MSR.
    unsafe { asm!("mfmsr {}", out(reg) now, options(nomem, nostack, preserves_flags)) };
    // SAFETY: the caller's promise: everything the kernel runs on is
    // mapped where it is.
    unsafe { translation_to(now | msr::IR | msr::DR) };
}

/// Nothing to do: there is no low map.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree.
///
/// # Safety
/// The tree must be the kernel's.
pub unsafe fn activate(root: u64) {
    set_entry(0, root);
    forget_pid(0);
}

/// No address-space tags yet: every switch forgets this CPU's PID's
/// translations.
pub fn tags_on() -> bool {
    false
}

/// A process's tree for quadrant 0; root 0 (a kernel thread's) is the
/// empty tree.
///
/// # Safety
/// The tree must be a process's.
pub unsafe fn activate_space(root: u64, _tag: u16, _forget: bool, _user_root: u64) {
    let pid = user_pid();
    set_entry(pid, if root == 0 { physical(&raw const EMPTY_ROOT) } else { root });
    forget_pid_here(pid);
}

/// CPU `cpu`'s PID given the empty tree, before it starts (smp.rs): the
/// started CPU turns translation on under it.
pub fn prepare_cpu(cpu: usize) {
    set_entry(kernel64::ppc64::smp::user_pid(cpu), physical(&raw const EMPTY_ROOT));
    ptesync();
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

pub fn forget_tag(_tag: u16) {
    forget_pid_here(user_pid());
}

pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Instructions were written to memory: the data cache's lines pushed
/// out and the instruction cache's forgotten, line by line (32 bytes, as
/// small as any POWER's line), then `isync`.
pub fn code_written(start: *const u8, length: usize) {
    const LINE: u64 = 32;
    // The lines from the start's to the end's (kernel64::cachelines: the
    // end from the unrounded start - rounded first, an unaligned
    // breakpoint's last line was left out).
    let lines = || kernel64::cachelines::lines(start as u64, length as u64, LINE);
    // SAFETY: cache operations on lines the caller wrote, and barriers.
    unsafe {
        for line in lines() {
            asm!("dcbst 0, {}", in(reg) line, options(nostack, preserves_flags));
        }
        asm!("sync", options(nostack, preserves_flags));
        for line in lines() {
            asm!("icbi 0, {}", in(reg) line, options(nostack, preserves_flags));
        }
        asm!("sync", "isync", options(nostack, preserves_flags));
    }
}

/// A page added where there was none: the TLB keeps no invalid entries,
/// but the walker must see the store first.
pub fn user_page_added(_page: u64) {
    ptesync();
}

pub fn commit_mappings() {
    ptesync();
}

/// Beyond this many pages a range is forgotten whole.
const PAGE_BY_PAGE: u64 = 64;

/// This CPU (and every other: `tlbie`) forgets `start..end`.
pub fn forget_everywhere(start: u64, end: u64) {
    if end.saturating_sub(start) / PAGE_SIZE > PAGE_BY_PAGE {
        pids_of(start).for_each(forget_pid);
        return;
    }
    let mut page = start & !(PAGE_SIZE - 1);
    while page < end {
        flush(page);
        page += PAGE_SIZE;
    }
}

/// The translation of `virt` forgotten: as a 4 KiB page and as a 2 MiB
/// one (`tlbie`'s AP field says the size; which one the TLB holds
/// depends on the leaf).
/// Under every PID it may be remembered under (`pids_of`).
pub fn flush(virt: u64) {
    for pid in pids_of(virt) {
        let rs = pid << 32;
        invalidate(virt & !(PAGE_SIZE - 1), rs, 0);
        invalidate((virt & !(BIG_PAGE_SIZE - 1)) | 1 << 5, rs, 0);
    }
}

/// What `virt` translates to for the kernel, reading or writing: the
/// CPU's walk, written apart from paging.rs's - from the process table
/// entry its quadrant names, each entry big-endian, to a leaf that
/// lets the kernel read (and write).
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    if !translatable(virt) {
        return None;
    }
    let mut table = entry_root(pid_here(virt));
    if table == 0 {
        return None;
    }
    for level in (1..=4u32).rev() {
        // SAFETY: a table of a tree the CPU walks, through the direct map.
        let entry = u64::from_be(unsafe { phys_to_virt(PhysAddr::new(table + 8 * index(virt, level))).as_ptr::<u64>().read_volatile() });
        if entry & leaf::VALID == 0 {
            return None;
        }
        if entry & leaf::LEAF == 0 {
            if level == 1 || entry & leaf::NEXT_SIZE_MASK != u64::from(LEVEL_BITS) {
                return None;
            }
            table = entry & leaf::NEXT_MASK;
            continue;
        }
        if entry & leaf::READ == 0 || (write && entry & leaf::READ_WRITE == 0) || entry & leaf::REFERENCED == 0 {
            return None;
        }
        let span = 1u64 << (12 + LEVEL_BITS * (level - 1));
        return Some(entry & leaf::ADDRESS_MASK & !(span - 1) | virt & (span - 1));
    }
    None
}

/// Whether the kernel's tree lets the kernel run what is at `virt`.
fn runnable(virt: u64) -> bool {
    let mut table = entry_root(0);
    for level in (1..=4u32).rev() {
        // SAFETY: as in `cpu_translate`.
        let entry = u64::from_be(unsafe { phys_to_virt(PhysAddr::new(table + 8 * index(virt, level))).as_ptr::<u64>().read_volatile() });
        if entry & leaf::VALID == 0 {
            return false;
        }
        if entry & leaf::LEAF != 0 {
            return entry & leaf::EXECUTE != 0;
        }
        table = entry & leaf::NEXT_MASK;
    }
    false
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = KERNEL_BASE | 0xD000_0020_0000;
static READ_ONLY: u64 = 0x0063_6F6E_7374;
static WRITABLE: AtomicU64 = AtomicU64::new(1);

/// s390x's checks (mmu.rs there), with the CPU's walk against
/// paging.rs's.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const WRITABLE as u64;
    let heap = &raw const *boxed as u64;
    let direct = mm::DIRECT_MAP + kernel_physical(constant);
    let guard = mm::kernel_layout().stack_guard;

    let addresses = [code, constant, variable, heap, direct, guard, RELOCATED_VECTORS, TEST_PAGE];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the CPU's walk at {address:#x}");
        }
    });
    assert_eq!(cpu_translate(direct, false), Some(kernel_physical(constant)), "the direct map is not direct");
    assert_eq!(cpu_translate(guard, false), None, "the page under the boot stack is mapped");
    // SAFETY: the direct map shows the image too.
    assert_eq!(unsafe { (direct as *const u64).read_volatile() }, READ_ONLY);
    kprintln!("[paging] the kernel's radix tree, read by paging.rs and by the CPU's rules: {} lookups, all the same", addresses.len());

    assert_eq!(cpu_translate(code, true), None, "the kernel's code is writable");
    assert_eq!(cpu_translate(constant, true), None, "the kernel's constants are writable");
    assert!(cpu_translate(variable, true).is_some(), "the kernel's variables are not writable");
    assert!(cpu_translate(heap, true).is_some(), "the kernel's heap is not writable");
    assert!(runnable(code) && !runnable(variable) && !runnable(heap) && !runnable(constant), "execute permissions are wrong");
    assert!(runnable(RELOCATED_VECTORS) && cpu_translate(RELOCATED_VECTORS, true).is_none(), "the vectors' page is not code");
    kprintln!("[paging] code runs and is read-only, constants read-only, variables and the heap writable, neither runs; the vectors' page is code");

    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(kernel_physical(code), false), None, "the image's physical address translates in quadrant 0");
    kprintln!("[paging] quadrant 0 is PID 1's empty tree: 0 and {:#x}, where this code really is, translate to nothing", kernel_physical(code));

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
            assert_eq!(cpu_translate(TEST_PAGE, false), None, "an unmapped page still translates");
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

/// The kernel can reach a program's memory through its addresses (no
/// AMR keys are set): it touches it only through its copies.
pub fn pan_on() -> bool {
    false
}
