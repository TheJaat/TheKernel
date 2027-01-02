//! LoongArch's device interrupts (K170, k170-loong-1): the bridge
//! chip's PCH-PIC and the CPU's EIOINTC, as Loongson's 3A5000 with its
//! 7A bridge has them and QEMU's `virt` makes them.
//!
//! A device's line goes into the PCH-PIC (up to 64 inputs, as many as
//! its ID register says - QEMU's `virt` has 32; the numbers the tree's
//! `interrupts` give). The PCH-PIC sends each line on as a
//! vector of the EIOINTC - line n as vector `base + n`, the tree's
//! `loongson,pic-base-vec` - over the bridge's HyperTransport messages.
//! The EIOINTC (256 vectors) routes each vector to a core and one of
//! the core's eight hardware lines; the kernel lets one of them in,
//! HWI1 (ESTAT bit 3, as Linux routes them), and asks the EIOINTC which
//! vectors are pending (its per-core ISR, written back to clear).
//!
//! The EIOINTC is reached through the CPU's IOCSR space (`iocsrrd`,
//! `iocsrwr`), not through memory; the PCH-PIC through memory, mapped
//! here. The register numbers are Linux's (drivers/irqchip:
//! irq-loongson-eiointc.c, irq-loongson-pch-pic.c), which QEMU follows
//! (hw/intc/loongarch_extioi.c, loongarch_pch_pic.c).
//!
//! Each line is masked at the PCH-PIC until its driver waits (`rearm`),
//! as the other CPUs' controllers do: the handler masks the line it
//! took, counts it for the driver, and the driver's next wait unmasks
//! it. Every EIOINTC vector the PCH-PIC can send is enabled, routed to
//! the boot CPU: device interrupts are taken by the one CPU, as the
//! port runs on one.

use core::arch::asm;
use core::sync::atomic::{compiler_fence, AtomicU32, AtomicU64, Ordering};

use kernel64::devicetree::PchPic;

/// The PCH-PIC's registers (Linux's irq-loongson-pch-pic.c), each a
/// 64-bit word, one bit per line, read and written as two 32-bit
/// halves as Linux does.
mod pch {
    /// The ID register: bits 48-55 the number of lines less one (Linux:
    /// `vec_count`).
    pub const ID: u64 = 0x00;
    /// A line set here is masked.
    pub const MASK: u64 = 0x20;
    /// A line set here is sent on as an EIOINTC vector (HyperTransport
    /// message), not on the bridge's own output pins.
    pub const HTMSI_EN: u64 = 0x40;
    /// A line set here is an edge; clear, a level.
    pub const EDGE: u64 = 0x60;
    /// Written: an edge line's latched request is cleared.
    pub const CLEAR: u64 = 0x80;
    /// The two automatic-routing words: zero, no bouncing between cores.
    pub const AUTO0: u64 = 0xC0;
    pub const AUTO1: u64 = 0xE0;
    /// A byte per line: where it is routed (1, HT0's low half, as Linux).
    pub const ROUTE: u64 = 0x100;
    /// A byte per line: the EIOINTC vector it is sent as.
    pub const HT_VECTOR: u64 = 0x200;
    /// A line set here is active low (or a falling edge): none are.
    pub const POLARITY: u64 = 0x3E0;
    /// The most lines a PCH-PIC has: the per-line words are 64 bits.
    pub const MAX_LINES: u32 = 64;
}

/// The EIOINTC's registers in IOCSR space (Linux's irq-loongson-
/// eiointc.c), and the MISC_FUNC register's bit that turns it on.
mod eio {
    pub const MISC_FUNC: u64 = 0x420;
    pub const EXT_INT_ENABLE: u64 = 1 << 48;
    /// 16 bits a node: which nodes a group of 32 vectors may go to.
    pub const NODE_MAP: u64 = 0x14A0;
    /// A byte per group of 32 vectors: which of the core's lines (a
    /// bit per line, HWI0 to HWI3) the group raises.
    pub const IP_MAP: u64 = 0x14C0;
    /// A bit per vector: enabled.
    pub const ENABLE: u64 = 0x1600;
    /// A bit per vector: sent to the next core each time (none here).
    pub const BOUNCE: u64 = 0x1680;
    /// A bit per vector: pending for the core reading it; written back
    /// to clear.
    pub const CORE_ISR: u64 = 0x1800;
    /// A byte per vector: which core (a bit per core of the node).
    pub const CORE_MAP: u64 = 0x1C00;
    /// How many vectors.
    pub const VECTORS: u64 = 256;
}

/// The core's hardware line the EIOINTC raises: HWI1, ESTAT bit 3
/// (`IP_MAP`'s bit 1).
pub const LINE: u64 = 1 << 3;

/// Where the PCH-PIC's registers are mapped; 0 until `init`.
static BASE: AtomicU64 = AtomicU64::new(0);
/// The vector of the PCH-PIC's line 0.
static BASE_VECTOR: AtomicU64 = AtomicU64::new(0);
/// How many lines this PCH-PIC has (its ID register); 0 until `init`.
static LINES: AtomicU32 = AtomicU32::new(0);
/// A bit per line: its driver was given it as an edge.
static EDGES: AtomicU64 = AtomicU64::new(0);

fn iocsr_read64(address: u64) -> u64 {
    let value: u64;
    // SAFETY: a read of an EIOINTC register; no memory is touched.
    unsafe { asm!("iocsrrd.d {value}, {address}", value = out(reg) value, address = in(reg) address, options(nostack, preserves_flags)) };
    value
}

fn iocsr_write64(address: u64, value: u64) {
    // SAFETY: a write of an EIOINTC register, of a value its callers
    // chose; no memory is touched.
    unsafe { asm!("iocsrwr.d {value}, {address}", value = in(reg) value, address = in(reg) address, options(nostack, preserves_flags)) };
}

fn iocsr_write32(address: u64, value: u32) {
    // SAFETY: as `iocsr_write64`.
    unsafe { asm!("iocsrwr.w {value}, {address}", value = in(reg) value, address = in(reg) address, options(nostack, preserves_flags)) };
}

fn pch_read(offset: u64) -> u32 {
    // SAFETY: a register of the PCH-PIC, mapped by `init` as device memory.
    unsafe { ((BASE.load(Ordering::Relaxed) + offset) as *const u32).read_volatile() }
}

fn pch_write(offset: u64, value: u32) {
    // SAFETY: as `pch_read`.
    unsafe { ((BASE.load(Ordering::Relaxed) + offset) as *mut u32).write_volatile(value) }
}

fn pch_write_byte(offset: u64, value: u8) {
    // SAFETY: as `pch_read`; the ROUTE and HT_VECTOR registers are a
    // byte per line.
    unsafe { ((BASE.load(Ordering::Relaxed) + offset) as *mut u8).write_volatile(value) }
}

/// The 32-bit half of a per-line word that holds `line`, and its bit.
fn half(register: u64, line: u32) -> (u64, u32) {
    (register + u64::from(line / 32) * 4, 1 << (line % 32))
}

/// Sets or clears `line`'s bit in a per-line word: read, changed,
/// written, with interrupts off - the handler masks lines in the same
/// words (`take_pending`), and a driver's `rearm` comes from a system
/// call with interrupts on. One CPU changes them: with more, this needs
/// a lock too.
fn set_bit(register: u64, line: u32, on: bool) {
    let (offset, bit) = half(register, line);
    let were_enabled = super::disable_interrupts();
    // The register's read and write kept between the two, said
    // outright: the asm is `nomem`.
    compiler_fence(Ordering::SeqCst);
    let value = pch_read(offset);
    pch_write(offset, if on { value | bit } else { value & !bit });
    compiler_fence(Ordering::SeqCst);
    super::restore_interrupts(were_enabled);
}

/// Maps the PCH-PIC and sets both chips up: every PCH-PIC line masked,
/// sent on as vector `base + n`, a level, active high; every vector the
/// PCH-PIC can send enabled at the EIOINTC, raising HWI1 on `core` (the
/// boot CPU's id). Lets HWI1 in (ECFG); CRMD.IE still decides. Returns
/// how many lines, or None - the tree's registers too few, its vectors
/// beyond the EIOINTC's, or a core this routing does not name.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init(pic: &PchPic, core: u64) -> Option<u32> {
    // The vectors the PCH-PIC's lines become must be the EIOINTC's, and
    // the registers the tree describes must hold every one used here.
    // CORE_MAP's byte is a bit per core of node 0 (bits 0-3; the node in
    // bits 4-7): the boot core must be one of them.
    let base = u64::from(pic.base_vector);
    if pic.registers.size < pch::POLARITY + 8 || core >= 4 {
        return None;
    }
    let registers = crate::mm::map_mmio(pic.registers.start, pic.registers.size);
    // SAFETY: the ID register, mapped just now; only read.
    let id = unsafe { ((registers + pch::ID) as *const u64).read_volatile() };
    let lines = (((id >> 48) & 0xff) as u32 + 1).min(pch::MAX_LINES);
    // Line 0 is never used (`has`): one line is none.
    if lines < 2 || base + u64::from(lines) > eio::VECTORS {
        return None;
    }
    BASE.store(registers, Ordering::Relaxed);
    BASE_VECTOR.store(base, Ordering::Relaxed);
    LINES.store(lines, Ordering::Relaxed);

    for line in 0..lines {
        pch_write_byte(pch::HT_VECTOR + u64::from(line), (base + u64::from(line)) as u8);
        pch_write_byte(pch::ROUTE + u64::from(line), 1);
    }
    for word in [0, 4] {
        pch_write(pch::MASK + word, u32::MAX);
        pch_write(pch::CLEAR + word, u32::MAX);
        pch_write(pch::EDGE + word, 0);
        pch_write(pch::POLARITY + word, 0);
        pch_write(pch::AUTO0 + word, 0);
        pch_write(pch::AUTO1 + word, 0);
        pch_write(pch::HTMSI_EN + word, u32::MAX);
    }

    // The EIOINTC: on; each node's groups as Linux sets them (node 0
    // here); every group of 32 vectors to HWI1; every vector to this
    // core; the PCH-PIC's vectors enabled, none bouncing.
    iocsr_write64(eio::MISC_FUNC, iocsr_read64(eio::MISC_FUNC) | eio::EXT_INT_ENABLE);
    for group in 0..eio::VECTORS / 32 {
        iocsr_write32(eio::NODE_MAP + group * 4, (1 << (group * 2 + 1)) << 16 | 1 << (group * 2));
    }
    let ip = 1u32 << 1;
    for word in 0..eio::VECTORS / 32 / 4 {
        iocsr_write32(eio::IP_MAP + word * 4, ip | ip << 8 | ip << 16 | ip << 24);
    }
    let to_core = 1u32 << core;
    for word in 0..eio::VECTORS / 4 {
        iocsr_write32(eio::CORE_MAP + word * 4, to_core | to_core << 8 | to_core << 16 | to_core << 24);
    }
    for word in 0..eio::VECTORS / 32 {
        let first = word * 32;
        let enabled = (0..32u64).filter(|bit| (base..base + u64::from(lines)).contains(&(first + bit))).fold(0u32, |bits, bit| bits | 1 << bit);
        iocsr_write32(eio::ENABLE + word * 4, enabled);
        iocsr_write32(eio::BOUNCE + word * 4, 0);
    }
    // Anything pending from before is dropped.
    for word in 0..eio::VECTORS / 64 {
        iocsr_write64(eio::CORE_ISR + word * 8, u64::MAX);
    }
    // SAFETY: only lets HWI1 in; interrupts are still masked (CRMD.IE).
    // The two registers named: `csrxchg` with $r0 or $r1 as its mask
    // would be csrrd or csrwr.
    unsafe {
        asm!(
            "csrxchg $t0, $t1, {ecfg}",
            ecfg = const kernel64::loongarch64::csr::ECFG,
            inout("$t0") LINE => _,
            in("$t1") LINE,
            options(nomem, nostack),
        )
    };
    Some(lines)
}

pub fn on() -> bool {
    BASE.load(Ordering::Relaxed) != 0
}

/// Whether `line` is one of the PCH-PIC's. Line 0 is refused, as the
/// PLIC's is on RISC-V: the shared `InterruptLine` takes source 0 for
/// "none" (its `rearm` skips it). No device on QEMU's `virt` uses it.
pub fn has(line: u32) -> bool {
    on() && line != 0 && line < LINES.load(Ordering::Relaxed)
}

/// `line` as its driver will have it: masked, an edge or a level.
pub fn configure(line: u32, edge: bool) {
    mask(line);
    set_bit(pch::EDGE, line, edge);
    let bit = 1u64 << line;
    if edge {
        EDGES.fetch_or(bit, Ordering::Relaxed);
    } else {
        EDGES.fetch_and(!bit, Ordering::Relaxed);
    }
}

pub fn mask(line: u32) {
    set_bit(pch::MASK, line, true);
}

/// Lets `line` in again: its driver waits for the next. An edge's
/// latched request was cleared when it was taken (`take_pending`).
pub fn unmask(line: u32) {
    set_bit(pch::MASK, line, false);
}

/// Every PCH-PIC line pending at this core, each masked (and an edge's
/// request cleared) before `each` is called with it. The EIOINTC's ISR
/// bits are written back to clear them; a level still raised by its
/// device is raised again when its driver unmasks it. A vector that is
/// not a PCH-PIC line is cleared and given as None.
pub fn take_pending(mut each: impl FnMut(Option<u32>)) {
    let base = BASE_VECTOR.load(Ordering::Relaxed);
    for word in 0..eio::VECTORS / 64 {
        let pending = iocsr_read64(eio::CORE_ISR + word * 8);
        if pending == 0 {
            continue;
        }
        let mut left = pending;
        while left != 0 {
            let vector = word * 64 + u64::from(left.trailing_zeros());
            left &= left - 1;
            let line = vector.checked_sub(base).filter(|&line| line < u64::from(LINES.load(Ordering::Relaxed))).map(|line| line as u32);
            if let Some(line) = line {
                mask(line);
                if EDGES.load(Ordering::Relaxed) & 1 << line != 0 {
                    let (offset, bit) = half(pch::CLEAR, line);
                    pch_write(offset, bit);
                }
            }
            each(line);
        }
        iocsr_write64(eio::CORE_ISR + word * 8, pending);
    }
}
