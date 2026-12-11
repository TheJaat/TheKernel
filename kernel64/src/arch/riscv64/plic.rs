//! The PLIC, RISC-V's platform-level interrupt controller: every device
//! line of the machine comes in here, and goes out to the harts as one
//! "supervisor external interrupt" each. Which line it was, the hart
//! asks the PLIC (`claim`), and says when it is done (`complete`, the
//! same register written).
//!
//! It has a priority per line (0: never), and per "context" - one hart
//! in one privilege mode - an enable bit per line and a threshold. The
//! kernel's contexts are the harts' supervisor ones, which the tree
//! names (`Plic::contexts`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use kernel64::devicetree::Plic;
use kernel64::riscv64::plic::{claim, enable, priority, threshold};
use kernel64::smp::MAX_CPUS;

/// Where the registers are mapped; 0 until `init`.
static BASE: AtomicU64 = AtomicU64::new(0);
/// How many lines; line 0 is none.
static SOURCES: AtomicU32 = AtomicU32::new(0);
/// Each CPU's supervisor context, by the kernel's number for the CPU;
/// NONE for a CPU not set up.
static CONTEXTS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(NONE) }; MAX_CPUS];
const NONE: u32 = u32::MAX;

/// Device lines are let in on CPU 0's context only: every device
/// interrupt is taken by the boot hart, as the first port of each
/// architecture did. Spreading them is for later (it needs a line's
/// enable bit moved between contexts, and the claim raced by two).
const DEVICES_ON: usize = 0;

fn register(offset: u64) -> *mut u32 {
    (BASE.load(Ordering::Relaxed) + offset) as *mut u32
}

fn read(offset: u64) -> u32 {
    // SAFETY: a register of the PLIC, mapped by `init` as device memory.
    unsafe { register(offset).read_volatile() }
}

fn write(offset: u64, value: u32) {
    // SAFETY: as `read`.
    unsafe { register(offset).write_volatile(value) }
}

/// Maps the PLIC and turns every line off for the boot hart's context,
/// with its threshold at 0 (every line with a priority gets through).
/// `place` is the boot hart's place in the tree's list of harts (the
/// contexts are given by place). Returns the number of lines, or None
/// if the tree names no supervisor context for the boot hart.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init(plic: &Plic, place: usize) -> Option<u32> {
    let context = plic.context(place)?;
    let base = crate::mm::map_mmio(plic.registers.start, plic.registers.size);
    BASE.store(base, Ordering::Relaxed);
    SOURCES.store(plic.sources, Ordering::Relaxed);
    for line in 1..=plic.sources {
        write(priority(line), 0);
    }
    // SAFETY: the caller's promise.
    unsafe { init_here(0, context) };
    Some(plic.sources)
}

/// Sets up `cpu`'s context: every line off, threshold 0. Another
/// hart's interrupts from the PLIC then never come (no line is let in
/// on its context), but its claim register is its own.
///
/// # Safety
/// After `init`; once per CPU, on that CPU, interrupts masked.
pub unsafe fn init_here(cpu: usize, context: u32) {
    let sources = SOURCES.load(Ordering::Relaxed);
    for word in 0..=sources / 32 {
        write(enable(context, word * 32), 0);
    }
    write(threshold(context), 0);
    CONTEXTS[cpu].store(context, Ordering::Release);
}

/// The context a CPU claims on; for one not set up, CPU 0's (which a
/// CPU only reaches by an interrupt it should not have had).
fn own_context() -> u32 {
    match CONTEXTS[super::cpu()].load(Ordering::Acquire) {
        NONE => CONTEXTS[DEVICES_ON].load(Ordering::Relaxed),
        context => context,
    }
}

pub fn has(line: u32) -> bool {
    line != 0 && line <= SOURCES.load(Ordering::Relaxed)
}

/// Lets `line` in, at priority 1, to the CPU that takes device lines.
pub fn enable_line(line: u32) {
    let context = CONTEXTS[DEVICES_ON].load(Ordering::Relaxed);
    write(priority(line), 1);
    let offset = enable(context, line);
    write(offset, read(offset) | 1 << (line % 32));
}

pub fn disable(line: u32) {
    let context = CONTEXTS[DEVICES_ON].load(Ordering::Relaxed);
    let offset = enable(context, line);
    write(offset, read(offset) & !(1 << (line % 32)));
}

/// The line that interrupted, if any is still waiting.
pub fn claim_next() -> Option<u32> {
    match read(claim(own_context())) {
        0 => None,
        line => Some(line),
    }
}

pub fn complete(line: u32) {
    write(claim(own_context()), line);
}
