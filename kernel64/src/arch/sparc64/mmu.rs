//! The MMU on SPARC64 (K173): what the memory manager (mm.rs) asks of
//! this CPU.
//!
//! The sun4u MMU is a TLB the kernel fills (entry.rs's miss handler)
//! from windows it computes - the image's, the direct map, the boot
//! identity window - and from two roots: `TLB_ROOTS[0]` a process's tree
//! for the low half, `TLB_ROOTS[1]` the kernel's for the high. So a
//! change to a table needs only the TLB told: a demap of the page.
//!
//! Before the kernel's tables the identity window is open (`TLB_ROOTS[2]`
//! its end): mm::init writes its first tables and its frame bitmap at
//! their physical addresses (`early_reach`), as on MIPS with ERL.
//! `install_kernel_tables` closes it and forgets every TTE the handler
//! made, keeping the locked ones (the image's, entry.rs).
//!
//! Contexts (k173-5): the kernel runs in context 0, a process in its own
//! - its space's tag (spaces.rs), `kernel64::sparc64::context_of`. The
//! secondary context register always holds the running process's: the
//! way back to user mode copies it into the primary (entry.rs), and the
//! spills and fills of a program's windows go through it. A switch to a
//! process keeps what the TLB holds of it, unless the tag was another
//! space's since (`forget`): then that context is demapped first.
//!
//! The TSB (k173-6): a table in memory of the walk's answers, which the
//! miss handler looks in before it walks (entry.rs) - a direct-mapped
//! cache of TTEs by page, tagged with the address and context the MMU's
//! tag access register gives (kernel64::sparc64::tsb). What makes the
//! TLB forget makes the TSB forget too: a page's demap clears its entry
//! (`flush`), a context's or everything's clears all of it. The miss
//! handler reads and writes it physically; the kernel writes it so too
//! (`tsb_clear`), never through the image's window - the UltraSPARC's
//! data cache is virtually indexed, and the handler's accesses bypass
//! it.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::Ordering;

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::sparc64::{asi, index, leaf, tsb, tte, tte_of_big, tte_of_leaf, window_of, window_physical, Window, IDENTITY_SIZE, KERNEL_WINDOW, LEVELS, TLB_ENTRIES};

use super::entry::TLB_ROOTS;
use crate::mm;

pub fn init() {
    forget_all();
    TLB_ROOTS[5].store(kernel_physical(TSB.as_ptr() as u64), Ordering::Relaxed);
}

/// The TSB: ENTRIES pairs of (tag, TTE). A tag of 0 is no entry: address
/// 0 in context 0 is never walked (the boot identity window answers it,
/// then nothing does).
static TSB: [core::sync::atomic::AtomicU64; 2 * tsb::ENTRIES as usize] = [const { core::sync::atomic::AtomicU64::new(0) }; 2 * tsb::ENTRIES as usize];

/// The TSB's tag at entry `entry` made 0 - physically, as the miss
/// handler reads it.
fn tsb_clear(entry: u64) {
    let at = kernel_physical(TSB.as_ptr() as u64) + 16 * entry;
    // SAFETY: a doubleword of the TSB, physical: only the miss handler
    // reads it, which then walks.
    unsafe { asm!("stxa %g0, [{a}] {asi}", a = in(reg) at, asi = const asi::PHYS_USE_EC, options(nostack, preserves_flags)) };
}

/// Whether the TSB holds a TTE for `virt`'s page in context 0 (the
/// kernel's), read physically as the miss handler does.
fn tsb_holds(virt: u64) -> bool {
    let at = kernel_physical(TSB.as_ptr() as u64) + 16 * tsb::entry(virt);
    let (tag, data): (u64, u64);
    // SAFETY: reads of the TSB, physical.
    unsafe {
        asm!(
            "ldxa [{a}] {asi}, {t}",
            "ldxa [{b}] {asi}, {d}",
            a = in(reg) at,
            b = in(reg) at + 8,
            t = out(reg) tag,
            d = out(reg) data,
            asi = const asi::PHYS_USE_EC,
            options(nostack, preserves_flags, readonly),
        )
    };
    tag == virt & !(PAGE_SIZE - 1) && data & tte::VALID != 0
}

/// The whole TSB forgotten.
fn tsb_forget_all() {
    for entry in 0..tsb::ENTRIES {
        tsb_clear(entry);
    }
}

/// The entry that could hold `virt`'s page forgotten, in any context.
fn tsb_forget_page(virt: u64) {
    tsb_clear(tsb::entry(virt));
}

pub fn tlb_entries() -> u64 {
    TLB_ENTRIES
}

/// Every TTE of both TLBs this CPU holds forgotten, but the locked ones:
/// each entry read through the TLB's data access register, and an
/// unlocked one written invalid (its tag from the tag access register,
/// set to 0 first).
fn forget_all() {
    let were_enabled = super::disable_interrupts();
    tsb_forget_all();
    for entry in 0..TLB_ENTRIES {
        let at = entry << 3;
        let (data, instruction): (u64, u64);
        // SAFETY: reads of the TLBs' diagnostic registers.
        unsafe {
            asm!(
                "ldxa [{at}] {dtlb}, {d}",
                "ldxa [{at}] {itlb}, {i}",
                at = in(reg) at,
                d = out(reg) data,
                i = out(reg) instruction,
                dtlb = const asi::DTLB_DATA_ACCESS,
                itlb = const asi::ITLB_DATA_ACCESS,
                options(nostack, preserves_flags),
            )
        };
        // SAFETY: an unlocked entry made invalid: the handler fills it
        // again if it is wanted. Nothing here touches memory.
        unsafe {
            if data & tte::LOCKED == 0 {
                asm!(
                    "stxa %g0, [{tag}] {dmmu}",
                    "stxa %g0, [{at}] {dtlb}",
                    "membar #Sync",
                    tag = in(reg) kernel64::sparc64::mmu_register::TAG_ACCESS,
                    at = in(reg) at,
                    dmmu = const asi::DMMU,
                    dtlb = const asi::DTLB_DATA_ACCESS,
                    options(nostack, preserves_flags),
                );
            }
            if instruction & tte::LOCKED == 0 {
                asm!(
                    "stxa %g0, [{tag}] {immu}",
                    "stxa %g0, [{at}] {itlb}",
                    "flush {here}",
                    tag = in(reg) kernel64::sparc64::mmu_register::TAG_ACCESS,
                    at = in(reg) at,
                    here = in(reg) forget_all as *const () as u64,
                    immu = const asi::IMMU,
                    itlb = const asi::ITLB_DATA_ACCESS,
                    options(nostack, preserves_flags),
                );
            }
        }
    }
    super::restore_interrupts(were_enabled);
}

/// How many TLB entries are locked now (the image's), for the report.
pub fn locked_entries() -> (u64, u64) {
    let (mut data, mut instruction) = (0, 0);
    for entry in 0..TLB_ENTRIES {
        let (d, i): (u64, u64);
        // SAFETY: reads of the TLBs' diagnostic registers.
        unsafe {
            asm!(
                "ldxa [{at}] {dtlb}, {d}",
                "ldxa [{at}] {itlb}, {i}",
                at = in(reg) entry << 3,
                d = out(reg) d,
                i = out(reg) i,
                dtlb = const asi::DTLB_DATA_ACCESS,
                itlb = const asi::ITLB_DATA_ACCESS,
                options(nostack, preserves_flags),
            )
        };
        data += u64::from(d & (tte::VALID | tte::LOCKED) == tte::VALID | tte::LOCKED);
        instruction += u64::from(i & (tte::VALID | tte::LOCKED) == tte::VALID | tte::LOCKED);
    }
    (data, instruction)
}

pub fn set_load_address(_loaded_at: u64) {}

/// How far the loader moved the image's addresses from where they are
/// linked (K135): never here.
pub fn image_slide() -> u64 {
    0
}

/// The image's window: the physical address is the offset into it.
pub fn kernel_physical(virt: u64) -> u64 {
    virt.wrapping_sub(KERNEL_WINDOW)
}

/// What the boot identity window reaches.
pub fn early_reach() -> Range<u64> {
    0..IDENTITY_SIZE
}

/// Opens the boot identity window, for `mm::init`'s first half.
///
/// # Safety
/// The low half must not be used for anything else until
/// `install_kernel_tables`.
pub unsafe fn low_window_on() {
    TLB_ROOTS[2].store(IDENTITY_SIZE, Ordering::Relaxed);
}

/// No execute permission in the sun4u MMU: the tables keep the bit, the
/// TLB does not get it.
pub fn supports_no_execute() -> bool {
    false
}

pub fn five_levels() -> bool {
    false
}

/// Nothing to map again: the console is reached physically (ASI 0x15).
pub fn map_early_devices(_tables: &mut PageTables, _frames: &mut FrameAllocator) {}

/// Makes the tree at physical `root` the kernel's half, closes the boot
/// identity window, forgets every unlocked TTE.
///
/// # Safety
/// The tree must map everything the kernel uses in its half outside the
/// windows from here on. Nothing may use a low address any more.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    TLB_ROOTS[0].store(0, Ordering::Relaxed);
    TLB_ROOTS[1].store(root, Ordering::Relaxed);
    TLB_ROOTS[2].store(0, Ordering::Relaxed);
    forget_all();
}

/// Nothing to do: `install_kernel_tables` closed the low window.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree for its half.
///
/// # Safety
/// The tree must map what the kernel uses there.
pub unsafe fn activate(root: u64) {
    // The same tree again (a switch to a kernel thread): kept (k173-5).
    if TLB_ROOTS[1].swap(root, Ordering::Relaxed) != root {
        forget_all();
    }
}

/// Contexts: every switch keeps the TLB (k173-5).
pub fn tags_on() -> bool {
    true
}

/// A process's tree, for the low half, under its context (from `tag`);
/// the kernel's half stays. `forget`: what the TLB holds under that
/// context is not this process's - demapped first. A space without a tag
/// shares one context, forgotten every time.
///
/// # Safety
/// The tree must be a process's.
pub unsafe fn activate_space(root: u64, tag: u16, forget: bool, _user_root: u64) {
    let context = kernel64::sparc64::context_of(tag);
    let were_enabled = super::disable_interrupts();
    TLB_ROOTS[0].store(root, Ordering::Relaxed);
    if forget || tag == 0 {
        forget_context(context);
    }
    // SAFETY: the secondary context is the program's for its windows and
    // the way back; the kernel's own accesses use the primary (0).
    unsafe {
        asm!(
            "stxa {c}, [{r}] {dmmu}",
            "membar #Sync",
            c = in(reg) context,
            r = in(reg) kernel64::sparc64::mmu_register::SECONDARY_CONTEXT,
            dmmu = const asi::DMMU,
            options(nostack, preserves_flags),
        )
    };
    super::restore_interrupts(were_enabled);
}

/// The running process's context (the secondary register).
pub fn current_context() -> u64 {
    let value: u64;
    // SAFETY: reading an MMU register.
    unsafe {
        asm!(
            "ldxa [{r}] {dmmu}, {v}",
            r = in(reg) kernel64::sparc64::mmu_register::SECONDARY_CONTEXT,
            v = out(reg) value,
            dmmu = const asi::DMMU,
            options(nostack, preserves_flags),
        )
    };
    value
}

/// Both TLBs forget every TTE of `context` (a demap of the context, by
/// way of the secondary register, put back after).
fn forget_context(context: u64) {
    let were_enabled = super::disable_interrupts();
    // The TSB's entries are not kept by context: all of it.
    tsb_forget_all();
    let before = current_context();
    // SAFETY: only remembered translations are discarded; the secondary
    // context is the running process's again afterwards.
    unsafe {
        asm!(
            "stxa {c}, [{r}] {dmmu}",
            "membar #Sync",
            "stxa %g0, [{demap}] {ddemap}",
            "stxa %g0, [{demap}] {idemap}",
            "membar #Sync",
            "stxa {b}, [{r}] {dmmu}",
            "membar #Sync",
            "flush {here}",
            c = in(reg) context,
            b = in(reg) before,
            r = in(reg) kernel64::sparc64::mmu_register::SECONDARY_CONTEXT,
            // A demap of a context (bit 6), the secondary's (bits 5-4 01).
            demap = in(reg) 0x50u64,
            here = in(reg) forget_context as *const () as u64,
            dmmu = const asi::DMMU,
            ddemap = const asi::DMMU_DEMAP,
            idemap = const asi::IMMU_DEMAP,
            options(nostack, preserves_flags),
        )
    };
    super::restore_interrupts(were_enabled);
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

/// A tag given back, or every page of a process's: its context
/// forgotten.
pub fn forget_tag(tag: u16) {
    forget_context(kernel64::sparc64::context_of(tag));
}

pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Instructions were written to memory: the UltraSPARC's instruction
/// cache is kept coherent with stores by `flush`, a doubleword at a
/// time (the IIi's I-cache snoops stores; the flush also empties the
/// pipeline). Every 8 bytes, as the V9 manual's FLUSH says (its
/// doubleword; ports-64-jit-1: it stepped by 32, three doublewords of
/// four left out).
pub fn code_written(start: *const u8, length: usize) {
    // The end from the unrounded start (kernel64::cachelines; rounded
    // first, an unaligned breakpoint's last doubleword was left out).
    for at in kernel64::cachelines::lines(start as u64, length as u64, FLUSH_STRIDE) {
        // SAFETY: an instruction-cache synchronisation; touches nothing.
        unsafe { asm!("flush {}", in(reg) at, options(nostack, preserves_flags)) };
    }
}

/// What one `flush` covers: a doubleword (SPARC V9, FLUSH).
const FLUSH_STRIDE: u64 = 8;

/// A page added where there was none: the TLB never holds "nothing
/// here" (a miss is not remembered), so nothing to forget - but a
/// page's TTE may be stale if it was mapped before: forgotten anyway.
pub fn user_page_added(page: u64) {
    flush(page);
}

/// Mappings were added: nothing is remembered of an unmapped address.
pub fn commit_mappings() {}

/// Beyond this many pages a range is forgotten whole.
const PAGE_BY_PAGE: u64 = 64;

/// This CPU forgets what it remembered of `start..end` (the only CPU).
pub fn forget_everywhere(start: u64, end: u64) {
    if end.saturating_sub(start) / PAGE_SIZE > PAGE_BY_PAGE {
        forget_all();
        return;
    }
    let mut page = start & !(PAGE_SIZE - 1);
    while page < end {
        flush(page);
        page += PAGE_SIZE;
    }
}

/// Makes both TLBs forget `virt`'s page: a demap of the page in the
/// primary context (the kernel's 0, which a global TTE matches too), the
/// secondary (the running process's) and the nucleus.
pub fn flush(virt: u64) {
    let page = virt & !(PAGE_SIZE - 1);
    tsb_forget_page(page);
    // SAFETY: only discards remembered translations.
    unsafe {
        asm!(
            "stxa %g0, [{primary}] {ddemap}",
            "stxa %g0, [{secondary}] {ddemap}",
            "stxa %g0, [{nucleus}] {ddemap}",
            "membar #Sync",
            "stxa %g0, [{primary}] {idemap}",
            "stxa %g0, [{secondary}] {idemap}",
            "stxa %g0, [{nucleus}] {idemap}",
            "flush {here}",
            primary = in(reg) page,
            secondary = in(reg) page | 0x10,
            nucleus = in(reg) page | 0x20,
            here = in(reg) flush as *const () as u64,
            ddemap = const asi::DMMU_DEMAP,
            idemap = const asi::IMMU_DEMAP,
            options(nostack, preserves_flags),
        )
    };
}

/// What `virt` translates to for the kernel, reading or writing, by the
/// miss handler's rules in context 0 (the kernel's): a window, or the walk of the root its half
/// picks, then the leaf's W for a write.
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    let identity = TLB_ROOTS[2].load(Ordering::Relaxed) != 0;
    let window = window_of(virt, 0, identity);
    if let Some(physical) = window_physical(virt, window) {
        return Some(physical);
    }
    let root = TLB_ROOTS[if window == Window::KernelTree { 1 } else { 0 }].load(Ordering::Relaxed);
    if root == 0 {
        return None;
    }
    let mut table = root;
    for level in (1..=LEVELS).rev() {
        // SAFETY: a table of the tree the handler walks, read through
        // the direct map, as the handler reads it physically.
        let entry = unsafe { phys_to_virt(PhysAddr::new(table + 8 * index(virt, level))).as_ptr::<u64>().read_volatile() };
        if entry & leaf::PRESENT == 0 {
            return None;
        }
        let tte = match level {
            1 => tte_of_leaf(entry, window == Window::KernelTree)?,
            2 if entry & leaf::BIG != 0 => tte_of_big(entry, virt, window == Window::KernelTree)?,
            _ => {
                table = entry & leaf::ADDRESS_MASK;
                continue;
            }
        };
        if write && tte & tte::WRITABLE == 0 {
            return None;
        }
        let span = if tte & tte::SIZE_4M != 0 { kernel64::sparc64::WINDOW_PAGE } else { PAGE_SIZE };
        return Some(tte & tte::ADDRESS_MASK & !(span - 1) | virt & (span - 1));
    }
    None
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = 0xFFFF_D000_0020_0000;
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// MIPS's checks (mmu.rs there), for what the miss handler translates:
/// the heap and a thread stack's guard, by paging.rs and by the
/// handler's rules; the direct map; one address mapped to one page then
/// another.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let constant = &raw const READ_ONLY as u64;
    let heap = &raw const *boxed as u64;
    let direct = mm::DIRECT_MAP + kernel_physical(constant);
    let stack = mm::allocate_stack().expect("no stack for the MMU test");
    let guard = stack.top() - mm::STACK_SLOT;

    let addresses = [heap, guard, guard + PAGE_SIZE, TEST_PAGE];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the miss handler's walk at {address:#x}");
        }
    });
    assert_eq!(cpu_translate(guard, false), None, "a stack's guard page is mapped");
    assert!(cpu_translate(heap, true).is_some(), "the kernel's heap is not writable");
    assert_eq!(cpu_translate(direct, false), Some(kernel_physical(constant)), "the direct map is not direct");
    // SAFETY: the direct map shows the image too.
    assert_eq!(unsafe { (direct as *const u64).read_volatile() }, READ_ONLY);
    drop(stack);
    kprintln!("[paging] the kernel's tables, read by paging.rs and by the miss handler's rules: {} lookups, all the same", addresses.len());
    kprintln!("[paging] the image's window and the direct map: 4 MiB TTEs made by the miss handler, no tables");
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");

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
            user_page_added(TEST_PAGE);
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
    tsb_selftest();
}

/// Pages swept by the TSB's check: more than the TLB holds, fewer than
/// the TSB, so every access misses the TLB and, the second time round,
/// finds its TTE in the TSB.
const SWEPT: u64 = 3 * TLB_ENTRIES;
const ROUNDS: u64 = 16;

/// The TSB checked and measured (k173-6): SWEPT pages mapped at
/// TEST_PAGE, each holding its own number, read ROUNDS times over -
/// every read a TLB miss - with the TSB off (every miss walks) and on
/// (after the first round, every miss is the TSB's). Then a page mapped
/// to another frame and flushed reads the new frame: the TSB forgot it.
fn tsb_selftest() {
    let root = TLB_ROOTS[5].load(Ordering::Relaxed);
    let frames_used: alloc::vec::Vec<PhysAddr> = mm::with_memory(|tables, frames| {
        (0..SWEPT)
            .map(|n| {
                let frame = frames.allocate().expect("no free frame");
                // SAFETY: a fresh frame, through the direct map.
                unsafe { phys_to_virt(frame).as_mut_ptr::<u64>().write_volatile(n) };
                tables.map(VirtAddr::new(TEST_PAGE + n * PAGE_SIZE), frame, PageSize::Size4K, Flags::GLOBAL | Flags::NO_EXECUTE, frames).expect("mapping a TSB test page");
                frame
            })
            .collect()
    });
    let sweep = || {
        let start = super::clock();
        for _ in 0..ROUNDS {
            for n in 0..SWEPT {
                // SAFETY: mapped above, holding n.
                let read = unsafe { ((TEST_PAGE + n * PAGE_SIZE) as *const u64).read_volatile() };
                assert_eq!(read, n, "a TSB test page read another's number");
            }
        }
        super::clock() - start
    };
    // Each way three times, alternately, the fastest of each kept: the
    // clock is QEMU's, and the host's other work shows in it.
    let (mut walked, mut cached, mut kept) = (u64::MAX, u64::MAX, 0);
    for _ in 0..3 {
        TLB_ROOTS[5].store(0, Ordering::Relaxed);
        forget_all();
        walked = walked.min(sweep());
        TLB_ROOTS[5].store(root, Ordering::Relaxed);
        forget_all();
        cached = cached.min(sweep());
        // Every page swept has its TTE in the TSB now, under its own tag.
        kept = (0..SWEPT).filter(|n| tsb_holds(TEST_PAGE + n * PAGE_SIZE)).count() as u64;
        assert_eq!(kept, SWEPT, "the TSB lost a page's TTE that nothing made it forget");
    }
    // One page to a new frame: its old TTE is in the TSB, which `flush`
    // must make it forget.
    let fresh = mm::with_memory(|tables, frames| {
        let fresh = frames.allocate().expect("no free frame");
        // SAFETY: a fresh frame, through the direct map.
        unsafe { phys_to_virt(fresh).as_mut_ptr::<u64>().write_volatile(0x7473_6221) };
        assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(frames_used[0]));
        flush(TEST_PAGE);
        frames.free(frames_used[0]);
        tables.map(VirtAddr::new(TEST_PAGE), fresh, PageSize::Size4K, Flags::GLOBAL | Flags::NO_EXECUTE, frames).expect("mapping a TSB test page");
        user_page_added(TEST_PAGE);
        fresh
    });
    // SAFETY: mapped just now.
    let read = unsafe { (TEST_PAGE as *const u64).read_volatile() };
    assert_eq!(read, 0x7473_6221, "after a flush the TSB still gave the old page's TTE");
    mm::with_memory(|tables, frames| {
        for n in 0..SWEPT {
            let page = TEST_PAGE + n * PAGE_SIZE;
            let frame = tables.unmap(VirtAddr::new(page)).expect("a TSB test page went missing");
            flush(page);
            frames.free(frame);
        }
    });
    let _ = fresh;
    let misses = SWEPT * ROUNDS;
    kprintln!(
        "[paging] the TSB ({} entries): {misses} TLB misses over {SWEPT} pages took {} ticks walking the tables, {} with the TSB ({} and {} a miss); {kept} pages' TTEs kept there; a page flushed is forgotten there",
        tsb::ENTRIES,
        walked,
        cached,
        walked / misses,
        cached / misses
    );
}

/// No PAN on SPARC: the kernel touches programs' memory only through its
/// copies (process.rs).
pub fn pan_on() -> bool {
    false
}
