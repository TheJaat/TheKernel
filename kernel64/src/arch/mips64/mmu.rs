//! The MMU: what the memory manager (mm.rs) asks of this CPU, and the
//! way to reach a device before there is a memory manager.
//!
//! On MIPS64 most of the kernel needs no translation at all: the image
//! is in ckseg0, the direct map is xkphys, early devices are in ckseg1
//! (kernel64::mips64). What is translated - a program's xuseg, the
//! kernel's xkseg (heap, thread stacks, devices mapped later) - goes
//! through the TLB, filled by the kernel's own refill (entry.rs) from two
//! roots, as LoongArch's PGDL and PGDH: `TLB_ROOTS`. So a change to a
//! table needs only the TLB told: `tlbp` and `tlbwi`, which reach this
//! CPU only. With more than one CPU (k173-8, loongson3-virt), a mapping
//! taken away is forgotten on the others too, by request (smp.rs's
//! `forget_on`, from `forget_everywhere` and tlb.rs's shootdown); a
//! mapping added is not - another CPU holding the address's pair as
//! invalid takes one fault for it, which finds the page mapped and
//! forgets the pair (traps.rs: the program's `Filled`, the kernel's
//! spurious fault).
//!
//! Before the kernel's tables, the memory manager writes its first
//! tables and its frame bitmap at their physical addresses
//! (`early_reach`): Status.ERL makes xuseg's low 2 GiB physical memory,
//! unmapped and uncached - MIPS's boot window, as LoongArch's DMW0.
//! `low_window_on` sets it just for that; `install_kernel_tables` ends
//! it. Nothing in between may raise an exception: with ERL set, `eret`
//! would return to ErrorEPC.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::mips64::{
    is_kernel_mapped, leaf, status, CACHED_PHYSICAL, KERNEL_MAPPED, KERNEL_WINDOW, TEXT_OFFSET, UNCACHED_WINDOW, WINDOW_SIZE,
};
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::smp::{CpuSet, MAX_CPUS};

use super::entry::TLB_ROOTS;
use crate::mm;

/// The TLB's size, read from Config1 once (`init`).
static TLB_ENTRIES: AtomicU64 = AtomicU64::new(0);

/// The ASID the running process's entries carry on each CPU (k173-5): its
/// space's tag (spaces.rs), 0 for the kernel's own threads and a space
/// without one. EntryHi holds it whenever nothing else is being looked
/// up.
static ASID: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// EntryHi's ASID field.
const ASID_MASK: u64 = 0xFF;

fn asid() -> u64 {
    ASID[super::cpu()].load(Ordering::Relaxed)
}

/// Reads Config1's MMU size (bits 30-25, entries less one); PageMask 4
/// KiB pages, no wired entries, every entry forgotten.
pub fn init() {
    let config1: u64;
    // SAFETY: reading a configuration register.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $16, 1", ".set pop", out(reg) config1, options(nomem, nostack, preserves_flags)) };
    TLB_ENTRIES.store(((config1 >> 25) & 0x3F) + 1, Ordering::Relaxed);
    // SAFETY: 4 KiB pages for every entry written from now on, none
    // kept from the random replacement; nothing is mapped yet.
    unsafe { asm!("mtc0 $zero, $5", "mtc0 $zero, $6", "dmtc0 $zero, $10", "ehb", options(nostack, preserves_flags)) };
    forget_all();
}

pub fn tlb_entries() -> u64 {
    TLB_ENTRIES.load(Ordering::Relaxed)
}

/// Every TLB entry of this CPU forgotten: each written invalid, with an
/// EntryHi in ckseg0 - an address the TLB is never asked for, and a
/// different one each, since two entries that match one address are an
/// error the CPU may stop for (a machine check).
fn forget_all() {
    let entries = TLB_ENTRIES.load(Ordering::Relaxed);
    let were_enabled = super::disable_interrupts();
    for index in 0..entries {
        let unique = KERNEL_WINDOW + (index << 13);
        // SAFETY: rewrites one TLB entry as invalid; touches no memory,
        // so no refill can come between the writes and `tlbwi`.
        unsafe {
            asm!(
                ".set push",
                ".set noat",
                "dmtc0 {hi}, $10",
                "dmtc0 $zero, $2",
                "dmtc0 $zero, $3",
                "mtc0 {index}, $0",
                "ehb",
                "tlbwi",
                "ehb",
                ".set pop",
                hi = in(reg) unique,
                index = in(reg) index,
                options(nomem, nostack, preserves_flags),
            )
        };
    }
    // EntryHi's ASID back to the running process's.
    // SAFETY: as above.
    unsafe { asm!("dmtc0 {}, $10", "ehb", in(reg) asid(), options(nomem, nostack, preserves_flags)) };
    super::restore_interrupts(were_enabled);
}

/// Every entry of this CPU's TLB under `asid` forgotten - not the
/// global ones (the kernel's xkseg, whose pairs have G set: `tlbr`
/// gives it in both EntryLo's bit 0). Each entry read (`tlbr`), and one
/// of the ASID's written invalid at its own ckseg0 address, as
/// `forget_all` does.
fn forget_asid(asid: u64) {
    let entries = TLB_ENTRIES.load(Ordering::Relaxed);
    let were_enabled = super::disable_interrupts();
    for index in 0..entries {
        let unique = KERNEL_WINDOW + (index << 13);
        // SAFETY: reads one TLB entry and maybe rewrites it as invalid;
        // touches no memory, so no refill can come in between.
        unsafe {
            asm!(
                ".set push",
                ".set noat",
                ".set noreorder",
                "mtc0 {index}, $0",
                "ehb",
                "tlbr",
                "ehb",
                "dmfc0 {hi}, $10",
                "dmfc0 {lo}, $2",
                "andi {hi}, {hi}, 0xff",
                "bne {hi}, {asid}, 2f",
                "andi {lo}, {lo}, 1",
                "bnez {lo}, 2f",
                "nop",
                "dmtc0 {unique}, $10",
                "dmtc0 $zero, $2",
                "dmtc0 $zero, $3",
                "ehb",
                "tlbwi",
                "ehb",
                "2:",
                ".set pop",
                index = in(reg) index,
                asid = in(reg) asid,
                unique = in(reg) unique,
                hi = out(reg) _,
                lo = out(reg) _,
                options(nomem, nostack, preserves_flags),
            )
        };
    }
    // SAFETY: EntryHi's ASID back; PageMask stays 0 (every entry 4 KiB).
    unsafe { asm!("dmtc0 {}, $10", "ehb", in(reg) asid_now(), options(nomem, nostack, preserves_flags)) };
    super::restore_interrupts(were_enabled);
}

fn asid_now() -> u64 {
    asid()
}

/// Where a device's registers are before the memory manager: ckseg1,
/// uncached, no TLB - for the first 512 MiB of physical addresses,
/// where Malta has all of its own.
pub fn map_early_device(physical: u64) -> *mut u8 {
    assert!(physical < WINDOW_SIZE, "an early device above 512 MiB, beyond ckseg1: {physical:#x}");
    (UNCACHED_WINDOW + physical) as *mut u8
}

static LOADED_AT: AtomicU64 = AtomicU64::new(TEXT_OFFSET);

pub fn set_load_address(loaded_at: u64) {
    LOADED_AT.store(loaded_at, Ordering::Relaxed);
}

/// How far the loader moved the image's addresses from where they are
/// linked (K135): never here.
pub fn image_slide() -> u64 {
    0
}

/// ckseg0: the physical address is the low 29 bits.
pub fn kernel_physical(virt: u64) -> u64 {
    virt.wrapping_sub(KERNEL_WINDOW)
}

/// What the boot window reaches (Status.ERL: xuseg's low 2 GiB is
/// physical memory): Malta's memory is all below it.
pub fn early_reach() -> Range<u64> {
    0..(2 << 30)
}

/// Opens the boot window: Status.ERL. For `mm::init`'s first half only.
///
/// # Safety
/// Interrupts masked; nothing may raise an exception until
/// `install_kernel_tables` (with ERL set, `eret` returns to ErrorEPC).
pub unsafe fn low_window_on() {
    // SAFETY: the caller's promise.
    unsafe { set_status(status_now() | status::ERL) };
}

/// No execute-never on these cores (Config3.RXI clear): the tables keep
/// the bit, the TLB does not get it.
pub fn supports_no_execute() -> bool {
    false
}

/// Four levels (48 bits).
pub fn five_levels() -> bool {
    false
}

/// Nothing to map again: early devices are in ckseg1, which stays.
pub fn map_early_devices(_tables: &mut PageTables, _frames: &mut FrameAllocator) {}

fn status_now() -> u64 {
    super::traps::status()
}

/// # Safety
/// The new Status must keep the kernel running: kernel mode, 64-bit.
unsafe fn set_status(value: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!(".set push", ".set noat", "mtc0 {}, $12", "ehb", ".set pop", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

fn cpu_roots() -> &'static [AtomicU64; 2] {
    &TLB_ROOTS[super::cpu()]
}

/// CPU `cpu`'s roots before it starts (k173-8): the kernel's tree, as
/// this CPU's, and no process's - its refill can then fill its stack's
/// pages (xkseg) from its first instruction.
pub fn prepare_cpu(cpu: usize) {
    TLB_ROOTS[cpu][0].store(0, Ordering::Relaxed);
    TLB_ROOTS[cpu][1].store(cpu_roots()[1].load(Ordering::Relaxed), Ordering::Release);
}

/// Makes the tree at physical `root` the kernel's half (xkseg), and
/// ends the boot window: ERL clear. No process's tree yet. Every TLB
/// entry forgotten.
///
/// # Safety
/// The tree must map everything the kernel uses in xkseg from here on.
/// Nothing may use a low address any more.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    let roots = cpu_roots();
    roots[0].store(0, Ordering::Relaxed);
    roots[1].store(root | CACHED_PHYSICAL, Ordering::Relaxed);
    // SAFETY: the caller's promise; ERL off is Status as the kernel runs.
    unsafe { set_status(status_now() & !status::ERL) };
    forget_all();
}

/// Nothing to do: `install_kernel_tables` ended the low window.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree for xkseg.
///
/// # Safety
/// The tree must map what the kernel uses there.
pub unsafe fn activate(root: u64) {
    // The same tree again (a switch to a kernel thread): its entries are
    // global and right as they are - kept, now that a switch keeps the
    // TLB (k173-5).
    if cpu_roots()[1].swap(root | CACHED_PHYSICAL, Ordering::Relaxed) != root | CACHED_PHYSICAL {
        forget_all();
    }
}

/// Address-space tags (k173-5): EntryHi's 8-bit ASID, which the cores
/// here have (the Loongson-3A1000's read back 0xff) - spaces.rs's 255
/// tags fit it. A switch keeps what the TLB holds of each process.
pub fn tags_on() -> bool {
    true
}

/// A process's tree, for xuseg, under its ASID (its space's `tag`); the
/// kernel's half stays (global). `forget`: what the TLB holds under the
/// ASID is not this process's - forgotten first. A space without a tag
/// runs under ASID 0, forgotten every time.
///
/// # Safety
/// The tree must be a process's.
pub unsafe fn activate_space(root: u64, tag: u16, forget: bool, _user_root: u64) {
    let asid = u64::from(tag) & ASID_MASK;
    let were_enabled = super::disable_interrupts();
    cpu_roots()[0].store(if root == 0 { 0 } else { root | CACHED_PHYSICAL }, Ordering::Relaxed);
    if forget || asid == 0 {
        forget_asid(asid);
    }
    ASID[super::cpu()].store(asid, Ordering::Relaxed);
    // SAFETY: the ASID the refill's entries and the program's accesses
    // carry from now on; the kernel's own are unmapped or global.
    unsafe { asm!("dmtc0 {}, $10", "ehb", in(reg) asid, options(nomem, nostack, preserves_flags)) };
    super::restore_interrupts(were_enabled);
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

/// A tag given back, or every page of a process's: its entries
/// forgotten.
pub fn forget_tag(tag: u16) {
    forget_asid(u64::from(tag) & ASID_MASK);
}

/// Each of `pages` forgotten, page by page.
pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Instructions were written to memory: MIPS's instruction cache does
/// not see data stores, so each line is synchronised (`synci`, release
/// 2), between two `sync`s, and then an instruction hazard barrier
/// (`jr.hb`, ports-64-jit-1): what this CPU fetches next is fetched
/// after the lines were dropped. The line size is the CPU's (`rdhwr $1`,
/// SYNCI_Step); 0 means no caches to keep in step. This CPU's caches
/// only: `code_written_everywhere` for every CPU's.
pub fn code_written(start: *const u8, length: usize) {
    let step: u64;
    // SAFETY: reading a hardware register, allowed in kernel mode.
    unsafe { asm!(".set push", ".set noat", ".set push", ".set mips64r2", "rdhwr {}, $1", ".set pop", ".set pop", out(reg) step, options(nomem, nostack, preserves_flags)) };
    // SAFETY: barriers, and cache operations on lines the caller wrote.
    unsafe {
        asm!("sync", options(nostack, preserves_flags));
        if step.is_power_of_two() {
            for line in kernel64::cachelines::lines(start as u64, length as u64, step) {
                asm!(".set push", ".set noat", "synci 0({})", ".set pop", in(reg) line, options(nostack, preserves_flags));
            }
        }
        asm!("sync", options(nostack, preserves_flags));
        hazard_barrier();
    }
}

/// An instruction hazard barrier (release 2's `jr.hb`, as Linux's
/// `instruction_hazard`): a jump to the next instruction that clears
/// every hazard, the instruction fetch's included.
///
/// # Safety
/// Kernel mode; touches nothing but t9 ($25), a scratch register.
unsafe fn hazard_barrier() {
    // SAFETY: the caller's promise; a jump to the label just after it.
    unsafe {
        asm!(
            ".set push",
            ".set noreorder",
            ".set noat",
            ".set mips64r2",
            "dla $25, 2f",
            "jr.hb $25",
            "nop",
            "2:",
            ".set pop",
            out("$25") _,
            options(nostack, preserves_flags)
        )
    };
}

/// Code was written and made runnable: every other CPU running drops
/// its whole instruction cache (`instruction_cache_dropped`) and answers
/// before this returns (smp.rs's CODE request, loongson3-virt; Malta has
/// one CPU). `synci` reaches only its own CPU's instruction cache on the
/// cores here, so a JIT's code run on another CPU after MEMORY_PROTECT
/// could otherwise be stale lines; the data cache lines are written back
/// already (this CPU's `synci`, `code_written`). Called with no lock
/// held: a CPU spinning on a lock with interrupts off never answers.
pub fn code_written_on_others() {
    super::smp::code_on_others();
}

/// This CPU's whole instruction cache dropped, by index - Index
/// Invalidate I over every set and way of Config1's geometry
/// (`kernel64::mips64::instruction_cache`), from ckseg0 (unmapped, so
/// no TLB entry is needed) - then a `sync` and an instruction hazard
/// barrier. For the other CPUs' half of code made at run time.
pub fn instruction_cache_dropped() {
    let config1: u64;
    // SAFETY: reading a CP0 register, allowed in kernel mode.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $16, 1", ".set pop", out(reg) config1, options(nomem, nostack, preserves_flags)) };
    let prid: u64;
    // SAFETY: reading a CP0 register, allowed in kernel mode.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $15", ".set pop", out(reg) prid, options(nomem, nostack, preserves_flags)) };
    if let Some(cache) = kernel64::mips64::instruction_cache(config1 as u32) {
        // Loongson-3 takes the way from the index's lowest bits (as
        // Linux's waybit 0); elsewhere from above the way's size. The
        // instruction cache is taken to have no aliases that an index
        // walk would miss: a release 2 core's is virtually indexed, but
        // an index operation names the set, not an address.
        let loongson = kernel64::mips64::is_loongson64(prid as u32);
        for at in kernel64::mips64::index_addresses(cache, kernel64::mips64::KERNEL_WINDOW, loongson) {
            // SAFETY: an index operation on this CPU's instruction cache:
            // it reads and writes no memory.
            unsafe { asm!(".set push", ".set noat", ".set mips64r2", "cache 0x00, 0({})", ".set pop", in(reg) at, options(nostack, preserves_flags)) };
        }
    }
    // SAFETY: a barrier, and a jump to the next instruction.
    unsafe {
        asm!("sync", options(nostack, preserves_flags));
        hazard_barrier();
    }
}

/// A page added to a program's tables where there was none: the TLB may
/// hold its pair as invalid (the refill fills one for a missing entry),
/// so the pair is forgotten.
pub fn user_page_added(page: u64) {
    flush(page);
}

/// Mappings were added: the TLB may hold their addresses as invalid
/// pairs, so it forgets them all.
pub fn commit_mappings() {
    forget_all();
}

/// Beyond this many pages a range is forgotten whole.
const PAGE_BY_PAGE: u64 = 64;

/// Every CPU forgets what it remembered of `start..end`, under every
/// ASID; returns when they have (k173-8: the others by request).
pub fn forget_everywhere(start: u64, end: u64) {
    // Interrupts off across both halves (ports-64-jit-1, from review):
    // "the others" are those other than the CPU asking, so a thread moved
    // between the two would leave the CPU it forgot on first, or the one
    // it moved to, unforgotten.
    let were_enabled = super::disable_interrupts();
    forget_here(start, end, None);
    super::smp::forget_on(CpuSet::ALL, start, end, None);
    super::restore_interrupts(were_enabled);
}

/// The CPUs in `cpus` but this one forget `start..end` - under `asid`,
/// or every ASID; returns when they have (tlb.rs's shootdown).
pub fn forget_on(cpus: CpuSet, start: u64, end: u64, asid: Option<u16>) {
    super::smp::forget_on(cpus, start, end, asid);
}

/// This CPU forgets `start..end` - under `asid` (None: whatever it
/// runs), page by page if they are few, else everything of the ASID
/// (or everything). A request for an ASID this CPU no longer runs
/// needs nothing: the process moved to a new generation first, and this
/// CPU forgets its tag before it runs it again (spaces.rs).
pub fn forget_here(start: u64, end: u64, asid: Option<u16>) {
    let were_enabled = super::disable_interrupts();
    let running = asid.is_none_or(|tag| u64::from(tag) & ASID_MASK == self::asid());
    if running {
        forget_range(start, end, asid);
    }
    super::restore_interrupts(were_enabled);
}

fn forget_range(start: u64, end: u64, asid: Option<u16>) {
    if end.saturating_sub(start) / PAGE_SIZE > PAGE_BY_PAGE {
        match asid {
            Some(tag) => forget_asid(u64::from(tag) & ASID_MASK),
            None => forget_all(),
        }
        return;
    }
    // From the pair's even page: a range starting on an odd page and
    // ending in the next pair's even one has its last page in a pair of
    // its own (k173-5: with ASIDs that entry stayed, and fscheck read an
    // old frame through it).
    let mut page = start & !(2 * PAGE_SIZE - 1);
    while page < end {
        flush(page);
        page += 2 * PAGE_SIZE;
    }
}

/// Makes this CPU forget the pair holding `virt`, if the TLB has it:
/// `tlbp` finds its index (under the running process's ASID; global
/// entries whatever the ASID), and `tlbwi` writes it invalid at a ckseg0
/// address of its own. All in one block: a refill between `tlbp` and
/// `tlbwi` would change EntryHi under it, so nothing in between touches
/// memory.
pub fn flush(virt: u64) {
    let pair = virt & !(2 * PAGE_SIZE - 1);
    let were_enabled = super::disable_interrupts();
    // SAFETY: only discards a remembered translation.
    unsafe {
        asm!(
            ".set push",
            ".set noat",
            "dmtc0 {probe}, $10",
            "ehb",
            "tlbp",
            "ehb",
            "mfc0 {index}, $0",
            "bltz {index}, 2f",
            "nop",
            "dsll {unique}, {index}, 13",
            "daddu {unique}, {unique}, {window}",
            "dmtc0 {unique}, $10",
            "dmtc0 $zero, $2",
            "dmtc0 $zero, $3",
            "ehb",
            "tlbwi",
            "ehb",
            "2:",
            "dmtc0 {asid}, $10",
            "ehb",
            ".set pop",
            probe = in(reg) pair | asid(),
            asid = in(reg) asid(),
            index = out(reg) _,
            unique = out(reg) _,
            window = in(reg) KERNEL_WINDOW,
            options(nomem, nostack, preserves_flags),
        )
    };
    super::restore_interrupts(were_enabled);
}

/// What `virt` translates to for the kernel, reading or writing: the
/// architecture's unmapped segments as they are, the rest by the
/// refill's walk (from the root its top bit picks), then the leaf's V
/// (and D for a write).
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    match virt >> 62 {
        // xkphys: the physical address is the low bits (48 here).
        2 => return Some(virt & 0x0000_FFFF_FFFF_FFFF),
        // ckseg0 and ckseg1: the low 29 bits.
        3 if (KERNEL_WINDOW..KERNEL_WINDOW + 2 * WINDOW_SIZE).contains(&virt) => return Some(virt & (WINDOW_SIZE - 1)),
        _ => {}
    }
    // The segments the TLB maps: xuseg and xkseg below 2^48 of their
    // own, and ckseg2 and 3 (above ckseg1).
    let mapped = virt >> 48 == 0 || virt >> 48 == KERNEL_MAPPED >> 48 || virt >= KERNEL_WINDOW + 2 * WINDOW_SIZE;
    if !mapped {
        return None;
    }
    let root = cpu_roots()[if is_kernel_mapped(virt) { 1 } else { 0 }].load(Ordering::Relaxed);
    if root == 0 {
        return None;
    }
    let mut table = root & leaf::ADDRESS_MASK;
    for level in (1..=4u32).rev() {
        let index = kernel64::mips64::index(virt, level);
        // SAFETY: a table of the tree the refill walks, read through the
        // direct map (xkphys), as the refill reads it.
        let entry = unsafe { phys_to_virt(PhysAddr::new(table + 8 * index)).as_ptr::<u64>().read_volatile() };
        if entry & leaf::PRESENT == 0 {
            return None;
        }
        let is_leaf = level == 1 || (level == 2 && entry & leaf::BIG != 0);
        if !is_leaf {
            table = entry & leaf::ADDRESS_MASK;
            continue;
        }
        if entry & leaf::VALID == 0 || (write && entry & leaf::DIRTY == 0) {
            return None;
        }
        let span = 1u64 << (12 + 9 * (level - 1));
        return Some(entry & leaf::ADDRESS_MASK & !(span - 1) | virt & (span - 1));
    }
    None
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = KERNEL_MAPPED | 0xD000_0020_0000;
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// LoongArch's checks (mmu.rs there), for what MIPS translates: the
/// heap and a thread stack's guard, by paging.rs and by the refill's
/// rules; the direct map; one address mapped to one page then another.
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
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the refill's walk at {address:#x}");
        }
    });
    assert_eq!(cpu_translate(guard, false), None, "a stack's guard page is mapped");
    assert!(cpu_translate(heap, true).is_some(), "the kernel's heap is not writable");
    assert_eq!(cpu_translate(direct, false), Some(kernel_physical(constant)), "the direct map is not direct");
    // SAFETY: the direct map shows the image too.
    assert_eq!(unsafe { (direct as *const u64).read_volatile() }, READ_ONLY);
    drop(stack);
    kprintln!("[paging] xkseg's tables, read by paging.rs and by the refill's rules: {} lookups, all the same", addresses.len());
    kprintln!("[paging] the image runs in ckseg0 and the direct map is xkphys: neither goes through the TLB");
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");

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
    other_asid_selftest();
}

/// A kernel page read under one ASID - a program's, say - and taken away
/// under another (ports-64-jit-1, from review): `flush` probes under its
/// own ASID only, so the pair must be global for it to be found. The
/// page's odd neighbour is unmapped, as a stack's guard is: before the
/// refill set G on both halves of xkseg's pairs, the pair was entered
/// under the reader's ASID and the reader then read the freed frame.
fn other_asid_selftest() {
    /// EntryHi's ASID, set for this CPU alone with interrupts off.
    fn run_as(asid: u64) {
        // SAFETY: only the ASID the TLB matches against; the kernel's
        // image is in ckseg0, its other memory refilled under any ASID.
        unsafe { asm!("dmtc0 {}, $10", "ehb", in(reg) asid, options(nomem, nostack, preserves_flags)) };
    }
    const FIRST: u64 = 0x6f74_6865_7231;
    const SECOND: u64 = 0x6f74_6865_7232;
    let ours = asid();
    let reader = (ours + 1) & ASID_MASK;
    let were_enabled = super::disable_interrupts();
    let (old, new) = mm::with_memory(|tables, frames| {
        let first = frames.allocate().expect("no free frame");
        let second = frames.allocate().expect("no free frame");
        let flags = Flags::GLOBAL | Flags::NO_EXECUTE;
        // SAFETY: both frames are fresh, written through the direct map
        // and read at TEST_PAGE, mapped to one of them each time; the
        // address is the kernel's own.
        let read = unsafe {
            phys_to_virt(first).as_mut_ptr::<u64>().write_volatile(FIRST);
            phys_to_virt(second).as_mut_ptr::<u64>().write_volatile(SECOND);
            tables.map(VirtAddr::new(TEST_PAGE), first, PageSize::Size4K, flags, frames).expect("mapping the test page");
            commit_mappings();
            run_as(reader);
            let before = (TEST_PAGE as *const u64).read_volatile();
            run_as(ours);
            assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(first));
            flush(TEST_PAGE);
            tables.map(VirtAddr::new(TEST_PAGE), second, PageSize::Size4K, flags, frames).expect("mapping the test page");
            user_page_added(TEST_PAGE);
            run_as(reader);
            let after = (TEST_PAGE as *const u64).read_volatile();
            run_as(ours);
            assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(second));
            // Whatever was left, under any ASID.
            commit_mappings();
            (before, after)
        };
        frames.free(first);
        frames.free(second);
        read
    });
    super::restore_interrupts(were_enabled);
    assert_eq!(old, FIRST, "the test page under ASID {reader}");
    assert_eq!(new, SECOND, "a kernel page read under ASID {reader}, taken away under {ours}: the old frame still read");
    kprintln!("[paging] a kernel page read under ASID {reader}, taken away and mapped again under {ours}: read again, the new page");
}

/// The kernel touching programs' memory through their addresses is not
/// prevented on MIPS (no PAN): it touches it only through its copies
/// (process.rs).
pub fn pan_on() -> bool {
    false
}
