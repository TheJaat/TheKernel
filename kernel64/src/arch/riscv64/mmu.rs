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
//!
//! On RV32 (K175, k175-rv32-1) the same, with Sv32: `satp` is 32 bits
//! (a 9-bit ASID at 22), the boot table is entry32.rs's single root of
//! megapages over low memory, the image runs where it was loaded, and
//! the early devices are megapages in that root. Those parts are cfg'd
//! on the width below; the rest is shared.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::memory::frame::FrameAllocator;
use kernel64::paging::{Flags, PageSize, PageTables};
#[cfg(target_arch = "riscv64")]
use kernel64::riscv64::{index, pte, satp, Mode, BLOCK_SIZE, DEVICE_SLOTS, DEVICE_WINDOW, KERNEL_WINDOW, TEXT_OFFSET};
#[cfg(target_arch = "riscv32")]
use kernel64::riscv32::{early::{DEVICE_FIRST, DEVICE_SLOTS, DEVICE_WINDOW}, pte, satp, KERNEL_LINK, MEGAPAGE as BLOCK_SIZE};

use crate::mm;

#[cfg(target_arch = "riscv64")]
extern "C" {
    /// The device window's table, in entry.rs: `DEVICE_SLOTS` entries.
    static mut boot_mib_device: [u64; DEVICE_SLOTS];
}

// RV32: the device window's entries are the boot root's own, from
// `DEVICE_FIRST` (entry32.rs), four bytes each.
#[cfg(target_arch = "riscv32")]
extern "C" {
    static mut boot_root: [u32; 1024];
}

/// The early device window's entries, as u64s (RV32's widened).
#[cfg(target_arch = "riscv64")]
fn device_slot(slot: usize) -> u64 {
    // SAFETY: the table is in the kernel's .bss; `slot` is inside it.
    unsafe { (&raw mut boot_mib_device).cast::<u64>().add(slot).read_volatile() }
}
#[cfg(target_arch = "riscv32")]
fn device_slot(slot: usize) -> u64 {
    // SAFETY: the root is in the kernel's .bss; the slot inside it.
    u64::from(unsafe { (&raw mut boot_root).cast::<u32>().add(DEVICE_FIRST + slot).read_volatile() })
}

/// Writes a device window entry for the block holding `step`.
#[cfg(target_arch = "riscv64")]
unsafe fn set_device_slot(slot: usize, step: u64) {
    // SAFETY: the caller's: an entry never used, in a table the CPU walks.
    unsafe { (&raw mut boot_mib_device).cast::<u64>().add(slot).write_volatile(pte::entry(step, pte::DEVICE_LEAF)) }
}
#[cfg(target_arch = "riscv32")]
unsafe fn set_device_slot(slot: usize, step: u64) {
    // SAFETY: as RV64's.
    unsafe { (&raw mut boot_root).cast::<u32>().add(DEVICE_FIRST + slot).write_volatile(kernel64::riscv32::early::device_entry(step)) }
}

/// The physical address a device window entry maps.
fn device_address(entry: u64) -> u64 {
    #[cfg(target_arch = "riscv64")]
    return pte::address(entry);
    #[cfg(target_arch = "riscv32")]
    return pte::address(entry as u32);
}

static NEXT: AtomicUsize = AtomicUsize::new(0);
static EARLY_OVER: AtomicBool = AtomicBool::new(false);

/// Maps the 2 MiB that hold `physical` in the device window and returns
/// where `physical` now is. As AArch64's: for the few devices needed
/// before the memory manager; `mm::map_mmio` after.
pub fn map_early_device(physical: u64) -> *mut u8 {
    assert!(!EARLY_OVER.load(Ordering::Relaxed), "map_early_device after the memory manager started");
    let step = physical & !(BLOCK_SIZE - 1);
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        let entry = device_slot(slot);
        if device_address(entry) == step {
            return (DEVICE_WINDOW + slot as u64 * BLOCK_SIZE + (physical - step)) as *mut u8;
        }
    }
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    assert!(slot < DEVICE_SLOTS, "no room left in the early device window");
    // SAFETY: an entry never used, in a table the CPU walks; the fence
    // makes the hart see it (it may have remembered it missing).
    unsafe {
        set_device_slot(slot, step);
        asm!("sfence.vma", options(nostack, preserves_flags));
    }
    (DEVICE_WINDOW + slot as u64 * BLOCK_SIZE + (physical - step)) as *mut u8
}

static IMAGE_DELTA: AtomicU64 = AtomicU64::new(0);
static LOADED_AT: AtomicU64 = AtomicU64::new(0);

pub fn set_load_address(loaded_at: u64) {
    LOADED_AT.store(loaded_at, Ordering::Relaxed);
    #[cfg(target_arch = "riscv64")]
    IMAGE_DELTA.store((KERNEL_WINDOW + TEXT_OFFSET).wrapping_sub(loaded_at), Ordering::Relaxed);
    // RV32: linked where loaded (entry32.rs checked), a delta of 0.
    #[cfg(target_arch = "riscv32")]
    IMAGE_DELTA.store(KERNEL_LINK.wrapping_sub(loaded_at), Ordering::Relaxed);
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
#[cfg(target_arch = "riscv64")]
pub fn early_reach() -> Range<u64> {
    const GIB: u64 = 1 << 30;
    let start = LOADED_AT.load(Ordering::Relaxed) & !(GIB - 1);
    start..start + GIB
}

/// RV32: low memory, which entry32.rs's table maps where it is.
#[cfg(target_arch = "riscv32")]
pub fn early_reach() -> Range<u64> {
    let windows = kernel64::memory::windows::WRV32;
    windows.ram_base..windows.low_memory.expect("RV32's windows have low memory")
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
#[cfg(target_arch = "riscv64")]
static MODE: AtomicU64 = AtomicU64::new(satp::MODE_SV48);

/// Reads the mode the boot tables were turned on in - entry.rs's probe
/// left `satp` in the deepest mode the hart has, Sv48 or Sv39 - and
/// makes it the kernel's: every `satp` written after, and, for Sv39,
/// every tree made (`Format::use_three_levels`). The boot hart, first
/// thing, before any tree is made; the other harts take it from there.
#[cfg(target_arch = "riscv64")]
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
#[cfg(target_arch = "riscv64")]
pub fn mode() -> Mode {
    Mode::of_satp(MODE.load(Ordering::Relaxed)).unwrap_or(Mode::Sv48)
}

pub fn map_early_devices(tables: &mut PageTables, frames: &mut FrameAllocator) {
    EARLY_OVER.store(true, Ordering::Relaxed);
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | Flags::NO_EXECUTE;
    for slot in 0..NEXT.load(Ordering::Relaxed).min(DEVICE_SLOTS) {
        let physical = PhysAddr::new(device_address(device_slot(slot)));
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
    unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) satp_for(root, 0), options(nostack)) };
}

/// `satp` for the tree at `root`, tagged `tag`: RV64's mode, or RV32's Sv32.
fn satp_for(root: u64, tag: u16) -> usize {
    // RV64: the mode the boot probed (k169-sv39-1), Sv48 or Sv39.
    #[cfg(target_arch = "riscv64")]
    return satp::make(MODE.load(Ordering::Relaxed), root, tag) as usize;
    #[cfg(target_arch = "riscv32")]
    return satp::sv32(root, tag) as usize;
}

/// The ASID field's place in `satp`, and its width's mask.
#[cfg(target_arch = "riscv64")]
const ASID_FIELD: (u32, usize) = (satp::ASID_SHIFT, 0xFFFF);
#[cfg(target_arch = "riscv32")]
const ASID_FIELD: (u32, usize) = (satp::ASID_SHIFT, satp::ASID_MASK as usize);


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
    let read_back: usize;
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
            ones = in(reg) ASID_FIELD.1 << ASID_FIELD.0,
            options(nostack, preserves_flags),
        );
    }
    // asid::bits reads Sv48's field: RV32's moved there.
    let bits = kernel64::riscv64::asid::bits((((read_back >> ASID_FIELD.0) & ASID_FIELD.1) as u64) << 44);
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
            asm!("sfence.vma zero, {}", in(reg) usize::from(tag), options(nostack, preserves_flags));
        }
        asm!("csrw satp, {}", in(reg) satp_for(root, tag), options(nostack));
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
            (Some(asid), true) => asm!("sfence.vma zero, {}", in(reg) usize::from(asid), options(nostack, preserves_flags)),
            (Some(asid), false) => {
                let mut page = start & !(PAGE_SIZE - 1);
                while page < end {
                    asm!("sfence.vma {}, {}", in(reg) page as usize, in(reg) usize::from(asid), options(nostack, preserves_flags));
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
/// instruction of this hart reaches). Interrupts off across both
/// halves (ports-64-jit-1, from review): "the others" are worked out
/// from this hart's number when the SBI is asked, so a thread moved to
/// another hart between the two fences would leave that hart - the one
/// it fenced locally on no longer, the new one never - unfenced. The
/// SBI's call does not sleep.
pub fn code_written(_start: *const u8, _length: usize) {
    let were_enabled = super::disable_interrupts();
    // SAFETY: a fence only.
    unsafe { asm!("fence.i", options(nostack, preserves_flags)) };
    super::smp::fence_i_others();
    super::restore_interrupts(were_enabled);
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
    let value: usize;
    // SAFETY: reading a register, then only discarding remembered
    // translations.
    unsafe {
        asm!("csrr {}, satp", out(reg) value, options(nomem, nostack, preserves_flags));
        asm!("sfence.vma zero, {}", in(reg) (value >> ASID_FIELD.0) & ASID_FIELD.1, options(nostack, preserves_flags));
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
#[cfg(target_arch = "riscv64")]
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

/// The same on RV32 (K175): Sv32's walk, by the manual - two levels of
/// four-byte entries, a megapage at the root, a 34-bit address.
#[cfg(target_arch = "riscv32")]
pub fn cpu_translate(virt: u64, write: bool) -> Option<u64> {
    let satp: u32;
    // SAFETY: reading a register.
    unsafe { asm!("csrr {}, satp", out(reg) satp, options(nomem, nostack, preserves_flags)) };
    if virt >> 32 != 0 {
        return None;
    }
    let mut table = satp::root(satp);
    for level in [1u32, 0] {
        let index = (virt >> (12 + 10 * level)) & 0x3FF;
        let at = PhysAddr::new(table + 4 * index);
        // SAFETY: a table of the tree the hart uses, read through the
        // direct map (the RAM where it is).
        let entry = u64::from(unsafe { phys_to_virt(at).as_ptr::<u32>().read_volatile() });
        if entry & pte::VALID == 0 {
            return None;
        }
        if entry & (pte::READ | pte::WRITE | pte::EXECUTE) == 0 {
            table = pte::address(entry as u32);
            continue;
        }
        if entry & pte::READ == 0 || entry & pte::USER != 0 || (write && entry & pte::WRITE == 0) {
            return None;
        }
        let span = 1u64 << (12 + 10 * level);
        return Some(pte::address(entry as u32) & !(span - 1) | virt & (span - 1));
    }
    None
}

/// Makes this hart forget the translation of the page at `virt`.
pub fn flush(virt: u64) {
    // SAFETY: only discards remembered translations.
    unsafe { asm!("sfence.vma {}, zero", in(reg) virt as usize, options(nostack, preserves_flags)) };
}

/// An address nothing else uses (2 MiB above the one selftest.rs has, in
/// the RV64 half's heap room, k169-sv39-1);
/// on RV32 the second page past every CPU's slots, as the i686 and
/// ARMv7 mmu.rs checks (memory::windows's TEST_PAGES_32, k175-9; the
/// first is selftest.rs's).
#[cfg(target_arch = "riscv64")]
const TEST_PAGE: u64 = kernel64::riscv64::half::SELFTEST_PAGE + (2 << 20);
#[cfg(target_arch = "riscv32")]
const TEST_PAGE: u64 = kernel64::memory::windows::TEST_PAGES_32 + PAGE_SIZE;
/// An address below the kernel's: the top of the programs' half.
#[cfg(target_arch = "riscv64")]
const BELOW_KERNEL: u64 = KERNEL_WINDOW - PAGE_SIZE;
#[cfg(target_arch = "riscv32")]
const BELOW_KERNEL: u64 = 0x8000_0000 - PAGE_SIZE;
static READ_ONLY: u64 = 0x0063_6F6E_7374;

/// AArch64's checks (mmu.rs there), with the walk above for the CPU's
/// reading.
pub fn selftest() {
    let boxed = alloc::boxed::Box::new(0x6865_6170u64);
    let code = selftest as *const () as u64;
    let constant = &raw const READ_ONLY as u64;
    let variable = &raw const IMAGE_DELTA as u64;
    let heap = &raw const *boxed as u64;
    let direct = mm::PHYSICAL_OFFSET + kernel_physical(constant);
    let guard = mm::kernel_layout().stack_guard;

    #[cfg(target_arch = "riscv64")]
    let addresses = [code, constant, variable, heap, direct, guard, BELOW_KERNEL];
    // RV32: also an address deep in one of the direct map's 4 MiB
    // megapages (RAM 18 MiB in, past the image), where the walk must
    // keep the low 22 bits of the address.
    #[cfg(target_arch = "riscv32")]
    let inside_megapage = mm::PHYSICAL_OFFSET + kernel64::riscv32::RAM_START + 0x0123_4568;
    #[cfg(target_arch = "riscv32")]
    let addresses = [code, constant, variable, heap, direct, guard, BELOW_KERNEL, inside_megapage];
    mm::with_memory(|tables, _| {
        for address in addresses {
            let ours = tables.translate(VirtAddr::new(address)).map(|found| found.physical.as_u64());
            assert_eq!(ours, cpu_translate(address, false), "the tables read differently by the walk at {address:#x}");
        }
        #[cfg(target_arch = "riscv32")]
        assert_eq!(
            tables.translate(VirtAddr::new(inside_megapage)).map(|found| found.page_size),
            Some(kernel64::riscv32::MEGAPAGE),
            "the direct map is not in megapages at {inside_megapage:#x}"
        );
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

    // RV32 started on no low mapping (its image runs where it is, in the
    // kernel's half): the programs' half's top is what is looked at.
    #[cfg(target_arch = "riscv64")]
    let low = kernel_physical(code);
    #[cfg(target_arch = "riscv32")]
    let low = BELOW_KERNEL;
    assert_eq!(cpu_translate(0, false), None, "address 0 is mapped");
    assert_eq!(cpu_translate(low, false), None, "the low mapping the kernel started on is still there");
    #[cfg(target_arch = "riscv64")]
    kprintln!("[paging] the low half is empty: address 0 and {low:#x}, where this code really is, translate to nothing");
    #[cfg(target_arch = "riscv32")]
    kprintln!("[paging] the programs' half is empty: address 0 and {low:#x}, its last page, translate to nothing");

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
