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
//! Only traps from the kernel itself so far: the port has not reached
//! programs (the port contract's step 6). A trap from user mode would
//! arrive on the program's stack; `sscratch`, kept 0 for now, is where
//! the kernel stack's address will wait while a program runs - the
//! usual RISC-V way, swapped in by the entry's first instruction.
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
use kernel64::riscv64::{cause, instruction_length};

use kernel64::smp::MAX_CPUS;

use crate::mm::STACK_SLOT;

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

    // The thread may come back here on another CPU, much later (a
    // switch inside `trap`): sepc and sstatus are this thread's, from
    // its frame. tp is the CPU's, not the thread's, and stays.
    ld      t0, 256(sp)
    csrw    sepc, t0
    ld      t0, 264(sp)
    csrw    sstatus, t0
    ld      x1, 8(sp)
    ld      x3, 24(sp)
    .irp    n, 5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld      x\n, \n * 8(sp)
    .endr
    addi    sp, sp, {frame}
    sret

.Loverflow:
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
);

/// Each hart's stack for a stack that has run out, by the kernel's
/// number for it: the top, or 0 for the image's one (`overflow_stack_top`,
/// entry.rs - the boot hart's). Set by smp.rs before it starts a hart.
pub static OVERFLOW_TOPS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

extern "C" {
    static trap_entry: u8;
    fn exception_round_trip(out: *mut [u64; 27]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 26]);
}

/// Points the CPU at the entry.
///
/// # Safety
/// Once per CPU, before interrupts are let in.
pub unsafe fn init() {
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

/// Every trap, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    if frame.scause & cause::INTERRUPT != 0 {
        super::interrupt(frame.scause & !cause::INTERRUPT);
        return;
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

/// The registers, four to a line, by their ABI names.
fn dump(frame: &Frame) {
    const NAMES: [&str; 32] = [
        "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8",
        "s9", "s10", "s11", "t3", "t4", "t5", "t6",
    ];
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
