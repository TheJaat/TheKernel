//! The MMU: what the memory manager (mm.rs) asks of this CPU, and the
//! way to reach a device before there is a memory manager.
//!
//! RISC-V's MMU is simpler to change than AArch64's: one root register
//! (`satp`) for both halves, and no break-before-make - a mapping may
//! go straight from one translation to another, and `sfence.vma` makes
//! the hart forget what it remembered. So the kernel's own tables
//! replace the boot tables with one write (`install_kernel_tables`):
//! both map the kernel where it runs, and the new ones have no low half.
//!
//! What it does not have is AArch64's `at`, the instruction that asks
//! the CPU what an address translates to. `cpu_translate` walks the
//! tables `satp` points at instead, by the privileged manual's rules -
//! its own few lines, not paging.rs's code, so the self-test still
//! compares two readings.
//!
//! `sfence.vma` reaches only the hart that runs it: a change the other
//! harts must see goes to them through the SBI's remote fence
//! (`forget_everywhere`, `commit_mappings`, smp.rs).

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::riscv64::{index, pte, satp, Mode, BLOCK_SIZE, DEVICE_SLOTS, DEVICE_WINDOW, KERNEL_WINDOW, TEXT_OFFSET};

use crate::mm;

extern "C" {
    /// The device window's table, in entry.rs: `DEVICE_SLOTS` entries.
    static mut boot_mib_device: [u64; DEVICE_SLOTS];
}

static NEXT: AtomicUsize = AtomicUsize::new(0);
static EARLY_OVER: AtomicBool = AtomicBool::new(false);

/// Maps the 2 MiB that hold `physical` in the device window and returns
/// where `physical` now is. As AArch64's: for the few devices needed
/// before the memory manager; `mm::map_mmio` after.
pub fn map_early_device(physical: u64) -> *mut u8 {
    assert!(!EARLY_OVER.load(Ordering::Relaxed), "map_early_device after the memory manager started");
    let step = physical & !(BLOCK_SIZE - 1);
    let table = (&raw mut boot_mib_device).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        // SAFETY: the table is in the kernel's .bss; `slot` is inside it.
        let entry = unsafe { table.add(slot).read_volatile() };
        if pte::address(entry) == step {
            return (DEVICE_WINDOW + slot as u64 * BLOCK_SIZE + (physical - step)) as *mut u8;
        }
    }
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    assert!(slot < DEVICE_SLOTS, "no room left in the early device window");
    // SAFETY: an entry never used, in a table the CPU walks; the fence
    // makes the hart see it (it may have remembered it missing).
    unsafe {
        table.add(slot).write_volatile(pte::entry(step, pte::DEVICE_LEAF));
        asm!("sfence.vma", options(nostack, preserves_flags));
    }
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

/// The GiB the image is in, which entry.rs mapped to itself.
pub fn early_reach() -> Range<u64> {
    const GIB: u64 = 1 << 30;
    let start = LOADED_AT.load(Ordering::Relaxed) & !(GIB - 1);
    start..start + GIB
}

/// A page without X is never run.
pub fn supports_no_execute() -> bool {
    true
}

/// Never five: Sv48 or Sv39 (`mode`). (Sv57 would be five; QEMU's CPU
/// has it, and the kernel's layout does not need it.)
pub fn five_levels() -> bool {
    false
}

/// The paging mode entry.rs found (k169-sv39-1): `satp::MODE_SV48` or
/// `MODE_SV39`, for every `satp` written from here on. Sv48 until
/// `take_boot_mode` reads what the boot chose.
static MODE: AtomicU64 = AtomicU64::new(satp::MODE_SV48);

/// Reads the mode the boot tables were turned on in - entry.rs's probe
/// left `satp` in the deepest mode the hart has, Sv48 or Sv39 - and
/// makes it the kernel's: every `satp` written after, and, for Sv39,
/// every tree made (`Format::use_three_levels`). The boot hart, first
/// thing, before any tree is made; the other harts take it from there.
pub fn take_boot_mode() -> Mode {
    let value: u64;
    // SAFETY: reading a register.
    unsafe { asm!("csrr {}, satp", out(reg) value, options(nomem, nostack, preserves_flags)) };
    // entry.rs never gets here without one of the two (it stops first).
    let mode = Mode::of_satp(value).expect("satp in neither Sv39 nor Sv48 after entry.rs's probe");
    MODE.store(mode.bits(), Ordering::Relaxed);
    if mode == Mode::Sv39 {
        kernel64::paging::Format::use_three_levels();
    }
    mode
}

/// The kernel's paging mode (`take_boot_mode`).
pub fn mode() -> Mode {
    Mode::of_satp(MODE.load(Ordering::Relaxed)).unwrap_or(Mode::Sv48)
}

pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    EARLY_OVER.store(true, Ordering::Relaxed);
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE;
    let table = (&raw const boot_mib_device).cast::<u64>();
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        // SAFETY: as in `map_early_device`; nothing writes to it any more.
        let entry = unsafe { table.add(slot).read_volatile() };
        let physical = PhysAddr::new(pte::address(entry));
        let virt = VirtAddr::new(DEVICE_WINDOW + slot as u64 * BLOCK_SIZE);
        tables
            .map(virt, physical, PageSize::Size2M, flags, frames)
            .unwrap_or_else(|error| panic!("mapping the early device at {physical:#x} again failed: {error:?}"));
    }
}

/// Makes the tree at physical `root` the CPU's: one write of `satp`.
///
/// # Safety
/// The tree must map everything the kernel uses from here on, where it
/// is now. Nothing may use a low address any more.
pub unsafe fn install_kernel_tables(root: u64, _no_execute: bool) {
    // SAFETY: the caller's promise.
    unsafe { activate(root) };
}

/// Nothing to do: the kernel's tables have no low half to turn off.
///
/// # Safety
/// None needed.
pub unsafe fn low_half_off() {}

/// Switches to the kernel's own tree.
///
/// # Safety
/// The caller must not be using a low address.
pub unsafe fn activate(root: u64) {
    // SAFETY: the caller's promise; the tree maps the kernel's half as
    // every tree does.
    unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) satp::make(MODE.load(Ordering::Relaxed), root, 0), options(nostack)) };
}

/// How many ASID bits every hart started so far has (rv-asid-1): the
/// fewest any of them showed (`probe_asids`). u32::MAX until the boot
/// hart looked.
static ASID_BITS: AtomicU32 = AtomicU32::new(u32::MAX);

/// Finds how many ASID bits this hart has: all ones written to `satp`'s
/// field, and what stuck read back (the privileged specification's way),
/// then `satp` as it was and this hart's TLB emptied. Each hart, as it
/// starts, before it runs any program; the machine's count is the
/// fewest. Returns this hart's.
pub fn probe_asids() -> u32 {
    let read_back: u64;
    // SAFETY: the kernel's pages are global (pte::GLOBAL), so they are
    // used under any ASID; for the moment the field is all ones, only
    // kernel code runs, and nothing it remembers under that tag is kept
    // (the `sfence.vma` after).
    unsafe {
        asm!(
            "csrr {old}, satp",
            "or {t}, {old}, {ones}",
            "csrw satp, {t}",
            "csrr {t}, satp",
            "csrw satp, {old}",
            "sfence.vma",
            old = out(reg) _,
            t = out(reg) read_back,
            ones = in(reg) 0xFFFFu64 << satp::ASID_SHIFT,
            options(nostack, preserves_flags),
        );
    }
    let bits = kernel64::riscv64::asid::bits(read_back);
    ASID_BITS.fetch_min(bits, Ordering::SeqCst);
    bits
}

/// Whether the firmware has RFENCE (the SBI's "RFNC" extension):
/// probed once, by the boot hart, before any program runs.
static REMOTE_FENCE: AtomicBool = AtomicBool::new(false);

/// The boot hart: probes the firmware for RFENCE, and logs whether
/// switches use tags (`asid::decide`), and if not, why.
pub fn say_asids(bits: u32) {
    use kernel64::riscv64::asid::{decide, Decision, BITS_NEEDED};
    let remote_fence = super::sbi::has(super::sbi::RFENCE);
    REMOTE_FENCE.store(remote_fence, Ordering::SeqCst);
    match decide(bits, remote_fence) {
        Decision::Tags => kprintln!("[memory] ASIDs: {bits} bits - a switch between programs keeps what the hart remembers of each"),
        Decision::TooFewBits => {
            kprintln!("[memory] ASIDs: {bits} bits, fewer than the {BITS_NEEDED} the kernel's 255 tags need - every switch forgets everything")
        }
        Decision::NoRemoteFence => kprintln!(
            "[memory] ASIDs: {bits} bits, but the firmware has no RFENCE to make other harts forget under one - every switch forgets everything"
        ),
    }
}

/// Whether switches use ASIDs (K71's tags): every hart started has the
/// 8 bits the pool of 255 needs, and the firmware can make other harts
/// forget pages under one (`asid::decide`). A hart started later with
/// fewer bits turns them off - before any program runs, as harts start
/// first.
pub fn tags_on() -> bool {
    let bits = ASID_BITS.load(Ordering::Relaxed);
    bits != u32::MAX && kernel64::riscv64::asid::decide(bits, REMOTE_FENCE.load(Ordering::Relaxed)) == kernel64::riscv64::asid::Decision::Tags
}

/// Switches to a process's tree at physical `root`, tagged `tag` (its
/// ASID). `forget`: this hart first drops what it holds under the tag -
/// a hart may not have run this process with it, or the process moved
/// on since (spaces.rs). Without tags, as before: everything forgotten.
///
/// The forgetting comes before the switch: this hart is not running the
/// tag (the record said another space, or an older generation, had it
/// last), so nothing refills it in between, and the first walk under
/// the new `satp` finds an empty TLB for it.
///
/// # Safety
/// The tree must be a process's. The caller must not be using a low
/// address.
pub unsafe fn activate_space(root: u64, tag: u16, forget: bool, _user_root: u64) {
    if !tags_on() {
        // SAFETY: as `activate`.
        unsafe { activate(root) };
        return;
    }
    // SAFETY: as `activate`; the kernel's half is global, the same under
    // every tag. The `sfence.vma` with no address drops only the tag's
    // own (non-global) entries.
    unsafe {
        if forget {
            asm!("sfence.vma zero, {}", in(reg) u64::from(tag), options(nostack, preserves_flags));
        }
        asm!("csrw satp, {}", in(reg) satp::make(MODE.load(Ordering::Relaxed), root, tag), options(nostack));
    }
}

pub fn add_user_root(_tables: &mut PageTables) -> Result<u64, ()> {
    Ok(0)
}

/// A tag given back. Nothing here, as on x86: RISC-V has no broadcast
/// flush, and each hart's record of who last ran the tag (spaces.rs)
/// makes it forget the tag before it runs the next owner with it.
pub fn forget_tag(_tag: u16) {}

/// Each of `pages` forgotten (long-unmap-4): page by page here, where
/// each `flush` waits for nothing remote. Only AArch64 batches its
/// broadcasts' wait.
pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// This hart forgets `start..end` - under `asid`, or under every ASID
/// (None) - page by page if they are few, else all of the ASID.
pub fn forget_here(start: u64, end: u64, asid: Option<u16>) {
    let whole = end.saturating_sub(start) / PAGE_SIZE > PAGE_BY_PAGE;
    // SAFETY: only discards remembered translations.
    unsafe {
        match (asid, whole) {
            (Some(asid), true) => asm!("sfence.vma zero, {}", in(reg) u64::from(asid), options(nostack, preserves_flags)),
            (Some(asid), false) => {
                let mut page = start & !(PAGE_SIZE - 1);
                while page < end {
                    asm!("sfence.vma {}, {}", in(reg) page, in(reg) u64::from(asid), options(nostack, preserves_flags));
                    page += PAGE_SIZE;
                }
            }
            (None, true) => asm!("sfence.vma", options(nostack, preserves_flags)),
            (None, false) => {
                let mut page = start & !(PAGE_SIZE - 1);
                while page < end {
                    flush(page);
                    page += PAGE_SIZE;
                }
            }
        }
    }
}

/// The harts in `harts` forget `start..end` - under `asid`, or every
/// ASID - through the firmware; returns once they all have. Past
/// PAGE_BY_PAGE pages, everything of the ASID (or all).
pub fn forget_on(harts: kernel64::smp::CpuSet, start: u64, end: u64, asid: Option<u16>) {
    let size = end.saturating_sub(start);
    let (start, size) = if size / PAGE_SIZE > PAGE_BY_PAGE { (0, EVERYTHING) } else { (start, size) };
    super::smp::fence_on(harts, start, size, asid);
}

/// Instructions were written to memory: `fence.i` makes this hart's
/// instruction fetches see them, and the SBI's remote `fence.i` the
/// other harts' (which, unlike AArch64's cache maintenance, no
/// instruction of this hart reaches).
pub fn code_written(_start: *const u8, _length: usize) {
    // SAFETY: a fence only.
    unsafe { asm!("fence.i", options(nostack, preserves_flags)) };
    super::smp::fence_i_others();
}

/// A page added to a program's tables where there was none
/// (rv-fill-fence-1): only this hart is fenced, for that page - the
/// table write ordered before its own next walk. Another hart that
/// remembered the page as missing takes one spurious fault and fences
/// itself (traps.rs, `riscv64::spurious`). Removing, narrowing or
/// replacing a mapping keeps the remote fence (`spurious::remote_fence`).
pub fn user_page_added(page: u64) {
    debug_assert!(!kernel64::riscv64::spurious::remote_fence(kernel64::riscv64::spurious::Change::Added));
    flush(page);
}

/// A spurious fault (rv-fill-fence-1): this hart forgets what it holds
/// of the running program - all of its ASID's entries, the walk's cached
/// tables included (a fence for one address need not drop those), the
/// kernel's global ones kept. With tags off the program runs under ASID
/// 0, which is what is dropped.
pub fn forget_own_tag() {
    let value: u64;
    // SAFETY: reading a register, then only discarding remembered
    // translations.
    unsafe {
        asm!("csrr {}, satp", out(reg) value, options(nomem, nostack, preserves_flags));
        asm!("sfence.vma zero, {}", in(reg) (value >> satp::ASID_SHIFT) & 0xFFFF, options(nostack, preserves_flags));
    }
}

/// Mappings were added. The manual lets a hart remember that an
/// address had no mapping, so every hart must be told - the others by
/// the SBI's remote fence. (Costly - a trap to the firmware and an
/// interrupt to each hart - but rare: mm.rs calls it after mapping a
/// device, a stack or the heap's growth, not per page of a program.)
pub fn commit_mappings() {
    // SAFETY: a fence only.
    unsafe { asm!("sfence.vma", options(nostack, preserves_flags)) };
    super::smp::fence_others(0, EVERYTHING);
}

/// `size` for "every address" in the SBI's remote fence.
pub const EVERYTHING: u64 = u64::MAX;

/// Beyond this many pages a range is forgotten whole: one `sfence.vma`
/// instead of a page at a time (and OpenSBI makes the same choice for
/// the remote half past its own limit).
const PAGE_BY_PAGE: u64 = 64;

/// Every hart forgets what it remembered of `start..end`; returns when
/// they have. For pages taken out of a map, before their frames are
/// reused (tlb.rs).
pub fn forget_everywhere(start: u64, end: u64) {
    let size = end.saturating_sub(start);
    if size / PAGE_SIZE > PAGE_BY_PAGE {
        // SAFETY: only discards remembered translations.
        unsafe { asm!("sfence.vma", options(nostack, preserves_flags)) };
        super::smp::fence_others(0, EVERYTHING);
        return;
    }
    let mut page = start;
    while page < end {
        flush(page);
        page += PAGE_SIZE;
    }
    super::smp::fence_others(start, size);
}

/// What `virt` translates to for the kernel, reading or writing: the
/// walk the hart would do, from `satp`, by the manual's rules - a leaf
/// at any level; V, R, W; no U (the kernel touches no program's page
/// with SUM off); the address bits below the leaf from `virt`.
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    let satp: u64;
    // SAFETY: reading a register.
    unsafe { asm!("csrr {}, satp", out(reg) satp, options(nomem, nostack, preserves_flags)) };
    // In the mode satp says (Sv48 or Sv39, k169-sv39-1): canonical - the
    // bits above its top one copies of it - and walked from its root.
    let mode = Mode::of_satp(satp)?;
    if !mode.canonical(virt) {
        return None;
    }
    let mut table = (satp & ((1 << 44) - 1)) << 12;
    for level in (0..mode.levels()).rev() {
        let at = PhysAddr::new(table + 8 * index(virt, level) as u64);
        // SAFETY: a table of the tree the hart uses, read through the
        // direct map (or, before it, the low mapping: offset 0).
        let entry = unsafe { phys_to_virt(at).as_ptr::<u64>().read_volatile() };
        if entry & pte::VALID == 0 {
            return None;
        }
        if entry & (pte::READ | pte::WRITE | pte::EXECUTE) == 0 {
            table = pte::address(entry);
            continue;
        }
        const USER: u64 = 1 << 4;
        if entry & pte::READ == 0 || entry & USER != 0 || (write && entry & pte::WRITE == 0) {
            return None;
        }
        let span = 1u64 << (12 + 9 * level);
        return Some(pte::address(entry) & !(span - 1) | virt & (span - 1));
    }
    None
}

/// Makes this hart forget the translation of the page at `virt`.
pub fn flush(virt: u64) {
    // SAFETY: only discards remembered translations.
    unsafe { asm!("sfence.vma {}, zero", in(reg) virt, options(nostack, preserves_flags)) };
}

/// An address nothing else uses (2 MiB above the one selftest.rs has).
const TEST_PAGE: u64 = kernel64::riscv64::half::SELFTEST_PAGE + (2 << 20);
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// AArch64's checks (mmu.rs there), with the walk above for the CPU's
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
    kprintln!("[paging] the kernel's own tables, read by paging.rs and by the hart's rules: {} lookups, all the same", addresses.len());

    assert_eq!(cpu_translate(code, true), None, "the kernel's code is writable");
    assert_eq!(cpu_translate(constant, true), None, "the kernel's constants are writable");
    assert!(cpu_translate(variable, true).is_some(), "the kernel's variables are not writable");
    assert!(cpu_translate(heap, true).is_some(), "the kernel's heap is not writable");
    kprintln!("[paging] code and constants are read-only, variables and the heap writable");

    let low = kernel_physical(code);
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(low, false), None, "the low mapping the kernel started on is still there");
    kprintln!("[paging] the low half is empty: address 0 and {low:#x}, where this code really is, translate to nothing");

    // A mapping changed under an address the hart has just read
    // through: after `flush`, it reads the new page.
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
        "[paging] one address mapped to the page at {:#x}, then to the one at {:#x}: the hart reads the new page there",
        first.as_u64(),
        second.as_u64()
    );
}

/// The kernel touches programs' memory only through its copies: SUM
/// ("supervisor may touch user memory") off, which is how the hart
/// starts. It is said to be on as PAN is on AArch64.
pub fn pan_on() -> bool {
    true
}
