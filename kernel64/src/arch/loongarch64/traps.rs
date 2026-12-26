//! Exceptions and interrupts: everything that takes the CPU from what
//! it was doing to the kernel, but the TLB refill (entry.rs).
//!
//! LoongArch has one entry for all of them (`EENTRY`, with ECFG.VS 0),
//! as RISC-V has. The CPU notes why (`ESTAT`: the code, and which
//! interrupts are pending), where it was (`ERA`), the address at fault
//! (`BADV`), and the mode it was in (`PRMD`: the privilege level and
//! the interrupt flag), turns interrupts off, goes to privilege 0 and
//! jumps. Saving the registers is the entry's work, below: all 31 onto
//! the stack, then Rust, then all back and `ertn`, which puts PRMD's
//! mode back.
//!
//! # From a program, and back
//!
//! A trap from a program (PRMD.PPLV 3) arrives with the program's stack
//! pointer and thread pointer, neither of which the kernel may use. The
//! entry's first instruction puts t0 in SAVE0, and PRMD says whose trap
//! it is. From a program, SAVE1 - this CPU's block (`CpuBlock`), set
//! once by `init` and never changed - gives the thread's kernel stack
//! and the CPU's number for tp. No program runs yet on LoongArch (the
//! port contract's step 6): that half is written and wired
//! (`syscall::enter_user`, the FP registers kept), not yet run - no
//! program is built for LoongArch.
//!
//! # A stack that has run out
//!
//! As on RISC-V: a trap from the kernel taken with the stack pointer in
//! the bottom two pages of a stack slot is handled on a stack of its
//! own, to say what happened.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::loongarch64::{code, crmd, csr, estat};
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::smp::MAX_CPUS;

use crate::mm::STACK_SLOT;

/// As RISC-V's: the guard and the page above it, a power of two.
pub const OVERFLOW_MARGIN: u64 = {
    let two_pages = 2 * PAGE_SIZE;
    if two_pages <= STACK_SLOT / 2 { two_pages } else { STACK_SLOT / 2 }
};
const OVERFLOW_MASK: u64 = (STACK_SLOT - 1) & !(OVERFLOW_MARGIN - 1);
const _: () = assert!(OVERFLOW_MARGIN.is_power_of_two() && STACK_SLOT.is_power_of_two());

/// What the entry saves: r0 to r31 (r0's slot holds nothing; r3's holds
/// the stack pointer before the trap), then the four registers the CPU
/// wrote.
#[repr(C)]
pub struct Frame {
    pub r: [u64; 32],
    pub era: u64,
    pub prmd: u64,
    pub estat: u64,
    pub badv: u64,
}

const FRAME: usize = core::mem::size_of::<Frame>();
const _: () = assert!(FRAME % 16 == 0 && FRAME == 288);

global_asm!(
    r#"
    .section .text
    .balign {entry_align}           // EENTRY's low twelve bits are not an address
    .global trap_entry
trap_entry:
    csrwr       $t0, {save0}
    csrrd       $t0, {prmd}
    andi        $t0, $t0, {plv_mask}
    bnez        $t0, .Lfrom_program

    // The kernel's. Its stack first: in the bottom of a slot, it has run out.
    li.d        $t0, {overflow_mask}
    and         $t0, $t0, $sp
    beqz        $t0, .Loverflow
    csrrd       $t0, {save0}
    addi.d      $sp, $sp, -{frame}
    st.d        $zero, $sp, 0
    st.d        $r1, $sp, 8
    st.d        $r2, $sp, 16
    .irp        n, 4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    st.d        $r\n, $sp, \n * 8
    .endr
    addi.d      $t0, $sp, {frame}
    st.d        $t0, $sp, 24
    b           .Lsaved

.Lfrom_program:
    // This CPU's block (SAVE1): the thread's kernel stack, where the
    // frame goes; the CPU's number, for tp.
    csrrd       $t0, {save1}
    st.d        $sp, $t0, {block_scratch}
    ld.d        $sp, $t0, {block_stack}
    addi.d      $sp, $sp, -{frame}
    st.d        $zero, $sp, 0
    st.d        $r1, $sp, 8
    st.d        $r2, $sp, 16            // the program's tp: its thread's own
    .irp        n, 4,5,6,7,8,9,10,11,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    st.d        $r\n, $sp, \n * 8
    .endr
    csrrd       $t1, {save0}
    st.d        $t1, $sp, 12 * 8        // t0
    ld.d        $t1, $t0, {block_scratch}
    st.d        $t1, $sp, 24            // sp
    ld.d        $tp, $t0, {block_cpu}
    // No frame above: a backtrace stops here, not in the program.
    move        $fp, $zero

.Lsaved:
    csrrd       $t0, {era}
    st.d        $t0, $sp, 256
    csrrd       $t0, {prmd}
    st.d        $t0, $sp, 264
    csrrd       $t0, {estat}
    st.d        $t0, $sp, 272
    csrrd       $t0, {badv}
    st.d        $t0, $sp, 280
    move        $a0, $sp
    bl          {trap}

    // Back where the frame says: PRMD's PPLV, the mode the trap came
    // from (or, for `enter_user_frame`, the mode to start in). The
    // thread may come back here on another CPU, much later: ERA and
    // PRMD are the thread's, from its frame; tp is the CPU's, and stays
    // - but for a program, whose own is in the frame.
.Lreturn:
    ld.d        $t0, $sp, 264
    csrwr       $t0, {prmd}
    ld.d        $t0, $sp, 256
    csrwr       $t0, {era}
    ld.d        $t0, $sp, 264
    andi        $t0, $t0, {plv_mask}
    bnez        $t0, .Lto_program
    ld.d        $r1, $sp, 8
    .irp        n, 4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld.d        $r\n, $sp, \n * 8
    .endr
    addi.d      $sp, $sp, {frame}
    ertn

.Lto_program:
    ld.d        $r1, $sp, 8
    ld.d        $r2, $sp, 16
    .irp        n, 4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld.d        $r\n, $sp, \n * 8
    .endr
    ld.d        $sp, $sp, 24
    ertn

    // void enter_user_frame(u64 top, u64 entry, u64 stack, u64 first, u64 second, u64 pointer)
    //
    // Starts a program, as RISC-V's: the frame a program would have
    // left at the top of this thread's kernel stack had it trapped at
    // its first instruction, then "returns" to it. Every register zero
    // but a0 and a1, sp and tp; ERA the entry; PRMD privilege 3 with
    // interrupts on there.
    .global enter_user_frame
enter_user_frame:
    li.d        $t0, {ie}
    csrxchg     $zero, $t0, {crmd}
    addi.d      $sp, $a0, -{frame}
    move        $t0, $sp
1:  st.d        $zero, $t0, 0
    addi.d      $t0, $t0, 8
    bltu        $t0, $a0, 1b
    st.d        $a3, $sp, 32            // a0
    st.d        $a4, $sp, 40            // a1
    st.d        $a2, $sp, 24            // sp
    st.d        $a5, $sp, 16            // tp
    st.d        $a1, $sp, 256           // era
    li.d        $t0, {user_prmd}
    st.d        $t0, $sp, 264
    b           .Lreturn

.Loverflow:
    // The stack has run out: say so from a stack that has not - this
    // CPU's own (`OVERFLOW_TOPS[tp]`), or the image's.
    move        $a0, $sp
    li.d        $t0, {max_cpus}
    bgeu        $tp, $t0, 2f
    la.pcrel    $t0, {tops}
    alsl.d      $t0, $tp, $t0, 3
    ld.d        $sp, $t0, 0
    bnez        $sp, 3f
2:  la.pcrel    $sp, overflow_stack_top
3:
    csrrd       $a1, {era}
    csrrd       $a2, {estat}
    csrrd       $a3, {badv}
    bl          {ran_out}
1:  idle        0
    b           1b

    // ---- checks -----------------------------------------------------

    // exception_round_trip(out: *mut [u64; 28]): a known value in each
    // of r4 to r31, `break 0`, and what they hold afterwards, written out.
    .global exception_round_trip
exception_round_trip:
    addi.d      $sp, $sp, -352
    st.d        $ra, $sp, 0
    st.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    st.d        $s\n, $sp, (\n + 2) * 8
    .endr
    st.d        $a0, $sp, 88
    .irp        n, 4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    li.d        $r\n, 0xA00 + \n
    .endr
    break       0
    .irp        n, 4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    st.d        $r\n, $sp, 96 + (\n - 4) * 8
    .endr
    ld.d        $a0, $sp, 88
    addi.d      $t0, $sp, 96
    li.d        $t1, 28
2:  ld.d        $t2, $t0, 0
    st.d        $t2, $a0, 0
    addi.d      $t0, $t0, 8
    addi.d      $a0, $a0, 8
    addi.d      $t1, $t1, -1
    bnez        $t1, 2b
    ld.d        $ra, $sp, 0
    ld.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    ld.d        $s\n, $sp, (\n + 2) * 8
    .endr
    addi.d      $sp, $sp, 352
    jr          $ra

    // interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 26]):
    // a known value in r4-r11, r13-r20 and r22-r31 while the count at
    // `ticks` goes up `wait` times - interrupts, each saving and
    // restoring everything - then what they hold, written out. ra, r21
    // and t0 (r12) run the loop; tp is the CPU's and is not touched.
    .global interrupt_round_trip
interrupt_round_trip:
    addi.d      $sp, $sp, -352
    st.d        $ra, $sp, 0
    st.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    st.d        $s\n, $sp, (\n + 2) * 8
    .endr
    st.d        $a2, $sp, 88
    st.d        $r21, $sp, 336
    move        $ra, $a0
    ld.d        $r21, $a0, 0
    add.d       $r21, $r21, $a1
    .irp        n, 4,5,6,7,8,9,10,11,13,14,15,16,17,18,19,20,22,23,24,25,26,27,28,29,30,31
    li.d        $r\n, 0xA00 + \n
    .endr
3:  ld.d        $t0, $ra, 0
    bltu        $t0, $r21, 3b
    .irp        n, 4,5,6,7,8,9,10,11
    st.d        $r\n, $sp, 96 + (\n - 4) * 8
    .endr
    .irp        n, 13,14,15,16,17,18,19,20
    st.d        $r\n, $sp, 96 + (\n - 5) * 8
    .endr
    .irp        n, 22,23,24,25,26,27,28,29,30,31
    st.d        $r\n, $sp, 96 + (\n - 6) * 8
    .endr
    ld.d        $a0, $sp, 88
    addi.d      $t0, $sp, 96
    li.d        $t1, 26
4:  ld.d        $t2, $t0, 0
    st.d        $t2, $a0, 0
    addi.d      $t0, $t0, 8
    addi.d      $a0, $a0, 8
    addi.d      $t1, $t1, -1
    bnez        $t1, 4b
    ld.d        $r21, $sp, 336
    ld.d        $ra, $sp, 0
    ld.d        $fp, $sp, 8
    .irp        n, 0,1,2,3,4,5,6,7,8
    ld.d        $s\n, $sp, (\n + 2) * 8
    .endr
    addi.d      $sp, $sp, 352
    jr          $ra
"#,
    frame = const FRAME,
    entry_align = const kernel64::loongarch64::ENTRY_ALIGN,
    overflow_mask = const OVERFLOW_MASK,
    trap = sym trap,
    ran_out = sym stack_ran_out,
    tops = sym OVERFLOW_TOPS,
    max_cpus = const MAX_CPUS,
    block_stack = const core::mem::offset_of!(CpuBlock, kernel_stack),
    block_cpu = const core::mem::offset_of!(CpuBlock, cpu),
    block_scratch = const core::mem::offset_of!(CpuBlock, scratch),
    save0 = const csr::SAVE0,
    save1 = const csr::SAVE1,
    prmd = const csr::PRMD,
    era = const csr::ERA,
    estat = const csr::ESTAT,
    badv = const csr::BADV,
    crmd = const csr::CRMD,
    plv_mask = const crmd::PPLV_MASK,
    ie = const crmd::IE,
    user_prmd = const crmd::PLV_USER | crmd::PIE,
);

/// What a CPU's trap entry needs when a program was running: the kernel
/// stack of the thread, the CPU's number for tp, and a word to keep the
/// program's sp in while it works. SAVE1 points at it, always.
#[repr(C)]
pub struct CpuBlock {
    kernel_stack: AtomicU64,
    cpu: AtomicU64,
    scratch: AtomicU64,
    unused: AtomicU64,
}

/// Each CPU's block, by the kernel's number for it.
pub static CPU_BLOCKS: [CpuBlock; MAX_CPUS] = [const {
    CpuBlock { kernel_stack: AtomicU64::new(0), cpu: AtomicU64::new(0), scratch: AtomicU64::new(0), unused: AtomicU64::new(0) }
}; MAX_CPUS];

/// The top of the kernel stack a program's trap on this CPU lands on:
/// the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    CPU_BLOCKS[super::cpu()].kernel_stack.store(top, Ordering::Relaxed);
}

/// The top this CPU's block names, for `enter_user`.
pub fn kernel_stack() -> u64 {
    CPU_BLOCKS[super::cpu()].kernel_stack.load(Ordering::Relaxed)
}

/// Each CPU's stack for a stack that has run out: the top, or 0 for
/// the image's one (`overflow_stack_top`, entry.rs - the boot CPU's).
pub static OVERFLOW_TOPS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

extern "C" {
    static trap_entry: u8;
    fn exception_round_trip(out: *mut [u64; 28]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 26]);
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64, pointer: u64) -> !;
}

/// Points the CPU at the entry; SAVE1 at its block; every exception to
/// the one entry (ECFG.VS 0), no interrupt line let in yet.
///
/// # Safety
/// Once per CPU, before interrupts are let in.
pub unsafe fn init() {
    let block = &CPU_BLOCKS[super::cpu()];
    block.cpu.store(super::cpu() as u64, Ordering::Relaxed);
    // SAFETY: the entry is aligned as EENTRY needs; the block lives for ever.
    unsafe {
        asm!(
            "csrwr {entry}, {eentry}",
            "csrwr {block}, {save1}",
            "csrwr $zero, {ecfg}",
            entry = inout(reg) &raw const trap_entry as u64 => _,
            block = inout(reg) block as *const CpuBlock as u64 => _,
            eentry = const csr::EENTRY,
            save1 = const csr::SAVE1,
            ecfg = const csr::ECFG,
            options(nostack),
        )
    };
}

/// Breakpoints taken (`break 0`), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a breakpoint with a known value in each of 28 registers and
/// returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 28];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to, and writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != 0xA00 + n as u64 + 4).count() as u64
}

/// Waits, with a known value in each of 26 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 26];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupt_round_trip(ticks.as_ptr(), wait, &mut out) };
    let registers = (4..=11).chain(13..=20).chain(22..=31);
    out.iter().zip(registers).filter(|&(&value, n)| value != 0xA00 + n).count() as u64
}

impl Frame {
    /// Whether the trap came from a program (PRMD.PPLV not 0).
    fn from_program(&self) -> bool {
        self.prmd & crmd::PPLV_MASK != 0
    }
}

/// Every exception and interrupt, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    let which = estat::code(frame.estat);
    if which == code::INTERRUPT {
        // The profiler's sample (K140), as on the other CPUs.
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.era);
        super::interrupt(estat::pending(frame.estat));
        if frame.from_program() {
            crate::signals::on_return(frame);
        }
        return;
    }
    if frame.from_program() {
        return from_program(frame);
    }
    match which {
        code::BREAK => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.era += 4;
        }
        _ => fatal(frame),
    }
}

/// A program's exception, as RISC-V's (traps.rs there), case by case.
/// Not run yet: no program is built for LoongArch (step 6's other half).
fn from_program(frame: &mut Frame) {
    let which = estat::code(frame.estat);
    // `syscall 0`: the number in a7, the arguments in a0 to a5, the
    // answer in a0 - the LoongArch convention. ERA is the `syscall`.
    if which == code::SYSCALL {
        frame.era += 4;
        if frame.r[11] == abi::call::SIGNAL_RETURN {
            let context = frame.r[4];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [frame.r[4], frame.r[5], frame.r[6], frame.r[7], frame.r[8], frame.r[9]];
        let number = frame.r[11];
        frame.r[4] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs): back in a1 to a5.
        if crate::syscall::returns_args(number) {
            frame.r[5..10].copy_from_slice(&args[1..6]);
        }
        // THREAD_POINTER: the program's own tp, restored from this frame.
        if number == abi::call::THREAD_POINTER && frame.r[4] == 0 {
            frame.r[2] = args[0];
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first floating-point instruction, with the FPU off: the FP
    // registers cleared and turned on, and the instruction run again
    // (context.rs). With the FPU on, it is not ours to answer: SIGILL
    // below.
    if which == code::FPU_DISABLED && super::context::fp_first_use() {
        crate::signals::on_return(frame);
        return;
    }
    if which == code::BREAK && crate::debug::breakpoint(frame.era) {
        crate::signals::on_return(frame);
        return;
    }
    // No page, or a write to a page not writable (yet): filled or
    // copied, and run again. A fetch only for a program's code not read
    // from its file yet (J29 part 2, `fetch_in`).
    if matches!(which, code::PAGE_INVALID_LOAD | code::PAGE_INVALID_STORE | code::PAGE_MODIFIED | code::PAGE_INVALID_FETCH) {
        let fault = if which == code::PAGE_INVALID_FETCH { crate::process::fetch_in(frame.badv) } else { crate::process::fault_in(frame.badv, code::is_write(which)) };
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
                kprintln!("[process] {} at {:#x}, for {:#x}", code::name(which), frame.era, frame.badv);
                crate::process::out_of_memory(fault);
            }
        }
    }
    let signal = code::signal(which);
    if let Some(entry) = crate::process::fault_signal(signal) {
        crate::signals::deliver(frame, signal, entry);
        return;
    }
    let name = code::name(which);
    kprintln!("[process] {name} at {:#x} in user mode, address {:#x}", frame.era, frame.badv);
    let what = alloc::format!("{name} at {:#x}, address {:#x}", frame.era, frame.badv);
    let mut registers = [("", 0u64); 34];
    registers[0] = ("pc", frame.era);
    registers[1] = ("sp", frame.r[3]);
    registers[2] = ("prmd", frame.prmd);
    for n in 1..32 {
        registers[2 + n] = (NAMES[n], frame.r[n]);
    }
    crate::process::report_current(&what, &registers, frame.r[3]);
    crate::process::kill_current(name);
}

/// A program's registers as a signal's context, and back: r1 to r31 in
/// `registers` (r3 also as `sp`), ERA as `pc`. Nothing of PRMD is taken
/// back: a handler cannot make its program return at privilege 0.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers.copy_from_slice(&self.r[1..]);
        context.sp = self.r[3];
        context.pc = self.era;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        self.r[1..].copy_from_slice(&context.registers);
        self.r[3] = context.sp;
        self.era = context.pc;
    }

    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.era = entry;
        self.r[3] = stack;
        self.r[4] = signal;
        self.r[5] = context;
    }

    fn stack(&self) -> u64 {
        self.r[3]
    }

    // No single-step for a program here yet: the debugger's STEP
    // answers UnknownCall on LoongArch (debug.rs), so nothing asks.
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
        "[cpu] {} in the kernel at {:#x}, address {:#x} (estat {:#x}, prmd {:#x})",
        code::name(estat::code(frame.estat)),
        frame.era,
        frame.badv,
        frame.estat,
        frame.prmd
    );
    dump(frame);
    crate::backtrace::report(Some(frame.era), Some(frame.r[1]), frame.r[22]);
    crate::arch::halt_forever()
}

/// The registers' ABI names, r0 to r31.
const NAMES: [&str; 32] = [
    "zero", "ra", "tp", "sp", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "r21", "fp", "s0", "s1", "s2",
    "s3", "s4", "s5", "s6", "s7", "s8",
];

/// The registers, four to a line, by their ABI names.
fn dump(frame: &Frame) {
    for row in (0..32).step_by(4) {
        kprintln!(
            "    {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}  {:>4} {:#018x}",
            NAMES[row],
            frame.r[row],
            NAMES[row + 1],
            frame.r[row + 1],
            NAMES[row + 2],
            frame.r[row + 2],
            NAMES[row + 3],
            frame.r[row + 3]
        );
    }
}

/// A trap arrived with the stack pointer at `sp`, in the bottom two
/// pages of its slot: the stack has run out, or is about to.
extern "C" fn stack_ran_out(sp: u64, era: u64, estat: u64, badv: u64) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: as in `fatal`.
    unsafe { crate::console::break_lock() };
    let guard = crate::mm::kernel_layout().stack_guard;
    let in_guard = (guard..guard + PAGE_SIZE).contains(&badv) || crate::mm::is_stack_guard(badv);
    kprintln!();
    kprintln!(
        "[cpu] kernel stack overflow: {} at {era:#x}, address {badv:#x}{}, stack pointer {sp:#x}",
        code::name(estat::code(estat)),
        if in_guard { " (the stack's guard page)" } else { "" }
    );
    crate::arch::halt_forever()
}
