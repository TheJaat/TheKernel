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

/// Where the registers are mapped; 0 until `init`.
static BASE: AtomicU64 = AtomicU64::new(0);
/// How many lines; line 0 is none.
static SOURCES: AtomicU32 = AtomicU32::new(0);
/// The boot hart's supervisor context.
static CONTEXT: AtomicU32 = AtomicU32::new(0);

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
/// Returns the number of lines, or None if the tree names no supervisor
/// context for the boot hart.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init(plic: &Plic) -> Option<u32> {
    let context = plic.context(0)?;
    let base = crate::mm::map_mmio(plic.registers.start, plic.registers.size);
    BASE.store(base, Ordering::Relaxed);
    SOURCES.store(plic.sources, Ordering::Relaxed);
    CONTEXT.store(context, Ordering::Relaxed);
    for line in 1..=plic.sources {
        write(priority(line), 0);
    }
    for word in 0..=plic.sources / 32 {
        write(enable(context, word * 32), 0);
    }
    write(threshold(context), 0);
    Some(plic.sources)
}

pub fn has(line: u32) -> bool {
    line != 0 && line <= SOURCES.load(Ordering::Relaxed)
}

/// Lets `line` in, at priority 1.
pub fn enable_line(line: u32) {
    let context = CONTEXT.load(Ordering::Relaxed);
    write(priority(line), 1);
    let offset = enable(context, line);
    write(offset, read(offset) | 1 << (line % 32));
}

pub fn disable(line: u32) {
    let context = CONTEXT.load(Ordering::Relaxed);
    let offset = enable(context, line);
    write(offset, read(offset) & !(1 << (line % 32)));
}

/// The line that interrupted, if any is still waiting.
pub fn claim_next() -> Option<u32> {
    match read(claim(CONTEXT.load(Ordering::Relaxed))) {
        0 => None,
        line => Some(line),
    }
}

pub fn complete(line: u32) {
    write(claim(CONTEXT.load(Ordering::Relaxed)), line);
}
