//! The first instructions, the way into the firmware and back, and the
//! interrupt vectors.
//!
//! # The start
//!
//! QEMU's pseries loads the image at physical 4 MiB and SLOF, its
//! firmware, jumps to the first byte (linker-powerpc64le.ld): real mode
//! (translation off), r5 the firmware's client interface - and in
//! whatever byte order and mode SLOF itself runs, big-endian and 32-bit
//! as often as not. So the first instructions are Linux's FIXUP_ENDIAN:
//! a `tdi` that is harmless either way, then a branch that a big-endian
//! CPU reads as a sequence switching it to little-endian (`rfid` with
//! MSR[LE] flipped). Then 64-bit mode and the kernel's MSR, at the
//! image's linked address - in real mode the CPU ignores an address's
//! top four bits, so 0xC000_0000_0040_0000 is physical 4 MiB - the .bss
//! zeroed, the TOC pointer (r2) and the boot stack, and `kernel_main`.
//!
//! # The firmware
//!
//! The firmware's client interface is big-endian and 32-bit: a call is a
//! block of 32-bit big-endian cells (firmware.rs) whose physical address
//! goes in r3. `of_call` switches the CPU to what the firmware expects -
//! MSR[LE], [SF] and [EE] clear - jumps, and comes back through
//! FIXUP_ENDIAN to the MSR it left, at its linked address again. RTAS -
//! the run-time services, here only to switch the machine off - is the
//! same, in real mode too: `rtas_call` turns translation off for it, and
//! uses no memory of the kernel's while it is off (its stack is the
//! thread's, at an address real mode cannot reach).
//!
//! # The vectors
//!
//! An interrupt goes to a fixed offset: physical 0x300 (a data storage
//! interrupt), 0x500 (external), 0x900 (the decrementer), 0xC00 (`sc`)
//! and so on with translation off, and 0xC000_0000_0000_4000 plus the
//! offset with it on (LPCR[AIL] = 3, which the kernel asks the
//! hypervisor for, H_SET_MODE). Both places get the same 4 KiB block
//! (`vector_block`), position-independent: at each offset a stub of five
//! instructions - the F00s are only 32 bytes apart - which keeps r13 in
//! SPRG1, puts this CPU's area (traps.rs) in r13 from SPRG0, saves r12
//! there, puts the vector's number in r12 and branches to the block's
//! start; there r11 and CTR are saved too, and CTR given the area's
//! handler address (traps.rs's `trap_entry`) - an absolute address,
//! since the block runs at two places.

use core::arch::global_asm;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::ppc64::{msr, vector, VECTOR_BLOCK};

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The vectors a stub is put at: every one the guest's supervisor state
/// can be sent to (the hypervisor's own, 0x980 and 0xE00 to 0xEA0, never
/// reach it).
/// (The block's `.irp` list in the assembly below is this one.)
pub const VECTORS: [u64; 18] = [
    vector::SYSTEM_RESET,
    vector::MACHINE_CHECK,
    vector::DATA_STORAGE,
    vector::DATA_SEGMENT,
    vector::INSTRUCTION_STORAGE,
    vector::INSTRUCTION_SEGMENT,
    vector::EXTERNAL,
    vector::ALIGNMENT,
    vector::PROGRAM,
    vector::FP_UNAVAILABLE,
    vector::DECREMENTER,
    vector::DOORBELL,
    vector::SYSTEM_CALL,
    vector::TRACE,
    vector::PERFORMANCE,
    vector::VMX_UNAVAILABLE,
    vector::VSX_UNAVAILABLE,
    vector::FACILITY_UNAVAILABLE,
];

// FIXUP_ENDIAN, as Linux writes it (arch/powerpc/include/asm/ppc_asm.h):
// on a little-endian CPU `tdi` never traps and the branch skips the
// words; a big-endian CPU reads `tdi` as a branch past itself into the
// words, which are, in its order: mfmsr r11; xori r11,r11,1 (MSR[LE]);
// bcl to get the address; mflr r10; addi r10,r10,20; mtsrr0 r10; mtsrr1
// r11; rfid - so it continues at the instruction after, little-endian.
global_asm!(
    r#"
    .macro FIXUP_ENDIAN
    tdi     0, 0, 0x48
    b       191f
    .long   0xa600607d
    .long   0x01006b69
    .long   0x00004039
    .long   0x6401417d
    .long   0x05009f42
    .long   0xa602487d
    .long   0x14004a39
    .long   0xa6035a7d
    .long   0xa6037b7d
    .long   0x2400004c
191:
    .endm

    // An absolute 64-bit address in register \r.
    .macro LOAD_ADDRESS r, symbol
    lis     \r, \symbol@highest
    ori     \r, \r, \symbol@higher
    rldicr  \r, \r, 32, 31
    oris    \r, \r, \symbol@high
    ori     \r, \r, \symbol@l
    .endm

    .section .text.entry, "ax"
    .global _start
_start:
    FIXUP_ENDIAN
    // 64-bit, the kernel's MSR (translation still off), at the linked
    // address: an rfid does all three at once.
    mr      31, 5
    LOAD_ADDRESS 11, .Lhigh
    mtsrr0  11
    li      12, {boot_msr_low}
    li      11, 1
    rldicr  11, 11, 63, 0           // MSR[SF]
    or      12, 12, 11
    mtsrr1  12
    rfid

.Lhigh:
    // The .bss zeroed (page-aligned at both ends: linker-powerpc64le.ld).
    LOAD_ADDRESS 3, __bss_start
    LOAD_ADDRESS 4, __bss_end
    li      0, 0
1:  cmpld   3, 4
    bge     2f
    std     0, 0(3)
    addi    3, 3, 8
    b       1b
2:  LOAD_ADDRESS 2, .TOC.
    LOAD_ADDRESS 1, boot_stack_top
    stdu    0, -32(1)               // a frame with a zero back chain: the last
    mr      3, 31                   // the client interface's entry
    bl      kernel_main
    nop
3:  b       3b

    .section .text
    // A started CPU's first instruction (k171-3, smp.rs): RTAS's
    // start-cpu leaves it in real mode, big-endian, 64-bit, the kernel's
    // number for it in r3. Little-endian first; then its own PID in
    // PIDR (1 + its number: quadrant 0's process table entry on this
    // CPU, which the boot CPU gave the empty tree) and, at the linked
    // address, the kernel's MSR - translation on through the partition's
    // radix tree - by one rfid; then its stack (smp.rs's START_STACK),
    // the TOC, and secondary_main.
    .global secondary_start
secondary_start:
    FIXUP_ENDIAN
    mr      31, 3
    addi    11, 31, 1
    mtspr   48, 11
    isync
    LOAD_ADDRESS 11, .Lsecondary_high
    mtsrr0  11
    li      12, {kernel_msr_low}
    li      11, 1
    rldicr  11, 11, 63, 0           // MSR[SF]
    or      12, 12, 11
    mtsrr1  12
    rfid
.Lsecondary_high:
    LOAD_ADDRESS 2, .TOC.
    LOAD_ADDRESS 11, {start_stack}
    ld      1, 0(11)
    li      0, 0
    stdu    0, -32(1)               // a frame with a zero back chain: the last
    mr      3, 31
    bl      {secondary_main}
    nop
4:  b       4b

    // i64 of_call(u64 cells /* r3, physical */, u64 entry /* r4 */)
    .global of_call
of_call:
    mflr    0
    std     0, 16(1)
    stdu    1, -160(1)
    std     2, 40(1)
    std     13, 48(1)
    std     31, 64(1)
    std     30, 72(1)
    mfmsr   31
    std     31, 56(1)
    // The firmware's MSR: big-endian, 32-bit, no interrupts.
    li      11, {le}
    ori     11, 11, {ee}
    rldicr  12, 31, 0, 0            // MSR[SF] alone
    or      11, 11, 12
    andc    12, 31, 11
    LOAD_ADDRESS 11, .Lof_back
    mtlr    11
    mtsrr0  4
    mtsrr1  12
    rfid
.Lof_back:
    FIXUP_ENDIAN
    // Little-endian again, still 32-bit at a low address: back to the
    // MSR it left, at the linked address.
    ld      11, 56(1)
    LOAD_ADDRESS 12, .Lof_high
    mtsrr0  12
    mtsrr1  11
    rfid
.Lof_high:
    ld      2, 40(1)
    ld      13, 48(1)
    ld      31, 64(1)
    ld      30, 72(1)
    addi    1, 1, 160
    ld      0, 16(1)
    mtlr    0
    blr

    // i64 rtas_call(u64 args /* r3, physical */, u64 entry /* r4 */,
    //               u64 base /* r5 */, u64 stack /* r6, physical */)
    //
    // In real mode and big-endian, as RTAS runs: r3 the arguments, r4
    // RTAS's base, r1 a stack real mode can reach. The kernel's own MSR
    // and stack pointer wait in r31 and r30, which RTAS keeps (PAPR
    // 7.2.1: r13-r31 are preserved).
    .global rtas_call
rtas_call:
    mflr    0
    std     0, 16(1)
    stdu    1, -160(1)
    std     2, 40(1)
    std     13, 48(1)
    std     31, 64(1)
    std     30, 72(1)
    mfmsr   31
    mr      30, 1
    li      11, {to_rtas_low}
    ori     11, 11, {ee}
    andc    12, 31, 11
    LOAD_ADDRESS 11, .Lrtas_back
    mtlr    11
    mtsrr0  4
    mtsrr1  12
    mr      4, 5
    mr      1, 6
    rfid
.Lrtas_back:
    FIXUP_ENDIAN
    mr      1, 30
    LOAD_ADDRESS 12, .Lrtas_high
    mtsrr0  12
    mtsrr1  31
    rfid
.Lrtas_high:
    ld      2, 40(1)
    ld      13, 48(1)
    ld      31, 64(1)
    ld      30, 72(1)
    addi    1, 1, 160
    ld      0, 16(1)
    mtlr    0
    blr

    // ---- the vectors ------------------------------------------------

    .balign {block}
    .global vector_block
vector_block:
    // The common part, at the block's start (offset 0 is no vector):
    // r13 this CPU's area, r12 the vector, the interrupted r12 in the
    // area; r11 and CTR to it too, and to the handler.
    std     11, 8(13)
    mfctr   11
    std     11, 16(13)
    ld      11, 24(13)
    mtctr   11
    bctr

    .irp    v, 0x100,0x200,0x300,0x380,0x400,0x480,0x500,0x600,0x700,0x800,0x900,0xa00,0xc00,0xd00,0xf00,0xf20,0xf40,0xf60
    .org    vector_block + \v
    mtsprg1 13
    mfsprg0 13
    std     12, 0(13)
    li      12, \v
    b       vector_block
    .endr
    .org    vector_block + {block}
    .global vector_block_end
vector_block_end:

    .section .bss.boot_stack, "aw", @nobits
    .balign {stack_slot}
    .global __boot_stack_guard
__boot_stack_guard:
    .skip {page_size}
    .skip {stack_size}
    .global boot_stack_top
boot_stack_top:
"#,
    boot_msr_low = const msr::ME | msr::RI | msr::LE,
    kernel_msr_low = const msr::KERNEL & !msr::SF,
    start_stack = sym super::smp::START_STACK,
    secondary_main = sym super::smp::secondary_main,
    le = const msr::LE,
    ee = const msr::EE,
    to_rtas_low = const msr::LE | msr::IR | msr::DR | msr::RI,
    block = const VECTOR_BLOCK,
    stack_slot = const STACK_SLOT,
    page_size = const PAGE_SIZE,
    stack_size = const BOOT_STACK_SIZE,
);

/// Where a started CPU begins (smp.rs gives its physical address to
/// RTAS's start-cpu).
pub fn secondary_start_address() -> u64 {
    secondary_start as *const () as u64
}

extern "C" {
    fn secondary_start();
    pub fn of_call(cells: u64, entry: u64) -> i64;
    pub fn rtas_call(args: u64, entry: u64, base: u64, stack: u64) -> i64;
    pub static vector_block: u8;
    pub static vector_block_end: u8;
}

// The MSR bits fit `li` (EE, bit 15, goes in with `ori`); the vectors fit it too, and leave
// room for their five instructions before the next.
const _: () = assert!(msr::KERNEL & !msr::SF < 0x8000 && msr::KERNEL & msr::SF == msr::SF);
const _: () = assert!(msr::ME | msr::RI | msr::LE < 0x8000 && msr::LE | msr::IR | msr::DR | msr::RI < 0x8000 && msr::EE <= 0xFFFF);
const _: () = {
    let mut n = 0;
    while n < VECTORS.len() {
        assert!(VECTORS[n] < 0x8000 && VECTORS[n] >= 0x40 && VECTORS[n] + 20 <= VECTOR_BLOCK);
        n += 1;
    }
};
