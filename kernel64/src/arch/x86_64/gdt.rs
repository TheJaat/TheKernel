//! The GDT and TSS: the kernel's own, replacing the bootloader's.
//!
//! In 64-bit mode segmentation is almost gone - bases and limits are
//! ignored - but two things still depend on these tables:
//!
//!   - privilege: CS says whether the CPU runs kernel (ring 0) or user
//!     (ring 3) code, and SS must agree with it
//!   - the TSS: not a "task" any more, just a table of stack pointers the
//!     CPU switches to when an interrupt arrives. Its IST entries are what
//!     make a double fault survivable. Behind it sits the I/O permission
//!     bitmap: which ports ring 3 may use (kernel64::ioports).
//!
//! Every CPU has its own of both. The TSS has to be separate: it holds
//! the stacks *this* CPU switches to, and two CPUs taking an interrupt
//! at the same moment onto one stack would each overwrite what the
//! other had just saved. And the GDT is where a CPU finds its TSS - one
//! slot, one address - so a GDT can describe only one of them.
//!
//! (Nothing stops two CPUs loading the same pair. The CPU marks a TSS
//! "busy" when it is loaded and refuses a busy one, but `load` below
//! writes the descriptor afresh each time, which clears the mark. I
//! gave two CPUs the same tables to see the refusal, and both started;
//! the damage would have come later, at the first interrupt they took
//! together.)

use core::arch::asm;
use core::mem::size_of;

use alloc::boxed::Box;

use kernel64::ioports::{self, PortBitmap};

/// Selectors - the byte offset of each descriptor in the GDT, plus the
/// requested privilege level in the low two bits.
///
/// The order is not arbitrary. `syscall`/`sysret`, which user mode will
/// use later, derive the user selectors from one base: user data must be
/// immediately followed by user code. Laying it out now saves reshuffling
/// the table later.
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS: u16 = 0x28;

/// IST slot used by the double-fault handler (1-based, as the IDT wants).
pub const DOUBLE_FAULT_IST: u8 = 1;
/// IST slot of the debug exception (#DB, K262): the lower part of the
/// same stack (`DEBUG_STACK_BELOW` under its top), so that the double
/// fault and the NMI keep the upper part as before. A #DB from user mode
/// moves to the thread's own stack at once (idt.rs); one in the kernel
/// - a program's watched address touched by the kernel, or one held
/// back by `mov ss` until after a `syscall` - is handled here, on a
/// stack that is the kernel's whatever RSP was.
pub const DEBUG_IST: u8 = 2;
pub const DEBUG_STACK_BELOW: u64 = 16 * 1024;
/// IST slot of the machine check (#MC, K252): the part of the same stack
/// under #DB's (`MACHINE_CHECK_STACK_BELOW` under its top). Like the NMI
/// it is held back by nothing, so it may come just after a `syscall`,
/// with RSP still the program's; it has a stack of its own, not the
/// NMI's, since it may come in an NMI's handler.
pub const MACHINE_CHECK_IST: u8 = 3;
pub const MACHINE_CHECK_STACK_BELOW: u64 = 2 * DEBUG_STACK_BELOW;

// Descriptor bits. In 64-bit mode the only ones that matter for code and
// data are: present, privilege level, code/data, and L (64-bit code).
const PRESENT: u64 = 1 << 47;
const USER: u64 = 3 << 45; // DPL = 3
const CODE_OR_DATA: u64 = 1 << 44; // "S": not a system descriptor
const EXECUTABLE: u64 = 1 << 43;
const WRITABLE: u64 = 1 << 41; // for data; readable, for code
const LONG_MODE: u64 = 1 << 53; // L: 64-bit code

const fn code(user: bool) -> u64 {
    PRESENT | CODE_OR_DATA | EXECUTABLE | WRITABLE | LONG_MODE | if user { USER } else { 0 }
}

const fn data(user: bool) -> u64 {
    PRESENT | CODE_OR_DATA | WRITABLE | if user { USER } else { 0 }
}

/// The 64-bit TSS. `packed(4)` because the 64-bit fields start at
/// offset 4 - natural alignment would insert padding the CPU does not
/// expect.
#[repr(C, packed(4))]
struct TaskStateSegment {
    reserved0: u32,
    /// Stacks for entering rings 0-2 from a less privileged ring. Slot 0
    /// will hold each thread's kernel stack once user mode exists.
    privilege_stacks: [u64; 3],
    reserved1: u64,
    /// Interrupt Stack Table: an IDT entry may name one of these, and the
    /// CPU then switches to it unconditionally.
    interrupt_stacks: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    /// Offset of the I/O permission bitmap; past the end means "none".
    io_map_base: u16,
}

const _: () = assert!(size_of::<TaskStateSegment>() == 104);

/// The TSS followed by its I/O permission bitmap. The CPU reads the
/// bitmap two bytes at a time, so it must end with a byte of all ones.
#[repr(C)]
struct TssBlock {
    tss: TaskStateSegment,
    io_bitmap: [u8; ioports::BYTES],
    terminator: u8,
}

/// 48 KiB: 16 for the double fault and the NMI, 16 below them for #DB
/// (DEBUG_IST), 16 below those for #MC (MACHINE_CHECK_IST). Each other
/// CPU's is a kernel stack (mm.rs, 60 KiB).
const DOUBLE_FAULT_STACK_SIZE: usize = 48 * 1024;
// Room for both parts, here and on the other CPUs (smp.rs: a kernel
// stack). split.rs maps the whole stack in a program's tables - #DB's
// part with it, which `debug_entry` needs before the kernel's are loaded.
const _: () = assert!(MACHINE_CHECK_STACK_BELOW as usize + DEBUG_STACK_BELOW as usize <= DOUBLE_FAULT_STACK_SIZE);
const _: () = assert!(MACHINE_CHECK_STACK_BELOW + DEBUG_STACK_BELOW <= crate::mm::STACK_BYTES);

/// Pages of its own (K94): a program's tables map it, for a double fault
/// or an NMI that arrives in user mode.
#[repr(C, align(4096))]
struct Stack([u8; DOUBLE_FAULT_STACK_SIZE]);

/// The boot CPU's double-fault stack (for split.rs).
pub fn boot_double_fault_stack() -> core::ops::Range<u64> {
    let start = (&raw const DOUBLE_FAULT_STACK) as u64;
    start..start + DOUBLE_FAULT_STACK_SIZE as u64
}

/// The stack a double fault runs on, on the boot CPU. A double fault
/// often *means* the normal stack is unusable - overflowed, or pointing
/// at nothing - so its handler needs one that is known to be good.
static mut DOUBLE_FAULT_STACK: Stack = Stack([0; DOUBLE_FAULT_STACK_SIZE]);

/// One CPU's descriptor tables. Pages of their own (K94): with separate
/// tables for user mode the CPU reads them while a program's tables are
/// loaded, so those map them - and nothing else on their pages.
#[repr(C, align(4096))]
pub struct CpuTables {
    /// Seven slots: null, four segments, and the TSS, which takes two
    /// because it holds a full 64-bit base address.
    gdt: [u64; 7],
    /// This CPU's block (percpu.rs), or 0 before it is installed: where
    /// the NMI's and #DB's ways in find it (idt.rs, `debug_entry`), from
    /// the GDT's base (`sgdt`) rather than from GS, whose base a program
    /// may set itself with FSGSBASE on (K252). Right after the GDT, at
    /// BLOCK, outside its limit.
    block: u64,
    tss: TssBlock,
    /// How far the bitmap in the TSS has bytes that are not 0xFF.
    loaded: usize,
}

impl CpuTables {
    const fn new() -> CpuTables {
        CpuTables {
            gdt: [
                0,
                code(false), // 0x08 kernel code
                data(false), // 0x10 kernel data
                data(true),  // 0x18 user data
                code(true),  // 0x20 user code
                0,           // 0x28 TSS, low half  - filled in by load()
                0,           // 0x30 TSS, high half
            ],
            block: 0,
            tss: TssBlock {
                tss: TaskStateSegment {
                    reserved0: 0,
                    privilege_stacks: [0; 3],
                    reserved1: 0,
                    interrupt_stacks: [0; 7],
                    reserved2: 0,
                    reserved3: 0,
                    // The bitmap starts right after the TSS proper.
                    io_map_base: size_of::<TaskStateSegment>() as u16,
                },
                io_bitmap: [0xFF; ioports::BYTES],
                terminator: 0xFF,
            },
            loaded: 0,
        }
    }
}

/// Where `block` is from the GDT's base, for the assembly.
pub const BLOCK: usize = 56;
const _: () = assert!(core::mem::offset_of!(CpuTables, block) == BLOCK);

/// Names `block` as the block of the CPU whose tables these are
/// (percpu::install).
///
/// # Safety
/// `tables` valid; `block` that CPU's block, already in its GS_BASE.
pub unsafe fn set_block(tables: *mut CpuTables, block: u64) {
    (&raw mut (*tables).block).write_volatile(block);
}

/// The boot CPU's: a static, because it is needed before there is a
/// heap to put anything in.
static mut BOOT_TABLES: CpuTables = CpuTables::new();

pub fn boot_tables() -> *mut CpuTables {
    &raw mut BOOT_TABLES
}

/// Tables for one more CPU, from the heap, never freed: a CPU that has
/// started stays. Made by the boot CPU and handed over, so that the new
/// CPU's first steps need nothing but what it is given.
pub fn new_tables() -> *mut CpuTables {
    Box::into_raw(Box::new(CpuTables::new()))
}

/// The operand of `lgdt` and `lidt`: a size and an address, packed.
#[repr(C, packed)]
pub struct TablePointer {
    pub limit: u16,
    pub base: u64,
}

/// Builds the TSS descriptor - the one entry whose contents depend on a
/// runtime address, which is why a GDT starts with zeros there.
fn tss_descriptor(base: u64) -> (u64, u64) {
    // The limit covers the bitmap: ports past it are refused.
    let limit = (size_of::<TssBlock>() - 1) as u64;
    let low = (limit & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x9 << 40) // type 9: available 64-bit TSS
        | PRESENT
        | (((limit >> 16) & 0xF) << 48)
        | (((base >> 24) & 0xFF) << 56);
    let high = base >> 32;
    (low, high)
}

/// Installs the boot CPU's GDT and TSS. Must run once, before
/// interrupts are used.
///
/// # Safety
/// Called once, on the boot CPU, with interrupts disabled. It rewrites
/// mutable statics and reloads every segment register.
pub unsafe fn init() {
    // `&raw mut` takes an address without creating a Rust reference -
    // the right tool for statics the CPU itself reads and writes.
    let stack_top = (&raw mut DOUBLE_FAULT_STACK) as u64 + DOUBLE_FAULT_STACK_SIZE as u64;
    load(&raw mut BOOT_TABLES, stack_top);
}

/// Makes `tables` the GDT and TSS of the CPU this runs on, with double
/// faults handled on the stack ending at `double_fault_stack`.
///
/// # Safety
/// Interrupts disabled; `tables` valid for as long as the CPU runs and
/// loaded by no other CPU; the stack mapped, writable, and this CPU's
/// alone.
pub unsafe fn load(tables: *mut CpuTables, double_fault_stack: u64) {
    let tss = &raw mut (*tables).tss;
    (*tss).tss.interrupt_stacks[(DOUBLE_FAULT_IST - 1) as usize] = double_fault_stack;
    (*tss).tss.interrupt_stacks[(DEBUG_IST - 1) as usize] = double_fault_stack - DEBUG_STACK_BELOW;
    (*tss).tss.interrupt_stacks[(MACHINE_CHECK_IST - 1) as usize] = double_fault_stack - MACHINE_CHECK_STACK_BELOW;

    let gdt = &raw mut (*tables).gdt;
    let (low, high) = tss_descriptor(tss as u64);
    (*gdt)[5] = low;
    (*gdt)[6] = high;

    let pointer = TablePointer { limit: (size_of::<[u64; 7]>() - 1) as u16, base: gdt as u64 };

    asm!(
        "lgdt [{pointer}]",
        // CS cannot be loaded with `mov`. A far return pops a new RIP and
        // CS, so push the two and "return" to the very next instruction.
        "push {code}",
        "lea {scratch}, [rip + 2f]",
        "push {scratch}",
        "retfq",
        "2:",
        // The data segment registers take ordinary moves.
        "mov ds, {data:x}",
        "mov es, {data:x}",
        "mov ss, {data:x}",
        "mov fs, {data:x}",
        "mov gs, {data:x}",
        // Load the task register, which is how the CPU finds the TSS.
        "ltr {tss:x}",
        pointer = in(reg) &pointer,
        code = const KERNEL_CODE as u64,
        scratch = out(reg) _,
        data = in(reg) KERNEL_DATA as u64,
        tss = in(reg) TSS as u64,
    );
}

/// Where `tables` are, and how long (for split.rs).
pub fn tables_range(tables: *const CpuTables) -> core::ops::Range<u64> {
    tables as u64..tables as u64 + size_of::<CpuTables>() as u64
}

/// Sets the stack the CPU switches to when an interrupt or exception
/// arrives in user mode (TSS.RSP0) - the running thread's kernel stack,
/// or with separate tables (K94) this CPU's entry stack, for good.
/// User-mode RSP cannot be trusted, so the CPU never pushes onto it.
///
/// In the TSS of the CPU this runs on.
pub fn set_kernel_stack(top: u64) {
    // SAFETY: this CPU's TSS is only written here, by this CPU, with
    // interrupts disabled (on a thread switch); the CPU reads it only
    // when entering ring 0. `packed`: the field may be unaligned, so
    // write it unaligned.
    unsafe {
        let tss = &raw mut (*(*super::percpu::current()).tables).tss;
        core::ptr::addr_of_mut!((*tss).tss.privilege_stacks).cast::<u64>().write_unaligned(top);
    }
}

/// Loads the ports the next thread's process may use: its bytes, and
/// 0xFF over whatever the last process allowed beyond them.
pub fn set_io_bitmap(map: &PortBitmap) {
    let bytes = map.bytes();
    // SAFETY: as for set_kernel_stack - written only with interrupts
    // disabled, on this CPU, in this CPU's TSS; the CPU reads the bitmap
    // only on an `in` or `out` in ring 3.
    unsafe {
        let tables = (*super::percpu::current()).tables;
        let bitmap = &mut (*tables).tss.io_bitmap;
        let loaded = (*tables).loaded;
        bitmap[..bytes.len()].copy_from_slice(bytes);
        if loaded > bytes.len() {
            bitmap[bytes.len()..loaded].fill(0xFF);
        }
        (*tables).loaded = bytes.len();
    }
}
