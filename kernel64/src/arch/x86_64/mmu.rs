//! The MMU's control registers: the few instructions that make page
//! tables take effect. The tables themselves are built by
//! `kernel64::paging`, which never touches hardware.

use core::arch::asm;
use core::arch::x86_64::__cpuid;

pub(super) const EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;
const CR4_PGE: u64 = 1 << 7;
/// IA32_PAT: what each of the eight memory types a page entry's PWT,
/// PCD and PAT bits pick means.
const PAT: u32 = 0x277;
/// The kernel's PAT: the CPU's reset value (0x0007040600070406) but
/// entry 1 - PWT alone, what `Flags::WRITE_THROUGH` asks - is
/// write-combining (1) instead of write-through (4), as Linux sets it
/// (fb-wc-1).
/// On x86 only the framebuffer is mapped so (main.rs). Write-through
/// does not combine writes, and under the uncached MTRRs firmware gives
/// PCI memory it comes out uncached: every 4-byte pixel its own bus
/// write, tens of ms to copy a 1024x768 screen on a PC. Write-combining
/// over the same MTRR is write-combining. NO_CACHE with WRITE_THROUGH -
/// device registers - is entry 3, uncached, unchanged; entries 4 to 7
/// need the PAT bit, which the kernel never sets (`leaf_entry`).
/// Under KVM on MaK-WSL it makes no difference: a whole 1024x768
/// composition, presented, takes a median 0.43-0.62 ms write-combining
/// against 0.42-0.80 ms write-through, three boots each (fb-wc-1) -
/// QEMU's emulated framebuffer is host memory either way. It is for
/// real PCs.
const PAT_KERNEL: u64 = 0x0007_0406_0007_0106;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

/// SMAP is on (K84): the entry to the kernel clears AC (`clac`), which a
/// program may set to switch SMAP off for the kernel.
static SMAP_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether SMAP is on - for the kernel's entries, to clear AC.
pub fn smap_on() -> bool {
    SMAP_ON.load(core::sync::atomic::Ordering::Relaxed)
}

/// SMEP and SMAP (K84), if this CPU has them: the kernel cannot run
/// code from a user page (SMEP), nor read or write one (SMAP) - it
/// touches programs' memory only through its explicit copies, which go
/// through the pages' frames in the direct map, never their user
/// addresses. CPUs started later copy this CPU's CR4 (`control`), and
/// so have them too. Returns which are on.
///
/// # Safety
/// The kernel must not reach user memory through user addresses.
pub unsafe fn enable_user_protection() -> (bool, bool) {
    // CPUID leaf 7, subleaf 0, EBX: bit 7 SMEP, bit 20 SMAP - leaf 7
    // only if the CPU has it (leaf 0's EAX).
    let leaf7 = if __cpuid(0).eax >= 7 { core::arch::x86_64::__cpuid_count(7, 0).ebx } else { 0 };
    let (smep, smap) = (leaf7 & (1 << 7) != 0, leaf7 & (1 << 20) != 0);
    let mut cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    if smep {
        cr4 |= CR4_SMEP;
    }
    if smap {
        cr4 |= CR4_SMAP;
    }
    asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
    if smap {
        // AC clear from here on, as every entry will leave it.
        asm!("clac", options(nomem, nostack));
        SMAP_ON.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    (smep, smap)
}

pub(super) unsafe fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
    (u64::from(high) << 32) | u64::from(low)
}

pub(super) unsafe fn write_msr(msr: u32, value: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32,
         options(nostack, preserves_flags));
}

/// Whether this CPU can mark pages no-execute (CPUID 0x80000001, EDX
/// bit 20). Every x86_64 CPU ever made can, but asking costs nothing.
pub fn supports_no_execute() -> bool {
    // Every x86_64 CPU has CPUID and extended leaf 0x80000001 - the
    // bootloader already used it to check for long mode.
    let leaf = __cpuid(0x8000_0001);
    leaf.edx & (1 << 20) != 0
}

/// Whether this CPU has 1 GiB pages (CPUID 0x80000001, EDX bit 26,
/// "Page1GB"; K91). QEMU's default CPU model has not; `-cpu host` on a
/// CPU that has them has.
pub fn supports_giant_pages() -> bool {
    __cpuid(0x8000_0001).edx & (1 << 26) != 0
}

/// Whether the CPU walks five levels of page tables (CR4.LA57, K205).
/// The loader decides: the bit can only change while paging is off, so
/// the kernel finds it set or not, and makes every table it builds the
/// same shape as the one it was started on.
pub fn five_levels() -> bool {
    const CR4_LA57: u64 = 1 << 12;
    let cr4: u64;
    // SAFETY: reading CR4 changes nothing.
    unsafe { asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    cr4 & CR4_LA57 != 0
}

/// Turns on the protections the kernel's page tables rely on:
///   - EFER.NXE: the NO_EXECUTE bit means something (if supported)
///   - CR0.WP: read-only pages are read-only for the kernel too. Without
///     it ring 0 can write anywhere, and a stray kernel write to its own
///     code would silently succeed.
///   - CR4.PGE: GLOBAL entries stay in the TLB across CR3 reloads.
///
/// # Safety
/// Must run before tables using NO_EXECUTE are loaded, and the current
/// tables must not rely on the kernel writing to read-only pages.
pub unsafe fn enable_protection(no_execute: bool) {
    if no_execute {
        write_msr(EFER, read_msr(EFER) | EFER_NXE);
    }
    let mut cr0: u64;
    asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
    cr0 |= CR0_WP;
    asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));

    let mut cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    cr4 |= CR4_PGE;
    asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
}

/// The control registers and EFER of the CPU this runs on - what a
/// CPU started later must be given to be set up the same way.
pub fn control() -> Control {
    let (cr0, cr4): (u64, u64);
    // SAFETY: reading control registers and an MSR every x86_64 CPU has
    // changes nothing.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        Control { cr0, cr4, efer: read_msr(EFER), pat: read_msr(PAT) }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Control {
    pub cr0: u64,
    pub cr4: u64,
    pub efer: u64,
    pub pat: u64,
}

/// Makes this CPU's CR0 and CR4 the same as another's (EFER the
/// start-up code has already set: paging needs it).
///
/// # Safety
/// `control` must come from `control()` on a CPU of the same machine,
/// already running the kernel: every bit in it is then one this code
/// runs correctly with.
pub unsafe fn set_control(control: Control) {
    asm!("mov cr4, {}", in(reg) control.cr4, options(nostack, preserves_flags));
    asm!("mov cr0, {}", in(reg) control.cr0, options(nostack, preserves_flags));
    // Every CPU's PAT the same: two CPUs mapping a page as different
    // types is undefined. Nothing on this CPU has used entry 1 yet.
    write_msr(PAT, control.pat);
}

/// The kernel's PAT on the boot CPU (`PAT_KERNEL`), before anything is
/// mapped with it. Then, as Intel asks of a change to a type that may be
/// in use (SDM 12.12.4): caches written back and the TLB emptied, global
/// entries too - in case the loader's mappings used entry 1.
///
/// # Safety
/// Once, early, on the boot CPU, with interrupts off.
pub unsafe fn set_pat() {
    write_msr(PAT, PAT_KERNEL);
    asm!("wbinvd", options(nostack, preserves_flags));
    let cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    if cr4 & CR4_PGE != 0 {
        asm!("mov cr4, {}", in(reg) cr4 & !CR4_PGE, options(nostack, preserves_flags));
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
    } else {
        let cr3: u64;
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
    kprintln!("[memory] PAT: entry 1 write-combining, for the framebuffer (as Linux); device registers uncached");
}

/// Whether this CPU's PAT is the kernel's (the SMP check).
pub fn pat_is_kernels() -> bool {
    // SAFETY: reading an MSR every x86_64 CPU has changes nothing.
    unsafe { read_msr(PAT) == PAT_KERNEL }
}

// ---- what the memory manager asks of any CPU ---------------------------

/// How far the kernel's addresses are from where its bytes really are:
/// `virtual - physical`, for anything in the image. The kernel is linked
/// to run at KERNEL_WINDOW + 1 MiB, and is put at physical 1 MiB if that
/// is free, so this is KERNEL_WINDOW. Either loader may put it higher in
/// the first gigabyte, a whole number of 2 MiB pages up (K135): the UEFI
/// loader where the firmware gives it pages (or at random, `place=random`),
/// the BIOS loader where the memory map says the linked place is not all
/// usable. Each maps the window there; the boot info says where
/// (`set_image_place`).
static IMAGE_DELTA: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(crate::mm::KERNEL_WINDOW);

/// The 2 MiB pages the loaders map the window with: a moved image is
/// moved by whole ones.
const WINDOW_PAGE: u64 = 2 << 20;

/// Where the image is linked: physical 1 MiB (linker.ld's
/// KERNEL_PHYSICAL), and that in the window virtually.
const LINKED_PHYSICAL: u64 = 1 << 20;
const LINKED_VIRTUAL: u64 = crate::mm::KERNEL_WINDOW + LINKED_PHYSICAL;

/// How far up the loader moved the image's virtual addresses from where
/// it is linked (K135): 0 from the BIOS loader, and from the UEFI loader
/// until it chooses a random one. The kernel is position-independent
/// (k135-kaslr-1), the loader applied its relocations for this move,
/// and everything that compares an address with the linked ones - the
/// symbol table, gdb - takes it off first.
static IMAGE_SLIDE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The most the image may be moved virtually: it must stay in the top
/// 2 GiB, where the kernel code model puts all of it (its addresses are
/// sign-extended 32-bit values), with room for the image itself - 1 GiB
/// up, the window's own size.
const SLIDE_MAX: u64 = 1 << 30;

/// Records where the loader put the image (K135), from the boot info:
/// called once, before anything below is asked. Its bytes may be moved
/// up from physical 1 MiB, and its addresses up from the window's, each
/// by whole 2 MiB pages (the pages the window is mapped with), the bytes
/// within the first GiB and the addresses within 1 GiB of where they are
/// linked. Anything else is the loader's mistake, said at once.
pub fn set_image_place(physical: u64, virtual_address: u64) {
    let moved = physical.wrapping_sub(LINKED_PHYSICAL);
    let slide = virtual_address.wrapping_sub(LINKED_VIRTUAL);
    assert!(
        moved.is_multiple_of(WINDOW_PAGE) && moved < 1 << 30,
        "the loader put the kernel at physical {physical:#x}: not a whole number of 2 MiB pages up from 1 MiB, inside the first GiB"
    );
    assert!(
        slide.is_multiple_of(WINDOW_PAGE) && slide < SLIDE_MAX,
        "the loader ran the kernel at virtual {virtual_address:#x}: not a whole number of 2 MiB pages up from {LINKED_VIRTUAL:#x}, within 1 GiB"
    );
    IMAGE_DELTA.store(virtual_address.wrapping_sub(physical), core::sync::atomic::Ordering::Relaxed);
    IMAGE_SLIDE.store(slide, core::sync::atomic::Ordering::Relaxed);
    kernel64::gdbstub::IMAGE_SLIDE.store(slide, core::sync::atomic::Ordering::Relaxed);
}

/// How far up from its linked place the loader put the image's bytes:
/// 0 from the BIOS loader mostly, perhaps more from UEFI's (K135).
pub fn image_moved() -> u64 {
    // (physical - 1 MiB, by the delta: wrapping, since a virtual move
    // bigger than the physical one takes it below 0 on the way.)
    crate::mm::KERNEL_WINDOW.wrapping_sub(IMAGE_DELTA.load(core::sync::atomic::Ordering::Relaxed)).wrapping_add(image_slide())
}

/// How far up from its linked place the loader moved the image's
/// addresses (K135): what an address seen running is minus this to be
/// the linked one.
pub fn image_slide() -> u64 {
    IMAGE_SLIDE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Where the byte the kernel sees at `virt`, an address inside its own
/// image, really is.
pub fn kernel_physical(virt: u64) -> u64 {
    virt - IMAGE_DELTA.load(core::sync::atomic::Ordering::Relaxed)
}

/// The physical memory that can be read and written, at its physical
/// address, before the kernel has page tables of its own: the loader
/// maps the first 4 GiB to themselves.
pub fn early_reach() -> core::ops::Range<u64> {
    0..4 << 30
}

/// Makes the tree at physical `root` the kernel's page tables, with
/// the protections they rely on.
///
/// # Safety
/// As for `enable_protection` and `activate`.
pub unsafe fn install_kernel_tables(root: u64, no_execute: bool) {
    enable_protection(no_execute);
    activate(root);
    if !PCID_WANTED.load(core::sync::atomic::Ordering::Relaxed) {
        kprintln!("[memory] PCIDs off (pcid=off): every switch between programs forgets what the TLB remembered");
    } else if enable_tags() {
        kprintln!("[memory] PCIDs on: a switch between programs keeps what the TLB remembers of each");
    }
    match enable_user_protection() {
        (true, true) => kprintln!("[memory] SMEP and SMAP on: the kernel runs no user code and touches user memory only through its copies"),
        (smep, smap) => kprintln!(
            "[memory] SMEP {}, SMAP {}: {}",
            if smep { "on" } else { "off" },
            if smap { "on" } else { "off" },
            "this CPU does not have both"
        ),
    }
}

/// Carries over devices mapped before there was a memory manager. On
/// a PC there are none: the early console is an I/O port, which no
/// page table has a say in.
pub fn map_early_devices(_tables: &mut kernel64::paging::PageTables, _frames: &mut kernel64::memory::frame::FrameAllocator) {}

/// A page added to a program's tables where there was none: nothing to
/// do - x86 never remembers a missing translation.
pub fn user_page_added(_page: u64) {
    commit_mappings();
}

/// Called after mappings are added, before they are used. Nothing to
/// do on x86: a CPU that finds no mapping looks in the tables again
/// before it faults, so a new one is seen at once.
pub fn commit_mappings() {}

/// Switches to the address space whose PML4 is at physical `root` - the
/// kernel's own, here. Loading CR3 also flushes every non-global TLB
/// entry; with PCIDs on (K71), only those of PCID 0, the kernel's and
/// that of processes that have no PCID of their own.
///
/// # Safety
/// The new tables must map everything the kernel uses from here on:
/// its code, its stack, and every static it touches.
pub unsafe fn activate(root: u64) {
    asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
}

const CR4_PCIDE: u64 = 1 << 17;
/// CR3's bit 63, written with PCIDs on: keep what is remembered under
/// the PCID being loaded.
const CR3_KEEP: u64 = 1 << 63;

/// PCIDs are on (K71).
static PCID_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// PCIDs wanted where the CPU has them: yes unless the command line says
/// `pcid=off` (K252), the way to the path without them on a CPU that has
/// them - to compare, or to rule them out.
static PCID_WANTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// `pcid=off` or `pcid=on` (main.rs's options), read before the kernel's
/// tables are installed.
pub fn ask_for_pcids(on: bool) {
    PCID_WANTED.store(on, core::sync::atomic::Ordering::Relaxed);
}

pub fn tags_on() -> bool {
    PCID_ON.load(core::sync::atomic::Ordering::Relaxed)
}

/// PCIDs (K71), if this CPU has them (CPUID 1, ECX bit 17): what the TLB
/// remembers is tagged with the 12 low bits of CR3, so a switch between
/// processes need not forget. CPUs started later copy this CPU's CR4.
/// CR3's PCID must be 0 when the bit is set: the kernel's tables, here.
///
/// # Safety
/// The kernel's own tables loaded, with PCID 0.
unsafe fn enable_tags() -> bool {
    if __cpuid(1).ecx & (1 << 17) == 0 {
        return false;
    }
    let mut cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    asm!("mov cr4, {}", in(reg) cr4 | CR4_PCIDE, options(nostack, preserves_flags));
    PCID_ON.store(true, core::sync::atomic::Ordering::Relaxed);
    true
}

/// Switches to a process's tables at physical `root`, tagged `tag` (its
/// PCID, K71); `forget`: drop what is remembered under the tag first.
/// Without PCIDs, a plain switch, which forgets everything.
///
/// With separate tables (K94), `user_root` is the process's table for
/// user mode: the ways in and out load CR3 with the two values kept in
/// this CPU's block. Both keep what is remembered (with PCIDs); the user
/// side is forgotten on the way out when `forget`, or when anything was
/// forgotten meanwhile (`user_flush`).
///
/// # Safety
/// As `activate`.
pub unsafe fn activate_space(root: u64, tag: u16, forget: bool, user_root: u64) {
    let value = if tags_on() { root | u64::from(tag) | if forget { 0 } else { CR3_KEEP } } else { root };
    asm!("mov cr3, {}", in(reg) value, options(nostack, preserves_flags));
    if !super::split::on() {
        return;
    }
    let block = super::percpu::current();
    if (*block).split != 0 {
        if tags_on() {
            (*block).kernel_cr3 = root | u64::from(tag) | CR3_KEEP;
            (*block).user_cr3 = user_root | u64::from(tag) | USER_TAG | CR3_KEEP;
        } else {
            (*block).kernel_cr3 = root;
            (*block).user_cr3 = user_root;
        }
        if forget {
            (*block).user_flush = 1;
        }
    }
}

/// The PCID bit that marks a process's tag for user mode (K94).
const USER_TAG: u64 = 1 << 11;

/// What this CPU holds under the running program's user-mode tag may be
/// stale (K94): forgotten on the way out.
pub fn user_tag_stale() {
    // Not before separate tables are on: early in the boot there is no
    // block to write to yet.
    if super::split::on() {
        // SAFETY: this CPU's block; the field is read only on the way
        // out, by this CPU.
        unsafe { (*super::percpu::current()).user_flush = 1 };
    }
}

/// Gives a new process's tables their table for user mode, if the kernel
/// keeps its tables from programs (K94): its physical address, or 0.
pub fn add_user_root(tables: &mut kernel64::paging::PageTables) -> Result<u64, ()> {
    super::split::add_user_root(tables)
}

/// A tag given back (K71): nothing to do on x86 - each CPU forgets it
/// when it next gives it to another space (spaces.rs).
pub fn forget_tag(_tag: u16) {}

/// Each of `pages` forgotten (long-unmap-4): page by page here, where
/// each `flush` waits for nothing remote. Only AArch64 batches its
/// broadcasts' wait.
pub fn flush_pages(pages: &[u64]) {
    pages.iter().for_each(|&page| flush(page));
}

/// Drops the TLB's cached translation of the page containing `address`.
/// Needed after unmapping or changing a mapping; the CPU would otherwise
/// keep using the old one.
pub fn flush(address: u64) {
    // SAFETY: invlpg only discards a cached translation.
    unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
    // Only under the kernel's tag: the user-mode tag's go on the way out
    // (K94).
    user_tag_stale();
}

/// Called after instructions were written to memory, before they are
/// run. Nothing to do: an x86 CPU notices writes to memory it has
/// instructions cached from. Not every CPU does (arch/aarch64).
pub fn code_written(_start: *const u8, _length: usize) {}
