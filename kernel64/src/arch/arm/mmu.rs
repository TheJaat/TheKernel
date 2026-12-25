//! The MMU on ARMv7-A (K175, k175-armv7-1): LPAE's long descriptors
//! (`paging::Format::ArmLpae`) with the 2/2 split.
//!
//! The boot tables (entry.rs) have TTBR0 translate all 4 GiB: the RAM's
//! first 256 MiB at its own address and in the direct map (which starts
//! at the RAM's base, k175-armv7-2). mm.rs builds the
//! kernel's own tree from what they reach; `install_kernel_tables` then
//! splits the space (TTBCR's T0SZ = T1SZ = 1): TTBR1 the kernel's root
//! plus 16 (its entries 2 and 3, the upper 2 GiB), TTBR0 an empty table
//! until a program's tree takes it (`activate_space`). The image stays
//! where the linker put it; kernel pages are global (nG clear) and a
//! program's are not. Since k175-armv7-2 each process's tree goes in
//! TTBR0 with its ASID (spaces.rs's tag, 8 bits), so a switch forgets
//! nothing but what spaces.rs says is another space's.
//!
//! The CPU says what an address translates to (ATS1CPR/ATS1CPW and the
//! 64-bit PAR, as AArch64's `at`), so the self-test compares paging.rs's
//! reading with the CPU's own.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kernel64::armv7::{early, regs, IMAGE_OFFSET, KERNEL_WINDOW, RAM_START, TTBR1_OFFSET};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};

use crate::mm;

static NEXT: AtomicUsize = AtomicUsize::new(0);
static EARLY_OVER: AtomicBool = AtomicBool::new(false);

/// An empty first-level table: TTBR0 while no program's tree is in it
/// (the kernel's own threads), so that nothing below 2 GiB translates.
#[repr(C, align(4096))]
struct Empty([u64; 512]);
static EMPTY: Empty = Empty([0; 512]);

fn empty_root() -> u64 {
    &raw const EMPTY as u64 - IMAGE_OFFSET
}

/// Maps the 2 MiB that hold `physical` in the early device window
/// (kernel64::armv7::early) and returns where `physical` now is: for
/// the console, before the memory manager; `mm::map_mmio` after.
pub fn map_early_device(physical: u64) -> *mut u8 {
    assert!(!EARLY_OVER.load(Ordering::Relaxed), "map_early_device after the memory manager started");
    let step = physical & !(early::BLOCK - 1);
    let table = (&raw mut super::entry::BOOT_DEVICES).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(early::DEVICE_SLOTS) {
        // SAFETY: the boot directory, in .bss; the slot is inside it.
        let entry = unsafe { table.add(early::DEVICE_FIRST + slot).read_volatile() };
        if entry & 0xFF_FFE0_0000 == step {
            return (early::DEVICE_WINDOW + slot as u64 * early::BLOCK + (physical - step)) as *mut u8;
        }
    }
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    assert!(slot < early::DEVICE_SLOTS, "no room left in the early device window");
    let virt = early::DEVICE_WINDOW + slot as u64 * early::BLOCK;
    // SAFETY: an entry never used, in the directory the CPU walks for
    // the window's GiB; the barrier makes the walk see it, and the
    // address is forgotten in case it was looked up before.
    unsafe {
        table.add(early::DEVICE_FIRST + slot).write_volatile(early::device_entry(physical));
        asm!("dsb ishst", options(nostack, preserves_flags));
    }
    flush(virt);
    (virt + (physical - step)) as *mut u8
}

/// The image runs where it is linked: nothing moves it.
pub fn image_slide() -> u64 {
    0
}

/// A kernel address in the image to physical: the direct map's rule
/// (from the RAM's base, k175-armv7-2).
pub fn kernel_physical(virt: u64) -> u64 {
    virt - IMAGE_OFFSET
}

/// What the boot tables map (each at the RAM's address and the window).
pub fn early_reach() -> Range<u64> {
    RAM_START..RAM_START + early::REACH
}

/// LPAE's XN and PXN: always there.
pub fn supports_no_execute() -> bool {
    true
}

pub fn five_levels() -> bool {
    false
}

/// The early device window's blocks, mapped again in the kernel's own
/// tree at the same addresses: the console's pointer stays good.
pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    EARLY_OVER.store(true, Ordering::Relaxed);
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE;
    let table = (&raw const super::entry::BOOT_DEVICES).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(early::DEVICE_SLOTS) {
        // SAFETY: as in `map_early_device`; nothing writes there any more.
        let entry = unsafe { table.add(early::DEVICE_FIRST + slot).read_volatile() };
        let physical = PhysAddr::new(entry & 0xFF_FFE0_0000);
        let virt = VirtAddr::new(early::DEVICE_WINDOW + slot as u64 * early::BLOCK);
        tables
            .map(virt, physical, PageSize::Size2M, flags, frames)
            .unwrap_or_else(|error| panic!("mapping the early device at {physical:#x} again failed: {error:?}"));
    }
}

fn set_ttbr0(root: u64) {
    set_ttbr0_tagged(root, 0);
}

/// TTBR0: `root` under ASID `tag`, in one write (regs::ttbr0).
fn set_ttbr0_tagged(root: u64, tag: u16) {
    let value = regs::ttbr0(root, tag);
    // SAFETY: TTBR0 written; the caller forgets what the TLB held under
    // the ASID if it was another tree's.
    unsafe { asm!("mcrr p15, 0, {}, {}, c2", "isb", in(reg) value as u32, in(reg) (value >> 32) as u32, options(nostack, preserves_flags)) };
}

/// Forgets this CPU's entries under ASID `tag` (TLBIASID): what a
/// space switched to holds there if the tag was another's.
fn forget_tag_here(tag: u16) {
    // SAFETY: drops TLB entries only.
    unsafe { asm!("mcr p15, 0, {}, c8, c7, 2", "dsb nsh", "isb", in(reg) u32::from(tag & 0xFF), options(nostack, preserves_flags)) };
}

fn set_ttbr1(root: u64) {
    let value = root + TTBR1_OFFSET;
    // SAFETY: as `set_ttbr0`, for the upper half's register.
    unsafe { asm!("mcrr p15, 1, {}, {}, c2", "isb", in(reg) value as u32, in(reg) (value >> 32) as u32, options(nostack, preserves_flags)) };
}

/// Forgets every translation, on every CPU (TLBIALLIS), and the branch
/// predictor's targets.
fn forget_all() {
    // SAFETY: drops TLB entries only.
    unsafe { asm!("dsb ishst", "mcr p15, 0, {0}, c8, c3, 0", "mcr p15, 0, {0}, c7, c1, 6", "dsb ish", "isb", in(reg) 0u32, options(nostack, preserves_flags)) };
}

/// Splits the space and makes the kernel's tree the upper half's.
/// TTBR1 first (unused while TTBCR's T1SZ is 0), then the split - from
/// which instruction on, this code (in the upper half) is translated by
/// the kernel's tree, which maps it where the boot tables did - then an
/// empty TTBR0: the identity the first instructions ran in is gone.
///
/// # Safety
/// As on the other CPUs: `root` maps everything the kernel uses now.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    assert!(root < 1 << 32 && root.is_multiple_of(PAGE_SIZE), "the kernel's root at {root:#x}");
    // SAFETY: the tables are written (the barrier makes the walk see
    // them); the caller's promise for the rest.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
    set_ttbr1(root);
    // SAFETY: the split itself (TTBCR); then everything forgotten.
    unsafe { asm!("mcr p15, 0, {}, c2, c0, 2", "isb", in(reg) regs::TTBCR_SPLIT, options(nostack, preserves_flags)) };
    forget_all();
    set_ttbr0(empty_root());
    forget_all();
}

/// A started CPU's TTBR0 from the boot tables (which it came up in,
/// smp.rs) to the empty table, and what its TLB holds of them
/// forgotten (TLBIALL, this CPU only). On the boot CPU
/// `install_kernel_tables` did it.
///
/// # Safety
/// The caller runs in the kernel's half.
pub unsafe fn low_half_off() {
    set_ttbr0(empty_root());
    // SAFETY: drops this CPU's TLB entries only.
    unsafe { asm!("mcr p15, 0, {0}, c8, c7, 0", "dsb nsh", "isb", in(reg) 0u32, options(nostack, preserves_flags)) };
}

/// The kernel's own threads' space: TTBR1 holds the kernel's tree for
/// good, so only the low half goes - the empty table in TTBR0, so that
/// no program's tables stay live under a kernel thread (they may be
/// freed while it runs).
///
/// # Safety
/// `root` must be the kernel's tree.
pub unsafe fn activate(root: u64) {
    debug_assert_eq!(root, mm::kernel_root());
    // ASID 0 - an untagged process's too: what it left is forgotten
    // (AArch64's `tlbi aside1, xzr`). Kernel pages are global.
    set_ttbr0(empty_root());
    forget_tag_here(0);
}

/// ASIDs: LPAE's 8 bits are on every ARMv7 CPU with LPAE.
pub fn tags_on() -> bool {
    true
}

/// A thread's address space: a program's tree in TTBR0 under its ASID
/// (`tag`), forgetting this CPU's entries under the tag first only when
/// spaces.rs says they are another space's (`forget`: always for tag 0,
/// a space past the 255th). The kernel's own threads get the empty
/// table (`activate`).
///
/// # Safety
/// `root` must be a program's tree.
pub unsafe fn activate_space(root: u64, tag: u16, forget: bool, _user_root: u64) {
    if root == mm::kernel_root() {
        // SAFETY: the caller's promise.
        unsafe { activate(root) };
        return;
    }
    set_ttbr0_tagged(root, tag);
    if forget {
        forget_tag_here(tag);
    }
}

/// Separate tables for programs (K94): not on ARMv7.
pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

/// A tag given back (spaces.rs): every CPU forgets its entries
/// (TLBIASIDIS), before another process can be given it.
pub fn forget_tag(tag: u16) {
    // SAFETY: drops TLB entries only; `dsb ish` waits for every CPU.
    unsafe { asm!("dsb ishst", "mcr p15, 0, {}, c8, c3, 2", "dsb ish", "isb", in(reg) u32::from(tag & 0xFF), options(nostack, preserves_flags)) };
}

/// Forgets one page's translation, any ASID, every CPU (TLBIMVAAIS).
pub fn flush(virt: u64) {
    let Ok(virt) = u32::try_from(virt) else { return };
    // SAFETY: drops a TLB entry only.
    unsafe { asm!("dsb ishst", "mcr p15, 0, {}, c8, c3, 3", "dsb ish", "isb", in(reg) virt & !0xFFF, options(nostack, preserves_flags)) };
}

/// Forgets one page's translation, any ASID, on this CPU alone
/// (TLBIMVAA): a temporary mapping's slot (k175-9), which only this CPU
/// ever maps (memory::windows::with_frame).
pub fn flush_here(virt: u64) {
    let Ok(virt) = u32::try_from(virt) else { return };
    // SAFETY: drops a TLB entry only; `dsb nsh` waits for this CPU's.
    unsafe { asm!("dsb ishst", "mcr p15, 0, {}, c8, c7, 3", "dsb nsh", "isb", in(reg) virt & !0xFFF, options(nostack, preserves_flags)) };
}

pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Code was written at `start`: the data cache cleaned to where the
/// instruction fetches see it (DCCMVAU, line by line - the smallest
/// data cache line of this CPU's caches, CTR's DminLine: a stride of a
/// fixed 32 bytes would skip lines on a CPU with 16-byte ones), then
/// the instruction cache and the branch predictor forgotten
/// (ICIALLUIS, BPIALLIS).
pub fn code_written(start: *const u8, length: usize) {
    let kind: u32;
    // SAFETY: reading the register that describes the caches (CTR).
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 1", out(reg) kind, options(nomem, nostack, preserves_flags)) };
    // Bits 16-19: the smallest data cache line, as log2 of its words.
    let stride = 4usize << ((kind >> 16) & 0xF);
    let mut line = start as usize & !(stride - 1);
    let end = start as usize + length;
    while line < end {
        // SAFETY: a cache clean by address changes no data.
        unsafe { asm!("mcr p15, 0, {}, c7, c11, 1", in(reg) line, options(nostack, preserves_flags)) };
        line += stride;
    }
    // SAFETY: as above, then invalidations of the instruction side.
    unsafe { asm!("dsb ish", "mcr p15, 0, {0}, c7, c1, 0", "mcr p15, 0, {0}, c7, c1, 6", "dsb ish", "isb", in(reg) 0u32, options(nostack, preserves_flags)) };
}

/// A program's page added: a walk that found nothing is never kept in
/// the TLB, so only the tables' writes need to be visible to the walk.
pub fn user_page_added(_page: u64) {
    commit_mappings();
}

/// The tables' writes, seen by every CPU's walks.
pub fn commit_mappings() {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}

pub fn forget_everywhere(start: u64, end: u64) {
    if end.saturating_sub(start) > 64 * PAGE_SIZE {
        forget_all();
        return;
    }
    let mut page = start;
    while page < end {
        flush(page);
        page += PAGE_SIZE;
    }
}

/// What the CPU makes of `virt` (ATS1CPR, or ATS1CPW with `write`: a
/// stage 1 lookup as the kernel, PL1): the physical address, None if it
/// faults. With the long descriptors PAR is 64 bits: F (bit 0) for a
/// fault, else the address in bits 39-12.
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    let virt = u32::try_from(virt).ok()?;
    let were = super::disable_interrupts();
    let (low, high): (u32, u32);
    // SAFETY: an address lookup changes nothing but PAR, read at once
    // with interrupts off (nothing else uses PAR).
    unsafe {
        if write {
            asm!("mcr p15, 0, {}, c7, c8, 1", "isb", in(reg) virt, options(nostack, preserves_flags));
        } else {
            asm!("mcr p15, 0, {}, c7, c8, 0", "isb", in(reg) virt, options(nostack, preserves_flags));
        }
        asm!("mrrc p15, 0, {}, {}, c7", out(reg) low, out(reg) high, options(nomem, nostack, preserves_flags));
    }
    super::restore_interrupts(were);
    let par = u64::from(high) << 32 | u64::from(low);
    (par & 1 == 0).then(|| (par & 0xFF_FFFF_F000) | u64::from(virt & 0xFFF))
}

/// An address nothing else uses: the second page past the temporary
/// mappings' slots (selftest.rs has the first; memory::windows's
/// TEST_PAGES_32, k175-9).
const TEST_PAGE: u64 = kernel64::memory::windows::TEST_PAGES_32 + PAGE_SIZE;
static READ_ONLY: u64 = 0x0063_6F6E_7374;
static VARIABLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The kernel's tables checked against the CPU, as on the other ports:
/// paging.rs's reading of each kind of the kernel's mappings is the
/// CPU's own; read-only parts refuse a write lookup; the low half is
/// empty; a mapping changed and flushed reads the new page.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const VARIABLE as u64;
    let heap = &raw const *boxed as u64;
    let layout = mm::kernel_layout();
    let guard = layout.stack_guard;
    let below_image = KERNEL_WINDOW + PAGE_SIZE; // the direct map's own page (RAM_START's second)
    // The last page of low memory the frame allocator has: the direct
    // map reaches it (above it, with -m 3G, is high memory: k175-9).
    let top = mm::with_frames(|frames| frames.total_frames().min(frames.low_limit()) as u64) * PAGE_SIZE;
    let last_low = phys_to_virt(PhysAddr::new(top - PAGE_SIZE)).as_u64();
    let stack = mm::allocate_stack().expect("no stack for the MMU's test");
    let thread_stack = stack.top() - 8;
    let stack_guard = stack.top() - mm::STACK_SLOT;
    let device = early::DEVICE_WINDOW;

    let addresses = [code, constant, variable, heap, guard, below_image, last_low, thread_stack, stack_guard, device, 0, KERNEL_WINDOW - PAGE_SIZE];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the CPU at {address:#x}");
        }
    });
    drop(stack);
    assert_eq!(cpu_translate(guard, false), None, "the page under the boot stack is mapped");
    assert_eq!(cpu_translate(stack_guard, false), None, "a thread stack's guard page is mapped");
    assert_eq!(cpu_translate(constant, false), Some(kernel_physical(constant)), "the image is not where the direct map says");
    kprintln!("[paging] the kernel's own tables, read by paging.rs and by the CPU (ATS1CPR): {} lookups, all the same", addresses.len());
    assert_eq!(cpu_translate(below_image, false), Some(RAM_START + PAGE_SIZE), "the direct map does not start at the RAM's base");
    assert_eq!(cpu_translate(last_low, false), Some(top - PAGE_SIZE), "the direct map does not reach the last frame");
    kprintln!(
        "[paging] the direct map starts at the RAM's base: physical {RAM_START:#x} at {KERNEL_WINDOW:#x}, the last frame ({:#x}) at {last_low:#x}",
        top - PAGE_SIZE
    );

    assert_eq!(cpu_translate(code, true), None, "the kernel's code is writable");
    assert_eq!(cpu_translate(constant, true), None, "the kernel's constants are writable");
    assert!(cpu_translate(variable, true).is_some() && cpu_translate(heap, true).is_some(), "the kernel's variables or heap are not writable");
    mm::with_memory(|tables, _| {
        let flags = |address: u64| tables.translate(VirtAddr::new(address)).expect("mapped").flags;
        assert!(!flags(code).contains(Flags::NO_EXECUTE), "the kernel's code is not executable");
        for address in [constant, variable, heap] {
            assert!(flags(address).contains(Flags::NO_EXECUTE), "{address:#x} is executable");
        }
        assert!([code, constant, variable, heap].iter().all(|&a| !flags(a).contains(Flags::USER)), "a kernel page is a program's");
    });
    kprintln!("[paging] code RX, constants R, variables and the heap RW and XN, none a program's");
    VARIABLE.fetch_add(1, Ordering::Relaxed);

    let low = kernel_physical(code);
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(low, false), None, "the identity the kernel started in is still there");
    kprintln!("[paging] the low half is empty (TTBR0 an empty table): address 0 and {low:#x}, where this code really is, translate to nothing");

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
    asid_selftest();
}

/// ASIDs on this CPU (k175-armv7-2): two programs' trees mapping one
/// low address to different frames, switched between under their own
/// tags without forgetting, read the right frame each time; then one
/// tag for both trees in turn reads right only because the switch
/// forgets the tag's entries (`forget`), as spaces.rs asks when a tag
/// has passed to another space - a CPU that keeps entries while the
/// ASID stays the same would read the first tree's frame (QEMU does).
/// Last, a switch back under that tag without forgetting, then
/// `forget_tag` (a tag given back, TLBIASIDIS): the first tree's frame
/// again. Every switch is the scheduler's own `activate_space`. The
/// tags are the pool's last three, which no process has yet (before
/// init).
fn asid_selftest() {
    const LOW: u64 = 0x1000_0000;
    let [first, second, shared] = [255u16, 254, 253];
    let were = super::disable_interrupts();
    let (rounds, frames_used) = mm::with_memory(|kernel, frames| {
        let a = frames.allocate().expect("no free frame");
        let b = frames.allocate().expect("no free frame");
        // SAFETY: fresh frames, through the direct map; new trees for
        // programs (the kernel's half is TTBR1's, not theirs).
        let (mut tree_a, mut tree_b) = unsafe {
            phys_to_virt(a).as_mut_ptr::<u64>().write_volatile(0xA5A5);
            phys_to_virt(b).as_mut_ptr::<u64>().write_volatile(0xB6B6);
            (
                PageTables::new_user(frames, mm::PHYSICAL_OFFSET, kernel).expect("no frame for a tree"),
                PageTables::new_user(frames, mm::PHYSICAL_OFFSET, kernel).expect("no frame for a tree"),
            )
        };
        let flags = Flags::USER | Flags::NO_EXECUTE;
        tree_a.map(VirtAddr::new(LOW), a, PageSize::Size4K, flags, frames).expect("mapping");
        tree_b.map(VirtAddr::new(LOW), b, PageSize::Size4K, flags, frames).expect("mapping");
        commit_mappings();
        // SAFETY: LOW is mapped in both trees, readable by the kernel
        // (no PAN); interrupts are off, so nothing else runs meanwhile.
        let read = || unsafe { (LOW as *const u64).read_volatile() };
        // SAFETY: both roots are whole program trees sharing the
        // kernel's half; the switch back to the empty table is below.
        let switch = |tree: &PageTables, tag: u16, forget: bool| unsafe { activate_space(tree.root().as_u64(), tag, forget, 0) };
        let mut rounds = 0;
        for round in 0..8 {
            switch(&tree_a, first, round == 0);
            assert_eq!(read(), 0xA5A5, "under ASID {first} the address read another tree's frame");
            switch(&tree_b, second, round == 0);
            assert_eq!(read(), 0xB6B6, "under ASID {second} the address read another tree's frame");
            rounds += 1;
        }
        switch(&tree_a, shared, true);
        assert_eq!(read(), 0xA5A5);
        switch(&tree_b, shared, true);
        assert_eq!(read(), 0xB6B6, "one ASID for two trees: the first tree's entry was kept");
        switch(&tree_a, shared, false);
        forget_tag(shared);
        assert_eq!(read(), 0xA5A5, "a tag given back (TLBIASIDIS): the other tree's entry was kept");
        set_ttbr0(empty_root());
        for tag in [first, second, shared] {
            forget_tag(tag);
        }
        tree_a.destroy(frames);
        tree_b.destroy(frames);
        frames.free(a);
        frames.free(b);
        (rounds, 2)
    });
    super::restore_interrupts(were);
    kprintln!(
        "[paging] ASIDs: two trees at one address, {rounds} times each under its own tag, each read its own frame; one tag for both, forgotten between (at the switch, then given back), read each its own; {frames_used} frames given back"
    );
}

/// No PAN on ARMv7: the kernel reaches programs' pages only through its
/// copies (process.rs), by the direct map.
pub fn pan_on() -> bool {
    false
}
