//! Traps: everything that takes the CPU from what it was doing to the
//! kernel - an interrupt, or an exception (a fault, `ebreak`, `ecall`).
//!
//! RISC-V has one entry for all of them (`stvec`, in "direct" mode),
//! where x86 has a table of 256 and AArch64 one of 16. The CPU only
//! notes why (`scause`), where it was (`sepc`), what address was at
//! fault (`stval`) and what the interrupt flag was (`sstatus.SPIE`),
//! turns interrupts off and jumps. Saving the registers is the entry's
//! work, below: all 31 onto the stack, then Rust, then all back and
//! `sret`.
//!
//! # From a program, and back
//!
//! A trap from user mode arrives with the program's stack pointer and
//! thread pointer, neither of which the kernel may use. `sscratch` says
//! which mode was running: 0 while the kernel runs, the hart's block
//! (`HartBlock`) while a program does. The entry's first instruction
//! swaps it with sp:
//!
//! ```text
//!                      before the swap        after it
//!   from the kernel    sp = K, sscratch = 0   sp = 0, sscratch = K  -> swapped back: sp = K, sscratch = 0
//!   from a program     sp = U, sscratch = B   sp = B, sscratch = U  -> U saved, sp = B's kernel stack, sscratch = 0
//! ```
//!
//! On the way out, to the kernel sscratch stays 0; to a program it is
//! set to this hart's block - after interrupts are off and before the
//! program's registers are loaded - and every register comes from the
//! frame, so nothing of the kernel's goes with it. The invariant, "sscratch is
//! not 0 exactly while a program runs", holds at every instruction
//! where a trap can be taken (journal `arch-riscv64-4` has the proof,
//! case by case).
//!
//! # A stack that has run out
//!
//! As on AArch64 (vectors.rs there), a kernel stack is a slot whose
//! lowest page is missing. A trap taken with the stack pointer in that
//! page, or in the page above it, would push its frame into the hole
//! and fault again, for ever. So the entry looks first: in that part of
//! a slot, the bits `OVERFLOW_MASK` picks out are all zero, and the
//! trap is handled on a stack of its own - each hart's own - to say what
//! happened.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::PAGE_SIZE;
use kernel64::riscv64::{cause, instruction_length, spurious, sstatus};

use kernel64::smp::MAX_CPUS;

use crate::mm::STACK_SLOT;

/// Per hart, the page fault last taken as spurious (rv-fill-fence-1):
/// the instruction's address and the page; NONE once any other page
/// fault came. The hart's own, read and written with its interrupts off.
static LAST_PC: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(NONE) }; MAX_CPUS];
static LAST_PAGE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(NONE) }; MAX_CPUS];
const NONE: u64 = u64::MAX;
/// Spurious faults taken, for the boot's report.
pub static SPURIOUS: AtomicU64 = AtomicU64::new(0);

/// As AArch64's: the guard and the page above it, a power of two.
pub const OVERFLOW_MARGIN: u64 = {
    let two_pages = 2 * PAGE_SIZE;
    if two_pages <= STACK_SLOT / 2 { two_pages } else { STACK_SLOT / 2 }
};
const OVERFLOW_MASK: u64 = (STACK_SLOT - 1) & !(OVERFLOW_MARGIN - 1);
const _: () = assert!(OVERFLOW_MARGIN.is_power_of_two() && STACK_SLOT.is_power_of_two());

/// A register's width (K175): 8 bytes on RV64, 4 on RV32. The frame,
/// the hart blocks and the checks' buffers are of `usize`s, and the
/// assembly below says `sx`/`lx` (`sd`/`ld`, or `sw`/`lw`) and counts
/// offsets in `RB`s - one text for both widths.
pub type Reg = usize;
const RB: usize = core::mem::size_of::<Reg>();

/// The register store and load of this width, for the assembly.
#[cfg(target_arch = "riscv64")]
macro_rules! sx {
    () => {
        "sd"
    };
}
#[cfg(target_arch = "riscv64")]
macro_rules! lx {
    () => {
        "ld"
    };
}
#[cfg(target_arch = "riscv32")]
macro_rules! sx {
    () => {
        "sw"
    };
}
#[cfg(target_arch = "riscv32")]
macro_rules! lx {
    () => {
        "lw"
    };
}
pub(super) use {lx, sx};

/// enter_user_frame's arguments into the frame: RV64's a3 and a4 (the
/// two u64s) as the program's a0 and a1, a5 its tp.
#[cfg(target_arch = "riscv64")]
macro_rules! enter_user_arguments {
    () => {
        r#"
    sd      a3, 10 * 8(sp)          // a0
    sd      a4, 11 * 8(sp)          // a1
    sd      a5, 4 * 8(sp)           // tp
"#
    };
}
/// RV32's: a3-a6 the two u64s' halves, as the program's a0-a3
/// (`kernel64::riscv32::user::entry_registers`); a7 its tp.
#[cfg(target_arch = "riscv32")]
macro_rules! enter_user_arguments {
    () => {
        r#"
    sw      a3, 10 * 4(sp)          // a0
    sw      a4, 11 * 4(sp)          // a1
    sw      a5, 12 * 4(sp)          // a2
    sw      a6, 13 * 4(sp)          // a3
    sw      a7, 4 * 4(sp)           // tp
"#
    };
}
use enter_user_arguments;

/// What the entry saves: x0 to x31 (x0's slot holds nothing; x2's holds
/// the stack pointer before the trap), then the four registers the CPU
/// wrote.
#[repr(C)]
pub struct Frame {
    pub x: [Reg; 32],
    pub sepc: Reg,
    pub sstatus: Reg,
    pub scause: Reg,
    pub stval: Reg,
}

const FRAME: usize = core::mem::size_of::<Frame>();
const _: () = assert!(FRAME % 16 == 0);
const SEPC: usize = core::mem::offset_of!(Frame, sepc);
const SSTATUS: usize = core::mem::offset_of!(Frame, sstatus);
const SCAUSE: usize = core::mem::offset_of!(Frame, scause);
const STVAL: usize = core::mem::offset_of!(Frame, stval);
/// The round-trip checks' frames (below): 42 registers' room, 16-aligned.
const CHECK_FRAME: usize = (42 * RB).next_multiple_of(16);

global_asm!(
    concat!(
        r#"
    .section .text
    .balign 4
    .global trap_entry
trap_entry:
    // Whose trap: sscratch is 0 while the kernel runs, and this hart's
    // block (`HART_BLOCKS`) while a program does. One swap tells which,
    // and from a program gives a register to work with at once.
    csrrw   sp, sscratch, sp
    bnez    sp, .Lfrom_program
    // The kernel's: its stack pointer back, sscratch 0 again.
    csrrw   sp, sscratch, zero

    // Room to work: t0 waits in sscratch while the stack is checked.
    csrw    sscratch, t0
    li      t0, {overflow_mask}
    and     t0, t0, sp
    beqz    t0, .Loverflow
    csrr    t0, sscratch
    csrw    sscratch, zero

    addi    sp, sp, -{frame}
    "#, sx!(), r#"      zero, 0(sp)             // x0's slot: zero, as the register is
    "#, sx!(), r#"      x1, 1 * {rb}(sp)
    "#, sx!(), r#"      x3, 3 * {rb}(sp)
    "#, sx!(), r#"      x4, 4 * {rb}(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, sx!(), r#"      x\n, \n * {rb}(sp)
    .endr
    addi    t0, sp, {frame}
    "#, sx!(), r#"      t0, 2 * {rb}(sp)
    j       .Lsaved

.Lfrom_program:
    // sp is this hart's block; sscratch holds the program's sp. The
    // frame goes at the top of the thread's kernel stack, which the
    // block names (`syscall::set_kernel_stack`): a program's trap
    // always finds that stack empty.
    "#, sx!(), r#"      t0, {block_scratch}(sp)
    mv      t0, sp
    "#, lx!(), r#"      sp, {block_stack}(t0)
    addi    sp, sp, -{frame}
    "#, sx!(), r#"      zero, 0(sp)
    "#, sx!(), r#"      x1, 1 * {rb}(sp)
    "#, sx!(), r#"      x3, 3 * {rb}(sp)
    "#, sx!(), r#"      x4, 4 * {rb}(sp)              // the program's tp: its thread's own
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, sx!(), r#"      x\n, \n * {rb}(sp)
    .endr
    "#, lx!(), r#"      t1, {block_scratch}(t0)
    "#, sx!(), r#"      t1, 5 * {rb}(sp)              // t0
    csrr    t1, sscratch
    "#, sx!(), r#"      t1, 2 * {rb}(sp)              // sp
    // The kernel's own registers: tp the CPU's number; sscratch 0, as
    // long as the kernel runs; gp unused by the kernel, s0 0 so that a
    // backtrace stops here, not in the program.
    "#, lx!(), r#"      tp, {block_cpu}(t0)
    csrw    sscratch, zero
    li      s0, 0

.Lsaved:
    csrr    t0, sepc
    "#, sx!(), r#"      t0, {sepc}(sp)
    csrr    t0, sstatus
    "#, sx!(), r#"      t0, {sstatus}(sp)
    csrr    t0, scause
    "#, sx!(), r#"      t0, {scause}(sp)
    csrr    t0, stval
    "#, sx!(), r#"      t0, {stval}(sp)

    mv      a0, sp
    call    {trap}

    // Back where the frame says: SPP, the mode the trap came from (or,
    // for `enter_user_frame`, the mode to start in). The thread may
    // come back here on another hart, much later (a switch inside
    // `trap`): sepc and sstatus are the thread's, from its frame; tp is
    // the hart's, and stays.
.Lreturn:
    "#, lx!(), r#"      t0, {sstatus}(sp)
    // FS as the hart has it now, not as the frame does: the thread's FP
    // registers may have been saved, restored or turned on since the
    // trap (a switch, its first FP instruction), and FS must say what
    // the hart's registers are, not what they were (context.rs).
    li      t1, {fs_mask}
    csrr    t2, sstatus
    and     t2, t2, t1
    not     t1, t1
    and     t0, t0, t1
    or      t0, t0, t2
    andi    t1, t0, {spp}
    bnez    t1, .Lto_kernel

    // To a program. sstatus first: it turns interrupts off (the saved
    // SIE is 0, as every trap leaves it), so nothing can arrive while
    // sscratch already says "a program runs" and the kernel still does.
    csrw    sstatus, t0
    "#, lx!(), r#"      t0, {sepc}(sp)
    csrw    sepc, t0
    // This hart's block, for the program's next trap - this hart's,
    // which need not be the one the trap came in on.
    lla     t0, {blocks}
    slli    t1, tp, {block_shift}
    add     t0, t0, t1
    csrw    sscratch, t0
    // Every register the program's own, from the frame: none of the
    // kernel's values goes with it (tp and gp included).
    "#, lx!(), r#"      x1, 1 * {rb}(sp)
    "#, lx!(), r#"      x3, 3 * {rb}(sp)
    "#, lx!(), r#"      x4, 4 * {rb}(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, lx!(), r#"      x\n, \n * {rb}(sp)
    .endr
    "#, lx!(), r#"      sp, 2 * {rb}(sp)
    sret

.Lto_kernel:
    csrw    sstatus, t0
    "#, lx!(), r#"      t0, {sepc}(sp)
    csrw    sepc, t0
    "#, lx!(), r#"      x1, 1 * {rb}(sp)
    "#, lx!(), r#"      x3, 3 * {rb}(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, lx!(), r#"      x\n, \n * {rb}(sp)
    .endr
    addi    sp, sp, {frame}
    sret

    // enter_user_frame(top, entry, stack, ...): RV64's (top, entry,
    // stack, first, second, pointer); RV32's (top, entry, stack, a0, a1,
    // a2, a3, pointer) - the two u64 arguments as four registers.
    //
    // Starts a program: makes up, at the very top of this thread's
    // kernel stack, the frame a program would have left there had it
    // trapped at its first instruction, and "returns" to it, as
    // AArch64's does. Every register zero but the arguments, sp, and tp
    // (the thread's pointer, from its record); sepc the entry; sstatus
    // this hart's with SPP 0 (user mode), SPIE 1 (interrupts on there),
    // SIE 0 until then, SUM 0 (the kernel never reaches a program's
    // pages through its own addresses: process.rs copies through the
    // direct map). FS is the hart's, as on every return (above): for a
    // new thread, Off until its first FP instruction. Whatever was on
    // this stack is abandoned.
    .global enter_user_frame
enter_user_frame:
    csrci   sstatus, 2
    addi    sp, a0, -{frame}
    mv      t0, sp
1:  "#, sx!(), r#"      zero, 0(t0)
    addi    t0, t0, {rb}
    bltu    t0, a0, 1b
    "#, enter_user_arguments!(), r#"
    "#, sx!(), r#"      a2, 2 * {rb}(sp)              // sp
    "#, sx!(), r#"      a1, {sepc}(sp)                // sepc
    csrr    t0, sstatus
    li      t1, {clear_for_user}
    not     t1, t1
    and     t0, t0, t1
    ori     t0, t0, {spie}
    "#, sx!(), r#"      t0, {sstatus}(sp)
    j       .Lreturn

.Loverflow:
    // sscratch holds t0's value: back to 0, as the kernel keeps it.
    csrw    sscratch, zero
    // The stack has run out: say so from a stack that has not - this
    // hart's own (`OVERFLOW_TOPS[tp]`), so that two harts running out
    // at once do not write their reports over each other; the image's
    // for a hart that has none (the boot hart, or a `tp` out of range).
    // t0 and t1 are lost, as a0-a3 are: the report gives the four
    // registers that say what happened, not the others.
    mv      a0, sp
    li      t0, {max_cpus}
    bgeu    tp, t0, 2f
    lla     t0, {tops}
    slli    t1, tp, {rb_shift}
    add     t0, t0, t1
    "#, lx!(), r#"      sp, 0(t0)
    bnez    sp, 3f
2:  lla     sp, overflow_stack_top
3:
    csrr    a1, sepc
    csrr    a2, scause
    csrr    a3, stval
    call    {ran_out}
1:  wfi
    j       1b

    // ---- checks -----------------------------------------------------

    // exception_round_trip(out: *mut [Reg; 27]): a known value in each
    // of x5 to x31, `ebreak`, and what they hold afterwards, written out.
    .global exception_round_trip
exception_round_trip:
    addi    sp, sp, -{check_frame}
    "#, sx!(), r#"      ra, 0(sp)
    "#, sx!(), r#"      s0, 1 * {rb}(sp)
    "#, sx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, sx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    "#, sx!(), r#"      a0, 13 * {rb}(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      x\n, 0xA00 + \n
    .endr
    .option push
    .option norvc
    ebreak
    .option pop
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, sx!(), r#"      x\n, (14 + \n - 5) * {rb}(sp)
    .endr
    "#, lx!(), r#"      a0, 13 * {rb}(sp)
    addi    t0, sp, 14 * {rb}
    li      t1, 27
2:  "#, lx!(), r#"      t2, 0(t0)
    "#, sx!(), r#"      t2, 0(a0)
    addi    t0, t0, {rb}
    addi    a0, a0, {rb}
    addi    t1, t1, -1
    bnez    t1, 2b
    "#, lx!(), r#"      ra, 0(sp)
    "#, lx!(), r#"      s0, 1 * {rb}(sp)
    "#, lx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, lx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    addi    sp, sp, {check_frame}
    ret

    // interrupt_round_trip(ticks: *const Reg, wait: Reg, out: *mut [Reg; 26]):
    // a known value in x6 to x31 while the count at `ticks` goes up
    // `wait` times - interrupts, each saving and restoring everything -
    // then what they hold, written out. ra, gp and x5 run the loop. (On
    // RV32 `ticks` is the count's low half: `wait` is small.)
    .global interrupt_round_trip
interrupt_round_trip:
    addi    sp, sp, -{check_frame}
    "#, sx!(), r#"      ra, 0(sp)
    "#, sx!(), r#"      s0, 1 * {rb}(sp)
    "#, sx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, sx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    "#, sx!(), r#"      a2, 13 * {rb}(sp)
    "#, sx!(), r#"      gp, 40 * {rb}(sp)
    mv      ra, a0
    "#, lx!(), r#"      gp, 0(a0)
    add     gp, gp, a1
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      x\n, 0xA00 + \n
    .endr
3:  "#, lx!(), r#"      x5, 0(ra)
    bltu    x5, gp, 3b
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    "#, sx!(), r#"      x\n, (14 + \n - 6) * {rb}(sp)
    .endr
    "#, lx!(), r#"      a0, 13 * {rb}(sp)
    addi    t0, sp, 14 * {rb}
    li      t1, 26
4:  "#, lx!(), r#"      t2, 0(t0)
    "#, sx!(), r#"      t2, 0(a0)
    addi    t0, t0, {rb}
    addi    a0, a0, {rb}
    addi    t1, t1, -1
    bnez    t1, 4b
    "#, lx!(), r#"      gp, 40 * {rb}(sp)
    "#, lx!(), r#"      ra, 0(sp)
    "#, lx!(), r#"      s0, 1 * {rb}(sp)
    "#, lx!(), r#"      s1, 2 * {rb}(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    "#, lx!(), r#"      s\n, (\n + 1) * {rb}(sp)
    .endr
    addi    sp, sp, {check_frame}
    ret
"#
    ),
    frame = const FRAME,
    rb = const RB,
    rb_shift = const RB.trailing_zeros(),
    sepc = const SEPC,
    sstatus = const SSTATUS,
    scause = const SCAUSE,
    stval = const STVAL,
    check_frame = const CHECK_FRAME,
    overflow_mask = const OVERFLOW_MASK,
    trap = sym trap,
    ran_out = sym stack_ran_out,
    tops = sym OVERFLOW_TOPS,
    max_cpus = const MAX_CPUS,
    blocks = sym HART_BLOCKS,
    block_shift = const HART_BLOCK_SHIFT,
    block_stack = const core::mem::offset_of!(HartBlock, kernel_stack),
    block_cpu = const core::mem::offset_of!(HartBlock, cpu),
    block_scratch = const core::mem::offset_of!(HartBlock, scratch),
    spp = const sstatus::SPP,
    fs_mask = const sstatus::FS,
    spie = const sstatus::SPIE,
    clear_for_user = const sstatus::SPP | sstatus::SUM | sstatus::SIE | sstatus::FS,
);


/// What a hart's trap entry needs when a program was running: the
/// kernel stack of the thread (the program's own stack cannot be
/// trusted, or even be there), the hart's number for `tp` (which held
/// the program's thread pointer), and a word to keep t0 in while it
/// works. `sscratch` points at it while a program runs (see the entry).
#[repr(C)]
pub struct HartBlock {
    kernel_stack: AtomicUsize,
    cpu: AtomicUsize,
    scratch: AtomicUsize,
    unused: AtomicUsize,
}

/// Four registers: 32 bytes on RV64, 16 on RV32.
const HART_BLOCK_SHIFT: u32 = RB.trailing_zeros() + 2;
const _: () = assert!(core::mem::size_of::<HartBlock>() == 1 << HART_BLOCK_SHIFT);

/// Each hart's block, by the kernel's number for it.
pub static HART_BLOCKS: [HartBlock; MAX_CPUS] = [const {
    HartBlock { kernel_stack: AtomicUsize::new(0), cpu: AtomicUsize::new(0), scratch: AtomicUsize::new(0), unused: AtomicUsize::new(0) }
}; MAX_CPUS];

/// The top of the kernel stack a program's trap on this hart lands on:
/// the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    HART_BLOCKS[super::cpu()].kernel_stack.store(top as usize, Ordering::Relaxed);
}

/// The top this hart's block names, for `enter_user`.
pub fn kernel_stack() -> u64 {
    HART_BLOCKS[super::cpu()].kernel_stack.load(Ordering::Relaxed) as u64
}

/// Each hart's stack for a stack that has run out, by the kernel's
/// number for it: the top, or 0 for the image's one (`overflow_stack_top`,
/// entry.rs - the boot hart's). Set by smp.rs before it starts a hart.
pub static OVERFLOW_TOPS: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];

extern "C" {
    static trap_entry: u8;
    fn exception_round_trip(out: *mut [Reg; 27]);
    fn interrupt_round_trip(ticks: *const Reg, wait: Reg, out: *mut [Reg; 26]);
    #[cfg(target_arch = "riscv64")]
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> !;
    #[cfg(target_arch = "riscv32")]
    fn enter_user_frame(top: Reg, entry: Reg, stack: Reg, a0: Reg, a1: Reg, a2: Reg, a3: Reg, pointer: Reg) -> !;
}

/// Starts a program (mod.rs's `enter_user`): its first frame at `top`.
///
/// # Safety
/// As `enter_user`'s.
#[cfg(target_arch = "riscv64")]
pub unsafe fn enter_user(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> ! {
    // SAFETY: the caller's promise.
    unsafe { enter_user_frame(top, entry, stack, first, second, pointer) }
}

/// RV32: the two u64 arguments as four registers, low halves first
/// (`kernel64::riscv32::user::entry_registers`).
///
/// # Safety
/// As `enter_user`'s.
#[cfg(target_arch = "riscv32")]
pub unsafe fn enter_user(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> ! {
    let [a0, a1, a2, a3] = kernel64::riscv32::user::entry_registers(first, second).map(|r| r as Reg);
    // SAFETY: the caller's promise.
    unsafe { enter_user_frame(top as Reg, entry as Reg, stack as Reg, a0, a1, a2, a3, pointer as Reg) }
}

/// Points the CPU at the entry.
///
/// # Safety
/// Once per CPU, before interrupts are let in.
pub unsafe fn init() {
    HART_BLOCKS[super::cpu()].cpu.store(super::cpu(), Ordering::Relaxed);
    // SAFETY: the entry is 4-byte aligned (direct mode: the low two bits
    // of stvec are the mode, 0).
    unsafe { asm!("csrw stvec, {}", in(reg) &raw const trap_entry as usize, options(nomem, nostack)) };
}

/// Breakpoints taken (`ebreak`), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a breakpoint with a known value in each of 27 registers and
/// returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out: [Reg; 27] = [0; 27];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to, and writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n + 5).count() as u64
}

/// Waits, with a known value in each of 26 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out: [Reg; 26] = [0; 26];
    // SAFETY: as `round_trip`; `ticks` is read, never written - on RV32
    // its low half (little-endian: the first word).
    unsafe { interrupt_round_trip(ticks.as_ptr().cast::<Reg>(), wait as Reg, &mut out) };
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n + 6).count() as u64
}

impl Frame {
    /// Whether the trap came from a program (sstatus.SPP clear).
    fn from_program(&self) -> bool {
        self.sstatus as u64 & sstatus::SPP == 0
    }

    /// The cause as riscv64.rs's `cause` reads it: RV32's interrupt bit
    /// (31) moved to bit 63.
    fn cause(&self) -> u64 {
        #[cfg(target_arch = "riscv64")]
        return self.scause as u64;
        #[cfg(target_arch = "riscv32")]
        return kernel64::riscv32::cause64(self.scause as u32);
    }

    fn pc(&self) -> u64 {
        self.sepc as u64
    }

    fn address(&self) -> u64 {
        self.stval as u64
    }
}

/// Every trap, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    if frame.cause() & cause::INTERRUPT != 0 {
        // The profiler's sample (K140), as on AArch64.
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.pc());
        super::interrupt(frame.cause() & !cause::INTERRUPT);
        // About to return to a program, perhaps long after: if it was
        // asked to end meanwhile, this is where it does.
        if frame.from_program() {
            crate::signals::on_return(frame);
        }
        return;
    }
    if frame.from_program() {
        return from_program(frame);
    }
    match frame.cause() {
        cause::BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: sepc is the address of the `ebreak` just run: code,
            // mapped and readable.
            let low = unsafe { (frame.sepc as *const u16).read_volatile() };
            frame.sepc += instruction_length(low) as Reg;
        }
        _ => fatal(frame),
    }
}

/// A program's exception: a system call, a page to fill, or a rule
/// broken - which ends the program (or runs its handler), never the
/// kernel. AArch64's `exception` (vectors.rs), case by case.
fn from_program(frame: &mut Frame) {
    // `ecall`: the number in a7, the arguments in a0 to a5, the answer
    // in a0 - the RISC-V convention. sepc is the `ecall` itself (always
    // four bytes long): the program goes on after it.
    #[cfg(target_arch = "riscv32")]
    if frame.cause() == cause::USER_CALL {
        frame.sepc += 4;
        return system_call(frame);
    }
    #[cfg(target_arch = "riscv64")]
    if frame.cause() == cause::USER_CALL {
        frame.sepc += 4;
        if frame.x[17] as u64 == abi::call::SIGNAL_RETURN {
            let context = frame.x[10] as u64;
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [10, 11, 12, 13, 14, 15].map(|n| frame.x[n] as u64);
        let number = frame.x[17] as u64;
        frame.x[10] = crate::syscall::dispatch_returning_args(number, &mut args) as Reg;
        // A register message's answer (K251, abi::regs): back in a1 to a5.
        if crate::syscall::returns_args(number) {
            for (n, &word) in (11..16).zip(&args[1..6]) {
                frame.x[n] = word as Reg;
            }
        }
        // THREAD_POINTER: on RISC-V the thread pointer is the program's
        // own `tp`, restored from this frame on the way back - so the
        // frame is where it is set (context.rs). The call has checked
        // the value; it answers 0 when it took it.
        if number == abi::call::THREAD_POINTER && frame.x[10] == 0 {
            frame.x[4] = args[0] as Reg;
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first floating-point instruction, with FS Off: the FP
    // registers cleared and turned on, and the instruction run again
    // (context.rs). With FS on, it is really illegal: a signal below.
    if frame.cause() == cause::ILLEGAL_INSTRUCTION && super::context::fp_first_use() {
        crate::signals::on_return(frame);
        return;
    }
    // A program's breakpoint, under a debugger (K142).
    if frame.cause() == cause::BREAKPOINT && crate::debug::breakpoint(frame.pc()) {
        crate::signals::on_return(frame);
        return;
    }
    // A page whose A bit reclaim's clock cleared (reclaim-recency-1),
    // on a hart that faults rather than set it itself (no Svadu, or
    // its hardware updating off): set here, and the instruction run
    // again. Before the spurious-fault check, which would take the
    // fault for a stale translation, fence, and then - the same fault
    // straight back - call it real. A hart that sets A itself never
    // comes here for it.
    if spurious::Access::from_cause(frame.cause()).is_some() && crate::process::accessed_in(frame.address()) {
        // A page fault too: the judge's last one is no longer the one
        // just before the next (it would take a later fault at the same
        // place for the same fault back, and say it recurred).
        let cpu = super::cpu();
        LAST_PC[cpu].store(NONE, Ordering::Relaxed);
        LAST_PAGE[cpu].store(NONE, Ordering::Relaxed);
        crate::signals::on_return(frame);
        return;
    }
    // A fault on a page that is mapped, with the rights the access
    // needs (rv-fill-fence-1): another hart added it and fenced only
    // itself, and this one remembered it missing. Forgotten here, and
    // the instruction run again - once: the same fault straight back is
    // real (`riscv64::spurious`, host-tested).
    let mut real = false;
    if let Some(access) = spurious::Access::from_cause(frame.cause()) {
        use kernel64::paging::Flags;
        let cpu = super::cpu();
        let page = frame.address() & !(PAGE_SIZE - 1);
        // Taken by every page fault: `last` is the one just before.
        let last = match (LAST_PC[cpu].swap(NONE, Ordering::Relaxed), LAST_PAGE[cpu].swap(NONE, Ordering::Relaxed)) {
            (NONE, _) | (_, NONE) => None,
            (pc, page) => Some(spurious::Seen { pc, page }),
        };
        let mapped = crate::process::user_leaf(frame.address()).map(|flags| spurious::Mapped {
            user: flags.contains(Flags::USER),
            writable: flags.contains(Flags::WRITABLE),
            executable: !flags.contains(Flags::NO_EXECUTE),
        });
        match spurious::judge(access, mapped, frame.pc(), page, last) {
            spurious::Verdict::Spurious => {
                LAST_PC[cpu].store(frame.pc(), Ordering::Relaxed);
                LAST_PAGE[cpu].store(page, Ordering::Relaxed);
                super::mmu::forget_own_tag();
                SPURIOUS.fetch_add(1, Ordering::Relaxed);
                crate::signals::on_return(frame);
                return;
            }
            spurious::Verdict::Recurred => {
                kprintln!("[process] {} at {:#x} again after this hart's fence, for {:#x}: taken as real", cause::name(frame.cause()), frame.sepc, frame.stval);
                real = true;
            }
            spurious::Verdict::Ordinary => {}
        }
    }
    // A read or write that found no page, or a write to a page still
    // shared with its file: filled (or copied), and run again. RISC-V
    // says only "page fault", not which kind: `fault_in` decides.
    // A fetch only for a program's code not read from its file yet (J29
    // part 2, `fetch_in`), as on AArch64. (The frame's accessors are
    // RV32's too, ports-32-1.)
    if !real && matches!(frame.cause(), cause::LOAD_PAGE_FAULT | cause::STORE_PAGE_FAULT | cause::INSTRUCTION_PAGE_FAULT) {
        let fault = if frame.cause() == cause::INSTRUCTION_PAGE_FAULT {
            crate::process::fetch_in(frame.address())
        } else {
            crate::process::fault_in(frame.address(), frame.cause() == cause::STORE_PAGE_FAULT)
        };
        match fault {
            crate::process::Fault::Filled => {
                crate::signals::on_return(frame);
                return;
            }
            crate::process::Fault::NotOurs => {}
            // Its pager gone, none attached in time (k88-restart-1).
            crate::process::Fault::PagerGone => {
                crate::signals::bus_error(frame);
                return;
            }
            fault => {
                kprintln!("[process] {} at {:#x}, for {:#x}", cause::name(frame.cause()), frame.sepc, frame.stval);
                crate::process::out_of_memory(fault);
            }
        }
    }
    // Anything else: the program broke a rule. If it catches the signal
    // that means, its handler runs; if not, it ends.
    let signal = kernel64::riscv64::cause::signal(frame.cause());
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let name = cause::name(frame.cause());
    kprintln!("[process] {name} at {:#x} in user mode, address {:#x}", frame.sepc, frame.stval);
    let what = alloc::format!("{name} at {:#x}, address {:#x}", frame.sepc, frame.stval);
    let mut registers = [("", 0u64); 34];
    registers[0] = ("pc", frame.pc());
    registers[1] = ("sp", frame.x[2] as u64);
    registers[2] = ("sstatus", frame.sstatus as u64);
    for n in 1..32 {
        registers[2 + n] = (NAMES[n], frame.x[n] as u64);
    }
    crate::process::report_current(&what, &registers, frame.x[2] as u64);
    crate::process::kill_current(name);
}

/// RV32's system call (K175, k175-1's convention): `ecall`, the number
/// in a7, the six u64 arguments in a block at a0 (abi::Arguments), the
/// answer in a1:a0 - and a register message's (K251) in the block's
/// words 1 to 5. Every other register comes back as it was. As ARMv7's
/// (arch/arm/vectors.rs).
#[cfg(target_arch = "riscv32")]
fn system_call(frame: &mut Frame) {
    use kernel64::riscv32::user;
    // Interrupts in from here, as `dispatch` lets them in: the copy may
    // wait for a page.
    super::enable_interrupts();
    let number = frame.x[17] as u64;
    let block = frame.x[10] as u64;
    let mut args = match crate::process::copy_from_user(block, (abi::ARGUMENTS * 8) as u64) {
        Ok(bytes) => user::arguments(&bytes),
        Err(error) => {
            set_answer(frame, abi::encode(Err(error)));
            crate::signals::deliver_pending(frame);
            return;
        }
    };
    if number == abi::call::SIGNAL_RETURN {
        crate::signals::return_from(frame, args[0]);
        crate::signals::on_return(frame);
        return;
    }
    // A register message's answer (K251) goes back into the block.
    let answer = crate::syscall::dispatch_block(number, block, &mut args);
    set_answer(frame, answer);
    // THREAD_POINTER: the program's own `tp`, restored from this frame
    // (as RV64's, below).
    if number == abi::call::THREAD_POINTER && answer == 0 {
        frame.x[4] = args[0] as Reg;
    }
    crate::signals::deliver_pending(frame);
}

#[cfg(target_arch = "riscv32")]
fn set_answer(frame: &mut Frame, answer: u64) {
    let (low, high) = kernel64::riscv32::user::answer(answer);
    frame.x[10] = low as Reg;
    frame.x[11] = high as Reg;
}

/// A program's registers as a signal's context, and back: x1 to x31 in
/// `registers` (x2 also as `sp`), sepc as `pc`. RISC-V has no flags a
/// program may set, so `flags` is 0 and nothing of sstatus is taken
/// back - a handler cannot make its program return in supervisor mode.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        for (slot, &value) in context.registers.iter_mut().zip(&self.x[1..]) {
            *slot = value as u64;
        }
        context.sp = self.x[2] as u64;
        context.pc = self.sepc as u64;
        context
    }

    // On RV32 each slot's low 32 bits (`as Reg`): a context is u64s
    // for every CPU.
    fn restore(&mut self, context: &abi::signal::Context) {
        for (register, &value) in self.x[1..].iter_mut().zip(&context.registers) {
            *register = value as Reg;
        }
        self.x[2] = context.sp as Reg;
        self.sepc = context.pc as Reg;
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.sepc = entry as Reg;
        self.x[2] = stack as Reg;
        self.x[10] = signal as Reg;
        self.x[11] = context as Reg;
    }

    fn stack(&self) -> u64 {
        self.x[2] as u64
    }

    // No single-step a supervisor can give a program (RISC-V's debug
    // module is the machine's, not the kernel's): the debugger's STEP
    // answers UnknownCall here (debug.rs), so nothing asks for one.
    fn set_step(&mut self, _on: bool) {}
}

/// A fault in the kernel: what, where, the registers, how it got there;
/// then the kernel stops.
fn fatal(frame: &Frame) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    kprintln!();
    kprintln!(
        "[cpu] {} in the kernel at {:#x}, address {:#x} (scause {:#x}, sstatus {:#x})",
        cause::name(frame.cause()),
        frame.sepc,
        frame.stval,
        frame.scause,
        frame.sstatus
    );
    dump(frame);
    crate::backtrace::report(Some(frame.pc()), Some(frame.x[1] as u64), frame.x[8] as u64);
    crate::arch::halt_forever()
}

/// The registers' ABI names, x0 to x31.
const NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9",
    "s10", "s11", "t3", "t4", "t5", "t6",
];

/// The registers, four to a line, by their ABI names.
fn dump(frame: &Frame) {
    for row in (0..32).step_by(4) {
        kprintln!(
            "    {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}",
            NAMES[row],
            frame.x[row],
            NAMES[row + 1],
            frame.x[row + 1],
            NAMES[row + 2],
            frame.x[row + 2],
            NAMES[row + 3],
            frame.x[row + 3]
        );
    }
}

/// A trap arrived with the stack pointer at `sp`, in the bottom two
/// pages of its slot: the stack has run out, or is about to.
extern "C" fn stack_ran_out(sp: Reg, sepc: Reg, scause: Reg, stval: Reg) -> ! {
    #[cfg(target_arch = "riscv64")]
    let (sp, sepc, scause, stval) = (sp as u64, sepc as u64, scause as u64, stval as u64);
    #[cfg(target_arch = "riscv32")]
    let (sp, sepc, scause, stval) = (sp as u64, sepc as u64, kernel64::riscv32::cause64(scause as u32), stval as u64);
    crate::arch::stop_other_cpus();
    // SAFETY: as in `fatal`.
    unsafe { crate::console::break_lock() };
    let guard = crate::mm::kernel_layout().stack_guard;
    let in_guard = (guard..guard + PAGE_SIZE).contains(&stval) || crate::mm::is_stack_guard(stval);
    kprintln!();
    kprintln!(
        "[cpu] kernel stack overflow: {} at {sepc:#x}, address {stval:#x}{}, stack pointer {sp:#x}",
        cause::name(scause),
        if in_guard { " (the stack's guard page)" } else { "" }
    );
    crate::arch::halt_forever()
}
