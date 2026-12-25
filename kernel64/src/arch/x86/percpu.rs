//! What each CPU keeps for itself on i686 (K175, k175-7), and how it
//! finds it: through **FS**.
//!
//! x86_64 points GS's base at the CPU's block (`swapgs` exchanges it
//! with the program's on every way in and out). i686 has no `swapgs`,
//! and GS is the program's: k175-6b's contract makes it the thread
//! pointer, a ring-3 descriptor rewritten at every switch (gdt.rs). So
//! the kernel takes the other one, FS, which no program of TheTaaJ's
//! uses:
//!
//!   - each CPU's GDT (gdt.rs: one table per CPU) has, at the same index,
//!     a ring-0 data descriptor whose base is that CPU's block
//!     (`gdt::KERNEL_PERCPU`, selector 0x40). The selector is the same
//!     on every CPU; the base the CPU loads with it is its own;
//!   - FS holds that selector whenever the kernel runs: loaded when the
//!     CPU's tables are (gdt.rs), and at every way in from an interrupt,
//!     exception or system call (idt.rs's common path saves the FS it
//!     found, loads the kernel's, and puts the saved one back on the way
//!     out - as it does DS and ES);
//!   - in ring 3, FS is whatever the program loaded, else null: the CPU
//!     itself nulls a ring-0 data selector in FS on an `iretd` to ring 3,
//!     so a program never holds the kernel's, and its own value survives
//!     every trap.
//!
//! A thread switch does not touch FS: the base the CPU loaded is the
//! CPU's, not the thread's - a thread that moves to another CPU finds
//! that CPU's FS there, which is what "per CPU" means.

use core::arch::asm;

use super::gdt::Tables;

/// One CPU's block. `repr(C)`: `index` is read through `fs:[4]`.
#[repr(C)]
pub struct PerCpu {
    /// Where this block is: `fs:[0]` gives a pointer Rust can use.
    this: *mut PerCpu,
    /// The kernel's number for this CPU; 0 is the boot CPU.
    pub index: usize,
    /// This CPU's GDT, TSS and I/O bitmap (gdt.rs).
    pub(super) tables: *mut Tables,
}

/// Where `index` is, for `index`'s `fs:` read.
const INDEX: usize = 4;
const _: () = assert!(core::mem::offset_of!(PerCpu, this) == 0);
const _: () = assert!(core::mem::offset_of!(PerCpu, index) == INDEX);

impl PerCpu {
    pub const fn new(index: usize) -> PerCpu {
        PerCpu { this: core::ptr::null_mut(), index, tables: core::ptr::null_mut() }
    }
}

/// The boot CPU's: a static, because it is needed before the heap.
static mut BOOT: PerCpu = PerCpu::new(0);

pub fn boot() -> *mut PerCpu {
    &raw mut BOOT
}

/// Fills in `block` for the CPU whose tables are `tables` (gdt.rs then
/// points KERNEL_PERCPU's base at it and loads FS).
///
/// # Safety
/// `block` valid for as long as the CPU runs, and no other CPU's.
pub unsafe fn prepare(block: *mut PerCpu, tables: *mut Tables) {
    // SAFETY: the caller's promise; nothing reads the block yet.
    unsafe {
        (*block).this = block;
        (*block).tables = tables;
    }
}

/// The block of the CPU this runs on.
pub fn current() -> *mut PerCpu {
    let block: *mut PerCpu;
    // SAFETY: in the kernel FS is this CPU's KERNEL_PERCPU (the rules
    // above), whose base is its block, whose first word is its address.
    unsafe { asm!("mov {}, fs:[0]", out(reg) block, options(nostack, preserves_flags, readonly)) };
    block
}

/// The kernel's number for the CPU this runs on: one read through FS.
#[inline]
pub fn index() -> usize {
    let index: usize;
    // SAFETY: as `current`; `index` never changes.
    unsafe { asm!("mov {}, fs:[{at}]", out(reg) index, at = const INDEX, options(nostack, preserves_flags, readonly)) };
    index
}

/// This CPU's tables.
pub fn tables() -> *mut Tables {
    // SAFETY: `current` is a valid block; `tables` is set before FS is
    // loaded with the block's selector and never changes.
    unsafe { (*current()).tables }
}
