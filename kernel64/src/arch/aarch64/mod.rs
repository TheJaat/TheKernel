//! AArch64.
//!
//! Everything the kernel asks of an architecture: the first
//! instructions and the MMU, a serial console, exceptions, interrupts
//! and a timer, context switches, system calls, and the other CPUs.

pub mod context;
mod controller;
pub mod debugregs;
mod entry;
// The gdb stub over the kernel's network card (K225, k225-rest-1).
#[cfg(feature = "gdb-stub")]
pub mod gdb;
mod gic;
pub mod mmu;
pub mod pci;
mod pl011;
pub mod pnmi;
pub mod smp;
pub mod spec;
pub mod split;
pub mod energy;
pub mod thermal;
pub mod timer;
mod vectors;
pub mod watchdog;

use core::arch::asm;

/// Where QEMU's `virt` machine has its serial port, and the clock that
/// port counts from. Used only when the device tree does not say: a
/// guess, which is right on that one machine and may be anything on
/// another - but a kernel with no tree and no console could not even
/// say that it has no tree.
const QEMU_VIRT_UART: u64 = 0x0900_0000;
const QEMU_VIRT_UART_CLOCK: u32 = 24_000_000;

/// Sets up the earliest output there is: the serial port the device
/// tree described. Returns false if it described none (or none whose
/// clock it gave) and the guess above was used for what was missing.
pub fn init_early_console(serial: Option<kernel64::devicetree::Serial>) -> bool {
    let address = serial.map(|serial| serial.registers.start);
    let clock = serial.and_then(|serial| serial.clock_hz);
    let registers = mmu::map_early_device(address.unwrap_or(QEMU_VIRT_UART));
    // SAFETY: the tree (or, failing it, the virt machine's layout) says
    // a PL011 is at that address, just mapped as device memory; this is
    // called once, before anything is printed.
    unsafe { pl011::init(registers, clock.unwrap_or(QEMU_VIRT_UART_CLOCK)) };
    address.is_some() && clock.is_some()
}

pub fn console_write(text: &str) {
    pl011::write_bytes(text.as_bytes());
}

/// The same for bytes that may not be whole text.
pub fn console_write_bytes(bytes: &[u8]) {
    pl011::write_bytes(bytes);
}

/// Whether the console could take a chunk (console::CHUNK, twice that
/// with every "\n" a "\r\n") without waiting (K22): the PL011's
/// transmit queue, 32 bytes deep, is empty.
pub fn console_empty() -> bool {
    pl011::transmit_empty()
}

/// Whether the transmit interrupt may write (K22): the PL011's queue
/// at or below its trigger, 4 bytes - `pl011::fill`'s room.
pub fn console_room() -> bool {
    pl011::transmit_room()
}

/// The PL011's transmit interrupt (K22), once the kernel has taken the
/// port's line (`take_console_line`): the transmit half of its mask.
/// The receive half is the `serial` driver's, and kept as it is.
pub fn console_transmit_interrupt(on: bool) {
    pl011::transmit_interrupt(on);
}

/// From the transmit interrupt: the next bytes, as many as the queue
/// surely has room for. Returns how many were taken.
pub fn console_fill(next: impl FnMut() -> Option<u8>) -> usize {
    pl011::fill(next)
}

/// The PL011's one interrupt line becomes the kernel's (K22): on at the
/// GIC from now on, for good, so that its transmit half writes the log
/// as COM1's does on the PC. Its receive half is still the `serial`
/// driver's: the line init is handed (`controller.wired`) is told when
/// bytes arrive, the port's receive half switched off meanwhile and on
/// again when the driver waits - in place of switching the whole line
/// off at the GIC. Kernel messages written directly (early boot, a
/// panic's last words, the gdb stub) still poll the port, as before:
/// they never wait for the interrupt.
pub fn take_console_line(serial: Option<kernel64::devicetree::Serial>) {
    let Some((line, edge)) = serial.and_then(|serial| serial.interrupt) else {
        kprintln!("[serial] the device tree gives the port no interrupt: the tick writes programs' output (K22)");
        return;
    };
    if !gic::has_shared(line) {
        kprintln!("[serial] the port's interrupt {line} is not one the GIC has: the tick writes programs' output (K22)");
        return;
    }
    pl011::take_line(line);
    gic::enable_shared(line, edge);
    gic::enable(line);
    crate::console::transmit_by_interrupt();
    kprintln!("[serial] the port's interrupt {line} is the kernel's: its transmit half writes programs' output (K22)");
}

/// The CPU's ID registers as programs read them (K181): each register
/// shown (`kernel64::aarch64::id_registers`) at the lowest any CPU has
/// it. Every CPU notes its own as it starts (`init_cpu`); a program's
/// `mrs` is answered from here (vectors.rs), not from the CPU it
/// happens to run on.
pub mod id_registers {
    use core::sync::atomic::{AtomicU64, Ordering};
    use kernel64::aarch64::id_registers::{lowest, shown, SHOWN};

    /// Not yet noted: no shown value has all its bits set (each register
    /// hides some fields).
    const NONE: u64 = u64::MAX;
    static VALUES: [AtomicU64; SHOWN.len()] = [const { AtomicU64::new(NONE) }; SHOWN.len()];

    fn hardware(register: (u8, u8)) -> u64 {
        let value: u64;
        // SAFETY: reading an ID register at EL1 has no effect.
        unsafe {
            match register {
                (4, 0) => core::arch::asm!("mrs {}, id_aa64pfr0_el1", out(reg) value, options(nomem, nostack)),
                (6, 0) => core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) value, options(nomem, nostack)),
                (6, 1) => core::arch::asm!("mrs {}, id_aa64isar1_el1", out(reg) value, options(nomem, nostack)),
                _ => value = 0,
            }
        }
        value
    }

    /// This CPU's features, lowered into what every CPU shows.
    pub fn note_this_cpu() {
        for (slot, &register) in VALUES.iter().zip(SHOWN.iter()) {
            let mine = shown(register, hardware(register));
            // Two CPUs may start at once: each lowers what the other
            // left.
            let mut now = slot.load(Ordering::Acquire);
            loop {
                let new = if now == NONE { mine } else { lowest(register, now, mine) };
                match slot.compare_exchange(now, new, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => break,
                    Err(seen) => now = seen,
                }
            }
        }
    }

    /// What a program reads from sys_reg(3, 0, 0, CRm, op2): 0 for the
    /// registers not shown.
    pub fn value(register: (u8, u8)) -> u64 {
        SHOWN.iter().position(|&r| r == register).map_or(0, |n| match VALUES[n].load(Ordering::Acquire) {
            NONE => 0,
            value => value,
        })
    }
}

/// Points the CPU at the kernel's exception vectors: from here on a
/// fault is a message rather than silence.
pub fn init_cpu() {
    // SAFETY: called once, from kernel_main, on the only CPU running,
    // before any thread exists.
    unsafe {
        // Separate tables or not (K94): before the vectors, which are
        // the trampoline's if so, and before the kernel's tables are made.
        split::decide();
        vectors::init();
        context::enable_fpu();
        // The debugger's registers unlocked, and off (K262).
        debugregs::init_this_cpu();
        // What this CPU shows programs of its features (K181).
        id_registers::note_this_cpu();
        // PAN (K84): the kernel touches programs' memory only through
        // its copies.
        if mmu::enable_pan() {
            kprintln!("[memory] PAN on: the kernel touches user memory only through its copies");
        } else {
            kprintln!("[memory] PAN off: this CPU does not have it");
        }
    }
}

/// Raises a breakpoint exception, which the handler reports and
/// resumes from - with every register holding a known value, checked
/// afterwards. Proves the whole exception path - vector, save, Rust,
/// restore, `eret` - round-trips, and loses nothing on the way.
pub fn breakpoint() {
    let changed = vectors::round_trip();
    assert!(changed == 0, "{changed} of 31 registers were changed by an exception that should have restored them all");
}

/// Whether this CPU accepts interrupts now. PSTATE has four mask bits,
/// "DAIF"; the I bit (bit 7 as `mrs` shows it) masks ordinary
/// interrupts. Set means masked - the opposite sense from x86's IF.
/// With pseudo-NMIs (k223-arm-1, `pnmi.rs`) the GIC's priority mask must
/// let them through too.
pub fn interrupts_enabled() -> bool {
    let daif: u64;
    // SAFETY: reading the mask bits has no side effects.
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    if pnmi::on() {
        return kernel64::pnmi::irqs_on(daif, pnmi::read_pmr());
    }
    daif & kernel64::pnmi::DAIF_I == 0
}

/// Disables interrupts, returning whether they were enabled - to hand
/// back to `restore_interrupts`. With pseudo-NMIs, by priority: the
/// stop, the dump and the watchdog's timer still come (k223-arm-1).
pub fn disable_interrupts() -> bool {
    let were_enabled = interrupts_enabled();
    if pnmi::on() {
        pnmi::write_pmr(kernel64::pnmi::PMR_OFF);
    } else {
        // SAFETY: only sets the I mask bit.
        unsafe { asm!("msr daifset, #2", options(nomem, nostack, preserves_flags)) };
    }
    were_enabled
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

// Always inlined: an interrupt that waited for the mask is taken on the
// instruction after `msr daifclr`, so the idle loop's wake-ups are
// sampled where this body is. Out of line (it grew pnmi::on(), k223-arm-1)
// aarch64-profile-test found 43% of its samples here instead of in the
// idle loop's own symbols. Inlining changes no behaviour: the same
// instructions run in the caller.
#[inline(always)]
pub fn enable_interrupts() {
    // With pseudo-NMIs both masks open: PMR, and PSTATE.I, which every
    // exception sets (k223-arm-1).
    if pnmi::on() {
        pnmi::write_pmr(kernel64::pnmi::PMR_ON);
    }
    // SAFETY: only clears the I mask bit; the vectors handle whatever
    // then arrives.
    unsafe { asm!("msr daifclr, #2", options(nomem, nostack, preserves_flags)) };
}

/// Which CPU this is: the kernel's number for it, 0 for the one that
/// booted.
///
/// Every CPU runs the same code and sees the same memory, so the
/// answer cannot be in a variable. It is in a register that each CPU
/// has its own copy of and that is there for exactly this kind of
/// thing: `TPIDR_EL1`, "thread ID register" for exception level 1,
/// which the CPU itself never reads or changes. Each CPU's first
/// instructions put its number there (entry.rs).
/// This function's caller's frame pointer, for a backtrace: the frame
/// record of whoever called this (always inlined, so: of the function it
/// is written in).
#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u64;
    // SAFETY: reads a register; touches no memory.
    unsafe { core::arch::asm!("mov {}, x29", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    frame
}

pub fn cpu() -> usize {
    let number: u64;
    // SAFETY: reading a register that holds only what was put in it.
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) number, options(nomem, nostack, preserves_flags)) };
    number as usize
}

/// Whether `id` is a shared interrupt the GIC really has (platform-dev-1:
/// a platform device's line asked for by its device-tree node).
pub fn shared_line_exists(id: u32) -> bool {
    gic::has_shared(id)
}

/// The interrupt controller and the timer, as `arch::irq` has them
/// (K165): the GIC; the generic timer.
pub fn interrupt_controller() -> &'static dyn crate::arch::irq::InterruptController {
    &controller::CONTROLLER
}

pub fn timer() -> &'static dyn crate::arch::irq::Timer {
    &controller::TIMER
}

/// The clock to measure short times with: the counter the timer
/// compares against, and how many of its steps make a second. Not
/// through `timer()`: they are called often.
pub fn clock() -> u64 {
    crate::arch::irq::Timer::now(&controller::TIMER)
}

pub fn clock_hz() -> u64 {
    crate::arch::irq::Timer::hz(&controller::TIMER)
}

/// Makes this CPU's timer interrupt by the time `clock()` reads `at`, if
/// it is set for later (K24). With interrupts masked.
pub fn timer_wake_by(at: u64) {
    crate::arch::irq::Timer::wake_by(&controller::TIMER, at);
}

/// This CPU idles: its ticks stop (K72). With interrupts off.
pub fn timer_stop_ticks() {
    crate::arch::irq::Timer::stop_ticks(&controller::TIMER);
    // No ticks, no beats: not watched while idle (K223) - and the
    // watchdog's NMI timer paused, so it does not wake an idle CPU every
    // couple of seconds (k223-arm-1; x86's counter counts no halted
    // cycles).
    crate::watchdog::quiet();
    watchdog::nmi_pause_here();
}

/// This CPU has work: its ticks start again (K72). With interrupts off.
pub fn timer_resume_ticks() {
    crate::arch::irq::Timer::resume_ticks(&controller::TIMER);
    // Watched again, from now (K223); the NMI timer too (a load when it
    // was never paused).
    crate::watchdog::ticking();
    watchdog::nmi_resume_here();
}

/// Whether the CPU has RNDR (FEAT_RNG): ID_AA64ISAR0_EL1's bits 63:60.
fn has_rndr() -> bool {
    let features: u64;
    // SAFETY: an ID register, read-only.
    unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) features, options(nomem, nostack, preserves_flags)) };
    features >> 60 != 0
}

/// A random number from the CPU itself - RNDR - if it has it and gives
/// one within a few tries; None otherwise. QEMU's cortex-a72 has none;
/// `-cpu max` has it.
pub fn hardware_random() -> Option<u64> {
    if !has_rndr() {
        return None;
    }
    for _ in 0..10 {
        let (value, failed): (u64, u64);
        // SAFETY: the CPU said it has RNDR (S3_3_C2_C4_0); it writes the
        // register and the flags (Z set: no number this time).
        unsafe { asm!("mrs {0}, s3_3_c2_c4_0", "cset {1}, eq", out(reg) value, out(reg) failed, options(nomem, nostack)) };
        if failed == 0 {
            return Some(value);
        }
    }
    None
}

/// The name of the instruction `hardware_random` uses, for the log.
pub fn hardware_random_name() -> &'static str {
    if has_rndr() { "RNDR" } else { "none" }
}

/// A PC has "I/O ports", a second address space for devices, and each
/// process a list of the ports it may use. AArch64 has no such thing:
/// every device is in memory, and page tables decide.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Entering programs. (Leaving them is an exception like any other:
/// vectors.rs.)
pub mod syscall {
    use core::sync::atomic::{AtomicU64, Ordering};

    /// How far below the top of its stack a program's stack pointer
    /// starts. Nothing is pushed for it, as a return address is on
    /// x86; the gap only keeps the stack pointer a multiple of 16, as
    /// the calling convention wants, with two words above it that
    /// exist.
    pub const ENTRY_STACK_GAP: u64 = 16;

    /// The top of the kernel stack of the thread running on each CPU.
    static KERNEL_STACK: [AtomicU64; kernel64::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; kernel64::smp::MAX_CPUS];

    /// Notes where the kernel's stack is for the thread about to run.
    /// There is nothing to tell the CPU, as there is on x86: its
    /// kernel stack pointer is a register of its own (`SP_EL1`), which
    /// stays where the thread left it when it went to its program.
    /// The note is for `enter_user`, which puts it there the first
    /// time.
    pub fn set_kernel_stack(top: u64) {
        KERNEL_STACK[super::cpu()].store(top, Ordering::Relaxed);
    }

    /// Drops to level 0 at `entry`, with stack pointer `stack` and two
    /// arguments for `_start` in x0 and x1. Every other register is
    /// zero, so nothing of the kernel's leaks to the program.
    /// `step`: with PSTATE.SS, for a debugger that single-steps a
    /// program from its entry (debug::entry, which set MDSCR_EL1.SS).
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        let top = KERNEL_STACK[super::cpu()].load(Ordering::Relaxed);
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        let state = if step { super::vectors::STEP_STATE } else { 0 };
        // With pseudo-NMIs the program must start with PMR open: the
        // `eret` clears PSTATE.I but leaves PMR as the kernel had it,
        // which may be "off" (k223-arm-1).
        super::pnmi::before_first_entry();
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::vectors::enter_user_frame(top, entry, stack, first, second, state) }
    }
}

/// The idle loop's halt (`Scheduler::idle_round`), called with
/// interrupts masked, and returning with them still masked: `wfi` ends
/// when an interrupt is pending even if masked (PSTATE.I does not stop
/// the wake-up), so one that came after the loop's last look ends it at
/// once, and is taken when the loop lets interrupts in. Not `nomem`:
/// whatever the idle loop read before it stays before it.
pub fn halt_masked() {
    // Masked by priority, a pending interrupt would not end `wfi`: PMR is
    // opened around it, PSTATE.I set (k223-arm-1).
    if pnmi::on() {
        pnmi::halt_masked();
        return;
    }
    // SAFETY: wfi changes no register and writes no memory.
    unsafe { asm!("wfi", options(nostack, preserves_flags)) };
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub version: u8,
    pub lines: u32,
    pub timer_interrupt: u32,
    pub timer_hz: u64,
}

/// The virtual timer's interrupt on every machine that follows Arm's
/// recommendation - used only if the device tree does not say.
const USUAL_TIMER_INTERRUPT: u32 = 27;
/// The same for the (Non-secure EL1) physical timer: the watchdog's NMI
/// (k223-arm-1).
const USUAL_PHYSICAL_TIMER_INTERRUPT: u32 = 30;

/// Sets up the interrupt controller the device tree describes and
/// starts the timer. Interrupts stay masked: `enable_interrupts` is
/// the caller's to call. None if the tree describes no controller this
/// kernel knows.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
/// Makes `length` bytes at `virt` (the direct map) agree between the
/// caches and memory, for a device that does not see the caches (K164):
/// written back (`dc cvac`) before the device reads, written back and
/// forgotten (`dc civac`) around its writing; then a barrier, so that
/// the device's access comes after.
pub fn dma_sync(virt: u64, length: u64, to_device: bool) {
    let ctr: u64;
    // SAFETY: reads the cache type register; EL1 may.
    unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    // DminLine: log2 of the smallest data cache line, in words.
    let line = 4u64 << ((ctr >> 16) & 0xF);
    let mut at = virt & !(line - 1);
    while at < virt + length {
        // SAFETY: cache maintenance by address on memory the kernel
        // maps (the direct map); it changes no data.
        unsafe {
            if to_device {
                core::arch::asm!("dc cvac, {}", in(reg) at, options(nostack));
            } else {
                core::arch::asm!("dc civac, {}", in(reg) at, options(nostack));
            }
        }
        at += line;
    }
    // SAFETY: a barrier only.
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

pub unsafe fn init_interrupts(machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    let controller = machine.interrupt_controller?;
    // SAFETY: the caller's promises are these functions' conditions.
    unsafe {
        let info = gic::init(controller);
        // Pseudo-NMIs (K223, k223-arm-1): decided before any interrupt is
        // enabled, so that each is given its priority from the start. The
        // tree's second timer interrupt is the physical timer's: the
        // watchdog's NMI, as x86's performance counter.
        let watchdog_timer = machine.timer_interrupts[1].unwrap_or(USUAL_PHYSICAL_TIMER_INTERRUPT);
        match pnmi::decide(info.version, gic::distributor_control(), watchdog_timer) {
            Ok(()) => kprintln!(
                "[irq] pseudo-NMIs: interrupts off by priority (ICC_PMR_EL1); the stop, the dump and the watchdog's timer (interrupt {watchdog_timer}) still arrive"
            ),
            Err(refusal) => kprintln!("[irq] no pseudo-NMIs ({}): interrupts off by PSTATE.I", refusal.why()),
        }
        watchdog::nmi_timer_is(watchdog_timer);
        // The tree's third timer interrupt is the virtual timer's.
        let timer_interrupt = machine.timer_interrupts[2].unwrap_or(USUAL_TIMER_INTERRUPT);
        let timer_hz = timer::init(timer_interrupt);
        // The interrupts other CPUs may send this one. Asked for
        // even on a machine with one CPU: nobody sends them there.
        smp::enable_software_interrupts();
        // The serial port's line, for the log's transmit interrupt (K22).
        take_console_line(machine.serial);
        // Messages from PCI devices (K167), where the GIC has a v2m frame.
        if let Some(frame) = machine.msi_frame.filter(|_| info.version == 2) {
            match gic::init_v2m(frame) {
                Some((first, count)) => kprintln!("[irq] v2m frame at {:#x}: device messages raise interrupts {first} to {}", frame.start, first + count - 1),
                None => kprintln!("[irq] v2m frame at {:#x} has no interrupts: no device messages", frame.start),
            }
        }
        // GICv3's ITS (K207), where there is one: device messages as
        // LPIs. Without a PCI bus nothing would send any.
        if let (Some(range), Some(pci), 3) = (machine.its, machine.pci, info.version) {
            match gic::init_its(range, pci, controller.per_cpu.start) {
                Ok(count) => kprintln!(
                    "[irq] ITS at {:#x}: device messages raise LPIs {} to {}",
                    range.start,
                    kernel64::gic::FIRST_LPI,
                    kernel64::gic::FIRST_LPI + count - 1
                ),
                Err(why) => kprintln!("[irq] ITS at {:#x} not used: {why}; no device messages", range.start),
            }
        }
        Some(Interrupts { version: info.version, lines: info.lines, timer_interrupt, timer_hz })
    }
}

/// Interrupts that arrived and that nothing handles.
static UNEXPECTED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// How many device interrupts were passed on to drivers.
static DEVICE_INTERRUPTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn device_interrupts() -> u64 {
    DEVICE_INTERRUPTS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Device interrupts counted per CPU and per line, as the PC's
/// `platform` counts them: what `cpuoff=cycle` (K79's move test on
/// AArch64, small-kernel-1) watches - a line homed on CPU 1 firing
/// elsewhere while CPU 1 is off, and on CPU 1 again once it is back.
pub mod platform {
    use core::sync::atomic::AtomicU64;
    pub static DEVICE_TAKEN: [AtomicU64; kernel64::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; kernel64::smp::MAX_CPUS];
    pub static LINE_TAKEN: [AtomicU64; crate::interrupts::DEVICE_LINES] = [const { AtomicU64::new(0) }; crate::interrupts::DEVICE_LINES];
}

pub use controller::home_of_line;

/// A device's interrupt `id` counted on its line (and on this CPU, and
/// on the line, for `platform`): false if no line has it.
fn device_fired(id: u32) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    let Some(n) = crate::interrupts::source_fired_line(id) else { return false };
    platform::DEVICE_TAKEN[cpu()].fetch_add(1, Relaxed);
    platform::LINE_TAKEN[n].fetch_add(1, Relaxed);
    true
}

/// Called from the vectors when the CPU's interrupt input is raised:
/// ask the controller which, handle, say done - until it has no more.
/// Then, last, let the scheduler take the CPU from the interrupted
/// thread if its time is up: the switch happens here, inside the
/// handler, and the interrupt "returns" when the thread next runs.
fn interrupt(frame: &vectors::Frame) {
    // The CPU's time, not the interrupted thread's (irq-time-1).
    crate::interrupts::handler_entered_for(kernel64::irqtime::Source::Other);
    loop {
        // With pseudo-NMIs (k223-arm-1): PSTATE.I set and PMR open for the
        // acknowledgement - the GIC hands over only an interrupt PMR lets
        // through, so under PMR_OFF it would answer "none" and the
        // interrupt would be taken again at once, for ever. Once it is
        // acknowledged the running priority holds back every other
        // ordinary one; PMR_OFF and PSTATE.I clear then let only an NMI
        // preempt the handler (`after_acknowledge`). Linux's
        // `__gic_handle_irq_from_irqson` orders it the same way.
        pnmi::before_acknowledge();
        let Some((id, raw)) = gic::acknowledge() else { break };
        pnmi::after_acknowledge();
        crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(id));
        // Several interrupts in one entry: each one's time is its kind's
        // (irq-time-3), named after its end of interrupt, below.
        let mut source = kernel64::irqtime::Source::Other;
        if id == timer::interrupt() {
            timer::on_interrupt();
            source = kernel64::irqtime::Source::Timer;
        } else if id == kernel64::gic::SOFTWARE_RESCHEDULE {
            // Another CPU made a thread ready while this one sat
            // halted. Nothing to do but count it: the choosing is
            // done below, as after every interrupt.
            crate::interrupts::poked();
            source = kernel64::irqtime::Source::Reschedule;
        } else if id == kernel64::gic::SOFTWARE_STOP {
            // The kernel is stopping, on another CPU, and says so there.
            gic::end(raw);
            halt_forever();
        } else if id == kernel64::gic::SOFTWARE_DUMP || watchdog::is_nmi_timer(id) {
            // A pseudo-NMI that came while interrupts were on (k223-arm-1):
            // handled as one, here as in `nmi`.
            nmi_one(id, raw, frame);
        } else if kernel64::gic::is_lpi(id) && device_fired(id) {
            // A device's message, through the ITS (K207). Left on: a
            // message is one event, so it cannot keep interrupting as a
            // raised line would; one more while its driver is busy is
            // counted by the line, and seen when the driver waits.
            DEVICE_INTERRUPTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            source = kernel64::irqtime::Source::Device;
        } else if pl011::line() == Some(id) {
            // The serial port's (K22): the log's bytes, and the driver
            // told of what arrived. The line stays on: the port's own
            // mask, not the GIC, holds back what the driver has yet to
            // read.
            pl011::interrupt(|| crate::interrupts::source_fired(id));
            DEVICE_INTERRUPTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            source = kernel64::irqtime::Source::Serial;
        } else if gic::has_shared(id) && {
            // A device's. Off first, then counted: its driver is a
            // program, which will not have dealt with the device by
            // the time this returns, and a line still raised would
            // interrupt again at once, for ever. It comes back on
            // when the driver waits again (the controller's `rearm`).
            gic::disable(id);
            device_fired(id)
        } {
            DEVICE_INTERRUPTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            source = kernel64::irqtime::Source::Device;
        } else {
            // Nothing else is enabled, so this should not happen. If
            // it does, say so once and silence the line: a device
            // that keeps asking would otherwise be all the kernel
            // ever did again.
            UNEXPECTED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            gic::disable(id);
            kprintln!("[irq] unexpected interrupt {id}: disabled");
        }
        gic::end(raw);
        crate::interrupts::handler_served(source);
    }
    // The rest - the time counted, maybe another thread chosen - with
    // ordinary interrupts off by priority and NMIs let in, as in a
    // handler (k223-arm-1). The way out sets the masks back.
    pnmi::after_acknowledge();
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// Pseudo-NMIs taken while ordinary interrupts were masked by priority
/// (`kernel64::pnmi::Entry::NmiOnly`, k223-arm-1): only NMIs can have
/// been signalled, PSTATE.I is still set, and the interrupted code may
/// hold any lock - so nothing here takes one, counts time, or switches
/// threads. Each is acknowledged, handled and ended until none is left.
fn nmi(frame: &vectors::Frame) {
    while let Some((id, raw)) = gic::acknowledge() {
        nmi_one(id, raw, frame);
        gic::end(raw);
    }
}

/// One pseudo-NMI: the stop (this CPU halts), the dump (where it was,
/// written down: K222), or the watchdog's timer (this CPU's own beat
/// judged: `crate::watchdog::on_nmi`). Lock-free until a hang is found.
/// Anything else cannot be signalled under PMR_OFF; it is only ended.
fn nmi_one(id: u32, raw: u32, frame: &vectors::Frame) {
    let cpu = cpu();
    // EL0 in SPSR's mode bits: a program, "ring 3" as the dump says it.
    let ring = if frame.spsr & 0xF == 0 { 3 } else { 0 };
    if id == kernel64::gic::SOFTWARE_STOP {
        gic::end(raw);
        halt_forever();
    } else if id == kernel64::gic::SOFTWARE_DUMP {
        crate::dump::on_nmi(Some(cpu), frame.elr, frame.sp, frame.x[29], ring);
    } else if watchdog::is_nmi_timer(id) {
        crate::watchdog::on_nmi(Some(cpu), frame.elr, ring);
    }
}

/// Checks two things about interrupts that the timer test shared
/// with the PC (selftest.rs) does not: registers survive being
/// interrupted, and masked means masked - with the time that passed
/// meanwhile caught up afterwards.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;
    use kernel64::tickwindow::{ms_up, Bracket, TickWindow};
    use core::sync::atomic::Ordering;

    // 0. Not interrupts, but the same kind of check and needed before
    // there are threads: a switch to another stack and back keeps
    // every register it must.
    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off, and the stack was mapped a moment
    // ago for this alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 11 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 11 registers, none changed");

    // 1. Interrupted five times in the middle of a loop that has a
    // number in every register it can spare.
    let changed = vectors::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 28 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 28 registers, none changed");

    // 2. Masked for 35 ms: three ticks' worth. No interrupt may arrive;
    // and once unmasked, the one that was waiting must come at once, and
    // the tick count must have all three. (Since K24 the count is read
    // from the counter - journal entry 128 - so it has them even before
    // that interrupt; what the interrupt still does is wake sleepers.)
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

/// Set once, by the CPU that is stopping the system.
static STOPPING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Which CPU that is: its MPIDR_EL1 (the hardware's name for it, read
/// from the CPU itself - not the kernel's number, which a CPU stopped
/// where it stood may not be able to give).
static STOPPER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// CPU `cpu` is going offline (K256): the interrupt controller sends
/// the shared interrupts whose home it is to the boot CPU first (Track
/// C's `gic::cpu_leaving`, K79), so that none waits on a CPU that no
/// longer looks.
pub fn cpu_leaving(cpu: usize) {
    gic::cpu_leaving(cpu);
}

/// CPU `cpu` is back (K256): its interrupts go home to it again.
pub fn cpu_back(cpu: usize) {
    gic::cpu_back(cpu);
}

/// Whether a CPU taken offline can be switched off (K256): a firmware
/// (PSCI) to ask.
pub fn can_power_off(_cpu: usize) -> bool {
    smp::can_power_off()
}

/// This CPU, about to be switched off: its timer and its side of the
/// interrupt controller off (interrupts masked by the caller). Undone
/// by `cpu_unquiet` if the firmware refuses.
pub fn cpu_quiet() {
    timer::off_here();
    // The watchdog's NMI timer too: a CPU switched off is not watched,
    // and set again at its first tick when it is back (k223-arm-1).
    watchdog::nmi_off_here(cpu());
    gic::interface_off();
}

pub fn cpu_unquiet() {
    gic::interface_on();
    timer::on_here();
}

/// PSCI's CPU_OFF, for this CPU. Returns only if refused: why.
pub fn power_off() -> kernel64::psci::Refusal {
    smp::power_off()
}

/// Whether CPU `cpu`'s CPU_OFF finished, by the firmware (AFFINITY_INFO).
pub fn wait_until_off(cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    smp::wait_until_off(cpu)
}

/// CPU `cpu`, switched off, started again from the beginning.
pub fn power_on(cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    smp::power_on(cpu)
}

/// Stops every other CPU, for a kernel that is about to halt: each is
/// sent an interrupt whose handler halts it. Not waited for - a CPU
/// with interrupts off will not answer, and the one that is stopping
/// cannot do anything about that - but given a moment to get there.
///
/// If another CPU is already stopping the system, this one halts
/// instead: one report, not two through each other, and one call into
/// the firmware (as on x86_64).
pub fn stop_other_cpus() {
    use core::sync::atomic::Ordering;
    disable_interrupts();
    if STOPPING.swap(true, Ordering::AcqRel) {
        halt_forever();
    }
    STOPPER.store(smp::own_mpidr(), Ordering::Release);
    smp::stop_others();
    // Long enough for them to get there: the firmware's SetVariable,
    // which `halt_forever` may call next, must run alone. Not a timed
    // delay: this may be called before the timer is set up.
    for _ in 0..200_000 {
        core::hint::spin_loop();
    }
}

/// Whether some CPU is stopping the system.
pub fn stopping() -> bool {
    STOPPING.load(core::sync::atomic::Ordering::Acquire)
}

/// Stops this CPU for good. `wfi` ("wait for interrupt") sleeps until
/// one is pending - even a masked one wakes it, hence the loop.
///
/// On the CPU that is stopping the system, its last words go into the
/// firmware's variable first (K224, `logtap::to_firmware`), as on
/// x86_64: one place, so that no way of stopping misses it. Written
/// once, whoever asks again.
pub fn halt_forever() -> ! {
    use core::sync::atomic::Ordering;
    disable_interrupts();
    // PSTATE.I too: with pseudo-NMIs the priority mask still lets the
    // stop, the dump and the watchdog's timer in (k223-arm-1); a stopped
    // CPU takes nothing more. (Already set without them.)
    // SAFETY: sets the I mask bit only.
    unsafe { asm!("msr daifset, #2", options(nomem, nostack, preserves_flags)) };
    if stopping() && STOPPER.load(Ordering::Acquire) == smp::own_mpidr() {
        crate::logtap::to_firmware();
    }
    loop {
        // SAFETY: wfi touches no memory; this CPU simply stops.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// Stops a CPU that is not the kernel's yet (k223-arm-2): one started
/// that lost the race with the boot CPU's giving up (`secondary_main`).
/// Its GIC system registers may still be off (ICC_SRE_EL1.SRE) and its
/// vectors are not the kernel's, so it must not touch ICC_PMR_EL1 -
/// `halt_forever` would, through `disable_interrupts`, with pseudo-NMIs
/// on: on a real GICv3 that access is UNDEFINED or traps to EL2, and
/// the exception would go to whatever VBAR_EL1 held. PSTATE's four masks
/// and `wfi`, and nothing else: no interrupt is enabled for it anyway.
pub fn halt_unready() -> ! {
    // SAFETY: sets PSTATE's masks only.
    unsafe { asm!("msr daifset, #0xf", options(nomem, nostack, preserves_flags)) };
    loop {
        // SAFETY: wfi touches no memory; this CPU simply stops.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// What the kernel can say about the CPU it finds itself on.
pub struct Report {
    /// `MIDR_EL1`: who designed the CPU, and which one it is.
    pub cpu_id: u64,
    /// The exception level the kernel is running at.
    pub level: u64,
    /// The code for how many bits of physical address the CPU has.
    pub physical_range: u64,
}

pub fn report() -> Report {
    let (cpu_id, level, features): (u64, u64, u64);
    // SAFETY: three identification registers, readable at EL1, with no
    // side effects.
    unsafe {
        asm!("mrs {}, midr_el1", out(reg) cpu_id, options(nomem, nostack, preserves_flags));
        asm!("mrs {}, CurrentEL", out(reg) level, options(nomem, nostack, preserves_flags));
        asm!("mrs {}, id_aa64mmfr0_el1", out(reg) features, options(nomem, nostack, preserves_flags));
    }
    Report { cpu_id, level: level >> 2, physical_range: features & 0xF }
}

/// The device tree the loader left at `physical`, as bytes - or None
/// if that cannot be the address of one, or the bytes there do not
/// begin as one does.
///
/// Read wherever physical memory is to be found at the moment. Before
/// the kernel has its own tables that is the low mapping entry.rs
/// made: the one GiB the address is in - so a tree that runs over the
/// end of that GiB is refused rather than read into memory that is not
/// mapped. Afterwards it is the direct map, and the caller must have
/// had the tree's memory put in it (`BootMemory::taken`).
pub fn device_tree(physical: u64) -> Option<&'static [u8]> {
    use kernel64::devicetree::{Header, HEADER_SIZE};
    use kernel64::memory::addr::{phys_to_virt, physical_offset, PhysAddr};
    const GIB: u64 = 1 << 30;

    // The loader's contract: 8-byte aligned. Zero means "none". And
    // entry.rs mapped nothing above 512 GiB.
    if physical == 0 || !physical.is_multiple_of(8) || physical >> 39 != 0 {
        return None;
    }
    let early = physical_offset() == 0;
    let room = if early { GIB - physical % GIB } else { u64::MAX };
    if room < HEADER_SIZE as u64 {
        return None;
    }
    let address = phys_to_virt(PhysAddr::new(physical));
    // SAFETY: the forty bytes are mapped, readable - by entry.rs, which
    // mapped the GiB this address is in to itself, or by the direct
    // map. Nothing writes there while a slice from here is read: the
    // loader put the tree in memory the kernel has kept out of its
    // allocator, and the one write - main.rs's take_tree_seed zeroing
    // /chosen's random bytes (boot-rng-1) - comes after the last read of
    // the early slices and before this is called again.
    let header = unsafe { &*address.as_ptr::<[u8; HEADER_SIZE]>() };
    let size = u64::from(Header::parse(header).ok()?.total_size);
    if size > room {
        return None;
    }
    // SAFETY: as above, for the whole of the blob - which the header,
    // now known to be a device tree's, says is `size` bytes.
    Some(unsafe { core::slice::from_raw_parts(address.as_ptr::<u8>(), size as usize) })
}

/// Deliberately faults, for checking the handlers and the page-table
/// protections. Only built with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    /// An immutable static: the linker puts it in .rodata, which the
    /// kernel maps read-only.
    static READ_ONLY: u64 = 0x1234;

    /// Writes to read-only data.
    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// One `ret` instruction, stored as data in .data, which is mapped
    /// no-execute. `#[used]` keeps it even though nothing reads it as
    /// data.
    #[used]
    static mut DATA: [u32; 1] = [0xD65F_03C0];

    /// Calls into data. Code injected into a buffer is exactly this -
    /// and the no-execute bit is what stops it running.
    pub fn execute_data() {
        // black_box hides where the pointer came from, so the compiler
        // cannot reason about a call to a data object.
        let address = core::hint::black_box(&raw const DATA as *const ());
        // SAFETY: none - this is meant to fault.
        let code: extern "C" fn() = unsafe { core::mem::transmute(address) };
        code();
    }

    /// Reads an address no table maps: a data abort.
    pub fn page_fault() -> u64 {
        // In the kernel's half, 2 GiB below its window: the level 1
        // table has no entry there.
        let address = 0xFFFF_FFFF_0000_0000u64 as *const u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }

    /// Recurses until the stack runs into the page kept unmapped below
    /// it.
    #[allow(unconditional_recursion)]
    pub fn overflow_stack(depth: u64) -> u64 {
        // A big frame, kept alive by black_box, so this can neither be
        // turned into a loop nor optimised away.
        let frame = core::hint::black_box([depth; 64]);
        overflow_stack(depth + 1) + frame[7]
    }

    /// Reads through a null pointer - the commonest mistake there is.
    /// The low half of the address space is off, so there is nothing
    /// at address 0 to read.
    pub fn null_read() -> u64 {
        let address = core::hint::black_box(core::ptr::null::<u64>());
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }
}

/// Where the PL031 is mapped, once `pl031_seconds` has read it (K156).
static PL031: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Sets the PL031 to `seconds` since 1970 (K156): its load register, at
/// offset 8, is where the count starts again. What it then says, or
/// None if there is none, or a count past 32 bits.
pub fn pl031_set(seconds: u64) -> Option<u64> {
    let base = PL031.load(core::sync::atomic::Ordering::Relaxed);
    let seconds = u32::try_from(seconds).ok();
    if base == 0 {
        return None;
    }
    // SAFETY: the PL031's registers, mapped by `pl031_seconds` as device
    // memory: writing the load register sets the count.
    unsafe {
        ((base + 8) as *mut u32).write_volatile(seconds?);
        let now = (base as *const u32).read_volatile();
        (now != 0).then_some(u64::from(now))
    }
}

/// What the PL031 real-time clock at `registers` says: its data
/// register, at offset 0, counts seconds since 1970. None if it reads
/// 0 - a clock never set.
pub fn pl031_seconds(registers: kernel64::devicetree::Range) -> Option<u64> {
    let base = crate::mm::map_mmio(registers.start, registers.size.max(0x1000));
    PL031.store(base as usize, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: mapped just now as device memory; reading the data
    // register only reads the count.
    let seconds = unsafe { (base as *const u32).read_volatile() };
    (seconds != 0).then_some(u64::from(seconds))
}

/// A line for a PCI pin wired to `gsi` (K14): not yet - AArch64's PCI
/// devices interrupt by message (GICv3's ITS), and its boot reads the
/// device tree, not ACPI's routing.
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
