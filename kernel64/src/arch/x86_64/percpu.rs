//! What each CPU keeps for itself, and how it finds it.
//!
//! With one CPU, "the running thread's kernel stack" could be a global
//! variable. With several it cannot: each CPU runs a different thread.
//! Every CPU needs a block of memory of its own - and, harder, a way to
//! find it that works from the very first instruction of a system call,
//! when every general register still holds something of the program's.
//!
//! x86-64 has a register for exactly this: **GS**. In 64-bit mode a
//! segment register no longer describes a segment, but FS and GS still
//! have a *base address*, and `gs:[8]` means "the memory at that base,
//! plus 8". Point each CPU's GS base at its own block, and the same
//! instruction reads a different CPU's data on each CPU.
//!
//! The catch: GS is also the program's to use. So there are two bases,
//! in two model-specific registers, and an instruction that exchanges
//! them:
//!
//!   GS_BASE          the one `gs:` uses now
//!   KERNEL_GS_BASE   the other one, waiting
//!   swapgs           exchange them (ring 0 only)
//!
//! The rule the kernel keeps: **in ring 0, GS_BASE is this CPU's block;
//! in ring 3, it is the program's.** Every way into the kernel from a
//! program does `swapgs` first, every way out does it last:
//!
//!   system call     syscall.rs: first and last instruction
//!   interrupt or    idt.rs: only if the saved CS says ring 3 - an
//!   exception         interrupt that arrived in the kernel found the
//!                     kernel's GS already there, and swapping again
//!                     would hand the kernel the program's
//!   first entry     syscall.rs, `enter_user`
//!
//! Nothing is saved per thread: a thread in the kernel uses the GS of
//! whichever CPU it is on, which is what "per CPU" means.

use core::arch::asm;

use super::gdt::CpuTables;
use super::mmu::write_msr;

const GS_BASE: u32 = 0xC000_0101;
const KERNEL_GS_BASE: u32 = 0xC000_0102;
const FS_BASE: u32 = 0xC000_0100;

/// One CPU's block. `repr(C)`: the assembly in syscall.rs reads the
/// first fields by their offsets, so the order is the layout. A page of
/// its own (K94): with separate tables for user mode, this page is one of
/// the few of the kernel's a program's tables still map, and nothing else
/// may share it; the rest of the page is the stack an interrupt from user
/// mode arrives on.
#[repr(C, align(4096))]
pub struct PerCpu {
    /// Where this block is - so that `gs:[0]` gives a pointer Rust can
    /// use. (Reading the GS base itself needs a slow MSR read.)
    this: *mut PerCpu,
    /// The stack `syscall` switches to: the running thread's.
    kernel_rsp: u64,
    /// Where the system call entry parks the program's stack pointer
    /// for the two instructions before it is on the kernel stack.
    user_rsp: u64,
    /// The kernel's number for this CPU; 0 is the boot CPU.
    pub index: usize,
    /// This CPU's GDT and TSS.
    pub(super) tables: *mut CpuTables,
    /// With separate tables for user mode (K94, split.rs): CR3's value
    /// for the kernel and for the program, loaded on the way in and out.
    pub(super) kernel_cr3: u64,
    pub(super) user_cr3: u64,
    /// Where the way out parks a register of the program's.
    scratch: u64,
    /// 1 if this CPU runs programs with separate tables (K94).
    pub(super) split: u64,
    /// 1 if what the TLB holds under the program's user-mode tag may be
    /// stale: the way out loads CR3 so that it is forgotten.
    pub(super) user_flush: u64,
    /// What the program's GS base (in KERNEL_GS_BASE while in ring 0)
    /// holds, as the switch last read or wrote it - kept only with
    /// FSGSBASE on (context.rs, `load_user_gs`, K252): a switch to a
    /// thread whose base is already there writes nothing.
    pub(super) user_gs: u64,
    _pad: u64,
    /// The rest of the page: the stack an interrupt from user mode
    /// arrives on, with separate tables (K94).
    entry_stack: [u8; ENTRY_STACK],
}

const ENTRY_STACK: usize = 4096 - 96;
const _: () = assert!(size_of::<PerCpu>() == 4096);

/// Offsets for the assembly, checked against the struct.
pub const KERNEL_RSP: usize = 8;
pub const USER_RSP: usize = 16;
pub const KERNEL_CR3: usize = 40;
pub const USER_CR3: usize = 48;
pub const SCRATCH: usize = 56;
pub const SPLIT: usize = 64;
pub const USER_FLUSH: usize = 72;
/// The top of the entry stack, from the block's start.
pub const ENTRY_STACK_TOP: usize = 4096;
const _: () = assert!(core::mem::offset_of!(PerCpu, kernel_cr3) == KERNEL_CR3);
const _: () = assert!(core::mem::offset_of!(PerCpu, user_cr3) == USER_CR3);
const _: () = assert!(core::mem::offset_of!(PerCpu, scratch) == SCRATCH);
const _: () = assert!(core::mem::offset_of!(PerCpu, split) == SPLIT);
const _: () = assert!(core::mem::offset_of!(PerCpu, user_flush) == USER_FLUSH);
const _: () = assert!(core::mem::offset_of!(PerCpu, kernel_rsp) == KERNEL_RSP);
const _: () = assert!(core::mem::offset_of!(PerCpu, user_rsp) == USER_RSP);
const _: () = assert!(core::mem::offset_of!(PerCpu, this) == 0);

impl PerCpu {
    pub const fn new(index: usize) -> PerCpu {
        PerCpu {
            this: core::ptr::null_mut(),
            kernel_rsp: 0,
            user_rsp: 0,
            index,
            tables: core::ptr::null_mut(),
            kernel_cr3: 0,
            user_cr3: 0,
            scratch: 0,
            split: 0,
            user_flush: 0,
            user_gs: 0,
            _pad: 0,
            entry_stack: [0; ENTRY_STACK],
        }
    }
}

/// The boot CPU's: a static, because it is needed before the heap.
static mut BOOT: PerCpu = PerCpu::new(0);

pub fn boot() -> *mut PerCpu {
    &raw mut BOOT
}

/// Makes `block` the block of the CPU this runs on.
///
/// # Safety
/// In ring 0, interrupts off, after this CPU's GDT is loaded (loading
/// a segment into GS resets its base); `block` valid for as long as the
/// CPU runs, and no other CPU's.
pub unsafe fn install(block: *mut PerCpu, tables: *mut CpuTables) {
    (*block).this = block;
    (*block).tables = tables;
    write_msr(GS_BASE, block as u64);
    // What a program finds in GS and FS the first time: nothing - and
    // what the switch's record of its GS says (`user_gs`), also
    // for a CPU started again after it was switched off (K256), whose
    // MSRs the restart reset.
    write_msr(KERNEL_GS_BASE, 0);
    write_msr(FS_BASE, 0);
    (*block).user_gs = 0;
    // Last: the block as the paranoid entries find it, from the GDT and
    // not from GS (idt.rs, `debug_entry`; K252) - once GS_BASE is it.
    super::gdt::set_block(tables, block as u64);
}

/// The switch's record of the program's GS base on the CPU this runs on
/// (`user_gs`).
///
/// # Safety
/// Interrupts off: this CPU's block.
pub unsafe fn user_gs() -> *mut u64 {
    &raw mut (*current()).user_gs
}

/// The block of the CPU this runs on.
///
/// The pointer is this CPU's; a thread that could be moved to another
/// CPU between getting it and using it would be using the wrong one. So
/// far threads run on one CPU only. Callers keep interrupts off anyway.
pub fn current() -> *mut PerCpu {
    let block: *mut PerCpu;
    // SAFETY: in ring 0 GS_BASE is this CPU's block (the rule above),
    // whose first field is its own address.
    unsafe { asm!("mov {}, gs:[0]", out(reg) block, options(nostack, preserves_flags, readonly)) };
    block
}

/// The kernel's number for the CPU this runs on.
pub fn index() -> usize {
    // SAFETY: `current` is a valid block, and `index` never changes.
    unsafe { (*current()).index }
}

/// Sets the stack the next `syscall` on this CPU switches to.
pub(super) fn set_kernel_rsp(top: u64) {
    // SAFETY: written with interrupts off on a thread switch, read only
    // by syscall_entry on this same CPU.
    unsafe { (*current()).kernel_rsp = top };
}
