//! The floating-point and vector registers are each thread's own
//! (hardfloat-1): checked at every boot, with the registers themselves,
//! not by reading the switch's code.
//!
//! User programs are built hard float: every one keeps numbers in the
//! XMM (x86_64) or V (AArch64) registers and counts on them across any
//! interrupt. The switch saves and loads them (arch/*/context.rs); this
//! proves it on the machine:
//!
//! - **A new thread starts clean:** spawned after another thread filled
//!   the registers, it finds the reset state - every vector register 0,
//!   MXCSR 0x1F80 and the x87 control word 0x037F on the PC, FPCR and
//!   FPSR 0 on AArch64 - not what the other left. On RISC-V (K169) it
//!   finds them off (sstatus.FS), and zeroed when turned on.
//! - **Two threads keep their own across preemption:** both pinned to
//!   CPU 0, never yielding, each with its own values in every register
//!   and a different rounding mode. The timer takes the CPU from one and
//!   gives it to the other; a thread sees the other's counter move only
//!   after it was switched out and back, and then checks every register.
//!
//! The kernel itself is built soft float, so nothing between `load` and
//! `store` here - the loop, the atomics, the interrupts that come - may
//! touch these registers; only a switch that failed to save them could.
//! A kernel without the save fails this (hardfloat-1's journal entry:
//! the save taken out in a scratch build, the boot stopped here).

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{arch, threads};

/// The registers, as `load` and `store` read and write them: every
/// vector register (16 on the PC, 32 on AArch64; 128 bits each), then
/// two control words - MXCSR and the x87 control word on the PC, FPCR
/// and FPSR on AArch64.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State {
    v: [[u64; 2]; 32],
    control: [u64; 2],
}

#[cfg(target_arch = "x86_64")]
const VECTORS: usize = 16;
/// i686 (K175): xmm0-xmm7, all 32-bit mode has.
#[cfg(target_arch = "x86")]
const VECTORS: usize = 8;
#[cfg(target_arch = "aarch64")]
const VECTORS: usize = 32;
/// RISC-V (K169): f0-f31, 64 bits each - the second word of each stays 0.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
const VECTORS: usize = 32;
/// ARMv7-A (K175, k175-armv7-1): d0-d31 as 16 pairs (q0-q15). A VFP
/// with 16 d registers only would keep half: the Cortex-A15 has 32.
#[cfg(target_arch = "arm")]
const VECTORS: usize = 16;

#[cfg(not(target_arch = "s390x"))]
fn vectors() -> usize {
    VECTORS
}

/// s390x (K172, k172-6): v0-v31 where the kernel turned the vector
/// facility on; else f0-f15, v0-v15's left halves - the second word of
/// each stays 0, as on RISC-V.
#[cfg(target_arch = "s390x")]
fn vectors() -> usize {
    if arch::context::vectors_on() {
        32
    } else {
        16
    }
}

/// What a thread starts with: the reset state.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
const RESET: [u64; 2] = [0x1F80, 0x037F];
#[cfg(target_arch = "aarch64")]
const RESET: [u64; 2] = [0, 0];
/// RISC-V: fcsr 0 (round to nearest, no flag), as the kernel sets it
/// when a thread first uses the registers.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
const RESET: [u64; 2] = [0, 0];
/// ARMv7-A: FPSCR 0, as context.rs's first frame has it.
#[cfg(target_arch = "arm")]
const RESET: [u64; 2] = [0, 0];
/// s390x: an FPC of 0, as a thread's record starts.
#[cfg(target_arch = "s390x")]
const RESET: [u64; 2] = [0, 0];

/// Thread `seed`'s values: each register different, and different from
/// the other thread's; its own rounding mode (round down for 1, up for
/// 2) - in MXCSR and the x87's control word, or FPCR - and, on AArch64,
/// FPSR's cumulative flags.
fn values(seed: u64) -> State {
    let mut v = [[0; 2]; 32];
    for (i, r) in v.iter_mut().enumerate().take(vectors()) {
        let x = (seed << 56) | (0x5EED_0000 + i as u64) | (seed << 32);
        *r = [x, !x];
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    let control = [0x1F80 | (seed << 13), 0x037F | (seed << 10)];
    #[cfg(target_arch = "aarch64")]
    let control = [seed << 22, seed];
    // RISC-V: fcsr - the rounding mode in bits 5-7 (1 toward zero, 2
    // down) and a flag of its own in bits 0-4; one register only.
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
    let control = [(seed << 5) | seed, 0];
    // ARMv7-A: FPSCR - the rounding mode in bits 22-23, as AArch64's
    // FPCR, and the cumulative flags in bits 0-4, as its FPSR.
    #[cfg(target_arch = "arm")]
    let control = [(seed << 22) | seed, 0];
    #[cfg(target_arch = "arm")]
    for r in v.iter_mut().skip(VECTORS) {
        *r = [0, 0];
    }
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
    for r in v.iter_mut() {
        r[1] = 0;
    }
    // s390x: the FPC, stored as its word (the first 4 bytes of the
    // first control word) - the rounding mode in its last bits (1 toward
    // zero, 2 up) and a flag of its own (inexact, underflow).
    #[cfg(target_arch = "s390x")]
    let control = [(seed | seed << 19) << 32, 0];
    #[cfg(target_arch = "s390x")]
    if !arch::context::vectors_on() {
        for r in v.iter_mut() {
            r[1] = 0;
        }
    }
    State { v, control }
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .global selftest_fpu_load
selftest_fpu_load:
    movdqu xmm0, [rdi]
    movdqu xmm1, [rdi + 16]
    movdqu xmm2, [rdi + 32]
    movdqu xmm3, [rdi + 48]
    movdqu xmm4, [rdi + 64]
    movdqu xmm5, [rdi + 80]
    movdqu xmm6, [rdi + 96]
    movdqu xmm7, [rdi + 112]
    movdqu xmm8, [rdi + 128]
    movdqu xmm9, [rdi + 144]
    movdqu xmm10, [rdi + 160]
    movdqu xmm11, [rdi + 176]
    movdqu xmm12, [rdi + 192]
    movdqu xmm13, [rdi + 208]
    movdqu xmm14, [rdi + 224]
    movdqu xmm15, [rdi + 240]
    ldmxcsr [rdi + 512]
    fldcw [rdi + 520]
    ret

    .global selftest_fpu_store
selftest_fpu_store:
    movdqu [rdi], xmm0
    movdqu [rdi + 16], xmm1
    movdqu [rdi + 32], xmm2
    movdqu [rdi + 48], xmm3
    movdqu [rdi + 64], xmm4
    movdqu [rdi + 80], xmm5
    movdqu [rdi + 96], xmm6
    movdqu [rdi + 112], xmm7
    movdqu [rdi + 128], xmm8
    movdqu [rdi + 144], xmm9
    movdqu [rdi + 160], xmm10
    movdqu [rdi + 176], xmm11
    movdqu [rdi + 192], xmm12
    movdqu [rdi + 208], xmm13
    movdqu [rdi + 224], xmm14
    movdqu [rdi + 240], xmm15
    mov qword ptr [rdi + 512], 0
    mov qword ptr [rdi + 520], 0
    stmxcsr [rdi + 512]
    fnstcw [rdi + 520]
    ret
"#
);

// i686 (K175): x86_64's, for xmm0-xmm7, the State's address the cdecl
// argument at [esp + 4].
#[cfg(target_arch = "x86")]
core::arch::global_asm!(
    r#"
    .section .text
    .global selftest_fpu_load
selftest_fpu_load:
    mov eax, [esp + 4]
    movdqu xmm0, [eax]
    movdqu xmm1, [eax + 16]
    movdqu xmm2, [eax + 32]
    movdqu xmm3, [eax + 48]
    movdqu xmm4, [eax + 64]
    movdqu xmm5, [eax + 80]
    movdqu xmm6, [eax + 96]
    movdqu xmm7, [eax + 112]
    ldmxcsr [eax + 512]
    fldcw [eax + 520]
    ret

    .global selftest_fpu_store
selftest_fpu_store:
    mov eax, [esp + 4]
    movdqu [eax], xmm0
    movdqu [eax + 16], xmm1
    movdqu [eax + 32], xmm2
    movdqu [eax + 48], xmm3
    movdqu [eax + 64], xmm4
    movdqu [eax + 80], xmm5
    movdqu [eax + 96], xmm6
    movdqu [eax + 112], xmm7
    mov dword ptr [eax + 512], 0
    mov dword ptr [eax + 516], 0
    mov dword ptr [eax + 520], 0
    mov dword ptr [eax + 524], 0
    stmxcsr [eax + 512]
    fnstcw [eax + 520]
    ret
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text
    .arch_extension fp
    .arch_extension simd
    .global selftest_fpu_load
selftest_fpu_load:
    ldp q0, q1, [x0, #0]
    ldp q2, q3, [x0, #32]
    ldp q4, q5, [x0, #64]
    ldp q6, q7, [x0, #96]
    ldp q8, q9, [x0, #128]
    ldp q10, q11, [x0, #160]
    ldp q12, q13, [x0, #192]
    ldp q14, q15, [x0, #224]
    ldp q16, q17, [x0, #256]
    ldp q18, q19, [x0, #288]
    ldp q20, q21, [x0, #320]
    ldp q22, q23, [x0, #352]
    ldp q24, q25, [x0, #384]
    ldp q26, q27, [x0, #416]
    ldp q28, q29, [x0, #448]
    ldp q30, q31, [x0, #480]
    ldr x1, [x0, #512]
    msr fpcr, x1
    ldr x1, [x0, #520]
    msr fpsr, x1
    ret

    .global selftest_fpu_store
selftest_fpu_store:
    stp q0, q1, [x0, #0]
    stp q2, q3, [x0, #32]
    stp q4, q5, [x0, #64]
    stp q6, q7, [x0, #96]
    stp q8, q9, [x0, #128]
    stp q10, q11, [x0, #160]
    stp q12, q13, [x0, #192]
    stp q14, q15, [x0, #224]
    stp q16, q17, [x0, #256]
    stp q18, q19, [x0, #288]
    stp q20, q21, [x0, #320]
    stp q22, q23, [x0, #352]
    stp q24, q25, [x0, #384]
    stp q26, q27, [x0, #416]
    stp q28, q29, [x0, #448]
    stp q30, q31, [x0, #480]
    mrs x1, fpcr
    str x1, [x0, #512]
    mrs x1, fpsr
    str x1, [x0, #520]
    ret
"#
);

// ARMv7-A (K175): d0-d31 and FPSCR, assembled with the VFP allowed here
// only (the kernel is soft float), d16-d31 only where the CPU has them
// (context.rs's VFP_D32).
#[cfg(target_arch = "arm")]
core::arch::global_asm!(
    r#"
    .section .text
    .arm
    .fpu    vfpv3
    .global selftest_fpu_load
selftest_fpu_load:
    vldmia  r0, {{d0-d15}}
    ldr     r1, =VFP_D32
    ldr     r1, [r1]
    add     r2, r0, #128
    cmp     r1, #0
    vldmiane r2, {{d16-d31}}
    ldr     r1, [r0, #512]
    vmsr    fpscr, r1
    bx      lr

    .global selftest_fpu_store
selftest_fpu_store:
    vstmia  r0, {{d0-d15}}
    ldr     r1, =VFP_D32
    ldr     r1, [r1]
    add     r2, r0, #128
    cmp     r1, #0
    vstmiane r2, {{d16-d31}}
    vmrs    r1, fpscr
    mov     r2, #0
    str     r1, [r0, #512]
    str     r2, [r0, #516]
    str     r2, [r0, #520]
    str     r2, [r0, #524]
    bx      lr
    .ltorg
"#
);

// RISC-V (K169): the kernel is built without F and D (riscv64imac), so
// these are assembled with D allowed here only, as arch/riscv64/context.rs
// does for the switch's own save.
// fcsr's word: `ld`/`sd` on RV64, `lw`/`sw` on RV32 (K175) - the low half
// of State's control, its high half zero.
#[cfg(target_arch = "riscv64")]
macro_rules! fcsr_word {
    (load) => {
        "ld"
    };
    (store) => {
        "sd"
    };
}
#[cfg(target_arch = "riscv32")]
macro_rules! fcsr_word {
    (load) => {
        "lw"
    };
    (store) => {
        "sw"
    };
}

#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
core::arch::global_asm!(concat!(
    r#"
    .section .text
    .option push
    .option arch, +d
    .global selftest_fpu_load
selftest_fpu_load:
    fld f0, 0(a0)
    fld f1, 16(a0)
    fld f2, 32(a0)
    fld f3, 48(a0)
    fld f4, 64(a0)
    fld f5, 80(a0)
    fld f6, 96(a0)
    fld f7, 112(a0)
    fld f8, 128(a0)
    fld f9, 144(a0)
    fld f10, 160(a0)
    fld f11, 176(a0)
    fld f12, 192(a0)
    fld f13, 208(a0)
    fld f14, 224(a0)
    fld f15, 240(a0)
    fld f16, 256(a0)
    fld f17, 272(a0)
    fld f18, 288(a0)
    fld f19, 304(a0)
    fld f20, 320(a0)
    fld f21, 336(a0)
    fld f22, 352(a0)
    fld f23, 368(a0)
    fld f24, 384(a0)
    fld f25, 400(a0)
    fld f26, 416(a0)
    fld f27, 432(a0)
    fld f28, 448(a0)
    fld f29, 464(a0)
    fld f30, 480(a0)
    fld f31, 496(a0)
    "#, fcsr_word!(load), r#" t0, 512(a0)
    fscsr t0
    ret

    .global selftest_fpu_store
selftest_fpu_store:
    fsd f0, 0(a0)
    fsd f1, 16(a0)
    fsd f2, 32(a0)
    fsd f3, 48(a0)
    fsd f4, 64(a0)
    fsd f5, 80(a0)
    fsd f6, 96(a0)
    fsd f7, 112(a0)
    fsd f8, 128(a0)
    fsd f9, 144(a0)
    fsd f10, 160(a0)
    fsd f11, 176(a0)
    fsd f12, 192(a0)
    fsd f13, 208(a0)
    fsd f14, 224(a0)
    fsd f15, 240(a0)
    fsd f16, 256(a0)
    fsd f17, 272(a0)
    fsd f18, 288(a0)
    fsd f19, 304(a0)
    fsd f20, 320(a0)
    fsd f21, 336(a0)
    fsd f22, 352(a0)
    fsd f23, 368(a0)
    fsd f24, 384(a0)
    fsd f25, 400(a0)
    fsd f26, 416(a0)
    fsd f27, 432(a0)
    fsd f28, 448(a0)
    fsd f29, 464(a0)
    fsd f30, 480(a0)
    fsd f31, 496(a0)
    frcsr t0
    "#, fcsr_word!(store), r#" t0, 512(a0)
    ret
    .option pop
"#
));

// s390x (K172, k172-6): the State's layout is the switch's own area
// (kernel64::s390x::fp_area): v_n at 16 * n, the FPC at 512. The kernel
// is built soft-float without vectors, so these are assembled for z13
// here only; the `_fp` pair is for a machine without the facility.
#[cfg(target_arch = "s390x")]
core::arch::global_asm!(
    r#"
    .section .text
    .machine push
    .machine z13
    .global selftest_fpu_load_vector
selftest_fpu_load_vector:
    lfpc    512(%r2)
    vlm     %v0, %v15, 0(%r2)
    vlm     %v16, %v31, 256(%r2)
    br      %r14

    .global selftest_fpu_store_vector
selftest_fpu_store_vector:
    vstm    %v0, %v15, 0(%r2)
    vstm    %v16, %v31, 256(%r2)
    stfpc   512(%r2)
    br      %r14
    .machine pop

    .global selftest_fpu_load_fp
selftest_fpu_load_fp:
    lfpc    512(%r2)
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    ld      %f\n, \n * 16(%r2)
    .endr
    br      %r14

    .global selftest_fpu_store_fp
selftest_fpu_store_fp:
    .irp    n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    std     %f\n, \n * 16(%r2)
    .endr
    stfpc   512(%r2)
    br      %r14
"#
);

#[cfg(not(target_arch = "s390x"))]
extern "C" {
    fn selftest_fpu_load(state: *const State);
    fn selftest_fpu_store(state: *mut State);
}

#[cfg(target_arch = "s390x")]
extern "C" {
    fn selftest_fpu_load_vector(state: *const State);
    fn selftest_fpu_store_vector(state: *mut State);
    fn selftest_fpu_load_fp(state: *const State);
    fn selftest_fpu_store_fp(state: *mut State);
}

/// s390x: the vector pair where the vectors are on, else the FP pair.
#[cfg(target_arch = "s390x")]
unsafe fn selftest_fpu_load(state: *const State) {
    // SAFETY: the caller's promise; the vectors only where they are on.
    unsafe {
        if arch::context::vectors_on() {
            selftest_fpu_load_vector(state)
        } else {
            selftest_fpu_load_fp(state)
        }
    }
}

#[cfg(target_arch = "s390x")]
unsafe fn selftest_fpu_store(state: *mut State) {
    // SAFETY: as in `selftest_fpu_load`.
    unsafe {
        if arch::context::vectors_on() {
            selftest_fpu_store_vector(state)
        } else {
            selftest_fpu_store_fp(state)
        }
    }
}

fn load(state: &State) {
    // RISC-V: a thread's registers are off (sstatus.FS) until it first
    // uses them, and the kernel's own code has no trap that turns them
    // on as a program's has: on, zeroed, here (a no-op once on).
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
    arch::context::fp_first_use();
    // SAFETY: reads the State it is given, and writes only the FP and
    // vector registers, which the kernel never uses.
    unsafe { selftest_fpu_load(state) }
}

fn store() -> State {
    let mut state = State { v: [[0; 2]; 32], control: [0; 2] };
    // RISC-V: as in `load`.
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
    arch::context::fp_first_use();
    // SAFETY: writes only into `state`.
    unsafe { selftest_fpu_store(&mut state) };
    state
}

/// Switches each thread must see before the test ends; and the most
/// time it may take (the timer's tick is a few milliseconds).
const SWITCHES: u64 = 8;

pub fn fpu() {
    let reset = State { v: [[0; 2]; 32], control: RESET };
    let counters = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
    let seen = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
    let filled = Arc::new(AtomicU64::new(0));
    let spawn = |me: usize| {
        let (counters, seen, filled) = (Arc::clone(&counters), Arc::clone(&seen), Arc::clone(&filled));
        // `spawn_fp`, not `spawn`: an ordinary kernel thread's vector
        // registers are neither saved nor loaded at a switch (K254, the
        // kernel never uses them), so this test's threads - kernel
        // threads that do - ask for theirs to be kept, as a program
        // thread's are. They then go through the same save and load as a
        // program's, with skipped kernel threads (idle) between them.
        threads::spawn_fp("fpu", move || {
            // Its registers before it set any: the reset state, though
            // the first thread had filled them when this one was made.
            // On RISC-V, first: off (FS), so that nothing it runs could
            // read the hart's registers as the last thread left them.
            #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
            assert!(arch::context::fp_first_use(), "a new thread's FP registers are not off (thread {me})");
            let start = store();
            assert_eq!(start, reset, "a new thread's FP registers are not the reset state (thread {me})");
            threads::set_affinity(threads::current(), 1);
            threads::yield_now();
            let mine = values(me as u64 + 1);
            load(&mine);
            filled.fetch_add(1, Ordering::SeqCst);
            let other = 1 - me;
            let mut last = counters[other].load(Ordering::SeqCst);
            // Five seconds of this thread's own time (tick-window-1):
            // a host that stops the machine for longer is no fault.
            let mut ran = kernel64::tickwindow::Ran::new(arch::clock(), arch::clock_hz(), crate::interrupts::HZ);
            while seen[0].load(Ordering::SeqCst) < SWITCHES || seen[1].load(Ordering::SeqCst) < SWITCHES {
                counters[me].fetch_add(1, Ordering::SeqCst);
                let now = counters[other].load(Ordering::SeqCst);
                if now != last {
                    // The other ran: on this one CPU, this thread was
                    // switched out and back since it last looked.
                    last = now;
                    let got = store();
                    assert!(got == mine, "thread {me}'s FP registers changed across a switch: {:?} became {:?}", (mine.v[0], mine.control), (got.v[0], got.control));
                    seen[me].fetch_add(1, Ordering::SeqCst);
                }
                // With the backstop (tick-window-2): a thread that hardly
                // runs at all is said, not spun on for ever.
                let waited = ran.wait(arch::clock(), 5 * arch::clock_hz());
                let switched = || (seen[0].load(Ordering::SeqCst), seen[1].load(Ordering::SeqCst));
                assert!(waited != kernel64::tickwindow::Wait::Ran, "the FP threads were not switched {SWITCHES} times in 5 s: {:?}", switched());
                assert!(waited != kernel64::tickwindow::Wait::Backstop, "the FP threads were not switched {SWITCHES} times: {:?}; {}", switched(), ran.backstop_said());
                core::hint::spin_loop();
            }
            assert!(store() == mine, "thread {me}'s FP registers changed at the end");
        })
    };
    let first = spawn(0);
    // The second made only once the first has filled its registers: so
    // that a new thread inheriting the CPU's registers would show it.
    while filled.load(Ordering::SeqCst) == 0 {
        threads::yield_now();
    }
    let second = spawn(1);
    threads::join(first);
    threads::join(second);
    kprintln!(
        "[selftest] fpu: new threads start with the reset FP state; two threads on one CPU kept their {} vector registers and rounding modes across {} and {} switches",
        vectors(),
        seen[0].load(Ordering::SeqCst),
        seen[1].load(Ordering::SeqCst)
    );
}
