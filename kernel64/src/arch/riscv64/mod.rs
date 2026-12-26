//! RISC-V 64 (K169, Era 28): the third architecture.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions and the MMU (entry.rs, mmu.rs),
//! a console (a 16550, or the firmware's), traps (traps.rs), the PLIC
//! and the hart's timer, context switches, the other harts (smp.rs).
//! Not yet: programs (user mode, system calls), PCI's interrupts. Where the shared kernel asks for
//! those, the answers here say "not yet" rather than pretend.
//!
//! The kernel runs in supervisor mode, under firmware in machine mode
//! (OpenSBI on QEMU's `virt`), which it calls for what only machine mode
//! can do (sbi.rs).
//!
//! Two registers have a meaning of the kernel's choosing: `tp` holds the
//! CPU's number (`cpu`), set by entry.rs and never touched by compiled
//! code; `sscratch` is free for the trap entry.
//!
//! RV32 (K175, k175-rv32-1) is built from these same files: what differs
//! with the register's width is cfg'd on it - the first instructions
//! (entry32.rs), Sv32's `satp` and walk (mmu.rs), the trap frame's and
//! the switch's stores (`sx`/`lx`, traps.rs), the counter's and the
//! compare's two halves (timer.rs), the SBI's u64 timer argument
//! (sbi.rs), the system call's argument block (traps.rs) - and RV32's
//! 64-bit atomics are calls to the lock-backed ones (atomic64.rs).

pub mod context;
pub mod energy;
mod controller;
#[cfg(target_arch = "riscv64")]
mod entry;
/// RV32's first instructions (K175, k175-rv32-1): Sv32, the image where
/// it was loaded.
#[cfg(target_arch = "riscv32")]
mod entry32;
/// RV32's 64-bit atomics, through locks (K175: "RV32 with locks").
#[cfg(target_arch = "riscv32")]
mod atomic64;
pub mod mmu;
/// PCI Express through ECAM: AArch64's code, which has nothing of
/// AArch64 in it - the host bridge is the same generic one on QEMU's
/// `virt` for both. Interrupts from PCI devices (through the PLIC's
/// lines, or messages) are not wired yet.
#[path = "../aarch64/pci.rs"]
pub mod pci;
mod aia;
mod plic;
mod sbi;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
/// The hardware watchdog (K223): none yet - the stubs AArch64 had
/// until k223-arm-1 (`arch/watchdog_none.rs`). A hung CPU is still found and reported (`kernel/watchdog.rs`);
/// the machine then stays stopped. (Added at night-b17's merge of
/// watchdog-1, which came before the RISC-V port.)
#[path = "../watchdog_none.rs"]
pub mod watchdog;
mod traps;
mod uart;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::riscv64::{interrupt as interrupt_bit, sstatus};

/// A physical address found once and then only read: 0 for none.
pub struct Place(AtomicU64);

impl Place {
    const fn new() -> Place {
        Place(AtomicU64::new(0))
    }
    pub fn get(&self) -> Option<u64> {
        match self.0.load(Ordering::Relaxed) {
            0 => None,
            address => Some(address),
        }
    }
    fn set(&self, address: u64) {
        self.0.store(address, Ordering::Relaxed);
    }
}

/// Where SiFive's test device is mapped, if the tree has one: the way to
/// switch QEMU's `virt` off (smp.rs, `system_power`).
pub static TEST_DEVICE: Place = Place::new();

/// The console: the 16550 the tree names, mapped early; true if it named
/// one. Without, every byte goes through the firmware - slow, but there
/// is a console on any machine with an SBI.
pub fn init_early_console(serial: Option<kernel64::devicetree::Serial>) -> bool {
    match serial.filter(|serial| serial.ns16550) {
        Some(serial) => {
            let registers = mmu::map_early_device(serial.registers.start);
            // SAFETY: the tree says a 16550 is there, mapped just now.
            unsafe { uart::init(registers) };
            true
        }
        None => false,
    }
}

pub fn console_write(text: &str) {
    uart::write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    uart::write_bytes(bytes);
}

pub fn console_empty() -> bool {
    uart::transmit_empty()
}

/// Whether the transmit interrupt may write (K22): no transmit
/// interrupt here, so as `console_empty`, as on the PC. (Added at
/// night-b17's merge of k82-hunt-1, which came before this port.)
pub fn console_room() -> bool {
    console_empty()
}

/// No transmit interrupt (K22), as on AArch64: the tick writes while
/// the port is empty.
pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// Points the hart at the trap entry. With SUM off (the reset state),
/// the kernel cannot touch a program's pages through their addresses.
pub fn init_cpu() {
    // SAFETY: once, from kernel_main, on the only CPU running.
    unsafe {
        traps::init();
        asm!("csrc sstatus, {}", in(reg) sstatus::SUM as usize, options(nomem, nostack));
    }
    // FP registers off until a thread's first FP instruction (context.rs):
    // the firmware may have left them on, with its own values.
    context::set_fs(kernel64::riscv64::fp::fs::OFF);
    // How many ASID bits: before any program runs (rv-asid-1).
    mmu::say_asids(mmu::probe_asids());
    kprintln!("[memory] SUM off: the kernel touches user memory only through its copies");
}

/// Raises `ebreak` with a known value in 27 registers and checks they
/// all come back: the whole trap path round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 27 registers were changed by a trap that should have restored them all");
}

pub fn interrupts_enabled() -> bool {
    let value: usize;
    // SAFETY: reading a register.
    unsafe { asm!("csrr {}, sstatus", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as u64 & sstatus::SIE != 0
}

pub fn disable_interrupts() -> bool {
    let value: usize;
    // SAFETY: clears SIE and returns the old sstatus.
    unsafe { asm!("csrrci {}, sstatus, 2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as u64 & sstatus::SIE != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: sets SIE; the trap entry handles what then arrives.
    unsafe { asm!("csrsi sstatus, 2", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: usize;
    // SAFETY: reads a register.
    unsafe { asm!("mv {}, s0", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    frame as u64
}

/// This CPU's number: `tp` (entry.rs).
pub fn cpu() -> usize {
    let number: usize;
    // SAFETY: reads a register the kernel keeps for this.
    unsafe { asm!("mv {}, tp", out(reg) number, options(nomem, nostack, preserves_flags)) };
    number
}

pub fn interrupt_controller() -> &'static dyn crate::arch::irq::InterruptController {
    &controller::CONTROLLER
}

pub fn timer() -> &'static dyn crate::arch::irq::Timer {
    &controller::TIMER
}

pub fn clock() -> u64 {
    timer::counter()
}

pub fn clock_hz() -> u64 {
    timer::frequency()
}

pub fn timer_wake_by(at: u64) {
    timer::wake_by(at);
}

/// Hart `cpu` is going offline (K256): nothing to move, as on the
/// PC - an offline hart still takes what is routed to it and hands any
/// thread it makes ready to an online one. (Added at night-b18's merge
/// of sched-24, which came before this port; boot-arch.md W.)
pub fn cpu_leaving(_cpu: usize) {}

/// Hart `cpu` is back (K256). Nothing to move back.
pub fn cpu_back(_cpu: usize) {}

/// The PC's answers (K256): this port does not switch a hart off when
/// it is offline - it idles, ticks stopped, and answers interrupts
/// (the SBI's HSM stop is a later step). So none of these is called.
/// (Added at night-b18's merge of sched-25, which came before this
/// port; boot-arch.md W.)
pub fn can_power_off(_cpu: usize) -> bool {
    false
}

pub fn cpu_quiet() {}

pub fn cpu_unquiet() {}

pub fn power_off() -> kernel64::psci::Refusal {
    kernel64::psci::Refusal::NotSupported
}

pub fn wait_until_off(_cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    Err(kernel64::psci::Refusal::NotSupported)
}

pub fn power_on(_cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    Err(kernel64::psci::Refusal::NotSupported)
}

pub fn timer_stop_ticks() {
    timer::stop_ticks();
    // No ticks, no beats: not watched while idle (K223), as on x86 and
    // AArch64 - else an idle CPU would be found "hung".
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    // Watched again, from now (K223).
    crate::watchdog::ticking();
}

/// No random numbers from the hart: Zkr's `seed` register is not asked
/// for (QEMU's default CPU has none).
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

/// No I/O ports on RISC-V: every device is in memory.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: not yet (K169 has not reached the port contract's step 6).
pub mod syscall {
    /// How far below the top of its stack a program's stack pointer
    /// starts: as AArch64's, nothing pushed, the gap only keeping the
    /// stack pointer a multiple of 16 (the calling convention's rule).
    pub const ENTRY_STACK_GAP: u64 = 16;

    /// Names the kernel stack a program's trap on this hart lands on:
    /// the thread about to run's (traps.rs, `HartBlock`).
    pub fn set_kernel_stack(top: u64) {
        super::traps::set_kernel_stack(top);
    }

    /// Drops to user mode at `entry`, with stack pointer `stack` and
    /// two arguments for `_start` in a0 and a1, and the thread's pointer
    /// (THREAD_CREATE's, or 0) in tp. Every other register is zero, so
    /// nothing of the kernel's leaks to the program. `step`, for a
    /// debugger single-stepping from the entry, is never asked for here:
    /// STEP answers UnknownCall on RISC-V (debug.rs).
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "RISC-V cannot single-step a program");
        let top = super::traps::kernel_stack();
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::traps::enter_user(top, entry, stack, first, second, crate::threads::pointer()) }
    }
}

/// The idle loop's halt (`Scheduler::idle_round`, K?-cpu2-idle): called
/// with interrupts masked, and returning with them still masked. `wfi`
/// ends when an interrupt is pending and enabled in `sie`, whatever
/// sstatus.SIE says - the global mask does not stop the wake-up - so one
/// that came after the loop's last look ends it at once, and is taken
/// when the loop lets interrupts in. (With SIE set between a last look
/// and `wfi`, such an interrupt would be taken there, and `wfi` would
/// then sleep until the next one - which, with the ticks stopped while
/// idle (K72), may never come.) Not `nomem`: whatever the idle loop
/// read before it stays before it.
pub fn halt_masked() {
    // SAFETY: wfi changes no register and writes no memory.
    unsafe { asm!("wfi", options(nostack, preserves_flags)) };
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub lines: u32,
    pub timer_hz: u64,
    pub sstc: bool,
}

/// Makes `length` bytes at `virt` (the direct map) agree between the
/// caches and memory, for a device that does not see the caches (K164,
/// K206): with Zicbom (`kernel64::riscv64::cbom`), each block written
/// back (`cbo.clean`) before the device reads, written back and
/// forgotten (`cbo.flush`) around its writing. A fence before, so that
/// the CPU's stores come first, and one after - devices' accesses
/// included - so that the device's access comes after.
///
/// Without Zicbom (or before boot has read the tree) the fences alone:
/// right for a device that sees the caches, which every device of
/// QEMU's `virt` does; a board whose devices do not and whose harts
/// lack Zicbom cannot be served correctly, and `device.rs` says so.
pub fn dma_sync(virt: u64, length: u64, to_device: bool) {
    // SAFETY: a fence only.
    unsafe { asm!("fence rw, rw", options(nostack, preserves_flags)) };
    let block = kernel64::riscv64::cbom::block();
    for at in kernel64::riscv64::cbom::blocks(virt, length, block) {
        // SAFETY: cache maintenance by address on memory the kernel
        // maps (the direct map); it changes no data. Only run when the
        // tree said this hart has Zicbom (`cbom::set_block`).
        unsafe {
            if to_device {
                asm!(".4byte {op}", op = const kernel64::riscv64::cbom::CLEAN_A0, in("a0") at as usize, options(nostack, preserves_flags));
            } else {
                asm!(".4byte {op}", op = const kernel64::riscv64::cbom::FLUSH_A0, in("a0") at as usize, options(nostack, preserves_flags));
            }
        }
    }
    // SAFETY: a fence only.
    unsafe { asm!("fence iorw, iorw", options(nostack, preserves_flags)) };
}

/// Sets up the PLIC (or the AIA, rv-aia-1) and the timer the tree describes; also the test
/// device, for switching off. Interrupts stay masked. None if the tree
/// gives no PLIC with a context for the boot hart, or no timer rate.
/// The boot hart's context is found by its place in the tree's list
/// (`smp::boot_place`): it need not be the first listed.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    if let Some(device) = machine.riscv.test_device {
        TEST_DEVICE.set(crate::mm::map_mmio(device.start, device.size.max(PAGE)));
    }
    let hz = machine.riscv.timebase_hz?;
    // SAFETY: the caller's promises are these functions' conditions.
    unsafe {
        // The AIA where the tree has its supervisor's IMSIC and APLIC,
        // and the CPU the CSRs to drive it (Ssaia; rv-aia-1); else the
        // PLIC. A machine with neither has no device interrupts.
        let lines = match (&machine.riscv.imsic, &machine.riscv.aplic, machine.riscv.ssaia) {
            (Some(imsic), Some(aplic), true) => aia::init(imsic, aplic, smp::boot_place(machine))?,
            (Some(_), Some(_), false) if machine.riscv.plic.is_none() => {
                kprintln!("[irq] the tree has an AIA, but the CPU does not say Ssaia: its CSRs cannot be used - no device interrupts");
                return None;
            }
            _ => plic::init(machine.riscv.plic.as_ref()?, smp::boot_place(machine))?,
        };
        asm!("csrs sie, {}", in(reg) (interrupt_bit::EXTERNAL | interrupt_bit::SOFTWARE) as usize, options(nomem, nostack));
        timer::init(hz, machine.riscv.sstc);
        Some(Interrupts { lines, timer_hz: hz, sstc: machine.riscv.sstc })
    }
}

const PAGE: u64 = kernel64::memory::addr::PAGE_SIZE;

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);
static DEVICE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

pub fn device_interrupts() -> u64 {
    DEVICE_INTERRUPTS.load(Ordering::Relaxed)
}

/// An interrupt, by its cause: the timer, another hart's poke, or a
/// device through the PLIC (asked which, until none is left). Then the
/// scheduler may take the CPU (`interrupt_done`), as on the other CPUs.
fn interrupt(code: u64) {
    use kernel64::riscv64::cause;
    // The CPU's time, not the interrupted thread's (irq-time-1), given
    // to the cause's kind (irq-time-3): a hart's poke is a reschedule,
    // and an external interrupt a device's line (AIA's or the PLIC's).
    crate::interrupts::handler_entered_for(match code {
        cause::TIMER => kernel64::irqtime::Source::Timer,
        cause::SOFTWARE => kernel64::irqtime::Source::Reschedule,
        cause::EXTERNAL => kernel64::irqtime::Source::Device,
        _ => kernel64::irqtime::Source::Other,
    });
    crate::tracing::point(abi::trace::kind::INTERRUPT, code);
    match code {
        cause::TIMER => timer::on_interrupt(),
        cause::SOFTWARE => {
            // SAFETY: clears this hart's software interrupt (SSIP).
            unsafe { asm!("csrc sip, {}", in(reg) interrupt_bit::SOFTWARE as usize, options(nomem, nostack)) };
            // One software interrupt for two meanings: after
            // `stop_others`, it means halt.
            if smp::stopping() {
                halt_forever();
            }
            crate::interrupts::poked();
        }
        cause::EXTERNAL if aia::on() => {
            DEVICE_INTERRUPTS.fetch_add(aia::claim_all(), Ordering::Relaxed);
        }
        cause::EXTERNAL => {
            while let Some(line) = plic::claim_next() {
                // A device's: off, then counted - its driver turns it
                // back on when it waits (`rearm`), as on AArch64.
                plic::disable(line);
                if crate::interrupts::source_fired(line) {
                    DEVICE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
                } else {
                    UNEXPECTED.fetch_add(1, Ordering::Relaxed);
                    kprintln!("[irq] unexpected interrupt from line {line}: disabled");
                }
                plic::complete(line);
            }
        }
        _ => {
            UNEXPECTED.fetch_add(1, Ordering::Relaxed);
            kprintln!("[irq] unexpected interrupt, cause {code}");
        }
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// AArch64's checks (mod.rs there): a switch keeps every register it
/// must; interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;
    use kernel64::tickwindow::{ms_up, Bracket, TickWindow};

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 12 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 12 registers, none changed");

    let changed = traps::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 26 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 26 registers, none changed");

    let taken = timer::interrupts_taken();
    disable_interrupts();
    // The tick count read between two readings of the counter, and the
    // 35 ms counted from the second (tick-window-1, `kernel64::tickwindow`).
    // It was the ticks, then the counter: a host that stopped this CPU
    // between the two gave the ticks time the counter's span did not see
    // - "5 ticks were counted in 37 ms: more than the 4 periods that
    // passed" (aarch64-test's reserved-high boot, a loaded host).
    let (before, start) = Bracket::read(timer::counter, ticks);
    let interrupts_before = taken.load(Ordering::Relaxed);
    while timer::milliseconds_since(start.last) < 35 {
        core::hint::spin_loop();
    }
    let during = taken.load(Ordering::Relaxed) - interrupts_before;
    enable_interrupts();
    // "At once" counted in this CPU's own steps, not the clock's: the
    // interrupt is pending, so it comes within a few instructions. Five
    // milliseconds of the clock was the limit, and a busy host that
    // stopped this emulated CPU for longer failed it (K194's `make
    // test64`; K?-under-load, journal entry 250).
    let mut spins = 0u32;
    while taken.load(Ordering::Relaxed) == interrupts_before + during && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let came = taken.load(Ordering::Relaxed) - interrupts_before;
    let (counted, end) = Bracket::read(timer::counter, ticks);
    let after = counted - before;
    // The time that really passed, by the counter: 35 ms at least, more
    // if the host stopped this machine meanwhile, and then more ticks -
    // but never fewer than the periods surely between the readings, nor
    // more than those that can have been, plus one for where the start
    // fell. Outside that the count does not keep to the counter: a bug,
    // not a busy host.
    let allowed = TickWindow::new(start, end, timer::frequency(), crate::interrupts::HZ, !crate::clock::started());
    let elapsed = ms_up(allowed.longest, timer::frequency());
    assert!(during == 0, "{during} timer interrupts arrived while interrupts were masked");
    assert!(came >= 1, "no timer interrupt came within a million spins of unmasking");
    let least = allowed.least.max(3);
    assert!(after >= least, "after 35 ms masked only {after} ticks were counted, not the {least} that passed");
    assert!(after <= allowed.most, "{after} ticks were counted in {elapsed} ms: more than the {} periods that passed", allowed.most);
    kprintln!("[selftest] interrupts masked for 35 ms: no tick arrived; unmasked: {after} counted at once, {elapsed} ms after masking");

    let unexpected = UNEXPECTED.load(Ordering::Relaxed);
    assert!(unexpected == 0, "{unexpected} interrupts arrived that nothing asked for");
}

pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this hart for good. `wfi` may return for an interrupt even
/// when masked, hence the loop.
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        // SAFETY: wfi touches no memory.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// What the kernel can say about the hart and its firmware: the CPU's
/// identity registers are machine mode's, so the firmware is asked.
pub struct Report {
    pub firmware: &'static str,
    pub sbi_version: (u64, u64),
    pub vendor: u64,
    pub architecture: u64,
    pub implementation: u64,
}

pub fn report() -> Report {
    let (firmware, major, minor) = sbi::firmware();
    let ask = |fid| sbi::call(sbi::BASE, fid, 0, 0, 0).1;
    Report { firmware, sbi_version: (major, minor), vendor: ask(4), architecture: ask(5), implementation: ask(6) }
}

/// The device tree the firmware left at `physical`, as AArch64's
/// (mod.rs there): through the low mapping of its GiB before the
/// kernel's tables, the direct map after.
pub fn device_tree(physical: u64) -> Option<&'static [u8]> {
    use kernel64::devicetree::{Header, HEADER_SIZE};
    use kernel64::memory::addr::{phys_to_virt, physical_offset, PhysAddr};
    const GIB: u64 = 1 << 30;

    if physical == 0 || !physical.is_multiple_of(8) || physical >> 39 != 0 {
        return None;
    }
    let early = physical_offset() == 0;
    let room = if early { GIB - physical % GIB } else { u64::MAX };
    if room < HEADER_SIZE as u64 {
        return None;
    }
    let address = phys_to_virt(PhysAddr::new(physical));
    // SAFETY: the header's bytes are mapped (entry.rs's GiB, or the
    // direct map) and nothing writes there while a slice from here is
    // read (main.rs's take_tree_seed, boot-rng-1, zeroes /chosen's random
    // bytes between the early slices' last read and the next call).
    let header = unsafe { &*address.as_ptr::<[u8; HEADER_SIZE]>() };
    let size = u64::from(Header::parse(header).ok()?.total_size);
    if size > room {
        return None;
    }
    // SAFETY: as above, for the whole blob.
    Some(unsafe { core::slice::from_raw_parts(address.as_ptr::<u8>(), size as usize) })
}

/// The Goldfish clock's seconds since 1970, if the tree has one (QEMU
/// `virt`): nanoseconds in two 32-bit registers, low first - reading
/// the low one latches the high.
pub fn goldfish_seconds(registers: kernel64::devicetree::Range) -> Option<u64> {
    let base = crate::mm::map_mmio(registers.start, registers.size.max(PAGE));
    // SAFETY: the clock's registers, mapped as device memory.
    let nanoseconds = unsafe {
        let low = (base as *const u32).read_volatile();
        let high = ((base + 4) as *const u32).read_volatile();
        u64::from(high) << 32 | u64::from(low)
    };
    (nanoseconds != 0).then_some(nanoseconds / 1_000_000_000)
}

/// Deliberate faults, for checking the trap entry's reports and the page
/// tables' protections. Only built with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// `ret` (0x00008067), stored as data in .data, which is mapped
    /// without X.
    #[used]
    static mut DATA: [u32; 1] = [0x0000_8067];

    pub fn execute_data() {
        let address = core::hint::black_box(&raw const DATA as *const ());
        // SAFETY: none - this is meant to fault.
        let code: extern "C" fn() = unsafe { core::mem::transmute(address) };
        code();
    }

    /// An address no table maps: 2 GiB below the kernel's window.
    pub fn page_fault() -> u64 {
        let address = 0xFFFF_FFFF_0000_0000u64 as *const u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }

    #[allow(unconditional_recursion)]
    pub fn overflow_stack(depth: u64) -> u64 {
        let frame = core::hint::black_box([depth; 64]);
        overflow_stack(depth + 1) + frame[7]
    }

    pub fn null_read() -> u64 {
        let address = core::hint::black_box(core::ptr::null::<u64>());
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }
}

/// A line for a PCI pin wired to `gsi` (K14): not here - this port's
/// boot reads the device tree, not ACPI's routing, so no route is ever
/// told (added at night-b16's merge, as AArch64's).
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
