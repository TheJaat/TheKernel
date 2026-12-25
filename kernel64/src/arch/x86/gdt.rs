//! The GDT and TSS on i686 (K175, k175-5): the kernel's own, replacing
//! whatever the multiboot loader left (the specification says the
//! loader's GDT may be anywhere, even gone).
//!
//! In 32-bit mode segments still have bases and limits; the kernel's are
//! flat (base 0, limit 4 GiB), as everywhere since paging does the work.
//! What the table is for:
//!   - privilege: CS says ring 0 or ring 3, and SS must agree;
//!   - the TSS: the stack (SS0:ESP0) the CPU switches to when an
//!     interrupt comes from ring 3 - the thread's kernel stack, set at
//!     each switch (`set_kernel_stack`) - and the I/O permission bitmap
//!     after it (k175-5b-2): the running process's ports, as x86_64's
//!     (`set_io_bitmap`), every other port refused to ring 3;
//!   - the thread pointer (k175-5b-2, k175-6b's contract): a ring-3 data
//!     segment whose base is the running thread's pointer and whose limit
//!     is 4 GiB (so variant II's negative offsets wrap to base - N),
//!     always present, at the same index on every CPU (`USER_TLS`);
//!     rewritten and GS loaded from it at every switch to a program
//!     thread (`set_thread_pointer`);
//!   - a double fault's own task (`DOUBLE_FAULT_TSS`): the IDT's vector 8
//!     is a task gate, so a double fault from a stack that ran out runs
//!     on a stack of its own and says so, rather than resetting the
//!     machine;
//!   - the CPU's own block (k175-7, `KERNEL_PERCPU`): a ring-0 data
//!     segment whose base is the CPU's `PerCpu`, which FS holds in the
//!     kernel (percpu.rs says why FS).
//!
//! One set of tables per CPU (k175-7), as x86_64's: the boot CPU's
//! static, each other CPU's made for it (`new_tables`) - its own TSS
//! (its threads' kernel stacks, its running process's ports), its own
//! thread pointer's descriptor, its own double fault task and stack,
//! and its own block's base. The selectors are the same everywhere; a
//! CPU finds its tables through its block (`percpu::tables`).

use core::arch::asm;
use core::mem::size_of;

/// Selectors - each descriptor's byte offset, with the requested
/// privilege level in the low two bits. The same order as x86_64's.
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS: u16 = 0x28;
/// The thread pointer's segment (k175-5b-2): its base is written at each
/// switch, and GS holds it whenever a program runs.
pub const USER_TLS: u16 = 0x30 | 3;
/// The double fault's task (k175-5b-2): the IDT's task gate names it.
pub const DOUBLE_FAULT_TSS: u16 = 0x38;
/// This CPU's block (k175-7): its base is the CPU's `PerCpu`; FS holds
/// it in the kernel.
pub const KERNEL_PERCPU: u16 = 0x40;

const ENTRIES: usize = 9;

/// The thread pointer's descriptor for `base`: ring 3 data, writable,
/// present, 32-bit, limit 0xFFFFF in 4 KiB units (k175-6b's contract).
pub const fn thread_pointer_descriptor(base: u32) -> u64 {
    descriptor(base, 0xF_FFFF, USER_DATA_ACCESS, 0xC)
}

/// A flat descriptor: base 0, limit 0xFFFFF in 4 KiB units (4 GiB),
/// 32-bit (D/B), the access byte given.
const fn flat(access: u64) -> u64 {
    0xFFFF | 0xF << 48 | access << 40 | 0xC << 52
}

/// Access bytes: present, ring, code/data, executable or writable.
const KERNEL_CODE_ACCESS: u64 = 0x9A;
const KERNEL_DATA_ACCESS: u64 = 0x92;
const USER_CODE_ACCESS: u64 = 0xFA;
const USER_DATA_ACCESS: u64 = 0xF2;
/// An available 32-bit TSS, ring 0.
const TSS_ACCESS: u64 = 0x89;

/// A system or data descriptor for `base` and a byte-granular `limit`.
const fn descriptor(base: u32, limit: u32, access: u64, flags: u64) -> u64 {
    let (base, limit) = (base as u64, limit as u64);
    (limit & 0xFFFF) | (base & 0xFF_FFFF) << 16 | access << 40 | ((limit >> 16) & 0xF) << 48 | flags << 52 | (base >> 24) << 56
}

/// The 32-bit TSS (the Intel SDM, volume 3, 8.2.1): 104 bytes, of which
/// the kernel uses SS0 and ESP0 and the bitmap's offset.
#[repr(C)]
struct TaskStateSegment {
    link: u32,
    esp0: u32,
    ss0: u32,
    unused: [u32; 22],
    trap: u16,
    io_bitmap: u16,
}

const _: () = assert!(size_of::<TaskStateSegment>() == 104);
// The bitmap must follow the TSS at once: its offset is the TSS's size.
const _: () = assert!(core::mem::offset_of!(Tables, io_bitmap) == core::mem::offset_of!(Tables, tss) + size_of::<TaskStateSegment>());
const _: () = assert!(core::mem::offset_of!(Tables, terminator) == core::mem::offset_of!(Tables, io_bitmap) + kernel64::ioports::BYTES);

/// The fields of a 32-bit TSS a task switch loads, for the double
/// fault's task: the whole 104 bytes, named (SDM vol. 3, figure 8-2).
#[repr(C)]
struct TaskState {
    link: u32,
    esp0: u32,
    ss0: u32,
    esp1: u32,
    ss1: u32,
    esp2: u32,
    ss2: u32,
    cr3: u32,
    eip: u32,
    eflags: u32,
    eax: u32,
    ecx: u32,
    edx: u32,
    ebx: u32,
    esp: u32,
    ebp: u32,
    esi: u32,
    edi: u32,
    es: u32,
    cs: u32,
    ss: u32,
    ds: u32,
    fs: u32,
    gs: u32,
    ldt: u32,
    trap: u16,
    io_bitmap: u16,
}

const _: () = assert!(size_of::<TaskState>() == 104);

/// The double fault task's stack.
const DOUBLE_FAULT_STACK: usize = 16 * 1024;

#[repr(C, align(16))]
struct FaultStack([u8; DOUBLE_FAULT_STACK]);

/// The boot CPU's double fault stack (the others' are guarded kernel
/// stacks, smp.rs).
static mut DOUBLE_FAULT_STACK_AREA: FaultStack = FaultStack([0; DOUBLE_FAULT_STACK]);

/// One CPU's tables.
#[repr(C)]
pub struct Tables {
    gdt: [u64; ENTRIES],
    tss: TaskStateSegment,
    /// The I/O permission bitmap, right after the TSS (its offset 104):
    /// a bit set refuses its port. The CPU reads it two bytes at a time,
    /// so a byte of all ones ends it.
    io_bitmap: [u8; kernel64::ioports::BYTES],
    terminator: u8,
    /// How much of the bitmap the last process's ports took (the rest is
    /// all ones already).
    loaded: usize,
    double_fault: TaskState,
}

impl Tables {
    const fn new() -> Tables {
        Tables {
            gdt: [0; ENTRIES],
            tss: TaskStateSegment { link: 0, esp0: 0, ss0: 0, unused: [0; 22], trap: 0, io_bitmap: 0 },
            io_bitmap: [0xFF; kernel64::ioports::BYTES],
            terminator: 0xFF,
            loaded: 0,
            double_fault: TaskState {
                link: 0, esp0: 0, ss0: 0, esp1: 0, ss1: 0, esp2: 0, ss2: 0, cr3: 0, eip: 0, eflags: 0, eax: 0, ecx: 0, edx: 0, ebx: 0,
                esp: 0, ebp: 0, esi: 0, edi: 0, es: 0, cs: 0, ss: 0, ds: 0, fs: 0, gs: 0, ldt: 0, trap: 0, io_bitmap: 0,
            },
        }
    }
}

/// The boot CPU's tables, written by `load` and then by the CPU (the
/// TSS's busy bit) and this file's setters - each CPU only ever writes
/// its own tables, with interrupts off.
static mut BOOT_TABLES: Tables = Tables::new();

/// A new CPU's tables, for `load` on it (smp.rs). Never freed: the CPU
/// keeps them for as long as the machine is on.
pub fn new_tables() -> *mut Tables {
    alloc::boxed::Box::into_raw(alloc::boxed::Box::new(Tables::new()))
}

/// The tables of the CPU this runs on (percpu.rs's block names them).
fn here() -> *mut Tables {
    super::percpu::tables()
}

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u32,
}

/// The boot CPU's tables and block, loaded.
///
/// # Safety
/// Once, on the boot CPU, interrupts disabled.
pub unsafe fn init() {
    let stack_top = (&raw const DOUBLE_FAULT_STACK_AREA as u32) + DOUBLE_FAULT_STACK as u32;
    // SAFETY: the caller's promise; the boot CPU's own static tables and
    // block.
    unsafe { load(&raw mut BOOT_TABLES, super::percpu::boot(), stack_top) };
}

/// Fills `tables` for the CPU this runs on, with `block` its own and
/// `double_fault_stack` the top of its double fault task's stack; loads
/// the GDT, reloads every segment register from it (FS with the block's
/// selector), and loads the TSS. The double fault task's CR3 is the one
/// loaded now.
///
/// # Safety
/// Once per CPU, on that CPU, interrupts disabled; `tables` and `block`
/// its alone and kept for good.
pub unsafe fn load(tables: *mut Tables, block: *mut super::percpu::PerCpu, double_fault_stack: u32) {
    // SAFETY: the caller's promise: nothing else uses the tables yet.
    unsafe { super::percpu::prepare(block, tables) };
    let tables = unsafe { &mut *tables };
    let tss_base = &raw const tables.tss as u32;
    tables.tss.ss0 = u32::from(KERNEL_DATA);
    // The bitmap right after the TSS, the descriptor's limit past its
    // terminator: a port the bitmap does not allow is refused.
    tables.tss.io_bitmap = size_of::<TaskStateSegment>() as u16;
    let tss_limit = (&raw const tables.terminator as u32) - tss_base;
    // The double fault's task: the kernel's segments, its own stack, the
    // handler (idt.rs), interrupts off; CR3 the tables loaded now, and
    // the kernel's own once mm.rs loads them (`set_double_fault_root`).
    let df = &mut tables.double_fault;
    let cr3: u32;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    df.cr3 = cr3;
    df.eip = super::idt::double_fault_task() as u32;
    df.eflags = 0x2;
    df.esp = double_fault_stack;
    df.cs = u32::from(KERNEL_CODE);
    (df.ss, df.ds, df.es, df.gs) = (u32::from(KERNEL_DATA), u32::from(KERNEL_DATA), u32::from(KERNEL_DATA), u32::from(KERNEL_DATA));
    // The double fault's handler is the kernel's code: FS the block's.
    df.fs = u32::from(KERNEL_PERCPU);
    df.io_bitmap = size_of::<TaskState>() as u16;
    let df_base = &raw const tables.double_fault as u32;
    tables.gdt = [
        0,
        flat(KERNEL_CODE_ACCESS),
        flat(KERNEL_DATA_ACCESS),
        flat(USER_DATA_ACCESS),
        flat(USER_CODE_ACCESS),
        descriptor(tss_base, tss_limit, TSS_ACCESS, 0),
        // The thread pointer's: base 0 until a thread sets one.
        thread_pointer_descriptor(0),
        descriptor(df_base, size_of::<TaskState>() as u32 - 1, TSS_ACCESS, 0),
        percpu_descriptor(block as u32),
    ];
    let pointer = Pointer { limit: (size_of::<[u64; ENTRIES]>() - 1) as u16, base: &raw const tables.gdt as u32 };
    // SAFETY: the table is static and well-formed; the far return
    // reloads CS from it, the moves the data segments; then the TSS.
    unsafe {
        asm!(
            "lgdt [{pointer}]",
            "push {code}",
            "lea {scratch}, [2f]",
            "push {scratch}",
            "retf",
            "2:",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            "mov ss, {data:x}",
            "mov fs, {percpu:x}",
            "mov gs, {data:x}",
            "ltr {tss:x}",
            pointer = in(reg) &raw const pointer,
            code = const KERNEL_CODE as u32,
            scratch = out(reg) _,
            data = in(reg) u32::from(KERNEL_DATA),
            percpu = in(reg) u32::from(KERNEL_PERCPU),
            tss = in(reg) u32::from(TSS),
        );
    }
}

/// The CPU's block's descriptor: ring-0 data, writable, present, its
/// base the block, its limit the block's size (a byte too far is a
/// #GP, not someone else's memory).
const fn percpu_descriptor(base: u32) -> u64 {
    descriptor(base, size_of::<super::percpu::PerCpu>() as u32 - 1, KERNEL_DATA_ACCESS, 0x4)
}

/// The stack an interrupt from ring 3 lands on: the running thread's
/// kernel stack top.
pub fn set_kernel_stack(top: u64) {
    let top = u32::try_from(top).expect("a kernel stack above 4 GiB");
    // SAFETY: one aligned word of this CPU's TSS, which the CPU reads
    // only when an interrupt comes from ring 3 - not while the kernel
    // writes it.
    unsafe { (&raw mut (*here()).tss.esp0).write_volatile(top) };
}

/// The top `set_kernel_stack` named last: where `enter_user` builds a
/// program's first frame.
pub fn kernel_stack() -> u64 {
    // SAFETY: one aligned word, written only by `set_kernel_stack` on
    // this CPU.
    u64::from(unsafe { (&raw const (*here()).tss.esp0).read_volatile() })
}

/// The running thread's pointer as GS's base (k175-6b's contract): the
/// descriptor rewritten, GS loaded from it - the CPU keeps the base it
/// loaded until GS is loaded again. The kernel itself never uses GS.
///
/// # Safety
/// Interrupts off (this CPU's table, written while nothing else does).
pub unsafe fn set_thread_pointer(base: u32) {
    // SAFETY: the caller's promise; the descriptor is always a present
    // ring-3 data segment, so loading GS from it cannot fault.
    unsafe {
        (&raw mut (*here()).gdt[usize::from(USER_TLS >> 3)]).write_volatile(thread_pointer_descriptor(base));
        asm!("mov gs, {0:x}", in(reg) u32::from(USER_TLS), options(nostack, preserves_flags));
    }
}

/// GS's base as the CPU has it now, through the descriptor it was loaded
/// from: what the self-test compares.
pub fn thread_pointer_base() -> u32 {
    // SAFETY: an aligned read of the table's own entry.
    let entry = unsafe { (&raw const (*here()).gdt[usize::from(USER_TLS >> 3)]).read_volatile() };
    ((entry >> 16) & 0xFF_FFFF | (entry >> 56) << 24) as u32
}

/// Where the task the double fault interrupted was: its eip and esp, as
/// the task switch wrote them into the kernel's TSS (offsets 0x20 and
/// 0x38).
pub fn interrupted_task() -> (u32, u32) {
    // SAFETY: aligned words of the TSS; the CPU wrote them at the switch
    // into the double fault's task, and this CPU now runs that task.
    unsafe {
        let words = &raw const (*here()).tss.unused;
        ((*words)[(0x20 - 12) / 4], (*words)[(0x38 - 12) / 4])
    }
}

/// The double fault task's CR3: the kernel's own tables, once loaded
/// (mmu.rs), so that the task maps the heap and the stacks too. The
/// boot CPU's; the others load their tables with the kernel's in CR3.
pub fn set_double_fault_root(root: u32) {
    // SAFETY: one aligned word of this CPU's task's TSS, read by the CPU
    // only at a double fault.
    unsafe { (&raw mut (*here()).double_fault.cr3).write_volatile(root) };
}

/// Which I/O ports the running program may use (K75): its bitmap into
/// the TSS's, the rest of what the last one had set back to all ones -
/// as x86_64's.
pub fn set_io_bitmap(map: &kernel64::ioports::PortBitmap) {
    let bytes = map.bytes();
    // SAFETY: written only with interrupts off, on this CPU (its own
    // table); the CPU reads the bitmap only at an `in` or `out` in ring 3.
    unsafe {
        let tables = &mut *here();
        let loaded = tables.loaded;
        tables.io_bitmap[..bytes.len()].copy_from_slice(bytes);
        if loaded > bytes.len() {
            tables.io_bitmap[bytes.len()..loaded].fill(0xFF);
        }
        tables.loaded = bytes.len();
    }
}

/// The descriptors, checked at compile time against the SDM's encodings
/// (the values every flat-model kernel writes).
const _: () = {
    assert!(flat(KERNEL_CODE_ACCESS) == 0x00CF_9A00_0000_FFFF);
    assert!(flat(KERNEL_DATA_ACCESS) == 0x00CF_9200_0000_FFFF);
    assert!(flat(USER_CODE_ACCESS) == 0x00CF_FA00_0000_FFFF);
    assert!(flat(USER_DATA_ACCESS) == 0x00CF_F200_0000_FFFF);
    assert!(descriptor(0x8012_3456, 103, TSS_ACCESS, 0) == 0x8000_8912_3456_0067);
    // The thread pointer's: the flat user data descriptor with a base.
    assert!(thread_pointer_descriptor(0) == flat(USER_DATA_ACCESS));
    assert!(thread_pointer_descriptor(0x1234_5678) == 0x12CF_F234_5678_FFFF);
    // The block's: ring-0 data, 32-bit, byte-granular, 12 bytes.
    assert!(percpu_descriptor(0x8012_3456) == 0x8040_9212_3456_000B);
};
