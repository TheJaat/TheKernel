//! The gdb stub on AArch64 (TheTaaJ K225, k225-rest-1): gdb's remote
//! protocol (kernel64::gdbstub) over the kernel's network card, as a
//! PC's stub does it with `netdebug=` (arch/x86_64/gdb.rs, netdebug-2).
//! Only in a kernel built with the `gdb-stub` feature, and only with
//! `netdebug=` on the command line and a card kept: these machines have
//! no second serial port to give gdb, so without a card the kernel says
//! so and does not wait.
//!
//! It waits for gdb at boot, once the card is up; from then until gdb
//! detaches, every `brk` and every step in the kernel stops it there.
//! On a panic, too. gdb's datagrams come to the card's UDP port 6667,
//! the stub's answers go back; `tools/netdebug.py --gdb PORT` is gdb's
//! TCP port on the host.
//!
//! What differs from x86:
//! - the breakpoint is `brk #0`, four bytes, and the address saved is
//!   the `brk`'s own: a stop at one of the stub's stays there, where gdb
//!   expects it; a stop at any other `brk` (the boot's wait, a panic's)
//!   is reported past it, as an `int3` would be, or the kernel would
//!   take it again for ever;
//! - a step is MDSCR_EL1.SS with KDE (debug exceptions at EL1) and the
//!   saved PSTATE.SS, with PSTATE.D cleared for the one instruction (a
//!   step is not taken while debug exceptions are masked) and PSTATE.I
//!   set (an interrupt would be stepped into instead, as Linux's kgdb
//!   says); both are put back at the next stop;
//! - code is written through the direct map, then the data cache is
//!   cleaned to the point of unification and the instruction cache
//!   invalidated, so the CPU fetches the new instruction;
//! - an address is translated by the CPU itself (`at s1e1r`), so that
//!   one with nothing there is an `E14` and not a fault in the stub.
//!
//! Polled, with interrupts off, on the CPU that stopped: the other CPUs
//! run on (a stop is this CPU's).

use super::vectors::{Frame, STEP_STATE};
use crate::irqlock::IrqLock;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel64::gdbstub::{frame, Aarch64Registers, Action, Incoming, Receiver, Stub, Target};
use kernel64::memory::addr::{phys_to_virt, PhysAddr};

/// gdb is there: `brk`s and steps in the kernel stop it.
static ATTACHED: AtomicBool = AtomicBool::new(false);
/// gdb has seen the first stop (it asks for that one with '?'; the
/// later ones it is told of).
static TOLD: AtomicBool = AtomicBool::new(false);
static STUB: IrqLock<Option<Stub>> = IrqLock::new(None);
/// While a step runs: the stepped code's PSTATE.D and PSTATE.I as they
/// were, plus STEPPING - put back at the stop the step ends in.
static STEP_SAVED: AtomicU64 = AtomicU64::new(0);
const STEPPING: u64 = 1 << 63;

/// PSTATE's debug and interrupt masks, as saved in SPSR_EL1.
const PSTATE_D: u64 = 1 << 9;
const PSTATE_I: u64 = 1 << 7;
/// The condition flags: all of cpsr gdb may change (the rest is the
/// level, the masks and the stack choice, the kernel's own).
const PSTATE_FLAGS: u64 = 0xF000_0000;
/// MDSCR_EL1: software step, and debug exceptions at EL1.
const MDSCR_SS: u64 = 1 << 0;
const MDSCR_KDE: u64 = 1 << 13;

/// The stub's bytes not yet sent: sent as one datagram when the stub
/// next waits for gdb (or when full). Only the stopped CPU uses it.
struct Out {
    bytes: [u8; 4096],
    length: usize,
}

static OUT: IrqLock<Out> = IrqLock::new(Out { bytes: [0; 4096], length: 0 });

fn flush() {
    let mut out = OUT.lock();
    if out.length > 0 {
        let length = out.length;
        crate::netcons::gdb_send(&out.bytes[..length]);
        out.length = 0;
    }
}

fn put(byte: u8) {
    let full = {
        let mut out = OUT.lock();
        let at = out.length;
        out.bytes[at] = byte;
        out.length += 1;
        out.length == out.bytes.len()
    };
    if full {
        flush();
    }
}

fn get() -> u8 {
    // Whatever the stub said goes first: gdb answers it.
    flush();
    loop {
        if let Some(byte) = crate::netcons::gdb_byte() {
            return byte;
        }
        core::hint::spin_loop();
    }
}

/// Sends a packet until gdb takes it (`+`; `-` asks for it again).
fn send(data: &[u8]) {
    let framed = frame(data);
    loop {
        for &byte in &framed {
            put(byte);
        }
        loop {
            match get() {
                b'+' => return,
                b'-' => break,
                _ => {}
            }
        }
    }
}

/// The kernel's memory, as this CPU sees it now.
struct Kernel;

impl Kernel {
    /// The physical address of `virt`, if the CPU can read it at EL1:
    /// the translation the MMU itself makes (`at s1e1r`), so whatever
    /// the page size and the tables' shape.
    fn physical(virt: u64) -> Option<u64> {
        let par: u64;
        // SAFETY: an address translation instruction: it reads the
        // tables and writes PAR_EL1, nothing else, and never faults.
        // Interrupts are off, so nothing else uses PAR_EL1 meanwhile.
        unsafe { asm!("at s1e1r, {v}", "isb", "mrs {p}, par_el1", v = in(reg) virt, p = out(reg) par, options(nostack, preserves_flags)) };
        if par & 1 != 0 {
            return None;
        }
        Some((par & 0x0000_ffff_ffff_f000) | (virt & 0xfff))
    }

    fn each(address: u64, length: usize, mut byte: impl FnMut(*mut u8, usize)) -> bool {
        for n in 0..length {
            match Kernel::physical(address.wrapping_add(n as u64)) {
                Some(physical) => byte(phys_to_virt(PhysAddr::new(physical)).as_mut_ptr::<u8>(), n),
                None => return false,
            }
        }
        true
    }
}

impl Target for Kernel {
    fn read(&mut self, address: u64, out: &mut [u8]) -> bool {
        let length = out.len();
        // SAFETY: a mapped byte, through the direct map.
        Kernel::each(address, length, |at, n| out[n] = unsafe { at.read_volatile() })
    }

    fn write(&mut self, address: u64, data: &[u8]) -> bool {
        // Every byte mapped first: nothing written if any is not.
        if !Kernel::each(address, data.len(), |_, _| {}) {
            return false;
        }
        // Through the direct map: the kernel's code is read-only where
        // it runs, and a breakpoint goes in all the same. Each byte's
        // line cleaned to where the instruction fetches see it.
        // SAFETY: a mapped byte, through the direct map; `dc cvau` on
        // an address just written, which only cleans the cache.
        let written = Kernel::each(address, data.len(), |at, n| unsafe {
            at.write_volatile(data[n]);
            asm!("dc cvau, {}", in(reg) at, options(nostack, preserves_flags));
        });
        // SAFETY: barriers and invalidating the instruction caches (all
        // of them, in the inner shareable domain): no memory changes.
        unsafe { asm!("dsb ish", "ic ialluis", "dsb ish", "isb", options(nostack, preserves_flags)) };
        written
    }
}

fn mdscr() -> u64 {
    let value: u64;
    // SAFETY: reading a debug control register.
    unsafe { asm!("mrs {}, mdscr_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

fn set_mdscr(value: u64) {
    // SAFETY: MDSCR_EL1's step and kernel-debug bits, set and cleared by
    // the stub only around a step it asked for.
    unsafe { asm!("msr mdscr_el1, {}", "isb", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

/// Whether gdb is attached (a `brk` or a step in the kernel is its).
pub fn attached() -> bool {
    ATTACHED.load(Ordering::Acquire)
}

/// At boot, the card up: gdb awaited - the kernel stops here (a `brk`)
/// until gdb attaches and lets it go on. Without a card kept, said, and
/// not waited for: there is no other wire.
pub fn wait_at_boot() {
    if !crate::netcons::on() {
        kprintln!("[gdb] no network card kept for debugging (netdebug=): AArch64's stub has no other wire - not waiting for gdb");
        return;
    }
    *STUB.lock() = Some(Stub::default());
    kprintln!("[gdb] waiting for gdb over the network, on the kernel's card's UDP port 6667 (tools/netdebug.py --gdb PORT, then target remote :PORT)");
    ATTACHED.store(true, Ordering::Release);
    // SAFETY: a breakpoint: the exception handler takes it to `enter`.
    unsafe { asm!("brk #0") };
    kprintln!("[gdb] going on");
}

/// The kernel stopped (a `brk`, a step done): gdb's, until it says go.
/// `breakpoint`: a `brk` (else a step).
pub fn enter(frame: &mut Frame, breakpoint: bool) {
    // A step ends here: the masks it changed put back, and stepping off.
    let saved = STEP_SAVED.swap(0, Ordering::AcqRel);
    if saved & STEPPING != 0 {
        frame.spsr = (frame.spsr & !(PSTATE_D | PSTATE_I)) | (saved & (PSTATE_D | PSTATE_I));
        set_mdscr(mdscr() & !(MDSCR_SS | MDSCR_KDE));
    }
    frame.spsr &= !STEP_STATE;
    let first = !TOLD.swap(true, Ordering::AcqRel);
    let mut guard = STUB.lock();
    let Some(stub) = guard.as_mut() else { return };
    // A `brk` not the stub's: reported, and gone on from, past it.
    if breakpoint && !stub.is_breakpoint(frame.elr) {
        frame.elr += 4;
    }
    let mut registers = Aarch64Registers { x: frame.x, sp: frame.sp, pc: frame.elr, cpsr: frame.spsr as u32 };
    // gdb asks why at its first stop ('?'); after that, it is told.
    if !first {
        send(b"S05");
    }
    let mut receiver = Receiver::default();
    let action = loop {
        match receiver.feed(get()) {
            Some(Incoming::Packet(packet)) => {
                put(b'+');
                let (answer, action) = stub.handle(&packet, &mut registers, &mut Kernel);
                match action {
                    Action::Stay => send(&answer),
                    Action::Detach => {
                        send(&answer);
                        break action;
                    }
                    _ => break action,
                }
            }
            Some(Incoming::Damaged) => put(b'-'),
            Some(Incoming::Interrupt) | None => {}
        }
    };
    // The '+' of a 'c' or an 's' goes now, not with the next stop.
    flush();
    // Back into the frame: the general registers, pc and the flags. Not
    // sp: the frame is on the stack it names, and is popped by its size.
    frame.x = registers.x;
    frame.elr = registers.pc;
    frame.spsr = (frame.spsr & !PSTATE_FLAGS) | (u64::from(registers.cpsr) & PSTATE_FLAGS);
    if action == Action::Step {
        STEP_SAVED.store(STEPPING | (frame.spsr & (PSTATE_D | PSTATE_I)), Ordering::Release);
        frame.spsr = (frame.spsr & !PSTATE_D) | PSTATE_I | STEP_STATE;
        set_mdscr(mdscr() | MDSCR_SS | MDSCR_KDE);
    }
    if action == Action::Detach {
        ATTACHED.store(false, Ordering::Release);
        TOLD.store(false, Ordering::Release);
    }
}
