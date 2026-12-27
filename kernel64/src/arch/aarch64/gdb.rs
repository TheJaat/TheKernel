//! The gdb stub on AArch64 (TheTaaJ K225, k225-rest-1): gdb's remote
//! protocol (kernel64::gdbstub) over the kernel's network card, as a
//! PC's stub does it with `netdebug=` (arch/x86_64/gdb.rs, netdebug-2).
//! Only in a kernel built with the `gdb-stub` feature, and only with
//! `netdebug=` on the command line and a card kept: these machines have
//! no second serial port to give gdb, so without a card the kernel says
//! so and does not wait.
//!
//! It waits for gdb at boot, once the card is up; from then until gdb
//! detaches, gdb's breakpoints and steps in the kernel stop it there.
//! On a panic, too. Not on a machine that enforces Secure Boot
//! (k225-rest-2, `kernel64::gdbstub::stub_allowed`): there it says so
//! and never waits. gdb's datagrams come to the card's UDP port 6667,
//! the stub's answers go back; `tools/netdebug.py --gdb-socket PATH` is gdb's
//! way in on the host.
//!
//! What differs from x86:
//! - the breakpoint is `brk #0`, four bytes, and the address saved is
//!   the `brk`'s own: a stop at one of gdb's stays there, where gdb
//!   expects it; the stub's own stops (the boot's wait, a panic's) are
//!   `brk #0x4744` and are reported past it, as an `int3` would be, or
//!   the kernel would take it again for ever. Any other `brk` is not
//!   gdb's and goes the kernel's usual way (k225-rest-2). One gdb
//!   removed while another CPU was on its way here runs as it was;
//! - a breakpoint is written as one aligned 32-bit store, so that no
//!   CPU ever fetches half a `brk` and half the instruction it hides;
//! - a step is MDSCR_EL1.SS with KDE (debug exceptions at EL1) and the
//!   saved PSTATE.SS, with PSTATE.D cleared for the one instruction (a
//!   step is not taken while debug exceptions are masked) and PSTATE.I
//!   set (an interrupt would be stepped into instead, as Linux's kgdb
//!   says); both are put back at the next stop, and MDSCR_EL1's SS and
//!   KDE as they were (a program being stepped may have SS on). Kept
//!   for each CPU: MDSCR_EL1 is each CPU's own;
//! - code is written through the direct map, then the data cache is
//!   cleaned to the point of unification and the instruction cache
//!   invalidated, so the CPU fetches the new instruction;
//! - an address is translated by the CPU itself (`at s1e1r`), so that
//!   one with nothing there is an `E14` and not a fault in the stub; so
//!   is one in Device memory, or anywhere but the machine's memory
//!   (`mm::is_ram`): a device's register read through the cached direct
//!   map may hang the machine, and reading one may change it.
//!
//! Polled, with interrupts off, on the CPU that stopped: the other CPUs
//! run on (a stop is this CPU's).

use super::vectors::{Frame, STEP_STATE};
use crate::irqlock::IrqLock;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel64::gdbstub::{
    aarch64_par, frame, Aarch64Registers, Action, Incoming, Receiver, Stop, Stub, Target, AARCH64_CPSR_FLAGS, AARCH64_STUB_COMMENT,
};
use kernel64::memory::addr::{phys_to_virt, PhysAddr};
use kernel64::smp::MAX_CPUS;

/// gdb is there: `brk`s and steps in the kernel stop it.
static ATTACHED: AtomicBool = AtomicBool::new(false);
/// gdb has seen the first stop (it asks for that one with '?'; the
/// later ones it is told of).
static TOLD: AtomicBool = AtomicBool::new(false);
static STUB: IrqLock<Option<Stub>> = IrqLock::new(None);
/// While a step runs on a CPU: the stepped code's PSTATE.D and PSTATE.I
/// and that CPU's MDSCR_EL1 SS and KDE as they were, plus STEPPING - put
/// back at the stop the step ends in, which is on the same CPU (the
/// step runs with interrupts masked). One for each CPU (k225-rest-2):
/// a step on one CPU is no other's, and MDSCR_EL1 is each CPU's own.
static STEP_SAVED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
const STEPPING: u64 = 1 << 63;

/// PSTATE's debug and interrupt masks, as saved in SPSR_EL1.
const PSTATE_D: u64 = 1 << 9;
const PSTATE_I: u64 = 1 << 7;
/// MDSCR_EL1: software step, and debug exceptions at EL1. (Neither is
/// where PSTATE_D or PSTATE_I is: all four fit in one saved word.)
const MDSCR_SS: u64 = 1 << 0;
const MDSCR_KDE: u64 = 1 << 13;

/// This CPU's step state.
fn step_saved() -> &'static AtomicU64 {
    &STEP_SAVED[crate::arch::cpu().min(MAX_CPUS - 1)]
}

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
    /// The physical page `virt` is in, if the CPU can read it at EL1 and
    /// it is Normal memory: the translation the MMU itself makes (`at
    /// s1e1r`), so whatever the page size and the tables' shape.
    fn translate(virt: u64) -> Option<u64> {
        let par: u64;
        // SAFETY: an address translation instruction: it reads the
        // tables and writes PAR_EL1, nothing else, and never faults.
        // Interrupts are off, so nothing else uses PAR_EL1 meanwhile.
        unsafe { asm!("at s1e1r, {v}", "isb", "mrs {p}, par_el1", v = in(reg) virt, p = out(reg) par, options(nostack, preserves_flags)) };
        aarch64_par(par)
    }

    /// The physical address of `virt`, if the stub may reach it through
    /// the direct map (k225-rest-2): Normal memory where `virt` is, the
    /// machine's memory - never a device's registers, whatever the
    /// tables call them - and mapped as Normal memory in the direct map
    /// too, at the same place.
    fn physical(virt: u64) -> Option<u64> {
        let page = Kernel::translate(virt)?;
        let physical = page | (virt & 0xfff);
        if !crate::mm::is_ram(physical, 1) {
            return None;
        }
        let direct = phys_to_virt(PhysAddr::new(physical)).as_u64();
        (Kernel::translate(direct) == Some(page)).then_some(physical)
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
        let written = match <[u8; 4]>::try_from(data) {
            // An instruction (a breakpoint, or what it hid): one aligned
            // 32-bit store (k225-rest-2), so that another CPU fetching
            // it sees the old instruction or the new, never half of each.
            // Four aligned bytes are in one page.
            Ok(word) if address % 4 == 0 => match Kernel::physical(address) {
                Some(physical) => {
                    let at = phys_to_virt(PhysAddr::new(physical)).as_mut_ptr::<u32>();
                    // SAFETY: four mapped bytes of memory, aligned,
                    // through the direct map; `dc cvau` only cleans.
                    unsafe {
                        at.write_volatile(u32::from_ne_bytes(word));
                        asm!("dc cvau, {}", in(reg) at, options(nostack, preserves_flags));
                    }
                    true
                }
                None => false,
            },
            // SAFETY: a mapped byte, through the direct map; `dc cvau`
            // on an address just written, which only cleans the cache.
            _ => Kernel::each(address, data.len(), |at, n| unsafe {
                at.write_volatile(data[n]);
                asm!("dc cvau, {}", in(reg) at, options(nostack, preserves_flags));
            }),
        };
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
    if !crate::efi::gdb_stub_allowed() || !crate::netcons::gdb_allowed() {
        return;
    }
    *STUB.lock() = Some(Stub::default());
    kprintln!("[gdb] waiting for gdb over the network, on the kernel's card's UDP port 6667 (tools/netdebug.py --gdb-socket PATH, then target remote | nc -U PATH)");
    ATTACHED.store(true, Ordering::Release);
    // What was said reaches the serial line before the CPU stops, as on
    // x86_64 (stack-night-3's E3): the stub's loop polls only the network
    // with interrupts off, and a line held behind a program's half line
    // would wait there for gdb. At boot, before the log service.
    crate::console::drain();
    stop();
    kprintln!("[gdb] going on");
}

/// The stub's own stop: a `brk` with its number, which the exception
/// handler takes to `enter` while gdb is attached.
#[inline(always)]
pub fn stop() {
    // SAFETY: a breakpoint: the exception handler takes it to `enter`
    // (or, with gdb not attached, reports it and goes on past it).
    unsafe { asm!("brk #{n}", n = const AARCH64_STUB_COMMENT) };
}

/// The kernel took a `brk` or ended a step with gdb attached. `brk`:
/// the `brk`'s number (None: a step). True if it was gdb's - stopped
/// for it until it said go, or let run again; false if not, for the
/// kernel's usual way with a `brk`.
pub fn enter(frame: &mut Frame, brk: Option<u16>) -> bool {
    // A step ends here: the masks it changed put back, and this CPU's
    // MDSCR_EL1 as it was before it - a program's step left on.
    let saved = step_saved().swap(0, Ordering::AcqRel);
    let stepping = saved & STEPPING != 0;
    if stepping {
        frame.spsr = (frame.spsr & !(PSTATE_D | PSTATE_I | STEP_STATE)) | (saved & (PSTATE_D | PSTATE_I));
        set_mdscr((mdscr() & !(MDSCR_SS | MDSCR_KDE)) | (saved & (MDSCR_SS | MDSCR_KDE)));
    }
    let mut guard = STUB.lock();
    let Some(stub) = guard.as_mut() else { return false };
    if let Some(number) = brk {
        let mut word = [0u8; 4];
        let there = Kernel.read(frame.elr, &mut word).then_some(&word[..]);
        match stub.trap::<Aarch64Registers>(frame.elr, there, number == AARCH64_STUB_COMMENT, stepping) {
            // gdb's: it stays on it, as gdb wants.
            Stop::Here => {}
            // The stub's own: reported, and gone on from, past it.
            Stop::Past => frame.elr += 4,
            // Removed while this CPU was on its way: run what is there.
            Stop::Again => return true,
            Stop::Deliver => return false,
        }
    }
    let first = !TOLD.swap(true, Ordering::AcqRel);
    let mut registers = Aarch64Registers { x: frame.x, sp: frame.sp, pc: frame.elr, cpsr: frame.spsr as u32 };
    // gdb asks why at its first stop ('?'); after that, it is told.
    if !first {
        send(b"S05");
    }
    let mut receiver = Receiver::default();
    let mut epoch = crate::netcons::gdb_epoch();
    let action = loop {
        let byte = get();
        // A session begun or ended since (k225-rest-2's fifth review):
        // what the reader held was the old one's.
        let now = crate::netcons::gdb_epoch();
        if now != epoch {
            epoch = now;
            receiver = Receiver::default();
        }
        match receiver.feed(byte) {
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
    // sp, nor the rest of cpsr: the stub refused gdb those
    // (`Machine::accepts`) - the frame is on the stack sp names, and is
    // popped by its size.
    frame.x = registers.x;
    frame.elr = registers.pc;
    let flags = u64::from(AARCH64_CPSR_FLAGS);
    frame.spsr = (frame.spsr & !flags) | (u64::from(registers.cpsr) & flags);
    if action == Action::Step {
        let before = mdscr();
        step_saved().store(STEPPING | (frame.spsr & (PSTATE_D | PSTATE_I)) | (before & (MDSCR_SS | MDSCR_KDE)), Ordering::Release);
        frame.spsr = (frame.spsr & !PSTATE_D) | PSTATE_I | STEP_STATE;
        set_mdscr(before | MDSCR_SS | MDSCR_KDE);
    }
    if action == Action::Detach {
        ATTACHED.store(false, Ordering::Release);
        TOLD.store(false, Ordering::Release);
    }
    true
}
