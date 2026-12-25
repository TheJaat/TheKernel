//! The multiboot-1 header and `_start` - the kernel's first instructions
//! on i686 (K175, k175-5).
//!
//! A multiboot loader (QEMU's `-kernel`, GRUB) loads the ELF file at its
//! physical addresses (1 MiB on, linker-i686.ld) and jumps to the entry
//! in 32-bit protected mode: paging off, flat 4 GiB segments, interrupts
//! off, eax = the loader's magic (0x2BADB002), ebx = the physical address
//! of its information structure. No stack.
//!
//! The image is linked at 0x8010_0000, where nothing is yet: until paging
//! is on, every address these instructions use is a link address less
//! the window (`- {window}`). They:
//!   1. keep eax and ebx (in ebp and esi), and zero .bss;
//!   2. write the boot tables (kernel64::i686::early): a PAE page
//!      directory of 2 MiB pages over the first GiB, put in the root's
//!      entries 0 (the identity, which this code runs in when paging
//!      comes on) and 2 (the kernel's window, 0x8000_0000);
//!   3. turn on CR4.PAE; EFER.NXE if CPUID says the CPU has NX (k175-2:
//!      without NXE, bit 63 of an entry is reserved, so the kernel's
//!      tables may only write NX when this says yes); CR3; then CR0.PG
//!      and CR0.WP;
//!   4. jump to the link address, take the boot stack, and call
//!      `kernel_main(magic, info)`.
//!
//! The root (PDPT) must be below 4 GiB, 32-byte aligned (CR3 holds 32
//! bits in PAE mode): it is in .bss, page-aligned, at 1 MiB and a bit.

use core::arch::global_asm;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use kernel64::i686::{early, multiboot, KERNEL_WINDOW};

const STACK_SIZE: usize = 64 * 1024;

/// The boot stack: 64 KiB in .bss, 16-byte aligned (i686's System V ABI
/// as Rust's target uses it: the stack is 16-byte aligned at a call).
#[repr(C, align(16))]
struct Stack([u8; STACK_SIZE]);

#[link_section = ".bss.boot_stack"]
static mut BOOT_STACK: Stack = Stack([0; STACK_SIZE]);

/// The boot tables: the root (4 entries, a page for it alone, as every
/// root the kernel makes) and the one page directory.
#[repr(C, align(4096))]
struct Table([u64; 512]);

#[link_section = ".bss.boot_tables"]
static mut BOOT_ROOT: Table = Table([0; 512]);
#[link_section = ".bss.boot_tables"]
static mut BOOT_DIRECTORY: Table = Table([0; 512]);

/// What the loader left in eax and ebx, and whether NXE was turned on:
/// written by `_start` through their physical addresses, before any
/// Rust runs.
#[no_mangle]
static BOOT_MAGIC: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
static BOOT_INFO: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
static BOOT_NX: AtomicU8 = AtomicU8::new(0);

/// The loader's magic (multiboot::BOOTLOADER_MAGIC from a multiboot one).
pub fn multiboot_magic() -> u32 {
    BOOT_MAGIC.load(Ordering::Relaxed)
}

/// The physical address of the loader's information structure.
pub fn multiboot_info() -> u32 {
    BOOT_INFO.load(Ordering::Relaxed)
}

/// Whether the CPU has NX and `_start` turned EFER.NXE on.
pub fn no_execute() -> bool {
    BOOT_NX.load(Ordering::Relaxed) != 0
}

/// The boot root's physical address, for the kernel's own tables to
/// replace (k175-5b) and for the boot to report.
pub fn boot_root() -> u64 {
    &raw const BOOT_ROOT as u64 - KERNEL_WINDOW
}

global_asm!(
    // The header: in the file's first 8 KiB, 4-byte aligned. Its own
    // section, which linker-i686.ld puts first.
    ".section .text.multiboot, \"a\"",
    ".balign 4",
    ".long {mb_magic}",
    ".long {mb_flags}",
    ".long {mb_checksum}",

    ".section .text.entry, \"ax\"",
    ".global _start",
    "_start:",
    "    cli",
    "    cld",
    "    mov ebp, eax",
    "    mov esi, ebx",
    // 1. .bss zeroed, four bytes at a time (both ends page-aligned).
    "    mov edi, offset __bss_start - {window}",
    "    mov ecx, offset __bss_end - {window}",
    "    sub ecx, edi",
    "    shr ecx, 2",
    "    xor eax, eax",
    "    rep stosd",
    "    mov dword ptr [BOOT_MAGIC - {window}], ebp",
    "    mov dword ptr [BOOT_INFO - {window}], esi",
    // 2. The directory: entry i maps the 2 MiB at i * 2 MiB (the high
    //    word of each entry stays 0, from the zeroing).
    "    mov edi, offset {directory} - {window}",
    "    xor ecx, ecx",
    "2:  mov eax, ecx",
    "    shl eax, {page_shift}",
    "    or eax, {directory_entry}",
    "    mov dword ptr [edi + ecx * 8], eax",
    "    inc ecx",
    "    cmp ecx, {entries}",
    "    jne 2b",
    //    The root: the directory at the identity's slot and the window's.
    "    mov eax, edi",
    "    or eax, {root_entry}",
    "    mov edi, offset {root} - {window}",
    "    mov dword ptr [edi + {identity_slot} * 8], eax",
    "    mov dword ptr [edi + {window_slot} * 8], eax",
    // 3. PAE; NXE if the CPU has NX (CPUID leaf 0x8000_0001 exists and
    //    says so; cpuid writes eax, ebx, ecx and edx, not ebp or esi).
    "    mov eax, cr4",
    "    or eax, {cr4_pae}",
    "    mov cr4, eax",
    "    mov eax, 0x80000000",
    "    cpuid",
    "    cmp eax, 0x80000001",
    "    jb 3f",
    "    mov eax, 0x80000001",
    "    cpuid",
    "    test edx, {cpuid_nx}",
    "    jz 3f",
    "    mov ecx, {efer}",
    "    rdmsr",
    "    or eax, {efer_nxe}",
    "    wrmsr",
    "    mov byte ptr [BOOT_NX - {window}], 1",
    "3:  mov eax, offset {root} - {window}",
    "    mov cr3, eax",
    "    mov eax, cr0",
    "    or eax, {cr0_bits}",
    "    mov cr0, eax",
    // 4. To the link address (an absolute jump: the identity map keeps
    //    the next fetch working until it lands), the boot stack, and
    //    Rust. A zero frame pointer ends any walk of the stack.
    "    mov eax, offset _start_high",
    "    jmp eax",
    "_start_high:",
    "    mov esp, offset {stack} + {size}",
    "    sub esp, 8",
    "    push esi",
    "    push ebp",
    "    xor ebp, ebp",
    "    call {main}",
    "5:  cli",
    "    hlt",
    "    jmp 5b",
    mb_magic = const multiboot::MAGIC,
    mb_flags = const multiboot::FLAGS,
    mb_checksum = const multiboot::CHECKSUM,
    window = const KERNEL_WINDOW,
    directory = sym BOOT_DIRECTORY,
    root = sym BOOT_ROOT,
    page_shift = const early::PAGE.trailing_zeros(),
    directory_entry = const early::DIRECTORY_ENTRY,
    entries = const early::DIRECTORY_ENTRIES,
    root_entry = const early::ROOT_ENTRY,
    identity_slot = const early::ROOT_SLOTS[0],
    window_slot = const early::ROOT_SLOTS[1],
    cr4_pae = const early::CR4_PAE,
    cpuid_nx = const early::CPUID_NX,
    efer = const early::EFER,
    efer_nxe = const early::EFER_NXE,
    cr0_bits = const early::CR0_PG | early::CR0_WP,
    stack = sym BOOT_STACK,
    size = const STACK_SIZE,
    main = sym crate::boot_i686::kernel_main,
);
