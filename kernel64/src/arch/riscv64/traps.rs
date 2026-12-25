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
use core::sync::atomic::{AtomicU64, Ordering};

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

/// What the entry saves: x0 to x31 (x0's slot holds nothing; x2's holds
/// the stack pointer before the trap), then the four registers the CPU
/// wrote.
#[repr(C)]
pub struct Frame {
    pub x: [u64; 32],
    pub sepc: u64,
    pub sstatus: u64,
    pub scause: u64,
    pub stval: u64,
}

const FRAME: usize = core::mem::size_of::<Frame>();
const _: () = assert!(FRAME % 16 == 0);

global_asm!(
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
    sd      zero, 0(sp)             // x0's slot: zero, as the register is
    sd      x1, 8(sp)
    sd      x3, 24(sp)
    sd      x4, 32(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sd      x\n, \n * 8(sp)
    .endr
    addi    t0, sp, {frame}
    sd      t0, 16(sp)
    j       .Lsaved

.Lfrom_program:
    // sp is this hart's block; sscratch holds the program's sp. The
    // frame goes at the top of the thread's kernel stack, which the
    // block names (`syscall::set_kernel_stack`): a program's trap
    // always finds that stack empty.
    sd      t0, {block_scratch}(sp)
    mv      t0, sp
    ld      sp, {block_stack}(t0)
    addi    sp, sp, -{frame}
    sd      zero, 0(sp)
    sd      x1, 8(sp)
    sd      x3, 24(sp)
    sd      x4, 32(sp)              // the program's tp: its thread's own
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sd      x\n, \n * 8(sp)
    .endr
    ld      t1, {block_scratch}(t0)
    sd      t1, 40(sp)              // t0
    csrr    t1, sscratch
    sd      t1, 16(sp)              // sp
    // The kernel's own registers: tp the CPU's number; sscratch 0, as
    // long as the kernel runs; gp unused by the kernel, s0 0 so that a
    // backtrace stops here, not in the program.
    ld      tp, {block_cpu}(t0)
    csrw    sscratch, zero
    li      s0, 0

.Lsaved:
    csrr    t0, sepc
    sd      t0, 256(sp)
    csrr    t0, sstatus
    sd      t0, 264(sp)
    csrr    t0, scause
    sd      t0, 272(sp)
    csrr    t0, stval
    sd      t0, 280(sp)

    mv      a0, sp
    call    {trap}

    // Back where the frame says: SPP, the mode the trap came from (or,
    // for `enter_user_frame`, the mode to start in). The thread may
    // come back here on another hart, much later (a switch inside
    // `trap`): sepc and sstatus are the thread's, from its frame; tp is
    // the hart's, and stays.
.Lreturn:
    ld      t0, 264(sp)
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
    ld      t0, 256(sp)
    csrw    sepc, t0
    // This hart's block, for the program's next trap - this hart's,
    // which need not be the one the trap came in on.
    lla     t0, {blocks}
    slli    t1, tp, {block_shift}
    add     t0, t0, t1
    csrw    sscratch, t0
    // Every register the program's own, from the frame: none of the
    // kernel's values goes with it (tp and gp included).
    ld      x1, 8(sp)
    ld      x3, 24(sp)
    ld      x4, 32(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      x\n, \n * 8(sp)
    .endr
    ld      sp, 16(sp)
    sret

.Lto_kernel:
    csrw    sstatus, t0
    ld      t0, 256(sp)
    csrw    sepc, t0
    ld      x1, 8(sp)
    ld      x3, 24(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      x\n, \n * 8(sp)
    .endr
    addi    sp, sp, {frame}
    sret

    // void enter_user_frame(u64 top, u64 entry, u64 stack, u64 first, u64 second, u64 pointer)
    //
    // Starts a program: makes up, at the very top of this thread's
    // kernel stack, the frame a program would have left there had it
    // trapped at its first instruction, and "returns" to it, as
    // AArch64's does. Every register zero but a0 and a1 (the two
    // arguments), sp, and tp (the thread's pointer, from its record); sepc the entry; sstatus this hart's with SPP 0
    // (user mode), SPIE 1 (interrupts on there), SIE 0 until then, SUM
    // 0 (the kernel never reaches a program's pages through its own
    // addresses: process.rs copies through the direct map). FS is the
    // hart's, as on every return (above): for a new thread, Off until
    // its first FP instruction. Whatever was on this stack is abandoned.
    .global enter_user_frame
enter_user_frame:
    csrci   sstatus, 2
    addi    sp, a0, -{frame}
    mv      t0, sp
1:  sd      zero, 0(t0)
    addi    t0, t0, 8
    bltu    t0, a0, 1b
    sd      a3, 80(sp)              // a0
    sd      a4, 88(sp)              // a1
    sd      a2, 16(sp)              // sp
    sd      a5, 32(sp)              // tp
    sd      a1, 256(sp)             // sepc
    csrr    t0, sstatus
    li      t1, {clear_for_user}
    not     t1, t1
    and     t0, t0, t1
    ori     t0, t0, {spie}
    sd      t0, 264(sp)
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
    slli    t1, tp, 3
    add     t0, t0, t1
    ld      sp, 0(t0)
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

    // exception_round_trip(out: *mut [u64; 27]): a known value in each
    // of x5 to x31, `ebreak`, and what they hold afterwards, written out.
    .global exception_round_trip
exception_round_trip:
    addi    sp, sp, -336
    sd      ra, 0(sp)
    sd      s0, 8(sp)
    sd      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    sd      s\n, (\n + 1) * 8(sp)
    .endr
    sd      a0, 104(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      x\n, 0xA00 + \n
    .endr
    .option push
    .option norvc
    ebreak
    .option pop
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sd      x\n, 112 + (\n - 5) * 8(sp)
    .endr
    ld      a0, 104(sp)
    addi    t0, sp, 112
    li      t1, 27
2:  ld      t2, 0(t0)
    sd      t2, 0(a0)
    addi    t0, t0, 8
    addi    a0, a0, 8
    addi    t1, t1, -1
    bnez    t1, 2b
    ld      ra, 0(sp)
    ld      s0, 8(sp)
    ld      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    ld      s\n, (\n + 1) * 8(sp)
    .endr
    addi    sp, sp, 336
    ret

    // interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 26]):
    // a known value in x6 to x31 while the count at `ticks` goes up
    // `wait` times - interrupts, each saving and restoring everything -
    // then what they hold, written out. ra, gp and x5 run the loop.
    .global interrupt_round_trip
interrupt_round_trip:
    addi    sp, sp, -336
    sd      ra, 0(sp)
    sd      s0, 8(sp)
    sd      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    sd      s\n, (\n + 1) * 8(sp)
    .endr
    sd      a2, 104(sp)
    sd      gp, 320(sp)
    mv      ra, a0
    ld      gp, 0(a0)
    add     gp, gp, a1
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li      x\n, 0xA00 + \n
    .endr
3:  ld      x5, 0(ra)
    bltu    x5, gp, 3b
    .irp    n, 6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    sd      x\n, 112 + (\n - 6) * 8(sp)
    .endr
    ld      a0, 104(sp)
    addi    t0, sp, 112
    li      t1, 26
4:  ld      t2, 0(t0)
    sd      t2, 0(a0)
    addi    t0, t0, 8
    addi    a0, a0, 8
    addi    t1, t1, -1
    bnez    t1, 4b
    ld      gp, 320(sp)
    ld      ra, 0(sp)
    ld      s0, 8(sp)
    ld      s1, 16(sp)
    .irp    n, 2,3,4,5,6,7,8,9,10,11
    ld      s\n, (\n + 1) * 8(sp)
    .endr
    addi    sp, sp, 336
    ret
"#,
    frame = const FRAME,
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
    kernel_stack: AtomicU64,
    cpu: AtomicU64,
    scratch: AtomicU64,
    unused: AtomicU64,
}

const HART_BLOCK_SHIFT: u32 = 5;
const _: () = assert!(core::mem::size_of::<HartBlock>() == 1 << HART_BLOCK_SHIFT);

/// Each hart's block, by the kernel's number for it.
pub static HART_BLOCKS: [HartBlock; MAX_CPUS] = [const {
    HartBlock { kernel_stack: AtomicU64::new(0), cpu: AtomicU64::new(0), scratch: AtomicU64::new(0), unused: AtomicU64::new(0) }
}; MAX_CPUS];

/// The top of the kernel stack a program's trap on this hart lands on:
/// the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    HART_BLOCKS[super::cpu()].kernel_stack.store(top, Ordering::Relaxed);
}

/// The top this hart's block names, for `enter_user`.
pub fn kernel_stack() -> u64 {
    HART_BLOCKS[super::cpu()].kernel_stack.load(Ordering::Relaxed)
}

/// Each hart's stack for a stack that has run out, by the kernel's
/// number for it: the top, or 0 for the image's one (`overflow_stack_top`,
/// entry.rs - the boot hart's). Set by smp.rs before it starts a hart.
pub static OVERFLOW_TOPS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

extern "C" {
    static trap_entry: u8;
    fn exception_round_trip(out: *mut [u64; 27]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 26]);
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> !;
}

/// Points the CPU at the entry.
///
/// # Safety
/// Once per CPU, before interrupts are let in.
pub unsafe fn init() {
    HART_BLOCKS[super::cpu()].cpu.store(super::cpu() as u64, Ordering::Relaxed);
    // SAFETY: the entry is 4-byte aligned (direct mode: the low two bits
    // of stvec are the mode, 0).
    unsafe { asm!("csrw stvec, {}", in(reg) &raw const trap_entry as u64, options(nomem, nostack)) };
}

/// Breakpoints taken (`ebreak`), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a breakpoint with a known value in each of 27 registers and
/// returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 27];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to, and writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u64 + 5).count() as u64
}

/// Waits, with a known value in each of 26 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 26];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupt_round_trip(ticks.as_ptr(), wait, &mut out) };
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u64 + 6).count() as u64
}

impl Frame {
    /// Whether the trap came from a program (sstatus.SPP clear).
    fn from_program(&self) -> bool {
        self.sstatus & sstatus::SPP == 0
    }
}

/// Every trap, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    if frame.scause & cause::INTERRUPT != 0 {
        // The profiler's sample (K140), as on AArch64.
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.sepc);
        super::interrupt(frame.scause & !cause::INTERRUPT);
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
    match frame.scause {
        cause::BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: sepc is the address of the `ebreak` just run: code,
            // mapped and readable.
            let low = unsafe { (frame.sepc as *const u16).read_volatile() };
            frame.sepc += instruction_length(low);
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
    if frame.scause == cause::USER_CALL {
        frame.sepc += 4;
        if frame.x[17] == abi::call::SIGNAL_RETURN {
            let context = frame.x[10];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [frame.x[10], frame.x[11], frame.x[12], frame.x[13], frame.x[14], frame.x[15]];
        let number = frame.x[17];
        frame.x[10] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs): back in a1 to a5.
        if crate::syscall::returns_args(number) {
            frame.x[11..16].copy_from_slice(&args[1..6]);
        }
        // THREAD_POINTER: on RISC-V the thread pointer is the program's
        // own `tp`, restored from this frame on the way back - so the
        // frame is where it is set (context.rs). The call has checked
        // the value; it answers 0 when it took it.
        if number == abi::call::THREAD_POINTER && frame.x[10] == 0 {
            frame.x[4] = args[0];
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first floating-point instruction, with FS Off: the FP
    // registers cleared and turned on, and the instruction run again
    // (context.rs). With FS on, it is really illegal: a signal below.
    if frame.scause == cause::ILLEGAL_INSTRUCTION && super::context::fp_first_use() {
        crate::signals::on_return(frame);
        return;
    }
    // A program's breakpoint, under a debugger (K142).
    if frame.scause == cause::BREAKPOINT && crate::debug::breakpoint(frame.sepc) {
        crate::signals::on_return(frame);
        return;
    }
    // A fault on a page that is mapped, with the rights the access
    // needs (rv-fill-fence-1): another hart added it and fenced only
    // itself, and this one remembered it missing. Forgotten here, and
    // the instruction run again - once: the same fault straight back is
    // real (`riscv64::spurious`, host-tested).
    let mut real = false;
    if let Some(access) = spurious::Access::from_cause(frame.scause) {
        use kernel64::paging::Flags;
        let cpu = super::cpu();
        let page = frame.stval & !(PAGE_SIZE - 1);
        // Taken by every page fault: `last` is the one just before.
        let last = match (LAST_PC[cpu].swap(NONE, Ordering::Relaxed), LAST_PAGE[cpu].swap(NONE, Ordering::Relaxed)) {
            (NONE, _) | (_, NONE) => None,
            (pc, page) => Some(spurious::Seen { pc, page }),
        };
        let mapped = crate::process::user_leaf(frame.stval).map(|flags| spurious::Mapped {
            user: flags.contains(Flags::USER),
            writable: flags.contains(Flags::WRITABLE),
            executable: !flags.contains(Flags::NO_EXECUTE),
        });
        match spurious::judge(access, mapped, frame.sepc, page, last) {
            spurious::Verdict::Spurious => {
                LAST_PC[cpu].store(frame.sepc, Ordering::Relaxed);
                LAST_PAGE[cpu].store(page, Ordering::Relaxed);
                super::mmu::forget_own_tag();
                SPURIOUS.fetch_add(1, Ordering::Relaxed);
                crate::signals::on_return(frame);
                return;
            }
            spurious::Verdict::Recurred => {
                kprintln!("[process] {} at {:#x} again after this hart's fence, for {:#x}: taken as real", cause::name(frame.scause), frame.sepc, frame.stval);
                real = true;
            }
            spurious::Verdict::Ordinary => {}
        }
    }
    // A read or write that found no page, or a write to a page still
    // shared with its file: filled (or copied), and run again. RISC-V
    // says only "page fault", not which kind: `fault_in` decides.
    // A fetch only for a program's code not read from its file yet (J29
    // part 2, `fetch_in`), as on AArch64.
    if !real && matches!(frame.scause, cause::LOAD_PAGE_FAULT | cause::STORE_PAGE_FAULT | cause::INSTRUCTION_PAGE_FAULT) {
        let fault = if frame.scause == cause::INSTRUCTION_PAGE_FAULT {
            crate::process::fetch_in(frame.stval)
        } else {
            crate::process::fault_in(frame.stval, frame.scause == cause::STORE_PAGE_FAULT)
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
                kprintln!("[process] {} at {:#x}, for {:#x}", cause::name(frame.scause), frame.sepc, frame.stval);
                crate::process::out_of_memory(fault);
            }
        }
    }
    // Anything else: the program broke a rule. If it catches the signal
    // that means, its handler runs; if not, it ends.
    let signal = kernel64::riscv64::cause::signal(frame.scause);
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let name = cause::name(frame.scause);
    kprintln!("[process] {name} at {:#x} in user mode, address {:#x}", frame.sepc, frame.stval);
    let what = alloc::format!("{name} at {:#x}, address {:#x}", frame.sepc, frame.stval);
    let mut registers = [("", 0u64); 34];
    registers[0] = ("pc", frame.sepc);
    registers[1] = ("sp", frame.x[2]);
    registers[2] = ("sstatus", frame.sstatus);
    for n in 1..32 {
        registers[2 + n] = (NAMES[n], frame.x[n]);
    }
    crate::process::report_current(&what, &registers, frame.x[2]);
    crate::process::kill_current(name);
}

/// A program's registers as a signal's context, and back: x1 to x31 in
/// `registers` (x2 also as `sp`), sepc as `pc`. RISC-V has no flags a
/// program may set, so `flags` is 0 and nothing of sstatus is taken
/// back - a handler cannot make its program return in supervisor mode.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers.copy_from_slice(&self.x[1..]);
        context.sp = self.x[2];
        context.pc = self.sepc;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        self.x[1..].copy_from_slice(&context.registers);
        self.x[2] = context.sp;
        self.sepc = context.pc;
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.sepc = entry;
        self.x[2] = stack;
        self.x[10] = signal;
        self.x[11] = context;
    }

    fn stack(&self) -> u64 {
        self.x[2]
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
        cause::name(frame.scause),
        frame.sepc,
        frame.stval,
        frame.scause,
        frame.sstatus
    );
    dump(frame);
    crate::backtrace::report(Some(frame.sepc), Some(frame.x[1]), frame.x[8]);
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
extern "C" fn stack_ran_out(sp: u64, sepc: u64, scause: u64, stval: u64) -> ! {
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
