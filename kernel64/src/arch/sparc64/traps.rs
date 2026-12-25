//! Traps on SPARC64 (K173): the general path every trap the table does
//! not handle itself takes (entry.rs's `GENERIC` entries), into Rust.
//! Its assembly, `trap_common`, is in entry.rs beside the table: the
//! table's short branches (`ba,pt`, R_SPARC_WDISP19) must be resolved by
//! the assembler, which lld cannot do across sections. Its frame's
//! layout is here (`Frame`).
//!
//! SPARC V9's trap does not change the register window: it saves CCR,
//! ASI, PSTATE and CWP in TSTATE, the PC and next PC in TPC and TNPC,
//! raises the trap level and switches to the alternate (or MMU) globals.
//! So `trap_common`:
//!
//!   1. makes a frame on the stack the trap came from (`save` - only the
//!      kernel traps here yet: programs are k173-5's), reads TSTATE, TPC,
//!      TNPC, TT and TL into the new window's locals and Y;
//!   2. back to the normal globals with interrupts off, and trap level 0
//!      - so that a TLB miss or a window trap in Rust is taken as usual,
//!      and a thread switch in `interrupt_done` is a plain function call;
//!   3. saves the normal globals and the trap registers in the frame and
//!      calls `sparc_trap(frame)`, which may change TPC and TNPC (a `ta`
//!      returns past itself: TPC = TNPC);
//!   4. on the way back: the globals, then the trap level and registers
//!      again under the alternate globals, `restore` to the trapped
//!      window, and `retry`. TSTATE's CWP is written as the window number
//!      is now: the same window's registers, but a thread switched away
//!      and back may come back with another number.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::sparc64::{pstate, trap, tstate, MINIMUM_FRAME, STACK_BIAS};

/// What the general path saves: the normal globals (slot 0 holds
/// nothing: %g0), the trap's registers, and Y.
#[repr(C)]
pub struct Frame {
    pub g: [u64; 8],
    pub tstate: u64,
    pub tpc: u64,
    pub tnpc: u64,
    pub tt: u64,
    pub tl: u64,
    pub y: u64,
    pad: [u64; 2],
}

pub(super) const FRAME: u64 = core::mem::size_of::<Frame>() as u64;
const _: () = assert!(FRAME == 128);
pub(super) const TSTATE: u64 = core::mem::offset_of!(Frame, tstate) as u64;
pub(super) const TPC: u64 = core::mem::offset_of!(Frame, tpc) as u64;
pub(super) const TNPC: u64 = core::mem::offset_of!(Frame, tnpc) as u64;
pub(super) const TT: u64 = core::mem::offset_of!(Frame, tt) as u64;
pub(super) const TL: u64 = core::mem::offset_of!(Frame, tl) as u64;
pub(super) const Y: u64 = core::mem::offset_of!(Frame, y) as u64;

global_asm!(
    r#"
    .section .text
    ! exception_round_trip(out: *mut [u64; 19]): a known value in each of
    ! %g1-%g5, %o0-%o5 and %l0-%l7, `ta 1`, and what they hold after.
    .global exception_round_trip
exception_round_trip:
    save    %sp, -{frame}, %sp
    mov     0xA01, %g1
    mov     0xA02, %g2
    mov     0xA03, %g3
    mov     0xA04, %g4
    mov     0xA05, %g5
    mov     0xB00, %o0
    mov     0xB01, %o1
    mov     0xB02, %o2
    mov     0xB03, %o3
    mov     0xB04, %o4
    mov     0xB05, %o5
    mov     0xC00, %l0
    mov     0xC01, %l1
    mov     0xC02, %l2
    mov     0xC03, %l3
    mov     0xC04, %l4
    mov     0xC05, %l5
    mov     0xC06, %l6
    mov     0xC07, %l7
    ta      1
    ba,pt   %xcc, .Lstore_round_trip
    nop

    ! interrupted_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 19]):
    ! the same values while the count at `ticks` goes up `wait` times.
    .global interrupted_round_trip
interrupted_round_trip:
    save    %sp, -{frame}, %sp
    ldx     [%i0], %i3
    add     %i3, %i1, %i3                   ! %i3: the count to wait for
    mov     %i0, %i4                        ! %i4: the count's address
    mov     %i2, %i0                        ! %i0: out
    mov     0xA01, %g1
    mov     0xA02, %g2
    mov     0xA03, %g3
    mov     0xA04, %g4
    mov     0xA05, %g5
    mov     0xB00, %o0
    mov     0xB01, %o1
    mov     0xB02, %o2
    mov     0xB03, %o3
    mov     0xB04, %o4
    mov     0xB05, %o5
    mov     0xC00, %l0
    mov     0xC01, %l1
    mov     0xC02, %l2
    mov     0xC03, %l3
    mov     0xC04, %l4
    mov     0xC05, %l5
    mov     0xC06, %l6
    mov     0xC07, %l7
2:  ldx     [%i4], %i5
    cmp     %i5, %i3
    blu,pt  %xcc, 2b
    nop
.Lstore_round_trip:
    stx     %g1, [%i0 + 0]
    stx     %g2, [%i0 + 8]
    stx     %g3, [%i0 + 16]
    stx     %g4, [%i0 + 24]
    stx     %g5, [%i0 + 32]
    stx     %o0, [%i0 + 40]
    stx     %o1, [%i0 + 48]
    stx     %o2, [%i0 + 56]
    stx     %o3, [%i0 + 64]
    stx     %o4, [%i0 + 72]
    stx     %o5, [%i0 + 80]
    stx     %l0, [%i0 + 88]
    stx     %l1, [%i0 + 96]
    stx     %l2, [%i0 + 104]
    stx     %l3, [%i0 + 112]
    stx     %l4, [%i0 + 120]
    stx     %l5, [%i0 + 128]
    stx     %l6, [%i0 + 136]
    stx     %l7, [%i0 + 144]
    ret
    restore
"#,
    frame = const MINIMUM_FRAME,
);

extern "C" {
    fn exception_round_trip(out: *mut [u64; 19]);
    fn interrupted_round_trip(ticks: *const u64, wait: u64, out: *mut [u64; 19]);
}

/// The values the round trips put in %g1-%g5, %o0-%o5, %l0-%l7.
fn expected(n: usize) -> u64 {
    match n {
        0..=4 => 0xA01 + n as u64,
        5..=10 => 0xB00 + (n - 5) as u64,
        _ => 0xC00 + (n - 11) as u64,
    }
}

/// Breakpoints taken (`ta 1`), for the round-trip check.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Raises a breakpoint with a known value in each of 19 registers and
/// returns how many came back different.
pub fn round_trip() -> u64 {
    let mut out = [0u64; 19];
    let before = BREAKPOINTS.load(Ordering::Relaxed);
    // SAFETY: the routine keeps every register the calling convention
    // asks it to (its own window; %g1-%g5 are the caller's to lose), and
    // writes only `out`.
    unsafe { exception_round_trip(&mut out) };
    assert!(BREAKPOINTS.load(Ordering::Relaxed) == before + 1, "the breakpoint was not taken");
    out.iter().enumerate().filter(|&(n, &value)| value != expected(n)).count() as u64
}

/// Waits, with a known value in each of 19 registers, for `wait`
/// interrupts counted at `ticks`; returns how many came back different.
pub fn interrupted(ticks: &AtomicU64, wait: u64) -> u64 {
    let mut out = [0u64; 19];
    // SAFETY: as `round_trip`; `ticks` is read, never written.
    unsafe { interrupted_round_trip(ticks.as_ptr(), wait, &mut out) };
    out.iter().enumerate().filter(|&(n, &value)| value != expected(n)).count() as u64
}

/// The address the miss handler could not answer (its tag: address and
/// context), kept in TLB_ROOTS[3].
fn unanswered() -> u64 {
    super::entry::TLB_ROOTS[3].load(Ordering::Relaxed)
}

/// Every trap the table does not handle itself, after the general path
/// saved the registers.
#[no_mangle]
extern "C" fn sparc_trap(frame: &mut Frame) {
    if frame.tl > 1 {
        fatal(frame, "a trap inside a trap handler");
    }
    if let Some(level) = trap::interrupt_level(frame.tt) {
        crate::tracing::point(abi::trace::kind::SAMPLE, frame.tpc);
        super::interrupt(level);
        return;
    }
    if !tstate::from_kernel(frame.tstate) {
        fatal(frame, "a trap from a program (none run on SPARC64 yet)");
    }
    match frame.tt {
        trap::BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.tpc = frame.tnpc;
            frame.tnpc += 4;
        }
        _ => fatal(frame, trap::name(frame.tt)),
    }
}

/// A fault in the kernel: what, where, the registers; then the kernel
/// stops.
fn fatal(frame: &Frame, what: &str) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: this CPU is about to stop, and the others are stopped: a
    // lock someone held will never be released.
    unsafe { crate::console::break_lock() };
    let (sfsr, sfar): (u64, u64);
    // SAFETY: reading the data MMU's fault registers.
    unsafe {
        asm!(
            "ldxa [{s}] 0x58, {sfsr}",
            "ldxa [{a}] 0x58, {sfar}",
            s = in(reg) kernel64::sparc64::mmu_register::SFSR,
            a = in(reg) kernel64::sparc64::mmu_register::SFAR,
            sfsr = out(reg) sfsr,
            sfar = out(reg) sfar,
            options(nostack, preserves_flags),
        )
    };
    kprintln!();
    kprintln!(
        "[cpu] {what} (trap type {:#x}) in the kernel at {:#x}, next {:#x}, trap level {}, tstate {:#x}",
        frame.tt,
        frame.tpc,
        frame.tnpc,
        frame.tl,
        frame.tstate
    );
    kprintln!("[cpu] miss not answered: {:#x}; SFSR {sfsr:#x}, SFAR {sfar:#x}", unanswered());
    for row in (0..8).step_by(4) {
        kprintln!(
            "    g{} {:#018x}  g{} {:#018x}  g{} {:#018x}  g{} {:#018x}",
            row,
            frame.g[row],
            row + 1,
            frame.g[row + 1],
            row + 2,
            frame.g[row + 2],
            row + 3,
            frame.g[row + 3]
        );
    }
    crate::backtrace::report(Some(frame.tpc), None, 0);
    crate::arch::halt_forever()
}
