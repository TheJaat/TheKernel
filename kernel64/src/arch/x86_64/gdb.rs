//! The gdb stub on a PC (TheTaaJ K198): gdb's remote protocol
//! (kernel64::gdbstub) on COM2, the second serial port - COM1 is the
//! kernel's log. Only in a kernel built with the `gdb-stub` feature:
//! it waits for gdb at boot, and from then until gdb detaches, every
//! breakpoint (`int3`) and every step in the kernel stops it there, for
//! gdb to look at. On a panic, too.
//!
//! With `netdebug=` on the command line (K225, netdebug-2) gdb's bytes
//! go over the kernel's network card instead (crate::netcons): its
//! datagrams to port 6667, the stub's answers back, a packet's worth at
//! a time; `tools/netdebug.py --gdb-socket PATH` is gdb's way in on the host.
//!
//! Polled, with interrupts off, on the CPU that stopped: the other CPUs
//! run on (a stop is this CPU's). No locks but the stub's own and the
//! card's (`netcons`, waited for) - and the allocator's, for the stub's
//! packets (a known limit, k225-rest-2's journal). Not the generator's:
//! gdb's nonces are made from a secret drawn when the card was started
//! (k225-rest-2's fourth review). Memory
//! is reached by walking the page tables by hand, so that an address
//! with nothing there is an `E14` and not a fault inside the stub - and
//! only the machine's memory (k225-rest-2, `mm::is_ram`), mapped
//! cached: the direct map covers all of the first 4 GiB, devices'
//! registers too, and reading one can change it.
//!
//! An `int3` gdb removed while another CPU was on its way here is not
//! a stop: that CPU runs the instruction now back in its place, rather
//! than going on after its first byte (k225-rest-2).
//!
//! Not on a machine that enforces Secure Boot (k225-rest-2,
//! `kernel64::gdbstub::stub_allowed`): there it says so and never waits.

use super::idt::InterruptFrame;
use super::port::{inb, outb};
use crate::irqlock::IrqLock;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel64::gdbstub::{frame, x86_write_back, Action, Incoming, Receiver, Registers, Stop, Stub, Target, TRAP_FLAG};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, PAGE_SIZE};

const COM2: u16 = 0x2F8;
const DATA: u16 = 0;
const INTERRUPTS: u16 = 1;
const FIFO: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

/// gdb is there: breakpoints and steps in the kernel stop it.
static ATTACHED: AtomicBool = AtomicBool::new(false);
/// gdb has seen the first stop (it asks for that one with '?'; the
/// later ones it is told of).
static TOLD: AtomicBool = AtomicBool::new(false);
static STUB: IrqLock<Option<Stub>> = IrqLock::new(None);
/// gdb is over the network, not COM2 (set once, at boot).
static OVER_NET: AtomicBool = AtomicBool::new(false);

/// The stub's bytes not yet sent over the network: sent as one datagram
/// when the stub next waits for gdb (or when full). Only the stopped CPU
/// uses it, holding `STUB`.
struct Out {
    bytes: [u8; 4096],
    length: usize,
}

static OUT: IrqLock<Out> = IrqLock::new(Out { bytes: [0; 4096], length: 0 });

fn over_net() -> bool {
    OVER_NET.load(Ordering::Relaxed)
}

/// What is waiting in `OUT`, sent.
fn flush() {
    let mut out = OUT.lock();
    if out.length > 0 {
        let length = out.length;
        crate::netcons::gdb_send(&out.bytes[..length]);
        out.length = 0;
    }
}

/// COM2 as COM1 is: 115200 baud, 8N1, polled.
fn init() {
    // SAFETY: COM2's documented setup; it touches nothing else.
    unsafe {
        outb(COM2 + INTERRUPTS, 0x00);
        outb(COM2 + LINE_CONTROL, 0x80);
        outb(COM2 + DATA, 0x01);
        outb(COM2 + INTERRUPTS, 0x00);
        outb(COM2 + LINE_CONTROL, 0x03);
        outb(COM2 + FIFO, 0xC7);
        outb(COM2 + MODEM_CONTROL, 0x0B);
    }
}

fn put(byte: u8) {
    if over_net() {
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
        return;
    }
    // SAFETY: the UART's normal operation.
    unsafe {
        while inb(COM2 + LINE_STATUS) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        outb(COM2 + DATA, byte);
    }
}

fn get() -> u8 {
    if over_net() {
        // Whatever the stub said goes first: gdb answers it.
        flush();
        loop {
            if let Some(byte) = crate::netcons::gdb_byte() {
                return byte;
            }
            core::hint::spin_loop();
        }
    }
    // SAFETY: the UART's normal operation.
    unsafe {
        while inb(COM2 + LINE_STATUS) & 0x01 == 0 {
            core::hint::spin_loop();
        }
        inb(COM2 + DATA)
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

/// The kernel's memory, through the page tables of the CPU's CR3.
struct Kernel;

impl Kernel {
    /// The physical address of `virt`, if the stub may reach it through
    /// the direct map (k225-rest-2): mapped cached, the machine's memory,
    /// and in the direct map at the same place.
    fn physical(virt: u64) -> Option<u64> {
        let physical = Kernel::translate(virt)?;
        if !crate::mm::is_ram(physical, 1) {
            return None;
        }
        let direct = phys_to_virt(PhysAddr::new(physical)).as_u64();
        (Kernel::translate(direct) == Some(physical)).then_some(physical)
    }

    /// The physical address of `virt`, if it is mapped write-back: the
    /// leaf's PAT index chooses a write-back type in IA32_PAT
    /// (`x86_write_back`; k225-rest-2's second review). Device registers
    /// and the screen are mapped otherwise.
    fn translate(virt: u64) -> Option<u64> {
        let pat: u64;
        let cr3: u64;
        // SAFETY: reading IA32_PAT (0x277, every 64-bit CPU has it) and
        // CR3 has no effect.
        unsafe {
            let (low, high): (u32, u32);
            core::arch::asm!("rdmsr", in("ecx") 0x277u32, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
            pat = u64::from(high) << 32 | u64::from(low);
            core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
        }
        let mut table = cr3 & 0x000f_ffff_ffff_f000;
        for level in (0..4).rev() {
            let index = (virt >> (12 + 9 * level)) & 0x1ff;
            // SAFETY: a page table, through the direct map.
            let entry = unsafe { phys_to_virt(PhysAddr::new(table + index * 8)).as_ptr::<u64>().read_volatile() };
            if entry & 1 == 0 {
                return None;
            }
            let address = entry & 0x000f_ffff_ffff_f000;
            // A huge page (1 GiB, 2 MiB): the rest of the address is in it.
            if level > 0 && level < 3 && entry & 0x80 != 0 {
                if !x86_write_back(entry, true, pat) {
                    return None;
                }
                let size = 1u64 << (12 + 9 * level);
                return Some((address & !(size - 1)) + (virt & (size - 1)));
            }
            if level == 0 && !x86_write_back(entry, false, pat) {
                return None;
            }
            table = address;
        }
        Some(table + (virt & (PAGE_SIZE - 1)))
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
        // Through the direct map: the kernel's code is read-only where it
        // runs, and a breakpoint goes in all the same.
        // SAFETY: a mapped byte, through the direct map.
        Kernel::each(address, data.len(), |at, n| unsafe { at.write_volatile(data[n]) })
    }
}

/// Whether gdb is attached (a breakpoint or a step in the kernel is its).
pub fn attached() -> bool {
    ATTACHED.load(Ordering::Acquire)
}

/// At boot: COM2 ready, gdb awaited - the kernel stops here (an `int3`)
/// until gdb attaches and lets it go on.
pub fn wait_at_boot() {
    if !crate::efi::gdb_stub_allowed() {
        return;
    }
    // The stub made only once it will be waited on (k225-rest-2's third
    // review): refused, no stub is left for a later breakpoint to enter.
    if crate::netcons::on() {
        if !crate::netcons::gdb_allowed() {
            return;
        }
        *STUB.lock() = Some(Stub::default());
        OVER_NET.store(true, Ordering::Release);
        kprintln!("[gdb] waiting for gdb over the network, on the kernel's card's UDP port 6667 (tools/netdebug.py --gdb-socket PATH, then target remote | nc -U PATH)");
    } else {
        *STUB.lock() = Some(Stub::default());
        init();
        kprintln!("[gdb] waiting for gdb on COM2, the second serial port (target remote ...)");
    }
    ATTACHED.store(true, Ordering::Release);
    // What was said reaches the serial line before the CPU stops
    // (stack-night-3's E3): the kernel's lines go out by COM1's transmit
    // interrupt (console-fast-1), and the stub's loop polls only gdb's
    // wire with interrupts off - the line above stopped mid-way, and
    // netdebug-test, which runs gdb once the serial log says it waits,
    // never did. At boot, before the log service: nothing is replayed.
    crate::console::drain();
    // SAFETY: a breakpoint: the exception handler takes it to `enter`.
    unsafe { core::arch::asm!("int3") };
    kprintln!("[gdb] going on");
}

/// The kernel stopped (a breakpoint, a step): gdb's, until it says go.
pub fn enter(frame: &mut InterruptFrame) {
    let mut guard = STUB.lock();
    let Some(stub) = guard.as_mut() else { return };
    // An int3: the instruction pointer is past it. Still there, or gdb
    // took it out while this CPU waited for the lock (then the
    // instruction back in its place runs now, from its start).
    if frame.vector == 3 {
        let at = frame.rip.wrapping_sub(1);
        let mut byte = [0u8];
        let there = Kernel.read(at, &mut byte).then_some(&byte[..]);
        if stub.trap::<Registers>(at, there, true, false) == Stop::Again {
            frame.rip = at;
            return;
        }
    }
    let first = !TOLD.swap(true, Ordering::AcqRel);
    let mut registers = Registers {
        general: [
            frame.rax, frame.rbx, frame.rcx, frame.rdx, frame.rsi, frame.rdi, frame.rbp, frame.rsp, frame.r8, frame.r9, frame.r10,
            frame.r11, frame.r12, frame.r13, frame.r14, frame.r15,
        ],
        rip: frame.rip,
        eflags: frame.rflags as u32,
        segments: [frame.cs as u32, frame.ss as u32, 0, 0, 0, 0],
    };
    if frame.vector == 3 {
        stub.stopped_at_breakpoint(&mut registers);
    }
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
    // Every general register back, rsp too (k225-rest-2: `iretq` pops
    // it from the frame); not the segments, which the stub refused gdb
    // (`Machine::accepts`).
    let general = registers.general;
    (frame.rax, frame.rbx, frame.rcx, frame.rdx, frame.rsi, frame.rdi, frame.rbp, frame.rsp) =
        (general[0], general[1], general[2], general[3], general[4], general[5], general[6], general[7]);
    (frame.r8, frame.r9, frame.r10, frame.r11, frame.r12, frame.r13, frame.r14, frame.r15) =
        (general[8], general[9], general[10], general[11], general[12], general[13], general[14], general[15]);
    frame.rip = registers.rip;
    let flags = (frame.rflags & !0xffff_ffff) | u64::from(registers.eflags);
    frame.rflags = match action {
        Action::Step => flags | u64::from(TRAP_FLAG),
        _ => flags & !u64::from(TRAP_FLAG),
    };
    if action == Action::Detach {
        ATTACHED.store(false, Ordering::Release);
        TOLD.store(false, Ordering::Release);
    }
}
