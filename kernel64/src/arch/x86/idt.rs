//! The IDT on i686 (K175, k175-5): every vector has an entry, and every
//! exception says what it was and where, then stops - but the
//! breakpoint, which returns (`arch::breakpoint` checks the round trip).
//!
//! The path an exception takes, as on x86_64 with 32-bit words:
//!
//!   CPU          pushes EFLAGS, CS, EIP (and SS, ESP before them when it
//!                came from ring 3; an error code after them for some
//!                vectors), then jumps to the IDT entry
//!   stub         pushes a 0 if the CPU pushed no error code - so every
//!                frame has the same shape - then the vector number
//!   common       `pushad` (the eight general registers), calls Rust
//!   Rust         reads the saved state
//!   common       `popad`, drops the two words, `iretd`
//!
//! Interrupts arrive at vectors 32-255, whose stubs are the same, and go
//! to platform.rs (x86_64's, by path: k175-5b-1) - which may switch to
//! another thread before the `iretd`: the switch is a call, and ebx
//! keeps the frame across it. `int 0x80` (system calls) is k175-5b-2's.
//! A double fault has no stack of its own yet (a task gate, k175-5b-2):
//! one that comes from an overflowed stack resets the machine.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, Ordering};

use super::gdt::KERNEL_CODE;

/// Everything saved on an exception, in memory order (lowest address,
/// last pushed, first): this struct is the stack the stubs build.
#[repr(C)]
#[derive(Debug)]
pub struct InterruptFrame {
    // `pushad`'s, in memory order.
    pub edi: u32,
    pub esi: u32,
    pub ebp: u32,
    /// ESP as `pushad` found it: the stub's, not the interrupted code's.
    pub esp_pushed: u32,
    pub ebx: u32,
    pub edx: u32,
    pub ecx: u32,
    pub eax: u32,
    // The stub's.
    pub vector: u32,
    pub error_code: u32,
    // The CPU's.
    pub eip: u32,
    pub cs: u32,
    pub eflags: u32,
}

const _: () = assert!(size_of::<InterruptFrame>() == 13 * 4);

global_asm!(
    ".macro ISR_NO_ERROR vector",
    "isr32_stub_\\vector:",
    "    push 0",
    "    push \\vector",
    "    jmp isr32_common",
    ".endm",
    ".macro ISR_ERROR vector",
    "isr32_stub_\\vector:",
    "    push \\vector",
    "    jmp isr32_common",
    ".endm",
    "",
    ".section .text",
    "ISR_NO_ERROR 0",  // #DE divide error
    "ISR_NO_ERROR 1",  // #DB debug
    "ISR_NO_ERROR 2",  //     non-maskable interrupt
    "ISR_NO_ERROR 3",  // #BP breakpoint
    "ISR_NO_ERROR 4",  // #OF overflow
    "ISR_NO_ERROR 5",  // #BR bound range exceeded
    "ISR_NO_ERROR 6",  // #UD invalid opcode
    "ISR_NO_ERROR 7",  // #NM device not available
    "ISR_ERROR    8",  // #DF double fault (error code always 0)
    "ISR_NO_ERROR 9",  //     coprocessor segment overrun (legacy)
    "ISR_ERROR    10", // #TS invalid TSS
    "ISR_ERROR    11", // #NP segment not present
    "ISR_ERROR    12", // #SS stack-segment fault
    "ISR_ERROR    13", // #GP general protection
    "ISR_ERROR    14", // #PF page fault
    "ISR_NO_ERROR 15", //     reserved
    "ISR_NO_ERROR 16", // #MF x87 floating point
    "ISR_ERROR    17", // #AC alignment check
    "ISR_NO_ERROR 18", // #MC machine check
    "ISR_NO_ERROR 19", // #XM SIMD floating point
    "ISR_NO_ERROR 20", // #VE virtualization
    "ISR_ERROR    21", // #CP control protection
    "ISR_NO_ERROR 22",
    "ISR_NO_ERROR 23",
    "ISR_NO_ERROR 24",
    "ISR_NO_ERROR 25",
    "ISR_NO_ERROR 26",
    "ISR_NO_ERROR 27",
    "ISR_NO_ERROR 28",
    "ISR_ERROR    29",
    "ISR_ERROR    30",
    "ISR_NO_ERROR 31",
    "",
    // Vectors 32-255: none pushes an error code. Each stub padded to
    // 16 bytes: stub n at isr32_irq_stubs + 16 * (n - 32).
    ".balign 16",
    "isr32_irq_stubs:",
    ".set isr32_vector, 32",
    ".rept 224",
    "    .balign 16",
    "    push 0",
    "    push isr32_vector",
    "    jmp isr32_common",
    "    .set isr32_vector, isr32_vector + 1",
    ".endr",
    "",
    // The common path. Rust's i686 code wants the stack 16-byte aligned
    // at a call: ebx (kept by the callee) holds the frame across it.
    "isr32_common:",
    "    pushad",
    "    cld",
    "    mov ebx, esp",
    "    and esp, -16",
    "    sub esp, 12",
    "    push ebx",
    "    call {handler}",
    "    mov esp, ebx",
    "    popad",
    "    add esp, 8",
    "    iretd",
    "",
    // The 32 exception stubs' addresses, for `init`.
    ".section .rodata",
    ".balign 4",
    "isr32_exception_stubs:",
    ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
    "    .long isr32_stub_\\n",
    ".endr",
    handler = sym exception,
);

extern "C" {
    static isr32_exception_stubs: [u32; 32];
    static isr32_irq_stubs: u8;
}

const NAMES: [&str; 32] = [
    "divide error (#DE)",
    "debug (#DB)",
    "non-maskable interrupt",
    "breakpoint (#BP)",
    "overflow (#OF)",
    "bound range exceeded (#BR)",
    "invalid opcode (#UD)",
    "device not available (#NM)",
    "double fault (#DF)",
    "coprocessor segment overrun",
    "invalid TSS (#TS)",
    "segment not present (#NP)",
    "stack-segment fault (#SS)",
    "general protection (#GP)",
    "page fault (#PF)",
    "reserved (15)",
    "x87 floating point (#MF)",
    "alignment check (#AC)",
    "machine check (#MC)",
    "SIMD floating point (#XM)",
    "virtualization (#VE)",
    "control protection (#CP)",
    "reserved (22)",
    "reserved (23)",
    "reserved (24)",
    "reserved (25)",
    "reserved (26)",
    "reserved (27)",
    "hypervisor injection (28)",
    "VMM communication (29)",
    "security (30)",
    "reserved (31)",
];

const BREAKPOINT: u32 = 3;
const PAGE_FAULT: u32 = 14;

static BREAKPOINTS: AtomicU32 = AtomicU32::new(0);

/// How many breakpoints have been taken.
pub fn breakpoints() -> u32 {
    BREAKPOINTS.load(Ordering::Relaxed)
}

/// Every exception and interrupt lands here.
extern "C" fn exception(frame: &mut InterruptFrame) {
    let vector = frame.vector;
    if vector >= 32 {
        super::platform::handle_interrupt(vector as u8);
        return;
    }
    if vector == BREAKPOINT {
        BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        // eip is past the int3: the instruction after it, where the
        // `iretd` resumes.
        kprintln!("[cpu] breakpoint at {:#010x}", frame.eip.wrapping_sub(1));
        return;
    }
    let what = NAMES.get(vector as usize).copied().unwrap_or("an interrupt nothing asked for");
    kprintln!();
    kprintln!("*** EXCEPTION {vector}: {what}, error code {:#x}", frame.error_code);
    kprintln!(
        "    eip {:#010x}  cs {:#06x}  eflags {:#010x}  (ring {})",
        frame.eip,
        frame.cs,
        frame.eflags,
        frame.cs & 3
    );
    if vector == PAGE_FAULT {
        let address: u32;
        // SAFETY: reading CR2 has no side effects.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
        let code = frame.error_code;
        kprintln!(
            "    address {address:#010x}: {}, {}, {}{}",
            if code & 1 != 0 { "a protection violation" } else { "not present" },
            if code & 2 != 0 { "writing" } else { "reading" },
            if code & 4 != 0 { "ring 3" } else { "ring 0" },
            if code & 16 != 0 { ", fetching an instruction" } else { "" }
        );
    }
    kprintln!(
        "    eax {:#010x}  ebx {:#010x}  ecx {:#010x}  edx {:#010x}",
        frame.eax,
        frame.ebx,
        frame.ecx,
        frame.edx
    );
    kprintln!(
        "    esi {:#010x}  edi {:#010x}  ebp {:#010x}  esp {:#010x}",
        frame.esi,
        frame.edi,
        frame.ebp,
        // The interrupted code's ESP, in ring 0: just above the CPU's
        // three words (pushad saw it below the stub's two and those).
        frame.esp_pushed + 5 * 4
    );
    panic!("unhandled {what} at {:#010x} (i686 handles exceptions from k175-5b-2 on)", frame.eip);
}

/// The IDT: 256 eight-byte gates.
struct Table(UnsafeCell<[u64; 256]>);

// SAFETY: written once by `init`, on one CPU, before anything reads it;
// then only the CPU reads it.
unsafe impl Sync for Table {}

static IDT: Table = Table(UnsafeCell::new([0; 256]));

/// A 32-bit interrupt gate (present, ring 0, type 0xE: interrupts off on
/// entry) to `handler` in the kernel's code segment.
const fn gate(handler: u32) -> u64 {
    let handler = handler as u64;
    (handler & 0xFFFF) | (KERNEL_CODE as u64) << 16 | 0x8E00 << 32 | (handler >> 16) << 48
}

const _: () = assert!(gate(0x8012_3456) == 0x8012_8E00_0008_3456);

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u32,
}

/// Fills the IDT and loads it.
///
/// # Safety
/// Once, on the boot CPU, interrupts disabled, after the GDT (`gdt::init`).
pub unsafe fn init() {
    // SAFETY: the caller's promise: nothing reads the table yet.
    let table = unsafe { &mut *IDT.0.get() };
    // SAFETY: the stubs' table and the first stub are static, in .rodata
    // and .text.
    let (exceptions, first) = unsafe { (&*&raw const isr32_exception_stubs, &raw const isr32_irq_stubs as u32) };
    for (vector, entry) in table.iter_mut().enumerate() {
        let handler = match exceptions.get(vector) {
            Some(&stub) => stub,
            None => first + 16 * (vector as u32 - 32),
        };
        *entry = gate(handler);
    }
    let pointer = Pointer { limit: (size_of::<[u64; 256]>() - 1) as u16, base: table.as_ptr() as u32 };
    // SAFETY: a well-formed table that lives for ever.
    unsafe { asm!("lidt [{}]", in(reg) &raw const pointer, options(nostack)) };
}
