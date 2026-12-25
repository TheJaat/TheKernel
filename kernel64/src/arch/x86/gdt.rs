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
//!     after it, which the kernel's TSS has none of yet (offset past the
//!     limit: every port refused to ring 3);
//!   - the thread pointer: a segment whose base is the thread's TLS
//!     block, loaded into GS (k175-5b-2, the slot is reserved here).
//!
//! One CPU in this slice, so one table; per-CPU tables, as x86_64's, come
//! with the other CPUs (k175-5b-2).

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;

/// Selectors - each descriptor's byte offset, with the requested
/// privilege level in the low two bits. The same order as x86_64's.
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS: u16 = 0x28;
/// The thread pointer's segment (k175-5b-2): its base is written at each
/// switch, and programs load it into GS.
pub const USER_TLS: u16 = 0x30 | 3;

const ENTRIES: usize = 7;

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

struct Tables {
    gdt: [u64; ENTRIES],
    tss: TaskStateSegment,
}

/// The tables, written once by `init` and then by the CPU (the TSS's
/// busy bit) and `set_kernel_stack` - on one CPU, with interrupts off.
struct Shared(UnsafeCell<Tables>);

// SAFETY: one CPU in this slice; every writer runs with interrupts off
// (the callers' promises), so no two touch the tables at once.
unsafe impl Sync for Shared {}

static TABLES: Shared = Shared(UnsafeCell::new(Tables {
    gdt: [0; ENTRIES],
    tss: TaskStateSegment { link: 0, esp0: 0, ss0: 0, unused: [0; 22], trap: 0, io_bitmap: 0 },
}));

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u32,
}

/// Loads the GDT, reloads every segment register from it, and loads the
/// TSS.
///
/// # Safety
/// Once, on the boot CPU, interrupts disabled.
pub unsafe fn init() {
    // SAFETY: the caller's promise: nothing else uses the tables yet.
    let tables = unsafe { &mut *TABLES.0.get() };
    let tss_base = &raw const tables.tss as u32;
    tables.tss.ss0 = u32::from(KERNEL_DATA);
    // No bitmap: its offset past the TSS's limit.
    tables.tss.io_bitmap = size_of::<TaskStateSegment>() as u16;
    tables.gdt = [
        0,
        flat(KERNEL_CODE_ACCESS),
        flat(KERNEL_DATA_ACCESS),
        flat(USER_DATA_ACCESS),
        flat(USER_CODE_ACCESS),
        descriptor(tss_base, size_of::<TaskStateSegment>() as u32 - 1, TSS_ACCESS, 0),
        // The thread pointer's: not present until k175-5b-2 writes it.
        0,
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
            "mov fs, {data:x}",
            "mov gs, {data:x}",
            "ltr {tss:x}",
            pointer = in(reg) &raw const pointer,
            code = const KERNEL_CODE as u32,
            scratch = out(reg) _,
            data = in(reg) u32::from(KERNEL_DATA),
            tss = in(reg) u32::from(TSS),
        );
    }
}

/// The stack an interrupt from ring 3 lands on: the running thread's
/// kernel stack top.
pub fn set_kernel_stack(top: u64) {
    let top = u32::try_from(top).expect("a kernel stack above 4 GiB");
    // SAFETY: one aligned word of the TSS, which the CPU reads only when
    // an interrupt comes from ring 3 - not while the kernel writes it.
    unsafe { (&raw mut (*TABLES.0.get()).tss.esp0).write_volatile(top) };
}

/// Which I/O ports a program may use (K75): no TSS bitmap yet (k175-5b-2),
/// so none.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// The descriptors, checked at compile time against the SDM's encodings
/// (the values every flat-model kernel writes).
const _: () = {
    assert!(flat(KERNEL_CODE_ACCESS) == 0x00CF_9A00_0000_FFFF);
    assert!(flat(KERNEL_DATA_ACCESS) == 0x00CF_9200_0000_FFFF);
    assert!(flat(USER_CODE_ACCESS) == 0x00CF_FA00_0000_FFFF);
    assert!(flat(USER_DATA_ACCESS) == 0x00CF_F200_0000_FFFF);
    assert!(descriptor(0x8012_3456, 103, TSS_ACCESS, 0) == 0x8000_8912_3456_0067);
};
