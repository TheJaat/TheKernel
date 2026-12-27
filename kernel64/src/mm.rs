//! Memory management, wired to the machine.
//!
//! `kernel64::memory` and `kernel64::paging` are the algorithms; this is
//! where they meet real RAM. It is the same on every CPU. What differs
//! (how a table is made the one in use, where the kernel's bytes
//! really are, how much memory can be reached before the kernel has
//! tables of its own) it asks `arch::mmu` for. At boot it:
//!
//!   1. places the frame bitmap, using the memory map
//!   2. builds the kernel's own page tables, replacing the ones it was
//!      started on (the loader's, or its own first rough ones). The
//!      64-bit layout (the 32-bit one, the 2 GiB / 2 GiB split, is in
//!      `kernel64::memory::windows`, where both are described and
//!      tested; the constants below are its `NATIVE`):
//!
//! ```text
//!        0x0000_0000_0000_0000  lower half: nothing (for user space).
//!                               Address 0 faults, so null pointers do.
//!        0xFFFF_8000_0000_0000  the direct map: all physical memory,
//!                               read/write, never executable
//!        0xFFFF_C000_0000_0000  the kernel heap, growing upward
//!        0xFFFF_D800_0000_0000  kernel thread stacks, each with a guard
//!        0xFFFF_E000_0000_0000  device registers (MMIO), uncached
//!                               (RISC-V's four regions are smaller, in
//!                               Sv39's upper half from
//!                               0xFFFF_FFC0_0000_0000: riscv64::half,
//!                               k169-sv39-1)
//!        0xFFFF_FFFF_8000_0000  the kernel image: code read+execute,
//!                               rodata read-only, data read/write -
//!                               and an unmapped guard page below the
//!                               boot stack
//! ```
//!
//!   3. turns on the protections and switches to the new tables
//!   4. starts the heap, so `alloc` (Box, Vec, String) works
//!
//! Before the switch only part of memory can be reached (`early_reach`:
//! the first 4 GiB on a PC, the one GiB the kernel is in on AArch64),
//! and the bitmap and every page table have to be written. So memory
//! is handed to the frame allocator in two goes: what is in reach
//! first - the tables are built from that - and the rest once they are
//! built.
//!
//! Lock order, whenever more than one is held: HEAP, then TABLES, then
//! FRAMES. Taking them in one fixed order is what makes deadlock between
//! them impossible.

use core::alloc::{GlobalAlloc, Layout};
use core::ops::Range;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::bootinfo::{MemoryRegion, MEMORY_ACPI_NVS, MEMORY_ACPI_RECLAIMABLE};
use kernel64::memory::addr::{
    align_down, align_up, phys_to_virt, set_physical_offset, PhysAddr, VirtAddr, BIG_PAGE_FRAMES, BIG_PAGE_ORDER, BIG_PAGE_SIZE,
    PAGE_SIZE,
};
use kernel64::memory::ahead::{Ahead, AHEAD};
use kernel64::memory::frame::{FrameAllocator, NODES};
use kernel64::memory::numa::NodeLists;
use heap::{magazines, Heap};
use kernel64::memory::layout::{big_pieces, covered_windows, find_free_space, find_free_space_avoiding, inside, outside};
use kernel64::memory::windows::{SlotMmu, Temporary, Windows};
use kernel64::paging::{FrameSource, Flags, PageSize, PageTables};
use kernel64::acpi::PhysicalMemory;

use crate::arch::mmu;
use crate::irqlock::IrqLock;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// The kernel's windows for this address width (K175, k175-4).
const WINDOWS: Windows = kernel64::memory::windows::NATIVE;

/// Where the kernel is linked to run (linker.ld, linker-aarch64.ld).
pub const KERNEL_WINDOW: u64 = WINDOWS.kernel_window;
pub const DIRECT_MAP: u64 = WINDOWS.direct_map;
/// What a physical address gains in the direct map: DIRECT_MAP, less
/// the RAM's base where the map starts at one (ARMv7-A, k175-armv7-2;
/// RV32, whose direct map is its RAM where it is: 0).
pub const PHYSICAL_OFFSET: u64 = WINDOWS.physical_offset();
pub const HEAP_START: u64 = WINDOWS.heap;
/// Kernel thread stacks, one slot each (see KernelStack).
pub const STACKS_START: u64 = WINDOWS.stacks;
/// Device registers, mapped uncached, one after another.
pub const MMIO_START: u64 = WINDOWS.mmio;
const MMIO_SIZE: u64 = WINDOWS.mmio_size;
const HEAP_INITIAL: u64 = MIB;
const HEAP_GROWTH: u64 = MIB;
const HEAP_MAX: u64 = WINDOWS.heap_size;

// The 64-bit kernels' places, as they were before the windows were made
// per width: a change to any of them is a change to every 64-bit boot.
// (Not RISC-V's: its half is Sv39's, k169-sv39-1, checked below.
// MIPS64's, K173, are `windows::WMIPS`: the same low 48 bits; SPARC64's
// `windows::WSPARC`, the image's window below 4 GiB; PowerPC64's, K171,
// `windows::WPPC64`: radix's quadrant 3.)
#[cfg(all(target_pointer_width = "64", not(any(target_arch = "riscv64", target_arch = "mips64", target_arch = "sparc64", target_arch = "powerpc64"))))]
const _: () = assert!(
    KERNEL_WINDOW == 0xFFFF_FFFF_8000_0000
        && DIRECT_MAP == 0xFFFF_8000_0000_0000
        && HEAP_START == 0xFFFF_C000_0000_0000
        && STACKS_START == 0xFFFF_D800_0000_0000
        && MMIO_START == 0xFFFF_E000_0000_0000
        && MMIO_SIZE == GIB
        && HEAP_MAX == 256 * MIB
        && WINDOWS.stacks_size == GIB
        && WINDOWS.low_memory.is_none()
        && PHYSICAL_OFFSET == DIRECT_MAP
);

// What each region uses fits the room its CPU's half gives it - RISC-V's
// is far smaller than the PC's (k169-sv39-1).
// (stack-night-1: k169-sv39-2's rooms, from the windows k175-4 made
// per width; RISC-V 64's are memory::windows::SV39, at riscv64::half's
// places. On 64 bits each region's room ends at the next one's start.)
#[cfg(target_arch = "riscv64")]
const _: () = assert!(
    DIRECT_MAP == kernel64::riscv64::half::DIRECT_MAP
        && HEAP_START == kernel64::riscv64::half::HEAP_START
        && STACKS_START == kernel64::riscv64::half::STACKS_START
        && MMIO_START == kernel64::riscv64::half::MMIO_START
);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(HEAP_MAX <= STACKS_START - HEAP_START);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(STACK_SLOTS * STACK_SLOT <= MMIO_START - STACKS_START);
// The device window ends where the image's begins - except on SPARC64,
// whose image is below 4 GiB in the kernel's own context (WSPARC), and
// PowerPC64, whose image is at the bottom of quadrant 3 (WPPC64): no
// image follows the window there (stack-night-1: this check, written
// for k169-sv39-1's rooms, overflowed in kernel-sparc64's build).
#[cfg(all(target_pointer_width = "64", not(any(target_arch = "sparc64", target_arch = "powerpc64"))))]
const _: () = assert!(MMIO_SIZE <= KERNEL_WINDOW - MMIO_START);

pub static FRAMES: IrqLock<Option<FrameAllocator>> = IrqLock::new(None);
pub static TABLES: IrqLock<Option<PageTables>> = IrqLock::new(None);
static NO_EXECUTE: AtomicBool = AtomicBool::new(false);
/// Physical address of the kernel's PML4 - the address space kernel
/// threads run in.
static KERNEL_ROOT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The firmware's memory map as the loader gave it - (start, end,
/// usable) - kept for `firmware_owns` (k217-kms-1: the IGD OpRegion is
/// handed to its driver only if the map says the firmware keeps it).
/// The first FIRMWARE_MAP_MAX regions; one past them is never trusted.
const FIRMWARE_MAP_MAX: usize = 256;
static FIRMWARE_MAP: IrqLock<([(u64, u64, bool); FIRMWARE_MAP_MAX], usize)> = IrqLock::new(([(0, 0, false); FIRMWARE_MAP_MAX], 0));

/// Whether every byte of `range` is memory the firmware's map does not
/// call usable (kernel64::display::firmware_owns): never RAM the
/// allocator could hand out. False before `init`, and for a map longer
/// than was kept.
pub fn firmware_owns(range: Range<u64>) -> bool {
    let map = FIRMWARE_MAP.lock();
    let (regions, count) = (&map.0, map.1);
    count > 0 && kernel64::display::firmware_owns(range, regions[..count].iter().copied())
}

/// A page of ordinary memory below 1 MiB that nothing uses, or 0 if
/// there is none: where another CPU can be started (arch::smp). Found
/// here because here is where it is known what the loader left in low
/// memory that the kernel still reads.
static LOW_PAGE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn low_page() -> Option<u64> {
    match LOW_PAGE.load(Ordering::Relaxed) {
        0 => None,
        page => Some(page),
    }
}

pub fn kernel_root() -> u64 {
    KERNEL_ROOT.load(Ordering::Relaxed)
}

/// The shared zero page (K92): what a program reads from reserved memory
/// it has not written yet. Mapped read-only and without OWNED wherever
/// it is, so a write faults (and gets a frame of its own) and taking it
/// out of a process's tables frees nothing.
static ZERO_FRAME: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The shared zero page's frame (K92).
pub fn zero_frame() -> PhysAddr {
    PhysAddr::new(ZERO_FRAME.load(Ordering::Relaxed))
}

/// Runs `f` with the frame allocator alone - for work on a process's
/// page tables, which are not the kernel's.
pub fn with_frames<R>(f: impl FnOnce(&mut FrameAllocator) -> R) -> R {
    // Frames zeroed ahead are free memory nobody else can take - not the
    // kernel, not another CPU's allocation. Short of frames, they all go
    // back first (spawn-6; TheJat-WSL's condition for ever turning it
    // on, mailbox 20). Off (AHEAD 0): not even the load.
    if AHEAD > 0 && ZEROED.load(Ordering::Relaxed) > 0 && short_of_frames() {
        give_back_zeroed();
    }
    let mut frames = FRAMES.lock();
    let frames = frames.as_mut().expect("memory not initialised");
    let result = f(frames);
    // Under the level now: said at once, not at the next tick (K50).
    // Programs' frames are all taken through here. Low memory's count
    // too: on 32 bits it runs out on its own (k175-9).
    crate::pressure::note(frames.free_frames(), frames.free_low_frames(), frames.reserve());
    result
}

// ---- each CPU's own frames (K69) ------------------------------------------

/// Frames a CPU keeps for programs' pages, and how many it takes from
/// the allocator at a time.
const CPU_FRAMES: usize = 16;

struct CpuFrames {
    frames: [u64; CPU_FRAMES],
    count: usize,
}

/// Each CPU's frames for programs' pages (K69): a page fault takes one
/// without the allocator's lock, which is taken once for 16 of them. A
/// CPU's lock is taken by that CPU only, unless a thread moved between
/// reading its number and taking it - then two share one, which is only
/// slower. Lock order: a process's tables, a CPU's frames, FRAMES.
static CPU_CACHES: [IrqLock<CpuFrames>; kernel64::smp::MAX_CPUS] =
    [const { IrqLock::new(CpuFrames { frames: [0; CPU_FRAMES], count: 0 }) }; kernel64::smp::MAX_CPUS];

/// Frames in the CPUs' caches: free, though not the allocator's.
static CACHED: AtomicUsize = AtomicUsize::new(0);

/// A frame for a program's page (K69), not zeroed: from this CPU's own,
/// filled from the allocator when they run out. None rather than a
/// frame of the kernel's reserve (K85).
pub fn program_frame() -> Option<PhysAddr> {
    let cpu = mmu_cpu();
    let mut cache = CPU_CACHES[cpu].lock();
    if cache.count == 0 {
        // From this CPU's NUMA node, then the nearest (K256): the cache
        // is this CPU's, so its frames are near where they are touched.
        let mut near = [0; NODES];
        let nodes = NODE_LISTS.for_cpu(cpu, &mut near);
        with_frames(|frames| {
            while cache.count < CPU_FRAMES {
                // High memory first (k175-8): every user of these frames
                // reaches their contents through `with_page`. Then from
                // this CPU's NUMA node, the nearest after it (K256). On 64
                // bits there is no high memory; on 32, no NUMA zones.
                let Some(frame) = frames.allocate_high_block(0).or_else(|| frames.allocate_near_for_program(nodes)) else { break };
                let at = cache.count;
                cache.frames[at] = frame.as_u64();
                cache.count += 1;
            }
        });
        CACHED.fetch_add(cache.count, Ordering::Relaxed);
    }
    if cache.count == 0 {
        return None;
    }
    cache.count -= 1;
    CACHED.fetch_sub(1, Ordering::Relaxed);
    Some(PhysAddr::new(cache.frames[cache.count]))
}

/// Each CPU's frames zeroed ahead by its idle loop (spawn-6,
/// `kernel64::memory::ahead`). Taken by that CPU's page faults; the idle
/// thread, which fills it, never moves. Lock order: as CPU_CACHES.
/// Pools of none unless built with `zero-ahead` (AHEAD is 0: off).
static ZERO_AHEAD: [IrqLock<Ahead<AHEAD>>; kernel64::smp::MAX_CPUS] = [const { IrqLock::new(Ahead::new()) }; kernel64::smp::MAX_CPUS];

/// Frames in the CPUs' zeroed pools: free, though not the allocator's.
static ZEROED: AtomicUsize = AtomicUsize::new(0);

/// Faults that found a frame zeroed ahead, and those that zeroed their
/// own (spawn-6's measure: `zero_ahead_counts`).
static AHEAD_HITS: AtomicU64 = AtomicU64::new(0);
static AHEAD_MISSES: AtomicU64 = AtomicU64::new(0);

/// A zeroed frame for a program's page (spawn-6): one this CPU's idle
/// loop zeroed ahead, or else `program_frame`'s, zeroed here. None rather
/// than a frame of the kernel's reserve (K85).
pub fn zeroed_program_frame() -> Option<PhysAddr> {
    // Off (AHEAD 0, the default): not even the pool's lock - the fault
    // path exactly as before spawn-6.
    let frame = if AHEAD > 0 {
        // This CPU's pool, the allocator, then any CPU's pool: with
        // the allocator down to its reserve, every frame zeroed ahead is
        // still a program's to have.
        let (frame, to_zero) = kernel64::memory::ahead::program_frame(&ZeroPools, mmu_cpu(), || program_frame().map(|f| f.as_u64()))?;
        if !to_zero {
            AHEAD_HITS.fetch_add(1, Ordering::Relaxed);
            return Some(PhysAddr::new(frame));
        }
        PhysAddr::new(frame)
    } else {
        program_frame()?
    };
    // Zeroed: what its last owner left there must not be seen.
    zero_page(frame);
    if AHEAD > 0 {
        AHEAD_MISSES.fetch_add(1, Ordering::Relaxed);
    }
    Some(frame)
}

/// The CPUs' zeroed pools, for `kernel64::memory::ahead`'s choices.
struct ZeroPools;

impl kernel64::memory::ahead::Pools for ZeroPools {
    fn cpus(&self) -> usize {
        ZERO_AHEAD.len()
    }
    fn take(&self, cpu: usize) -> Option<u64> {
        let frame = ZERO_AHEAD[cpu].lock().take();
        if frame.is_some() {
            ZEROED.fetch_sub(1, Ordering::Relaxed);
        }
        frame
    }
    fn try_take(&self, cpu: usize) -> Option<u64> {
        let frame = ZERO_AHEAD[cpu].try_lock()?.take();
        if frame.is_some() {
            ZEROED.fetch_sub(1, Ordering::Relaxed);
        }
        frame
    }
}

/// Whether the allocator is short enough that the pools give back.
fn short_of_frames() -> bool {
    let frames = FRAMES.lock();
    let frames = frames.as_ref().expect("memory not initialised");
    kernel64::memory::ahead::short_of_frames(frames.free_frames(), frames.reserve())
}

/// Every CPU's zeroed frames back to the allocator (a pool whose lock
/// its CPU holds now is skipped: that CPU is asking the allocator, and
/// its pool goes at the next look).
fn give_back_zeroed() {
    kernel64::memory::ahead::give_back(&ZeroPools, |frame| {
        FRAMES.lock().as_mut().expect("memory not initialised").free(PhysAddr::new(frame));
    });
}

/// One step of an idle CPU's work ahead (spawn-6): zeroes one frame into
/// this CPU's pool, if it is not full and memory is plentiful
/// (`ahead::worth_zeroing`). The zeroing is done with interrupts as they
/// are - on, in the idle loop - and no lock held: a thread woken
/// meanwhile waits for this one frame at most. True if it zeroed one.
pub fn zero_one_ahead() -> bool {
    if AHEAD == 0 {
        return false; // off: the idle loop as before spawn-6
    }
    let cpu = mmu_cpu();
    let worth = {
        let pool = ZERO_AHEAD[cpu].lock();
        !pool.is_full() && with_frames(|frames| kernel64::memory::ahead::worth_zeroing(&pool, frames.free_frames(), frames.reserve()))
    };
    if !worth {
        return false;
    }
    let Some(frame) = program_frame() else { return false };
    zero_page(frame);
    let kept = ZERO_AHEAD[cpu].lock().put(frame.as_u64());
    match kept {
        Ok(()) => {
            ZEROED.fetch_add(1, Ordering::Relaxed);
        }
        // Filled meanwhile (the thread moved): back to the allocator.
        Err(frame) => with_frames(|frames| frames.free(PhysAddr::new(frame))),
    }
    true
}

/// Free frames wherever they are: the allocator's, and those in the
/// CPUs' caches and zeroed pools (spawn-6). An idle CPU moves frames
/// from the first to the others at any moment, so a count of the
/// allocator's alone can drop while nothing was used.
pub fn free_frames_anywhere() -> usize {
    with_frames(|frames| frames.free_frames()) + CACHED.load(Ordering::Relaxed) + ZEROED.load(Ordering::Relaxed)
}

/// Page faults that found a frame zeroed ahead, and those that zeroed
/// their own, since boot (spawn-6).
pub fn zero_ahead_counts() -> (u64, u64) {
    (AHEAD_HITS.load(Ordering::Relaxed), AHEAD_MISSES.load(Ordering::Relaxed))
}

fn mmu_cpu() -> usize {
    crate::arch::cpu()
}

// ---- high memory: temporary mappings (K175, k175-8) -----------------------

/// The temporary window's slots (memory::windows): 16 for each CPU. On 64
/// bits nothing is out of the direct map's reach, and they are never used.
const TEMPORARY: Temporary = kernel64::memory::windows::TEMPORARY_32;
#[cfg(target_pointer_width = "32")]
const _: () = assert!(kernel64::smp::MAX_CPUS <= TEMPORARY.cpus);
// Sv32: every slot in one table's first 1024 entries (k175-rv32-2).
#[cfg(target_arch = "riscv32")]
const _: () = assert!(TEMPORARY.tables() == 1 && TEMPORARY.pages() <= 1024 && TEMPORARY.base % (4 << 20) == 0);

/// The tables of the slots' entries (physical; low memory), made by
/// `prepare_temporary` before the switch.
static TEMPORARY_TABLES: [AtomicU64; TEMPORARY.tables()] = [const { AtomicU64::new(0) }; TEMPORARY.tables()];
/// A slot's entry for frame 0: a frame's is this with its address in.
static SLOT_ENTRY: AtomicU64 = AtomicU64::new(0);
/// Slots each CPU has in use now.
static SLOT_DEPTH: [AtomicUsize; kernel64::smp::MAX_CPUS] = [const { AtomicUsize::new(0) }; kernel64::smp::MAX_CPUS];
/// Temporary mappings made since boot, for the self-test's line.
static TEMPORARY_USES: AtomicU64 = AtomicU64::new(0);

fn prepare_temporary(tables: &mut PageTables, frames: &mut FrameAllocator) {
    assert!(TEMPORARY.fits(&WINDOWS));
    for (n, table) in TEMPORARY_TABLES.iter().enumerate() {
        let virt = VirtAddr::new(TEMPORARY.base + n as u64 * kernel64::memory::windows::BIG);
        let frame = tables.leaf_table(virt, frames).unwrap_or_else(|error| panic!("the temporary mappings' table at {virt:?}: {error:?}"));
        table.store(frame.as_u64(), Ordering::Relaxed);
    }
    // Writable, never executable; not global on the PC (its i686 has no
    // global pages), global on ARMv7 as its other kernel pages (k175-9):
    // either way a slot's translation is forgotten on its CPU when the
    // mapping goes (TLBIMVAA forgets a global one too).
    #[cfg(not(target_arch = "arm"))]
    let flags = Flags::WRITABLE | no_execute();
    #[cfg(target_arch = "arm")]
    let flags = Flags::WRITABLE | Flags::GLOBAL | no_execute();
    let entry = tables.page_entry(PhysAddr::new(0), flags);
    #[cfg(not(target_arch = "riscv32"))]
    {
        let sample = PhysAddr::new(0xF_FFFF_F000);
        assert_eq!(tables.page_entry(sample, flags), entry | sample.as_u64(), "a slot's entry is not its frame's address added in");
    }
    // Sv32 (k175-rv32-2): the frame's number goes in at bit 10, as
    // `riscv32::pte::entry` puts it; 34-bit physical addresses.
    #[cfg(target_arch = "riscv32")]
    {
        let sample = PhysAddr::new(0x3_FFFF_F000);
        assert_eq!(
            u64::from(kernel64::riscv32::pte::entry(sample.as_u64(), entry as u32)),
            tables.page_entry(sample, flags),
            "a slot's Sv32 entry is not the template with its frame's number in"
        );
    }
    SLOT_ENTRY.store(entry, Ordering::Relaxed);
}

/// The kernel's side of `Windows::with_frame`: the slots' entries,
/// written into the tables `prepare_temporary` made, and this CPU's TLB.
struct KernelSlots;

impl SlotMmu for KernelSlots {
    fn cpu(&self) -> usize {
        crate::arch::cpu()
    }
    fn depth(&self, cpu: usize) -> &AtomicUsize {
        &SLOT_DEPTH[cpu]
    }
    #[cfg(not(target_arch = "riscv32"))]
    fn set_entry(&self, virt: u64, frame: Option<u64>) {
        let (table, index) = TEMPORARY.table_and_entry(virt);
        let table = TEMPORARY_TABLES[table].load(Ordering::Relaxed);
        let value = frame.map_or(0, |frame| SLOT_ENTRY.load(Ordering::Relaxed) | frame);
        // SAFETY: the table is a frame of low memory, through the direct
        // map; the entry is this CPU's slot's, which nothing else writes.
        // One 8-byte store: a 32-bit CPU's page walk never sees half an
        // entry.
        let entry = unsafe { &*(phys_to_virt(PhysAddr::new(table)).as_mut_ptr::<u64>().add(index) as *const AtomicU64) };
        entry.store(value, Ordering::Release);
        // ARMv7 (k175-9): the walk sees the entry only after a barrier
        // (the PC's walk sees the store as it is).
        #[cfg(target_arch = "arm")]
        if frame.is_some() {
            mmu::commit_mappings();
        }
    }
    /// Sv32 (k175-rv32-2): four-byte entries, 1024 to a table of 4 MiB.
    /// The slots' 2 MiB is the first half of one such table (a const
    /// assert below), so `table_and_entry`'s (0, n) is its entry n. A
    /// mapping is followed by `sfence.vma` for the page on this hart: the
    /// privileged specification lets a hart's walk miss a written entry
    /// until it has fenced (without Svvptc), even one that was invalid.
    #[cfg(target_arch = "riscv32")]
    fn set_entry(&self, virt: u64, frame: Option<u64>) {
        use core::sync::atomic::AtomicU32;
        let (table, index) = TEMPORARY.table_and_entry(virt);
        let table = TEMPORARY_TABLES[table].load(Ordering::Relaxed);
        let value = frame.map_or(0, |frame| kernel64::riscv32::pte::entry(frame, SLOT_ENTRY.load(Ordering::Relaxed) as u32));
        // SAFETY: as above; one four-byte store, the whole entry.
        let entry = unsafe { &*(phys_to_virt(PhysAddr::new(table)).as_mut_ptr::<u32>().add(index) as *const AtomicU32) };
        entry.store(value, Ordering::Release);
        if frame.is_some() {
            mmu::flush(virt);
        }
    }
    fn forget_local(&self, virt: u64) {
        // This CPU's TLB alone: invlpg on the PC; on ARMv7 TLBIMVAA, not
        // `flush`'s TLBIMVAAIS to every CPU (k175-9).
        #[cfg(not(target_arch = "arm"))]
        mmu::flush(virt);
        #[cfg(target_arch = "arm")]
        mmu::flush_here(virt);
    }
}

/// Runs `work` with a pointer to physical `physical` (and the rest of its
/// page): through the direct map where it reaches - every frame on 64
/// bits, low memory on 32 - else through a temporary mapping of the page
/// in one of this CPU's slots, interrupts off while `work` runs
/// (k175-8). The pointer is good for that page alone, and only inside
/// `work`; `work` must not sleep, switch threads or take a page fault.
pub fn with_page<R>(physical: PhysAddr, work: impl FnOnce(*mut u8) -> R) -> R {
    if WINDOWS.reaches(physical.as_u64()) {
        return work(phys_to_virt(physical).as_mut_ptr::<u8>());
    }
    assert!(SLOT_ENTRY.load(Ordering::Relaxed) != 0, "a temporary mapping before memory is set up");
    let were = crate::arch::disable_interrupts();
    TEMPORARY_USES.fetch_add(1, Ordering::Relaxed);
    let result = WINDOWS.with_frame(&TEMPORARY, &KernelSlots, physical.as_u64(), |virt| work(virt as usize as *mut u8));
    crate::arch::restore_interrupts(were);
    result
}

/// Temporary mappings made since boot (k175-8).
pub fn temporary_uses() -> u64 {
    TEMPORARY_USES.load(Ordering::Relaxed)
}

/// Fills the frame at `frame` with zeros, wherever it is.
pub fn zero_page(frame: PhysAddr) {
    // SAFETY: a whole page, the caller's to write.
    with_page(frame, |page| unsafe { page.write_bytes(0, PAGE_SIZE as usize) });
}

/// Copies frame `from` into frame `to`, wherever they are (two slots
/// where both are high memory).
pub fn copy_page(from: PhysAddr, to: PhysAddr) {
    // SAFETY: two whole pages, `to` the caller's to write; different
    // frames, so the pointers never overlap.
    with_page(from, |source| with_page(to, |target| unsafe { target.copy_from_nonoverlapping(source, PAGE_SIZE as usize) }));
}

// ---- NUMA nodes (K256) ----------------------------------------------------

/// Which nodes each CPU takes its frames from, in order (K256): told at
/// boot by the architecture's code (ACPI's SRAT and SLIT, or the device
/// tree), empty - frames from anywhere, as before - on a machine of one
/// node.
pub static NODE_LISTS: NodeLists = NodeLists::new();

/// The nodes this CPU takes frames from, in order (empty without NUMA).
pub fn near_nodes(out: &mut [u8; NODES]) -> &[u8] {
    NODE_LISTS.for_cpu(mmu_cpu(), out)
}

/// Tells the frame allocator which memory is on which node: (start,
/// end, node) byte ranges (K256). Returns the ranges kept
/// (`FrameAllocator::set_zones`).
pub fn set_numa_zones(ranges: &[(u64, u64, u32)]) -> usize {
    FRAMES.lock().as_mut().map_or(0, |frames| frames.set_zones(ranges))
}

/// Each node's free frames, and how its CPUs' asks were met (from the
/// node itself, from another), for the nodes that have zones.
pub fn numa_counts() -> alloc::vec::Vec<(usize, usize, kernel64::memory::frame::NearCounts)> {
    let frames = FRAMES.lock();
    let Some(frames) = frames.as_ref() else { return alloc::vec::Vec::new() };
    let mut nodes: alloc::vec::Vec<usize> = frames.zones().iter().map(|zone| usize::from(zone.node)).collect();
    nodes.sort_unstable();
    nodes.dedup();
    nodes.into_iter().map(|node| (node, frames.node_free_frames(node), frames.near_counts(node))).collect()
}

/// The node of the frame at `frame`, if it is in a zone.
pub fn node_of_frame(frame: PhysAddr) -> Option<usize> {
    let index = (frame.as_u64() / PAGE_SIZE) as usize;
    let frames = FRAMES.lock();
    frames.as_ref()?.zones().iter().find(|zone| zone.first <= index && index < zone.end).map(|zone| usize::from(zone.node))
}

/// A frame from the nodes this CPU takes from, in order, past them from
/// anywhere: what a refill of its frames gets (K256's self-test asks
/// through here, without the CPU's cache in between).
pub fn near_frame() -> Option<PhysAddr> {
    let mut near = [0; NODES];
    let nodes = near_nodes(&mut near);
    with_frames(|frames| frames.allocate_near(0, nodes))
}

/// A frame from node `node` alone - None if it has none free.
pub fn frame_on_node(node: usize) -> Option<PhysAddr> {
    with_frames(|frames| frames.allocate_block_on(0, node))
}

/// A block of 2^`order` frames from node `node` alone (K256's measure).
pub fn block_on_node(order: usize, node: usize) -> Option<PhysAddr> {
    with_frames(|frames| frames.allocate_block_on(order, node))
}

/// Gives back a block from `block_on_node`.
pub fn free_block(start: PhysAddr, order: usize) {
    with_frames(|frames| frames.free_block(start, order));
}

/// Gives back a frame from `near_frame` or `frame_on_node`.
pub fn free_frame(frame: PhysAddr) {
    with_frames(|frames| frames.free(frame));
}

/// Tells the frame allocator and the frame lists where memory is
/// (K256), and says so: the zones, then the distances, nearest first
/// for each node. `nodes` are every node the firmware names; `table`
/// and `distances` the names of where they came from, for the log.
/// From ACPI (`arch::x86_64::smp`) or the device tree (`arch::aarch64::smp`).
pub fn numa_tell_memory(ranges: &[(u64, u64, u32)], nodes: &[u32], slit: Option<&kernel64::topology::Slit>, table: &str, distances: &str) {
    let kept = set_numa_zones(ranges);
    let mut by_node = alloc::string::String::new();
    for &node in nodes {
        let bytes: u64 = ranges.iter().filter(|&&(_, _, n)| n == node).map(|&(start, end, _)| end - start).sum();
        if !by_node.is_empty() {
            by_node.push_str(", ");
        }
        by_node.push_str(&alloc::format!("node {node} {} MiB", bytes >> 20));
    }
    kprintln!("[numa] {} nodes ({table}): {by_node}; {kept} memory ranges kept apart in the frame allocator", nodes.len());
    let mut rows = alloc::string::String::new();
    if let Some(slit) = slit {
        for &from in nodes {
            let nearer = slit.nearest_first(from, nodes);
            NODE_LISTS.set_nearer(from, &nearer);
            let row: alloc::vec::Vec<alloc::string::String> = nodes.iter().map(|&to| slit.distance(from, to).map_or(alloc::format!("-"), |d| alloc::format!("{d}"))).collect();
            if !rows.is_empty() {
                rows.push_str("; ");
            }
            rows.push_str(&alloc::format!("{from}: {}", row.join(" ")));
        }
        kprintln!("[numa] distances ({distances}, {0}x{0}): {rows}", slit.localities());
    } else {
        kprintln!("[numa] no {distances}: a CPU's frames come from its own node, then from anywhere");
    }
    NODE_LISTS.turn_on(kept > 0);
    let mut orders = alloc::string::String::new();
    for &from in nodes {
        let mut near = [0; kernel64::memory::frame::NODES];
        let order: alloc::vec::Vec<alloc::string::String> = NODE_LISTS.for_node(from as usize, &mut near).iter().map(|n| alloc::format!("{n}")).collect();
        if !orders.is_empty() {
            orders.push_str("; ");
        }
        orders.push_str(&alloc::format!("{from}: {}", order.join(" ")));
    }
    kprintln!("[numa] frames for a CPU of node n come from, in order: {orders}");
}

/// Says which CPUs are on which node (K256), as the frame lists were told.
pub fn numa_tell_cpus(cpus: usize) {
    let mut by_node: alloc::vec::Vec<(usize, alloc::vec::Vec<usize>)> = alloc::vec::Vec::new();
    for cpu in 0..cpus {
        let Some(node) = NODE_LISTS.cpu_node(cpu) else { continue };
        match by_node.iter_mut().find(|(n, _)| *n == node) {
            Some((_, list)) => list.push(cpu),
            None => by_node.push((node, alloc::vec![cpu])),
        }
    }
    by_node.sort_unstable();
    let text: alloc::vec::Vec<alloc::string::String> = by_node.iter().map(|(node, list)| alloc::format!("node {node}: CPU {}", list.iter().map(|c| alloc::format!("{c}")).collect::<alloc::vec::Vec<_>>().join(" "))).collect();
    kprintln!("[numa] CPUs by node: {}", text.join("; "));
}

/// The frame allocator as a `FrameSource` that takes its lock only when
/// a frame is asked for or given back - for a mapping that seldom needs
/// a new page table (K69).
pub struct LockedFrames;

impl FrameSource for LockedFrames {
    fn allocate_frame(&mut self) -> Option<PhysAddr> {
        // A page table for the kernel or a program, near the CPU that
        // maps (K256).
        let mut near = [0; NODES];
        let nodes = near_nodes(&mut near);
        with_frames(|frames| frames.allocate_near(0, nodes))
    }
    fn free_frame(&mut self, frame: PhysAddr) {
        with_frames(|frames| frames.free(frame));
    }
    // A table of several frames (s390x's, K172).
    fn allocate_block_of(&mut self, order: u32) -> Option<PhysAddr> {
        with_frames(|frames| frames.allocate_block(order as usize))
    }
    fn free_block_of(&mut self, first: PhysAddr, order: u32) {
        with_frames(|frames| frames.free_block(first, order as usize));
    }
}

extern "C" {
    // The linker scripts. Only their addresses mean anything.
    static __kernel_start: u8;
    static __text_end: u8;
    static __rodata_end: u8;
    static __kernel_end: u8;
    static __boot_stack_guard: u8;
}

/// The kernel's section boundaries, as virtual addresses.
pub struct KernelLayout {
    pub text: Range<u64>,
    pub rodata: Range<u64>,
    pub data: Range<u64>,
    pub stack_guard: u64,
}

pub fn kernel_layout() -> KernelLayout {
    let start = &raw const __kernel_start as u64;
    let text_end = &raw const __text_end as u64;
    let rodata_end = &raw const __rodata_end as u64;
    let end = &raw const __kernel_end as u64;
    KernelLayout {
        text: start..text_end,
        rodata: text_end..rodata_end,
        data: rodata_end..end,
        stack_guard: &raw const __boot_stack_guard as u64,
    }
}

/// NO_EXECUTE if this CPU supports it, nothing otherwise - so the same
/// mapping code works either way.
pub fn no_execute() -> Flags {
    if NO_EXECUTE.load(Ordering::Relaxed) {
        Flags::NO_EXECUTE
    } else {
        Flags::NONE
    }
}

/// Runs `f` with the kernel's page tables and frame allocator, taking
/// the locks in the documented order.
pub fn with_memory<R>(f: impl FnOnce(&mut PageTables, &mut FrameAllocator) -> R) -> R {
    let mut tables = TABLES.lock();
    let mut frames = FRAMES.lock();
    f(
        tables.as_mut().expect("memory not initialised"),
        frames.as_mut().expect("memory not initialised"),
    )
}

/// Maps `range` (physical) into the direct map, rounded out to 2 MiB
/// steps, skipping what is mapped already - the 1 GiB pages `map_giant`
/// made first too (K91): `Windows::map_direct`
/// (kernel64::memory::windows, where the host tests it), read/write,
/// global, never executable - and never the boot stack's guard page,
/// which on 32 bits is in the direct map with the image.
fn map_direct(tables: &mut PageTables, frames: &mut FrameAllocator, range: Range<u64>) {
    // MIPS64 (K173): the direct map is xkphys, which the CPU never
    // translates - and its address's low 48 bits are the physical
    // address, so entries for it would land in the tree's low half,
    // where address 0 and programs' addresses are walked.
    // SPARC64 (K173): the miss handler makes the direct map's TTEs from
    // the address alone (arch/sparc64/entry.rs), no tables.
    if cfg!(any(target_arch = "mips64", target_arch = "sparc64")) {
        return;
    }
    let flags = Flags::WRITABLE | Flags::GLOBAL | no_execute();
    WINDOWS.map_direct(tables, frames, range, flags, kernel_layout().stack_guard);
}

/// The direct map's 1 GiB pages (K91): each whole, aligned GiB of
/// memory the map calls usable, where the CPU has such pages
/// (`Format::giant_pages`). Before the 2 MiB pages, which then skip
/// them. Returns how many.
///
/// Only usable memory, not the rest the direct map shows (on a PC the
/// whole first 4 GiB, firmware and devices included): on x86 one page
/// must not span memory the MTRRs give different types - the processor
/// "can behave in an undefined manner" (Intel SDM vol. 3A, 12.11.9,
/// large page size considerations) - and the CPU may read ahead into
/// any of it. RAM is one type throughout. A reservation inside usable
/// memory (the crash record's area) is RAM too.
fn map_giant(tables: &mut PageTables, frames: &mut FrameAllocator, regions: &[MemoryRegion]) -> usize {
    let giant = PageSize::Size1G.bytes();
    if !kernel64::paging::Format::native().giant_pages() {
        return 0;
    }
    // Not where the direct map has no tables (MIPS64's xkphys, SPARC64's
    // TTEs made from the address: `map_direct`).
    if cfg!(any(target_arch = "mips64", target_arch = "sparc64")) {
        return 0;
    }
    // The direct map as `WINDOWS` places it (stack-night-1): its offset,
    // and only the memory it holds (`low_part`).
    let usable = || regions.iter().filter(|r| r.is_usable()).filter_map(|r| WINDOWS.low_part(r.base..r.base + r.length));
    let flags = Flags::WRITABLE | Flags::GLOBAL | no_execute();
    let mut count = 0;
    for physical in covered_windows(usable, giant) {
        match tables.map(VirtAddr::new(physical.wrapping_add(WINDOWS.physical_offset())), PhysAddr::new(physical), PageSize::Size1G, flags, frames) {
            Ok(()) => count += 1,
            Err(error) => panic!("direct map of the GiB at {physical:#x} failed: {error:?}"),
        }
    }
    count
}

/// Maps the kernel image pages in `range` with `flags`, leaving out the
/// stack guard page. Each whole 2 MiB of it in one big page (K91), where
/// its bytes are as far from 2 MiB boundaries as its addresses (both
/// loaders move it by whole 2 MiB pages, K135); returns how many.
fn map_kernel(tables: &mut PageTables, frames: &mut FrameAllocator, range: Range<u64>, flags: Flags) -> usize {
    let guard = kernel_layout().stack_guard;
    let big = PageSize::Size2M.bytes();
    let in_step = mmu::kernel_physical(range.start) % big == range.start % big;
    let mut bigs = 0;
    for (virt, whole) in big_pieces(range, if in_step { big } else { PAGE_SIZE }, PAGE_SIZE, Some(guard)) {
        if virt == guard {
            continue;
        }
        let (size, physical) = (if whole && in_step { PageSize::Size2M } else { PageSize::Size4K }, PhysAddr::new(mmu::kernel_physical(virt)));
        bigs += usize::from(size == PageSize::Size2M);
        tables
            .map(VirtAddr::new(virt), physical, size, flags | Flags::GLOBAL, frames)
            .unwrap_or_else(|error| panic!("mapping the kernel at {virt:#x} failed: {error:?}"));
    }
    bigs
}

/// What the kernel is told about memory when it starts - by the
/// loader's boot info on a PC, by the device tree on AArch64.
pub struct BootMemory<'a> {
    /// What memory there is, and of what kind. Regions may overlap;
    /// where they do, anything not usable wins.
    pub regions: &'a [MemoryRegion],
    /// Physical ranges that hold something already, whatever the
    /// regions say: the boot info, the ramdisk, the device tree. The
    /// kernel's own image need not be listed. Unused places are `0..0`.
    pub taken: [Range<u64>; BootMemory::TAKEN],
    /// Physical ranges to put in the direct map besides the memory
    /// itself: the screen, where firmware keeps its tables.
    pub also_mapped: [Range<u64>; BootMemory::ALSO_MAPPED],
}

impl BootMemory<'_> {
    pub const TAKEN: usize = 4;
    pub const ALSO_MAPPED: usize = 2;
}

/// The machine's memory (k225-rest-2, `kernel64::memory::ram`): written
/// once in `init`, on the boot CPU before any other runs, then only read.
struct RamCell(core::cell::UnsafeCell<kernel64::memory::ram::Ram>);
// SAFETY: written once by `init` before `RAM_READY` is set (Release);
// read only after it is seen set (Acquire), never written again.
unsafe impl Sync for RamCell {}
static RAM: RamCell = RamCell(core::cell::UnsafeCell::new(kernel64::memory::ram::Ram::new()));
static RAM_READY: AtomicBool = AtomicBool::new(false);

/// Whether `address..address + length` is the machine's memory - never
/// a device's registers, which the direct map may cover too (on a PC
/// all of the first 4 GiB). No lock: for the gdb stub, which may have
/// stopped the kernel anywhere.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn is_ram(address: u64, length: u64) -> bool {
    // SAFETY: see RamCell.
    RAM_READY.load(Ordering::Acquire) && unsafe { (*RAM.0.get()).contains(address, length) }
}

/// `start..end` into the stub's memory table (`is_ram`): on a PC only
/// what `ram::pc_pieces` allows of the first MiB (k225-rest-2's second
/// review); elsewhere all of it.
fn add_ram(ram: &mut kernel64::memory::ram::Ram, start: u64, end: u64, usable: bool) {
    #[cfg(target_arch = "x86_64")]
    for (start, end) in kernel64::memory::ram::pc_pieces(start, end, usable) {
        ram.add(start, end);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = usable;
        ram.add(start, end);
    }
}

/// Looks for a page of ordinary memory below 1 MiB that nothing uses,
/// for `low_page` - on a PC, where another CPU is started; they begin
/// in real mode and can run nowhere else. `still_read` is what down
/// there the kernel goes on reading; of everything else the loader is
/// done.
pub fn pick_low_page(regions: &[MemoryRegion], still_read: &[Range<u64>]) {
    let usable = regions.iter().filter(|r| r.is_usable()).map(|r| r.base..r.base + r.length);
    if let Some(page) = find_free_space(usable, still_read, PAGE_SIZE, PAGE_SIZE, MIB) {
        // Firmware maps can overlap, and anything not usable wins: a
        // page that is also in a region of another kind is not free.
        let disputed = regions.iter().any(|r| !r.is_usable() && r.base < page + PAGE_SIZE && page < r.base + r.length);
        if !disputed {
            LOW_PAGE.store(page, Ordering::Relaxed);
        }
    }
}

/// Sets up physical memory, the kernel's page tables and the heap.
///
/// Everything in `memory` must be readable now and is not used after
/// the switch: on return, physical memory is reached through the
/// direct map and no other way.
pub fn init(memory: &BootMemory) {
    let regions = memory.regions;
    {
        // Kept whole or not at all: a usable region left out could make
        // RAM look like the firmware's.
        let mut map = FIRMWARE_MAP.lock();
        if regions.len() <= FIRMWARE_MAP_MAX {
            for (slot, region) in map.0.iter_mut().zip(regions) {
                *slot = (region.base, region.base.saturating_add(region.length), region.is_usable());
            }
            map.1 = regions.len();
        }
    }
    // On 32 bits the direct map holds low memory only (K175,
    // memory::windows); the RAM above it is high memory (k175-8): the
    // allocator has it too, for programs' pages only, and the kernel
    // reaches it through temporary mappings (`with_page`). On 64 bits
    // `low_part` changes nothing and there is no high memory.
    let usable = || regions.iter().filter(|r| r.is_usable()).map(|r| r.base..r.base + r.length);
    let low_usable = || usable().filter_map(|r| WINDOWS.low_part(r));
    let high = WINDOWS.above_low_memory(usable());
    if high > 0 {
        kprintln!(
            "[memory] {} MiB above low memory ({} MiB): high memory, for programs' pages, reached through temporary mappings",
            high / MIB,
            WINDOWS.direct_map_size / MIB
        );
    }
    let unusable = || regions.iter().filter(|r| !r.is_usable()).map(|r| r.base..r.base + r.length);
    // What can be read and written before the switch, at its physical
    // address.
    let reach = mmu::early_reach();

    // ---- 1. physical frames ---------------------------------------------

    let top = usable().map(|r| r.end).max().expect("the memory map has no usable memory");
    let frame_count = (top / PAGE_SIZE) as usize;
    let words = FrameAllocator::words_for(frame_count);
    let bitmap_bytes = (words * 8) as u64;

    let layout = kernel_layout();
    let kernel = mmu::kernel_physical(layout.text.start)..mmu::kernel_physical(layout.data.end);
    // Memory and the kernel's image: never a platform device's
    // (platform-dev-1).
    crate::platform_devices::note_memory(regions, kernel.clone());
    // Everything that is not free, whatever kind of region it is in:
    // what the caller listed, the kernel, and whatever the map calls
    // by any name but "usable".
    let occupied = || memory.taken.iter().cloned().chain(core::iter::once(kernel.clone())).chain(unusable());

    // In low memory: the direct map has to reach it after the switch.
    let bitmap_address =
        find_free_space_avoiding(low_usable().filter_map(|r| inside(&r, &reach)), occupied, bitmap_bytes, PAGE_SIZE, u64::MAX)
            .expect("no room for the frame bitmap");
    let bitmap_range = bitmap_address..bitmap_address + bitmap_bytes;

    // SAFETY: the range is usable RAM that nothing else occupies (that is
    // what the search checked), inside the reach: readable and writable
    // at its physical address right now.
    let bitmap = unsafe { core::slice::from_raw_parts_mut(bitmap_address as *mut u64, words) };
    let mut frames = FrameAllocator::new(bitmap, frame_count);
    if let Some(low) = WINDOWS.low_memory {
        frames.set_low_limit((low / PAGE_SIZE) as usize);
    }
    let reserve_occupied = |frames: &mut FrameAllocator| {
        for range in occupied().chain(core::iter::once(bitmap_range.clone())) {
            frames.reserve_range(PhysAddr::new(range.start), PhysAddr::new(range.end));
        }
    };
    // The first go: only the low memory in reach.
    for range in low_usable().filter_map(|r| inside(&r, &reach)) {
        frames.free_range(PhysAddr::new(range.start), PhysAddr::new(range.end));
    }
    reserve_occupied(&mut frames);

    // ---- 2. the kernel's page tables -------------------------------------

    let nx = mmu::supports_no_execute();
    NO_EXECUTE.store(nx, Ordering::Relaxed);
    // W^X (jit-1): checked in every program entry, where it can be - not
    // on a CPU that cannot keep a page from running (ports-64-jit-1:
    // MIPS64's and SPARC64's cores here, s390x without IEP).
    kernel64::paging::set_cpu_no_execute(nx);

    // The shape the loader started the CPU on (K205): with five levels
    // (LA57) CR3 is the root of a five-level tree, and so must be every
    // tree made from here on - this one first.
    if mmu::five_levels() {
        kernel64::paging::Format::use_five_levels();
    }
    // No page past the CPU's addresses is mapped from here on
    // (platform-dev-1): refused, not masked to another.
    #[cfg(target_arch = "x86_64")]
    kernel64::paging::set_physical_limit(crate::arch::platform::address_limit());
    let format = kernel64::paging::Format::native();
    kprintln!("[memory] page tables of {} levels ({:?}), pages of {} KiB", format.levels(), format, PAGE_SIZE / 1024);

    // Separate tables on AArch64 (K94, arch/aarch64/split.rs): the
    // kernel's tree leaves TTBR1 while a program runs, so none of its
    // entries may be global - one would outlive the switch in the TLB.
    // And its top table is the one in the image a page below the
    // trampoline's, which the way in and out count on (split.rs,
    // `ROOTS`). Decided before this, the first mapping.
    #[cfg(target_arch = "aarch64")]
    let separate = crate::arch::split::decided().then(crate::arch::split::kernel_root_frame);
    #[cfg(not(target_arch = "aarch64"))]
    let separate: Option<kernel64::memory::addr::PhysAddr> = None;
    let mut tables = match separate {
        // SAFETY: zero (.bss) and in the image, which is in the reach:
        // written at its physical address like every table here.
        Some(root) => unsafe { PageTables::adopt(root, 0, kernel64::paging::Format::native()) },
        // SAFETY: every frame the allocator has so far is in the reach,
        // so each new table can be written at its physical address
        // (offset 0).
        None => unsafe { PageTables::new(&mut frames, 0) }.expect("no frame for the top table"),
    };
    if separate.is_some() {
        tables.set_no_global();
    }

    // Each part in 2 MiB pages where it can (K91): how many.
    let map_image = |tables: &mut PageTables, frames: &mut FrameAllocator| {
        map_kernel(tables, frames, layout.text.clone(), Flags::NONE)
            + map_kernel(tables, frames, layout.rodata.clone(), no_execute())
            + map_kernel(tables, frames, layout.data.clone(), Flags::WRITABLE | no_execute())
    };
    // On 32 bits the image is in the direct map (K175, k175-4): its
    // parts first, each with its own permissions, and the direct map
    // around them, which leaves their pages as they are. On 64 bits,
    // the image's own window after the direct map, as always.
    let image_bigs_first = if WINDOWS.image_in_direct_map() { map_image(&mut tables, &mut frames) } else { 0 };

    let giants = map_giant(&mut tables, &mut frames, regions);

    // SAFETY: once, here, on the boot CPU, before RAM_READY (RamCell).
    let ram = unsafe { &mut *RAM.0.get() };
    for region in regions {
        let interesting = region.is_usable()
            || region.kind == MEMORY_ACPI_RECLAIMABLE
            || region.kind == MEMORY_ACPI_NVS;
        if interesting {
            map_direct(&mut tables, &mut frames, region.base..region.base + region.length);
            add_ram(ram, region.base, region.base.saturating_add(region.length), region.is_usable());
        }
    }
    // The kernel's image and what the loader handed over are memory too,
    // whatever region holds them (`also_mapped` is not: the screen, a
    // PC's first 4 GiB).
    for range in memory.taken.iter().chain(core::iter::once(&kernel)) {
        add_ram(ram, range.start, range.end, false);
    }
    RAM_READY.store(true, Ordering::Release);
    for range in memory.also_mapped.iter().chain(&memory.taken).filter(|range| !range.is_empty()) {
        map_direct(&mut tables, &mut frames, range.clone());
    }

    let image_bigs = image_bigs_first + if WINDOWS.image_in_direct_map() { 0 } else { map_image(&mut tables, &mut frames) };
    kprintln!(
        "[memory] big pages for the kernel (K91): {giants} of {} MiB in the direct map ({}), {image_bigs} of {} KiB in its image",
        PageSize::Size1G.bytes() / MIB,
        if kernel64::paging::Format::native().giant_pages() { "the CPU has them" } else { "none on this CPU, or with these pages" },
        PageSize::Size2M.bytes() / 1024
    );

    // The temporary mappings' tables (k175-8), made now so that they are
    // in every process's kernel half and a slot's entry is written
    // without a walk.
    if WINDOWS.temporary_size > 0 {
        prepare_temporary(&mut tables, &mut frames);
    }

    // Devices the kernel is already using (its console, where that is
    // a device with registers) stay where they are.
    mmu::map_early_devices(&mut tables, &mut frames);

    // Every process shares the kernel half by copying these top-level
    // slots once, so they must never change: give each one its table
    // now. (Only where the two halves share a top table: x86.)
    tables.fill_kernel_slots(&mut frames).expect("no frames for the kernel's top-level slots");

    // The second go: the tables are built, so the memory out of reach
    // can join, and high memory (k175-8). Then everything occupied is
    // marked again - a region that is not usable may lie over memory
    // just freed. (Frames taken for tables are not touched by either:
    // they are in the reach, which this go leaves alone, and marking a
    // used frame used changes nothing.)
    for range in low_usable().flat_map(|r| outside(&r, &reach)) {
        frames.free_range(PhysAddr::new(range.start), PhysAddr::new(range.end));
    }
    let high_start = frames.low_limit() as u64 * PAGE_SIZE;
    for range in usable().filter(|r| r.end > high_start) {
        frames.free_range(PhysAddr::new(range.start.max(high_start)), PhysAddr::new(range.end));
    }
    reserve_occupied(&mut frames);
    BOOT_FREE_FRAMES.store(frames.free_frames() as u64, Ordering::Relaxed);
    // Whole frames only, as `free_range` takes them.
    let whole = |r: &core::ops::Range<u64>| (r.end / PAGE_SIZE).saturating_sub(r.start.div_ceil(PAGE_SIZE));
    MEMORY_FRAMES.store(usable().map(|r| whole(&r)).sum(), Ordering::Relaxed);
    // The kernel's reserve (K85): frames programs cannot take, so that
    // the heap and page tables always find some - of low memory, the
    // only memory those can have.
    frames.set_reserve(kernel_reserve(frames.free_low_frames()));
    kprintln!(
        "[memory] {} frames free of {} ({} MiB), bitmap {} KiB at {:#x}",
        frames.free_frames(),
        frames.total_frames(),
        frames.free_frames() as u64 * PAGE_SIZE / MIB,
        bitmap_bytes / 1024,
        bitmap_address
    );
    if frames.free_low_frames() != frames.free_frames() {
        let high = frames.free_frames() - frames.free_low_frames();
        kprintln!(
            "[memory] {} of them low memory ({} MiB, the direct map's), {} high memory ({} MiB, programs' pages)",
            frames.free_low_frames(),
            frames.free_low_frames() as u64 * PAGE_SIZE / MIB,
            high,
            high as u64 * PAGE_SIZE / MIB
        );
    }
    kprintln!("[memory] the kernel's reserve: {} frames ({} KiB) programs cannot take", frames.reserve(), frames.reserve() as u64 * PAGE_SIZE / 1024);

    // ---- 3. switch -------------------------------------------------------

    let root = tables.root();
    KERNEL_ROOT.store(root.as_u64(), Ordering::Relaxed);
    // SAFETY: the new tables map the kernel's code, data and stack (the
    // boot stack is in .bss), its console and the direct map; nothing
    // after the switch uses a physical address as it stands - `memory`
    // and `regions` are dead.
    unsafe {
        mmu::install_kernel_tables(root.as_u64(), nx);
        set_physical_offset(PHYSICAL_OFFSET);
        tables.set_offset(PHYSICAL_OFFSET);
        let bitmap = phys_to_virt(PhysAddr::new(bitmap_address)).as_mut_ptr::<u64>();
        frames.relocate(core::slice::from_raw_parts_mut(bitmap, words));
    }
    kprintln!(
        "[memory] own page tables at {:#x}: direct map {:#x}, NX {}, write protection on",
        root,
        DIRECT_MAP,
        if nx { "on" } else { "unsupported" }
    );

    // The shared zero page (K92): one frame of zeros, never freed.
    let zero = frames.allocate().expect("no frame for the zero page");
    // SAFETY: a fresh frame, through the direct map just switched to.
    unsafe { phys_to_virt(zero).as_mut_ptr::<u8>().write_bytes(0, PAGE_SIZE as usize) };
    ZERO_FRAME.store(zero.as_u64(), Ordering::Relaxed);

    *TABLES.lock() = Some(tables);
    *FRAMES.lock() = Some(frames);

    // ---- 4. the heap -----------------------------------------------------

    assert!(HEAP.state.lock().grow(HEAP_INITIAL), "no memory for the initial heap");
    // (More than HEAP_INITIAL if it began with a 2 MiB page, K91.)
    kprintln!("[memory] heap at {HEAP_START:#x}, {} KiB to start", heap_usage().1 / 1024);
}

// ---- the heap ---------------------------------------------------------

struct HeapState {
    heap: Heap,
    /// The first unmapped heap address.
    end: u64,
}

impl HeapState {
    /// Maps `bytes` more at the end of the heap and hands them to it.
    /// Returns whether any memory was added.
    ///
    /// In 2 MiB pages where it can (K91): wherever the end is on a 2 MiB
    /// boundary, a whole block of 512 frames if the allocator has one to
    /// spare beyond the kernel's reserve, as one big page - more than was
    /// asked, perhaps, which the heap keeps. Pages of 4 KiB otherwise,
    /// and where a big page is not 2 MiB (AArch64's 16 and 64 KiB pages
    /// make it 32 or 512 MiB, K205).
    fn grow(&mut self, bytes: u64) -> bool {
        let bytes = bytes.min(HEAP_START + HEAP_MAX - self.end);
        let mut mapped = 0;
        {
            let mut tables = TABLES.lock();
            let mut frames = FRAMES.lock();
            let (Some(tables), Some(frames)) = (tables.as_mut(), frames.as_mut()) else {
                return false; // allocating before init: no heap yet
            };
            let flags = Flags::WRITABLE | Flags::GLOBAL | no_execute();
            while mapped < bytes {
                let at = self.end + mapped;
                if heap_big_page_fits(at, frames) {
                    if let Some(block) = frames.allocate_block(BIG_PAGE_ORDER as usize) {
                        tables
                            .map(VirtAddr::new(at), block, PageSize::Size2M, flags, frames)
                            .unwrap_or_else(|error| panic!("heap mapping at {at:#x} failed: {error:?}"));
                        mapped += BIG_PAGE_SIZE;
                        HEAP_BIG_PAGES.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                }
                let Some(frame) = frames.allocate() else { break };
                let virt = VirtAddr::new(self.end + mapped);
                tables
                    .map(virt, frame, PageSize::Size4K, flags, frames)
                    .unwrap_or_else(|error| panic!("heap mapping at {virt:#x} failed: {error:?}"));
                mapped += PAGE_SIZE;
            }
        }
        if mapped == 0 {
            return false;
        }
        mmu::commit_mappings();
        // SAFETY: just mapped, writable, and used by nothing else.
        unsafe { self.heap.add_region(self.end as usize, mapped as usize) };
        self.end += mapped;
        true
    }
}

/// Whether the heap's next page, at `at`, may be a big one (`grow`).
fn heap_big_page_fits(at: u64, frames: &FrameAllocator) -> bool {
    BIG_PAGE_SIZE == 2 * MIB
        && at.is_multiple_of(BIG_PAGE_SIZE)
        && HEAP_START + HEAP_MAX - at >= BIG_PAGE_SIZE
        && frames.free_frames() >= frames.reserve() + 2 * BIG_PAGE_FRAMES as usize
}

/// The heap's 2 MiB pages mapped since boot, and given back (K91).
static HEAP_BIG_PAGES: AtomicU64 = AtomicU64::new(0);
static HEAP_BIG_PAGES_BACK: AtomicU64 = AtomicU64::new(0);

/// (the heap's big pages mapped since boot, given back since boot).
pub fn heap_big_pages() -> (u64, u64) {
    (HEAP_BIG_PAGES.load(Ordering::Relaxed), HEAP_BIG_PAGES_BACK.load(Ordering::Relaxed))
}

struct KernelHeap {
    state: IrqLock<HeapState>,
}

/// Each CPU's small free blocks (K200): taken and kept without the
/// heap's lock. Lock order: a CPU's blocks, then the heap.
static CPU_HEAP: [IrqLock<magazines::Magazines>; kernel64::smp::MAX_CPUS] =
    [const { IrqLock::new(magazines::Magazines::new()) }; kernel64::smp::MAX_CPUS];
/// Blocks taken from the heap at a time when a CPU has none of a class.
const REFILL: usize = magazines::MAGAZINE / 2;

/// What `alloc` - Box, Vec, String, ... - uses for memory.
#[global_allocator]
static HEAP: KernelHeap =
    KernelHeap { state: IrqLock::new(HeapState { heap: Heap::empty(), end: HEAP_START }) };

// SAFETY: `alloc` returns null or a block from the heap of at least
// `layout`'s size and alignment, which the heap hands to no one else until
// `dealloc` gives it back (heap crate, tested on the host); `dealloc` is
// given only what `alloc` returned, with its layout - GlobalAlloc's own
// contract on the caller. The lock keeps two CPUs out of the heap at once.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Small: from this CPU's own blocks (K200), filled from the heap
        // a few at a time; no shared lock most of the time.
        if let Some(class) = magazines::class_of(layout.size(), layout.align()) {
            let mut cache = CPU_HEAP[mmu_cpu()].lock();
            if let Some(block) = cache.take(class) {
                return block as *mut u8;
            }
            let size = magazines::class_size(class);
            // SAFETY: a power of two from 16 to 512, aligned to itself.
            let whole = unsafe { Layout::from_size_align_unchecked(size, size) };
            let mut state = self.state.lock();
            let mut first = None;
            for _ in 0..REFILL {
                let pointer = match state.heap.allocate(whole) {
                    Some(pointer) => pointer,
                    None if first.is_none() && state.grow(HEAP_GROWTH) => continue,
                    None => break,
                };
                match first {
                    None => first = Some(pointer),
                    Some(_) => {
                        if cache.keep(class, pointer as usize).is_err() {
                            state.heap.deallocate(pointer, whole);
                            break;
                        }
                    }
                }
            }
            return first.unwrap_or(ptr::null_mut());
        }
        let mut state = self.state.lock();
        loop {
            if let Some(pointer) = state.heap.allocate(layout) {
                return pointer;
            }
            // Enough for this request even at its worst alignment.
            let needed = align_up(layout.size() as u64 + layout.align() as u64, HEAP_GROWTH);
            if !state.grow(needed) {
                return ptr::null_mut(); // `alloc` turns this into a panic
            }
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // Small: kept by this CPU (K200); when it has a full stack of the
        // class, half of them go back to the heap with this one.
        if let Some(class) = magazines::class_of(layout.size(), layout.align()) {
            let size = magazines::class_size(class);
            let mut back = [0usize; magazines::MAGAZINE];
            let count = {
                let mut cache = CPU_HEAP[mmu_cpu()].lock();
                if cache.keep(class, pointer as usize).is_ok() {
                    return;
                }
                let half = cache.give_half(class, &mut back);
                let _ = cache.keep(class, pointer as usize);
                half
            };
            // SAFETY: as in alloc.
            let whole = unsafe { Layout::from_size_align_unchecked(size, size) };
            let mut state = self.state.lock();
            for &block in &back[..count] {
                let (start, freed) = state.heap.deallocate(block as *mut u8, whole);
                if start + freed == state.end as usize && freed as u64 >= TRIM_AT {
                    TRIM_WANTED.store(true, Ordering::Relaxed);
                }
            }
            return;
        }
        let mut state = self.state.lock();
        let (start, size) = state.heap.deallocate(pointer, layout);
        // A big free tail: given back later, from a place that may wait
        // for the other CPUs (`trim_heap`), not here, where interrupts
        // are off and the heap is locked (K85). A big free block short
        // of the end may be one too: small blocks the CPUs keep (K200)
        // can be all that lies past it, and trim_heap gives those back
        // first.
        if (start + size == state.end as usize && size as u64 >= TRIM_AT) || layout.size() as u64 >= TRIM_AT {
            TRIM_WANTED.store(true, Ordering::Relaxed);
        }
    }
}

/// How big a free tail of the heap must be to be given back: twice
/// what the heap grows by, so that it does not grow and shrink again
/// and again around one size.
const TRIM_AT: u64 = 2 * HEAP_GROWTH;
/// A free tail that big exists (`dealloc` saw it).
static TRIM_WANTED: AtomicBool = AtomicBool::new(false);

/// Gives the frames of the heap's free tail back (K85), if `dealloc` saw
/// one: called where waiting for the other CPUs is safe - after a system
/// call, with interrupts on and no lock held. Returns the pages given
/// back.
///
/// The tail first leaves the heap's free list (under the heap's lock),
/// so nothing can be handed out there; then its pages are unmapped and
/// every CPU forgets them, a batch at a time, before their frames are
/// freed. The heap's end comes down only if nothing grew the heap
/// meanwhile - growing maps at the end, past the tail, so the two never
/// meet; if it did grow, the tail stays a hole in the heap's addresses.
pub fn trim_heap() -> usize {
    // Read first, and swapped only when set (k252-wake-2): this runs at
    // the end of every system call on every CPU, and the swap was a
    // write to one line they all share - the next CPU's end missed it.
    if !TRIM_WANTED.load(Ordering::Relaxed) || !TRIM_WANTED.swap(false, Ordering::Relaxed) {
        return 0;
    }
    // The CPUs' small blocks (K200) back to the heap first: one kept at
    // the heap's end would keep the whole tail from being given back.
    for cpu in &CPU_HEAP {
        let mut cache = cpu.lock();
        let mut state = HEAP.state.lock();
        for class in 0..magazines::CLASSES {
            let size = magazines::class_size(class);
            // SAFETY: as in alloc.
            let whole = unsafe { Layout::from_size_align_unchecked(size, size) };
            while let Some(block) = cache.take(class) {
                // SAFETY: a block alloc took from the heap with this
                // layout, kept by this CPU and handed to no one since.
                unsafe { state.heap.deallocate(block as *mut u8, whole) };
            }
        }
    }
    let (start, end) = {
        let mut state = HEAP.state.lock();
        let end = state.end;
        let Some(new_end) = state.heap.release_tail(end as usize, PAGE_SIZE as usize, TRIM_AT as usize) else { return 0 };
        // A tail that begins inside a big page (K91) begins after it:
        // a big page goes back whole or not at all. Its part of the tail
        // is the heap's again.
        let new_end = new_end as u64;
        let cut = match TABLES.lock().as_ref().and_then(|tables| tables.translate(VirtAddr::new(new_end))) {
            Some(t) if t.page_size == BIG_PAGE_SIZE && !new_end.is_multiple_of(BIG_PAGE_SIZE) => align_up(new_end, BIG_PAGE_SIZE).min(end),
            _ => new_end,
        };
        if cut > new_end {
            // SAFETY: mapped, writable, and the heap's free tail a moment
            // ago: handed to no one.
            unsafe { state.heap.add_region(new_end as usize, (cut - new_end) as usize) };
        }
        if cut >= end {
            return 0;
        }
        (cut, end)
    };
    const BATCH: usize = 64;
    let mut given = 0;
    let mut at = start;
    while at < end {
        // Each a first frame and how many: one, or a big page's.
        let mut frames = [(PhysAddr::new(0), 0usize); BATCH];
        let mut count = 0;
        let batch_start = at;
        with_memory(|tables, _| {
            while at < end && count < BATCH {
                if at.is_multiple_of(BIG_PAGE_SIZE) && end - at >= BIG_PAGE_SIZE {
                    if let Some(first) = tables.unmap_big(VirtAddr::new(at)) {
                        frames[count] = (first, BIG_PAGE_FRAMES as usize);
                        count += 1;
                        at += BIG_PAGE_SIZE;
                        continue;
                    }
                }
                if let Some(frame) = tables.unmap(VirtAddr::new(at)) {
                    frames[count] = (frame, 1);
                    count += 1;
                }
                at += PAGE_SIZE;
            }
        });
        crate::tlb::kernel_unmapped(batch_start, at);
        with_frames(|allocator| {
            for &(first, frames) in &frames[..count] {
                if frames == 1 {
                    allocator.free(first);
                } else {
                    allocator.free_block(first, BIG_PAGE_ORDER as usize);
                    HEAP_BIG_PAGES_BACK.fetch_add(1, Ordering::Relaxed);
                }
                given += frames;
            }
        });
    }
    let mut state = HEAP.state.lock();
    if state.end == end {
        state.end = start;
    }
    given
}

/// (bytes in use, bytes the heap holds).
pub fn heap_usage() -> (usize, usize) {
    // What the CPUs keep (K200) is free: not counted as used. Counted
    // here, a CPU at a time, rather than in a word every CPU writes on
    // every allocation.
    let cached: usize = CPU_HEAP.iter().map(|cpu| cpu.lock().bytes()).sum();
    let state = HEAP.state.lock();
    (state.heap.used().saturating_sub(cached), state.heap.total())
}

// ---- device memory ------------------------------------------------------

/// The next free address in the MMIO window. Taken before TABLES.
static MMIO_NEXT: IrqLock<u64> = IrqLock::new(MMIO_START);

/// Maps `size` bytes of device registers at physical `physical`,
/// uncached, and returns the virtual address of `physical`.
///
/// The direct map also covers most device memory, but with normal
/// (write-back) caching: a read could be answered from the cache instead
/// of the device, and writes could be delayed or merged. Registers need
/// every access to reach the device, in order.
///
/// The kernel's own devices, without which it cannot go on (its
/// interrupt controllers, its clock): an address past the machine's is
/// a firmware's lie it cannot work around, and it stops, saying so. A
/// device it can do without is mapped with `try_map_mmio`.
pub fn map_mmio(physical: u64, size: u64) -> u64 {
    try_map_mmio(physical, size).unwrap_or_else(|| panic!("MMIO mapping of {physical:#x} ({size:#x} bytes): past this machine's physical addresses"))
}

/// `map_mmio`, or None - nothing mapped - for registers past this
/// machine's physical addresses (`paging::set_physical_limit`) or that
/// wrap: refused, never masked to some other page (platform-dev-1).
pub fn try_map_mmio(physical: u64, size: u64) -> Option<u64> {
    let start = align_down(physical, PAGE_SIZE);
    let end = align_up(physical.checked_add(size)?, PAGE_SIZE);
    if !kernel64::paging::Format::native().holds_physical(start, end - start) {
        return None;
    }
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | no_execute();

    let mut next = MMIO_NEXT.lock();
    let virt = *next;
    assert!(virt + (end - start) <= MMIO_START + MMIO_SIZE, "MMIO window full");
    with_memory(|tables, frames| {
        for offset in (0..end - start).step_by(PAGE_SIZE as usize) {
            tables
                .map(VirtAddr::new(virt + offset), PhysAddr::new(start + offset), PageSize::Size4K, flags, frames)
                .unwrap_or_else(|error| panic!("MMIO mapping of {physical:#x} failed: {error:?}"));
        }
    });
    mmu::commit_mappings();
    *next += end - start;
    Some(virt + (physical - start))
}

/// `map_mmio` that fails instead of panicking: None if the MMIO window
/// has no room left or a page cannot be mapped (the window's addresses
/// it took are then left unused, never handed out again half-mapped).
/// For mappings a caller can do without (big-usb-fault-1: an EHCI
/// controller's HCCPARAMS, read for a configuration window).
pub fn try_map_mmio(physical: u64, size: u64) -> Option<u64> {
    let start = align_down(physical, PAGE_SIZE);
    let end = align_up(physical.checked_add(size)?, PAGE_SIZE);
    let flags = Flags::WRITABLE | Flags::NO_CACHE | Flags::WRITE_THROUGH | Flags::GLOBAL | no_execute();

    let mut next = MMIO_NEXT.lock();
    let virt = *next;
    if virt + (end - start) > MMIO_START + MMIO_SIZE {
        return None;
    }
    *next += end - start;
    let mapped = with_memory(|tables, frames| {
        let mut done = 0;
        while done < end - start {
            if tables.map(VirtAddr::new(virt + done), PhysAddr::new(start + done), PageSize::Size4K, flags, frames).is_err() {
                // The pages mapped so far taken back - device pages, never
                // freed as memory - and the addresses left unused.
                for offset in (0..done).step_by(PAGE_SIZE as usize) {
                    let _ = tables.unmap(VirtAddr::new(virt + offset));
                    mmu::flush(virt + offset);
                }
                return false;
            }
            done += PAGE_SIZE;
        }
        true
    });
    mmu::commit_mappings();
    mapped.then_some(virt + (physical - start))
}

/// Physical memory as the ACPI parser reads it: through the direct map,
/// refusing any range the direct map does not cover - firmware tables
/// can point anywhere, and a bad pointer must be an error, not a fault.
pub struct DirectMap;

impl PhysicalMemory for DirectMap {
    fn read(&self, address: u64, buffer: &mut [u8]) -> bool {
        if buffer.is_empty() {
            return true;
        }
        let Some(end) = address.checked_add(buffer.len() as u64) else { return false };
        // Only what the direct map can hold (32 bits: low memory, k175-8);
        // the caller reads the rest some other way.
        if !WINDOWS.reaches(end - 1) {
            return false;
        }
        let mapped = with_memory(|tables, _| {
            (align_down(address, PAGE_SIZE)..end)
                .step_by(PAGE_SIZE as usize)
                .all(|page| tables.translate(phys_to_virt(PhysAddr::new(page))).is_some())
        });
        if mapped {
            let source = phys_to_virt(PhysAddr::new(address)).as_ptr::<u8>();
            // SAFETY: every page of the range is mapped, checked above;
            // the buffer is ours, and cannot overlap the direct map.
            unsafe { core::ptr::copy_nonoverlapping(source, buffer.as_mut_ptr(), buffer.len()) };
        }
        mapped
    }
}

// ---- kernel stacks ------------------------------------------------------

/// Each thread's stack lives in its own 64 KiB slot: the lowest page is
/// left unmapped as a guard, the other 15 pages (60 KiB) are the stack.
/// Overflowing the stack touches the guard page and faults at once,
/// instead of silently overwriting the slot below - another thread's
/// stack.
///
/// A stack, once mapped, stays mapped: a thread that ends gives its
/// stack back whole, and the next thread to start takes it as it is.
/// The reason is the other CPUs. Each CPU remembers the translations it
/// has used (its TLB), and `invlpg` makes only the CPU that executes it
/// forget. Unmap a stack here and map other frames at the same address
/// later, and a CPU that once ran the old thread could still write
/// through its memory of the old frames - into memory that by then
/// belongs to someone else. Never unmapping means there is nothing to
/// forget. The price is that the memory for the most threads there
/// have ever been at once stays stacks.
///
/// A slot is 64 KiB, or two pages if that is more (128 KiB with 64 KiB
/// pages, K205): a guard page and at least one page of stack. A power
/// of two, which the AArch64 vectors rely on (vectors.rs).
pub const STACK_SLOT: u64 = if 2 * PAGE_SIZE > 64 * 1024 { 2 * PAGE_SIZE } else { 64 * 1024 };
const STACK_SLOTS: u64 = WINDOWS.stacks_size / STACK_SLOT; // 1 GiB of address space (128 MiB on 32 bits)
const STACK_PAGES: u64 = STACK_SLOT / PAGE_SIZE - 1;
/// The bytes of a kernel stack below its top, all mapped.
pub const STACK_BYTES: u64 = STACK_PAGES * PAGE_SIZE;

struct Slots {
    next: u64,
    /// Slots whose thread has ended: still mapped, ready to be reused.
    free: alloc::vec::Vec<u64>,
}

/// Taken before TABLES.
static SLOTS: IrqLock<Slots> = IrqLock::new(Slots { next: 0, free: alloc::vec::Vec::new() });

/// A mapped kernel stack. Dropping it puts it aside for the next
/// thread.
pub struct KernelStack {
    slot: u64,
}

impl KernelStack {
    fn base(&self) -> u64 {
        STACKS_START + self.slot * STACK_SLOT
    }

    /// The highest address: stacks grow down from here.
    pub fn top(&self) -> u64 {
        self.base() + STACK_SLOT
    }
}

pub fn allocate_stack() -> Option<KernelStack> {
    let mut near = [0; NODES];
    let nodes = near_nodes(&mut near);
    allocate_stack_near(nodes)
}

/// A kernel stack whose new pages come from node `node`, then the
/// nodes nearest it (K256): a started CPU's own stacks, from its node.
/// A slot given back and taken again keeps the pages it had.
pub fn allocate_stack_on(node: Option<usize>) -> Option<KernelStack> {
    let mut near = [0; NODES];
    let nodes = match node {
        Some(node) => NODE_LISTS.for_node(node, &mut near),
        None => &near[..0],
    };
    allocate_stack_near(nodes)
}

fn allocate_stack_near(nodes: &[u8]) -> Option<KernelStack> {
    let mut slots = SLOTS.lock();
    if let Some(slot) = slots.free.pop() {
        return Some(KernelStack { slot }); // mapped already
    }
    if slots.next == STACK_SLOTS {
        return None;
    }
    slots.next += 1;
    let stack = KernelStack { slot: slots.next - 1 };
    let flags = Flags::WRITABLE | Flags::GLOBAL | no_execute();
    let mapped = with_memory(|tables, frames| {
        for page in (stack.base() + PAGE_SIZE..stack.top()).step_by(PAGE_SIZE as usize) {
            let Some(frame) = frames.allocate_near(0, nodes) else { return false };
            tables
                .map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames)
                .unwrap_or_else(|error| panic!("stack mapping at {page:#x} failed: {error:?}"));
        }
        true
    });
    if mapped {
        mmu::commit_mappings();
        return Some(stack);
    }
    // Out of memory part-way. This slot has never been used as a stack,
    // so no CPU remembers anything about it: what was mapped can go
    // back, and so can the slot's number (it was the last one given).
    with_memory(|tables, frames| {
        for page in (stack.base() + PAGE_SIZE..stack.top()).step_by(PAGE_SIZE as usize) {
            if let Some(frame) = tables.unmap(VirtAddr::new(page)) {
                mmu::flush(page);
                frames.free(frame);
            }
        }
    });
    slots.next -= 1;
    core::mem::forget(stack);
    None
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        SLOTS.lock().free.push(self.slot);
    }
}

/// Frames nothing is using: the free ones, and those of stacks waiting
/// for a thread. What "nothing leaked" must compare - how many stacks
/// are waiting depends on how many threads have just ended.
/// The frames free once the kernel had set memory up: the memory the
/// machine has for everything else. (`total_frames` is the span of the
/// bitmap, holes and all - 5 GiB on a PC with 4, its devices just below
/// 4 GiB.)
static BOOT_FREE_FRAMES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The frames of the machine's memory: all the memory map calls usable,
/// free or not, no holes. What `mem` and its like are told is there
/// (mem-count-1: told the bitmap's span, AArch64's `virt` machine with
/// 512 MiB, whose memory starts at 1 GiB, said 1536 MiB, 1070 used).
static MEMORY_FRAMES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn memory_frames() -> u64 {
    MEMORY_FRAMES.load(Ordering::Relaxed)
}

/// The frames kept for the kernel (K85): a 32nd of what is free at
/// boot, at least 1 MiB and at most 64 MiB. Enough for the heap and the
/// page tables of what programs are let do; the requests that would
/// need more are refused first (`kernel_room`).
pub fn kernel_reserve(free_at_boot: usize) -> usize {
    const MIB_FRAMES: usize = (MIB / PAGE_SIZE) as usize;
    (free_at_boot / 32).clamp(MIB_FRAMES, 64 * MIB_FRAMES)
}

/// Whether the kernel has room for what one request may allocate: free
/// frames above half its reserve (K85). A request refused here gets
/// OutOfMemory before it has taken anything; one let through finds,
/// within the reserve's other half, what it needs.
pub fn kernel_room() -> bool {
    with_frames(|frames| frames.free_low_frames() > frames.reserve() / 2)
}

/// Frames promised to calls that need more than a few at once and have
/// not finished (k85-half-1, `with_share`).
static PROMISED: AtomicUsize = AtomicUsize::new(0);
/// Bytes of the kernel's heap promised likewise (`with_heap_share`).
static HEAP_PROMISED: AtomicUsize = AtomicUsize::new(0);

/// Runs `work`, which may take up to `need` frames at once - a mapping's
/// page tables - if they can come from above the half of the reserve
/// the gate keeps (K85, k85-half-1; `kernel64::memory::share`). None,
/// before anything is taken, if they cannot: the caller answers
/// OutOfMemory. A need of a few frames (`share::SMALL`) always runs: the
/// kept half is for it.
pub fn with_share<R>(need: usize, work: impl FnOnce() -> R) -> Option<R> {
    use kernel64::memory::share;
    if need <= share::SMALL {
        return Some(work());
    }
    let others = PROMISED.fetch_add(need, Ordering::SeqCst);
    let fits = with_frames(|frames| share::fits(frames.free_frames(), frames.reserve(), others, need));
    let result = fits.then(work);
    PROMISED.fetch_sub(need, Ordering::SeqCst);
    result
}

/// `with_share` for `work` that makes one block of `bytes` on the
/// kernel's heap - a memory object's list of pages: its frames as
/// `with_share` takes them, and room in the heap itself, which is at most
/// HEAP_MAX - a quarter of it kept for every other call (k85-half-1:
/// sixteen 4 GiB paged objects, 16 MiB of list each and no memory
/// charged for them, filled the 256 MiB).
pub fn with_heap_share<R>(bytes: u64, work: impl FnOnce() -> R) -> Option<R> {
    use kernel64::memory::share;
    let need = usize::try_from(bytes).unwrap_or(usize::MAX);
    if need <= share::SMALL * PAGE_SIZE as usize {
        return Some(work());
    }
    let others = HEAP_PROMISED.fetch_add(need, Ordering::SeqCst);
    let used = HEAP.state.lock().heap.used();
    let result = if share::heap_fits(HEAP_MAX as usize, used, others, need) { with_share(share::heap_frames(bytes), work) } else { None };
    HEAP_PROMISED.fetch_sub(need, Ordering::SeqCst);
    result
}

pub fn boot_free_frames() -> u64 {
    BOOT_FREE_FRAMES.load(Ordering::Relaxed)
}

/// Frames nothing outside the kernel's own pools holds: the free ones,
/// the stacks kept for the next thread, and the kernel heap's pages
/// (K85: the heap grows and gives back as it is used, so what it holds
/// at one moment is no measure of a leak - its pages are counted as the
/// heap's, whichever way it moved). The self-tests compare this before
/// and after a round of programs: what a program's pages or page tables
/// kept would show.
pub fn unused_frames() -> usize {
    let waiting = SLOTS.lock().free.len();
    let heap_pages = HEAP.state.lock().heap.total() / PAGE_SIZE as usize;
    let cached = CACHED.load(Ordering::Relaxed) + ZEROED.load(Ordering::Relaxed);
    with_memory(|_, frames| frames.free_frames()) + cached + waiting * STACK_PAGES as usize + heap_pages
}

/// Whether a backtrace may read the word at `address`, having come from
/// a frame at `from` (backtrace.rs): both on one thread's stack, above its
/// guard page - a stack is mapped whole while it is in use - or both in
/// the kernel image's data (the boot stack), not in the boot stack's guard
/// page. A panic must not fault while it reports, so anything else is no.
pub fn may_read_stack(from: u64, address: u64) -> bool {
    let window = STACKS_START..STACKS_START + STACK_SLOTS * STACK_SLOT;
    let slot = |a: u64| (window.contains(&a) && !is_stack_guard(a)).then(|| (a - STACKS_START) / STACK_SLOT);
    let layout = kernel_layout();
    let guard = layout.stack_guard..layout.stack_guard + PAGE_SIZE;
    let in_image = |a: u64| layout.data.contains(&a) && !guard.contains(&a);
    match (slot(from), slot(address)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => in_image(from) && in_image(address),
        _ => false,
    }
}

/// Whether `address` is in the guard page of some thread's stack.
pub fn is_stack_guard(address: u64) -> bool {
    (STACKS_START..STACKS_START + STACK_SLOTS * STACK_SLOT).contains(&address)
        && (address - STACKS_START) % STACK_SLOT < PAGE_SIZE
}

/// How many stack slots have ever been used - stays low if stacks are
/// recycled.
pub fn stack_slots_used() -> u64 {
    SLOTS.lock().next
}
