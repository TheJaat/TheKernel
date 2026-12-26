//! Exceptions and interrupts: everything that takes the CPU from what
//! it was doing to the kernel, but the XTLB refill (entry.rs).
//!
//! MIPS has one entry for all of them, EBASE + 0x180 (Cause.IV clear),
//! as LoongArch and RISC-V have. The CPU notes why (Cause: the code, the
//! interrupts pending), where it was (EPC), the address at fault
//! (BadVAddr), sets Status.EXL - kernel mode, interrupts off - and
//! jumps. Two registers are the kernel's own, k0 and k1; the entry saves
//! the other 29 and HI and LO.
//!
//! # Why the registers go to a CPU's save area first
//!
//! With EXL set, a TLB miss does not go to the refill: it goes here
//! again, with EPC *not* updated - the trap being entered is lost. The
//! kernel's stacks are in xkseg, mapped by the TLB, so the entry must
//! not touch one with EXL set. So it saves everything into this CPU's
//! save area (in the image: ckseg0, no TLB), turns EXL off (interrupts
//! stay off, Status.IE clear), and only then copies the area onto the
//! stack - where a miss now goes to the refill like any other. The way
//! back is the same in reverse: the frame copied into the area with
//! interrupts off, EXL set, the registers loaded from the area, `eret`.
//! Between the two copies nothing else can use the area: interrupts are
//! off, and the refill uses k0 and k1 only.
//!
//! # From a program, and back
//!
//! A trap from a program (Status.KSU user, saved with EXL set) arrives
//! with the program's stack pointer: the frame goes on the thread's
//! kernel stack instead, which the save area names (`set_kernel_stack`,
//! at every switch). On the way back, Status's KSU and IE are the
//! frame's - the mode the trap came from, or for `enter_user_frame` the
//! mode to start in - and its other bits the CPU's as they are now (the
//! FPU's CU1, which the trap may have turned on for this thread).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::mips64::{cause, code, status};
use kernel64::smp::MAX_CPUS;

/// What the entry saves: r0 to r31 (r0's slot holds nothing, k0's and
/// k1's neither; r29's is the stack pointer before the trap), HI and LO,
/// then the four registers the CPU wrote.
#[repr(C)]
pub struct Frame {
    pub r: [u64; 32],
    pub hi: u64,
    pub lo: u64,
    pub epc: u64,
    pub status: u64,
    pub cause: u64,
    pub badvaddr: u64,
}

const FRAME: usize = core::mem::size_of::<Frame>();
const FRAME_WORDS: usize = FRAME / 8;
const _: () = assert!(FRAME % 16 == 0 && FRAME == 304);

/// A CPU's save area: a frame's words, and the thread's kernel stack
/// for a trap from a program. 512 bytes, so that the entry finds its
/// CPU's by a shift.
#[repr(C, align(512))]
pub struct SaveArea {
    words: [AtomicU64; FRAME_WORDS],
    kernel_stack: AtomicU64,
}

const AREA_SHIFT: u32 = 9;
const _: () = assert!(core::mem::size_of::<SaveArea>() == 1 << AREA_SHIFT);

/// Each CPU's save area, by its number (Context's software bits).
pub static SAVE_AREAS: [SaveArea; MAX_CPUS] =
    [const { SaveArea { words: [const { AtomicU64::new(0) }; FRAME_WORDS], kernel_stack: AtomicU64::new(0) } }; MAX_CPUS];

global_asm!(
    r#"
    .section .text
    .set push
    .set noreorder
    .set noat

    .global general_exception
general_exception:
    dmfc0   $k0, $4                 // this CPU's number: Context's
    dsrl    $k0, $k0, {cpu_shift}   // software bits (k173-8)
    dsll    $k0, $k0, {area_shift}
    lui     $k1, %hi({areas})
    daddiu  $k1, $k1, %lo({areas})
    daddu   $k0, $k0, $k1
    .irp    n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,28,29,30,31
    sd      $\n, \n * 8($k0)
    .endr
    mfhi    $k1
    sd      $k1, 256($k0)
    mflo    $k1
    sd      $k1, 264($k0)
    dmfc0   $k1, $14                // EPC
    sd      $k1, 272($k0)
    mfc0    $k1, $12                // Status
    sd      $k1, 280($k0)
    mfc0    $k1, $13                // Cause
    sd      $k1, 288($k0)
    dmfc0   $k1, $8                 // BadVAddr
    sd      $k1, 296($k0)

    // The stack: the thread's kernel stack for a program's trap, the
    // one it was on for the kernel's.
    mfc0    $k1, $12
    andi    $k1, $k1, {ksu_mask}
    beqz    $k1, 1f
    nop
    ld      $sp, {kernel_stack}($k0)
1:  daddiu  $sp, $sp, -{frame}
    move    $1, $k0

    // EXL off: kernel mode, interrupts still off. From here a TLB miss
    // is the refill's, which uses k0 and k1 - so they are not used.
    mfc0    $k1, $12
    addiu   $k0, $zero, {not_exl_ksu_ie}
    and     $k1, $k1, $k0
    mtc0    $k1, $12
    ehb

    move    $2, $sp
    addiu   $3, $zero, {frame_words}
2:  ld      $4, 0($1)
    sd      $4, 0($2)
    daddiu  $1, $1, 8
    addiu   $3, $3, -1
    bnez    $3, 2b
    daddiu  $2, $2, 8

    // No frame above a program's trap: a backtrace stops here.
    ld      $2, 280($sp)
    andi    $2, $2, {ksu_mask}
    beqz    $2, 3f
    nop
    move    $30, $zero
3:  jal     {trap}
    move    $4, $sp

    // Back where the frame says. The thread may come back here on
    // another CPU, much later: the area is found again.
    .global trap_return
trap_return:
    mfc0    $8, $12
    addiu   $9, $zero, -2
    and     $8, $8, $9
    mtc0    $8, $12                 // interrupts off
    ehb
    dmfc0   $1, $4
    dsrl    $1, $1, {cpu_shift}
    dsll    $1, $1, {area_shift}
    lui     $2, %hi({areas})
    daddiu  $2, $2, %lo({areas})
    daddu   $1, $1, $2
    move    $2, $sp
    move    $5, $1
    addiu   $3, $zero, {frame_words}
4:  ld      $4, 0($2)
    sd      $4, 0($5)
    daddiu  $2, $2, 8
    addiu   $3, $3, -1
    bnez    $3, 4b
    daddiu  $5, $5, 8

    // Status: the CPU's own, but KSU and IE from the frame, and EXL -
    // after which no TLB miss may happen: only the area is touched.
    ld      $8, 280($sp)
    andi    $8, $8, {ksu_mask} | {ie}
    mfc0    $9, $12
    addiu   $10, $zero, {not_exl_ksu_ie}
    and     $9, $9, $10
    or      $9, $9, $8
    ori     $9, $9, {exl}
    mtc0    $9, $12
    ehb
    move    $k0, $1
    ld      $k1, 272($k0)
    dmtc0   $k1, $14
    ld      $k1, 256($k0)
    mthi    $k1
    ld      $k1, 264($k0)
    mtlo    $k1
    .irp    n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,28,29,30,31
    ld      $\n, \n * 8($k0)
    .endr
    eret

    // void enter_user_frame(u64 top, u64 entry, u64 stack, u64 first, u64 second)
    //
    // Starts a program, as RISC-V's and LoongArch's: the frame a program
    // would have left at the top of this thread's kernel stack had it
    // trapped at its first instruction, then "returns" to it. Every
    // register zero but a0 and a1, sp, and t9 - the entry's address,
    // from which n64's position-independent code computes gp; EPC the
    // entry; user mode with interrupts on there.
    .global enter_user_frame
enter_user_frame:
    mfc0    $10, $12
    addiu   $11, $zero, -2
    and     $10, $10, $11
    mtc0    $10, $12
    ehb
    daddiu  $sp, $4, -{frame}
    move    $10, $sp
5:  sd      $zero, 0($10)
    daddiu  $10, $10, 8
    sltu    $11, $10, $4
    bnez    $11, 5b
    nop
    sd      $7, 4 * 8($sp)          // a0
    sd      $8, 5 * 8($sp)          // a1
    sd      $5, 25 * 8($sp)         // t9
    sd      $6, 29 * 8($sp)         // sp
    sd      $5, 272($sp)            // EPC
    addiu   $10, $zero, {ksu_user} | {ie}
    b       trap_return
    sd      $10, 280($sp)           // Status: user, interrupts on

    // ---- checks -----------------------------------------------------

    // exception_round_trip(out: *mut [u64; 28]): a known value in each
    // of r1-r25, gp, fp and ra, `break`, and what they hold afterwards,
    // written out.
    .global exception_round_trip
exception_round_trip:
    daddiu  $sp, $sp, -352
    sd      $31, 0($sp)
    sd      $30, 8($sp)
    sd      $28, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    sd      $\n, (\n - 13) * 8($sp)
    .endr
    sd      $4, 88($sp)
    .irp    n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,28,30,31
    addiu   $\n, $zero, 0xA00 + \n
    .endr
    break
    .irp    n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25
    sd      $\n, 96 + (\n - 1) * 8($sp)
    .endr
    sd      $28, 96 + 25 * 8($sp)
    sd      $30, 96 + 26 * 8($sp)
    sd      $31, 96 + 27 * 8($sp)
    ld      $4, 88($sp)
    daddiu  $1, $sp, 96
    addiu   $3, $zero, 28
6:  ld      $2, 0($1)
    sd      $2, 0($4)
    daddiu  $1, $1, 8
    addiu   $3, $3, -1
    bnez    $3, 6b
    daddiu  $4, $4, 8
    ld      $31, 0($sp)
    ld      $30, 8($sp)
    ld      $28, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    ld      $\n, (\n - 13) * 8($sp)
    .endr
    jr      $31
    daddiu  $sp, $sp, 352

    // interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 25]):
    // a known value in r2-r25 and gp while the count at `ticks` goes up
    // `wait` times - interrupts, each saving and restoring everything -
    // then what they hold, written out. ra, fp and r1 run the loop.
    .global interrupt_round_trip
interrupt_round_trip:
    daddiu  $sp, $sp, -352
    sd      $31, 0($sp)
    sd      $30, 8($sp)
    sd      $28, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    sd      $\n, (\n - 13) * 8($sp)
    .endr
    sd      $6, 88($sp)
    move    $31, $4
    ld      $30, 0($4)
    daddu   $30, $30, $5
    .irp    n, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,28
    addiu   $\n, $zero, 0xA00 + \n
    .endr
7:  ld      $1, 0($31)
    sltu    $1, $1, $30
    bnez    $1, 7b
    nop
    .irp    n, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25
    sd      $\n, 96 + (\n - 2) * 8($sp)
    .endr
    sd      $28, 96 + 24 * 8($sp)
    ld      $4, 88($sp)
    daddiu  $1, $sp, 96
    addiu   $3, $zero, 25
8:  ld      $2, 0($1)
    sd      $2, 0($4)
    daddiu  $1, $1, 8
    addiu   $3, $3, -1
    bnez    $3, 8b
    daddiu  $4, $4, 8
    ld      $31, 0($sp)
    ld      $30, 8($sp)
    ld      $28, 16($sp)
    .irp    n, 16,17,18,19,20,21,22,23
    ld      $\n, (\n - 13) * 8($sp)
    .endr
    jr      $31
    daddiu  $sp, $sp, 352

    .set pop
"#,
    frame = const FRAME,
    frame_words = const FRAME_WORDS,
    area_shift = const AREA_SHIFT,
    areas = sym SAVE_AREAS,
    cpu_shift = const kernel64::mips64::CPU_NUMBER_SHIFT,
    kernel_stack = const core::mem::offset_of!(SaveArea, kernel_stack),
    trap = sym trap,
    ksu_mask = const status::KSU_MASK,
    ksu_user = const status::KSU_USER,
    ie = const status::IE,
    exl = const status::EXL,
    not_exl_ksu_ie = const -((status::EXL | status::KSU_MASK | status::IE) as i64) - 1,
);

extern "C" {
    fn exception_round_trip(out: *mut [u64; 28]);
    fn interrupt_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 25]);
    pub fn enter_user_frame(top: u64, entry: u64, stack: u64, first: u64, second: u64) -> !;
}

/// The top of the kernel stack a program's trap on this CPU lands on:
/// the thread about to run's (threads.rs, at every switch).
pub fn set_kernel_stack(top: u64) {
    SAVE_AREAS[super::cpu()].kernel_stack.store(top, Ordering::Relaxed);
}

/// The top this CPU's area names, for `enter_user`.
pub fn kernel_stack() -> u64 {
    SAVE_AREAS[super::cpu()].kernel_stack.load(Ordering::Relaxed)
}

/// The kernel's faults on its own pages that another CPU had mapped
/// (k173-8), forgotten and run again.
pub static SPURIOUS: AtomicU64 = AtomicU64::new(0);

/// Each CPU's last spurious kernel fault - its address and EPC - and how
/// many times in a row it has come, each within a tick of the one
/// before (ports-64-jit-1, from review). A pair `flush` cannot forget
/// faults for ever, many times a tick: SPURIOUS_BOUND in a row is fatal.
/// One repeat is not - a program churning threads may get a stack
/// address again, and a CPU that refilled it invalid meanwhile faults
/// on it at the same instruction; a run of SPURIOUS_BOUND such, each
/// needing another CPU to take the page away and map it again between
/// two, within a tick each, it cannot make.
static LAST_SPURIOUS: [[AtomicU64; 4]; MAX_CPUS] =
    [const { [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)] }; MAX_CPUS];
const SPURIOUS_BOUND: u64 = 8;

/// Whether this spurious fault makes SPURIOUS_BOUND in a row on this
/// CPU (`kernel64::mips64::spurious_run`); notes it.
fn spurious_again(badvaddr: u64, epc: u64) -> bool {
    let [address, at, tick, run] = &LAST_SPURIOUS[super::cpu()];
    let now = crate::interrupts::ticks();
    let last = (address.load(Ordering::Relaxed), at.load(Ordering::Relaxed), tick.load(Ordering::Relaxed));
    let count = kernel64::mips64::spurious_run(last, run.load(Ordering::Relaxed), (badvaddr, epc, now));
    address.store(badvaddr, Ordering::Relaxed);
    at.store(epc, Ordering::Relaxed);
    tick.store(now, Ordering::Relaxed);
    run.store(count, Ordering::Relaxed);
    count >= SPURIOUS_BOUND
}

/// Breakpoints taken (`break`), for the round-trip check.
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
    let registers = (1..=25).chain([28, 30, 31]);
    out.iter().zip(registers).filter(|&(&value, n)| value != 0xA00 + n).count() as u64
}

/// Waits, with a known value in each of 25 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted_round_trip(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 25];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupt_round_trip(ticks.as_ptr(), wait, &mut out) };
    let registers = (2..=25).chain([28]);
    out.iter().zip(registers).filter(|&(&value, n)| value != 0xA00 + n).count() as u64
}

impl Frame {
    /// Whether the trap came from a program (Status.KSU user).
    fn from_program(&self) -> bool {
        status::from_user(self.status)
    }

    fn code(&self) -> u64 {
        cause::code(self.cause)
    }
}

/// Every exception and interrupt, after the entry saved the registers.
extern "C" fn trap(frame: &mut Frame) {
    let which = frame.code();
    if which == code::INTERRUPT {
        // The profiler's sample (K140), as on the other CPUs.
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.epc);
        frame.epc = super::skip_idle_wait(frame.epc);
        let let_in = (frame.status & status::IM_MASK) >> status::IM_SHIFT;
        super::interrupt(cause::pending(frame.cause) & let_in);
        if frame.from_program() {
            crate::signals::on_return(frame);
        }
        return;
    }
    if frame.from_program() {
        return from_program(frame);
    }
    match which {
        code::BREAK if !cause::in_delay_slot(frame.cause) => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.epc += 4;
        }
        // A pair the refill wrote invalid before another CPU mapped the
        // page (k173-8): mappings added are not sent to the other CPUs,
        // so the kernel's tables are asked - mapped there, the pair is
        // forgotten and the access runs again.
        _ if code::is_page_fault(which)
            && kernel64::mips64::is_kernel_mapped(frame.badvaddr)
            && super::mmu::cpu_translate(frame.badvaddr, code::is_write(which)).is_some()
            && !spurious_again(frame.badvaddr, frame.epc) =>
        {
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
            super::mmu::flush(frame.badvaddr);
        }
        _ => fatal(frame),
    }
}

/// A program's exception, as RISC-V's and LoongArch's, case by case.
fn from_program(frame: &mut Frame) {
    let which = frame.code();
    // `syscall`: the number in v0, the arguments in a0 to a5, the
    // answer in v0 (k173-1's convention). EPC is the `syscall`; it is
    // never in a delay slot (the C library's and taaj's are inline
    // assembly, which LLVM does not move into one).
    if which == code::SYSCALL && !cause::in_delay_slot(frame.cause) {
        frame.epc += 4;
        if frame.r[2] == abi::call::SIGNAL_RETURN {
            let context = frame.r[4];
            crate::signals::return_from(frame, context);
            crate::signals::on_return(frame);
            return;
        }
        let mut args = [frame.r[4], frame.r[5], frame.r[6], frame.r[7], frame.r[8], frame.r[9]];
        let number = frame.r[2];
        frame.r[2] = crate::syscall::dispatch_returning_args(number, &mut args);
        // A register message's answer (K251, abi::regs; ports-64-jit-1):
        // back in a1 to a5 (r5 to r9).
        if crate::syscall::returns_args(number) {
            frame.r[5..10].copy_from_slice(&args[1..6]);
        }
        crate::signals::deliver_pending(frame);
        return;
    }
    // Its first floating-point instruction, with the FPU off (CU1
    // clear): the FP registers cleared and turned on, and the
    // instruction run again (context.rs).
    if which == code::COPROCESSOR_UNUSABLE && cause::coprocessor(frame.cause) == 1 && super::context::fp_first_use() {
        crate::signals::on_return(frame);
        return;
    }
    // `rdhwr $rt, $29`, the thread pointer, on a core without UserLocal:
    // answered from the thread's record, as the hardware would.
    if which == code::RESERVED_INSTRUCTION && !cause::in_delay_slot(frame.cause) {
        if let Some(register) = read_instruction(frame.epc).and_then(kernel64::mips64::rdhwr_user_local) {
            if register != 0 {
                frame.r[register as usize] = crate::threads::pointer();
            }
            frame.epc += 4;
            crate::signals::on_return(frame);
            return;
        }
    }
    if which == code::BREAK && crate::debug::breakpoint(frame.epc) {
        crate::signals::on_return(frame);
        return;
    }
    // No page, or a write to a page not writable (yet): filled or
    // copied, and run again.
    if code::is_page_fault(which) {
        match crate::process::fault_in(frame.badvaddr, code::is_write(which)) {
            crate::process::Fault::Filled => {
                // The pair as the refill wrote it may still be in the TLB,
                // invalid: kept under this process's ASID since the page
                // was mapped by someone else (k173-5) - forgotten, so the
                // refill reads the tables again.
                super::mmu::flush(frame.badvaddr);
                crate::signals::on_return(frame);
                return;
            }
            crate::process::Fault::NotOurs => {}
            fault => {
                kprintln!("[process] {} at {:#x}, for {:#x}", code::name(which), frame.epc, frame.badvaddr);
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
    kprintln!("[process] {name} at {:#x} in user mode, address {:#x}", frame.epc, frame.badvaddr);
    let what = alloc::format!("{name} at {:#x}, address {:#x}", frame.epc, frame.badvaddr);
    let mut registers = [("", 0u64); 35];
    registers[0] = ("pc", frame.epc);
    registers[1] = ("sp", frame.r[29]);
    registers[2] = ("status", frame.status);
    registers[3] = ("cause", frame.cause);
    for n in 1..32 {
        registers[3 + n] = (NAMES[n], frame.r[n]);
    }
    crate::process::report_current(&what, &registers, frame.r[29]);
    crate::process::kill_current(name);
}

/// The instruction at a program's `pc`, if its page is mapped and
/// readable: through the program's tables (the current ones), as the
/// CPU just fetched it.
fn read_instruction(pc: u64) -> Option<u32> {
    if !pc.is_multiple_of(4) || pc >= abi::USER_END {
        return None;
    }
    // A word in memory, in the CPU's own (little-endian) order.
    crate::process::read_user_word(pc).ok()
}

/// A program's registers as a signal's context, and back: r1 to r31 in
/// `registers` (r29 also as `sp`), EPC as `pc`. Nothing of Status is
/// taken back: a handler cannot make its program return in kernel mode.
impl crate::signals::UserFrame for Frame {
    fn context(&self) -> abi::signal::Context {
        let mut context = abi::signal::Context::zeroed();
        context.registers.copy_from_slice(&self.r[1..]);
        context.sp = self.r[29];
        context.pc = self.epc;
        context
    }

    fn restore(&mut self, context: &abi::signal::Context) {
        self.r[1..].copy_from_slice(&context.registers);
        self.r[29] = context.sp;
        self.epc = context.pc;
    }

    /// The handler starts at `entry` with t9 holding it too: n64's
    /// position-independent code computes gp from t9.
    fn enter(&mut self, entry: u64, stack: u64, signal: u64, context: u64) {
        self.epc = entry;
        self.r[25] = entry;
        self.r[29] = stack;
        self.r[4] = signal;
        self.r[5] = context;
    }

    fn stack(&self) -> u64 {
        self.r[29]
    }

    // No single-step for a program here: STEP answers UnknownCall on
    // MIPS (debug.rs), as on LoongArch.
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
        "[cpu] {} in the kernel at {:#x}, address {:#x} (cause {:#x}, status {:#x})",
        code::name(frame.code()),
        frame.epc,
        frame.badvaddr,
        frame.cause,
        frame.status
    );
    dump(frame);
    // The place and ra; no walk (mod.rs, `frame_pointer`).
    crate::backtrace::report(Some(frame.epc), Some(frame.r[31]), 0);
    crate::arch::halt_forever()
}

/// The registers' ABI names (n64), r0 to r31.
const NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "t0", "t1", "t2", "t3", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1",
    "gp", "sp", "fp", "ra",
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

/// Whether interrupts are on (Status.IE), for mod.rs.
pub fn status() -> u64 {
    let value: u64;
    // SAFETY: reading Status changes nothing.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $12", ".set pop", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}
