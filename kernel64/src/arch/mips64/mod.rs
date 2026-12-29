//! MIPS64 (K173): the seventh architecture, first step - on QEMU's
//! Malta with a 64-bit core (kernel64::mips64 says which, and why).
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions and the exception vectors
//! (entry.rs), the XTLB refill and the MMU (entry.rs, mmu.rs), a console
//! (Malta's 16550), exceptions (traps.rs), CP0's Count and Compare as the
//! timer, context switches, threads - on one CPU; switching off through
//! Malta's FPGA reset. Programs' half is written in traps.rs (user mode,
//! `syscall`, faults, `rdhwr` for the thread pointer, the FPU on first
//! use). Device interrupts through Malta's i8259 pair (k173-4: the serial
//! port's, for init's terminal). PCI behind the GT-64120 (k173-5: a
//! virtio disk; k173-6: its pin through the PIIX4's routing).
//!
//! The kernel runs in kernel mode with no firmware under it: QEMU's
//! boot code jumps to the kernel and is done.
//!
//! Two boards, one image (k173-8): Malta, and QEMU's `loongson3-virt` -
//! more than one CPU (smp.rs: started through their IPI mailboxes),
//! the LIOINTC for device interrupts, a PCI Express host (pci.rs),
//! the Goldfish clock (loongson.rs). Which one, `loongson::choose` says
//! at the first line of `kernel_main`.
//!
//! Registers with a meaning of the kernel's choosing: CP0 Context's
//! software bits (63-23) hold the CPU's number (k173-8, as Linux keeps
//! it there: EBase.CPUNum is not 0 for loongson3-virt's boot CPU); k0
//! and k1 are the architecture's, for the refill and the trap entry.

pub mod cmos;
pub mod context;
pub mod energy;
mod controller;
mod entry;
mod i8259;
/// loongson3-virt's devices (k173-8).
pub mod loongson;
pub mod mmu;
/// Malta's PCI bus, behind the GT-64120 (k173-5); loongson3-virt's
/// through `ecam` (k173-8).
pub mod pci;
/// PCI Express through ECAM: AArch64's code, as RISC-V and LoongArch use
/// it - loongson3-virt's host is QEMU's generic one (k173-8).
#[path = "../aarch64/pci.rs"]
mod ecam;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
/// The hardware watchdog (K223): none - the stubs every port without one
/// shares (`arch/watchdog_none.rs`). Not aarch64/watchdog.rs, which this
/// port took when it began: k223-arm-1 made that AArch64's real one (SBSA's
/// watchdog, pseudo-NMIs) and moved the stubs (gaps-1).
#[path = "../watchdog_none.rs"]
pub mod watchdog;
mod traps;
/// Malta's serial port is a 16550, as RISC-V's: the same driver.
#[path = "../riscv64/uart.rs"]
mod uart;

/// What uart.rs writes through before the port is known: RISC-V's
/// firmware. There is no firmware here, so such a byte is dropped -
/// the port is set up before the first line (`init_early_console`).
mod sbi {
    pub fn putchar(_byte: u8) {}
}

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::mips64::{interrupt as line, status, UART};

/// The console: the board's 16550, through ckseg1 - Malta's at ISA
/// 0x3f8, loongson3-virt's at 0x1FE0_01E0 (both below 512 MiB). No
/// device tree on either, so it is always QEMU's port: false, "not
/// named by a tree".
pub fn init_early_console(_serial: Option<kernel64::devicetree::Serial>) -> bool {
    let registers = mmu::map_early_device(if loongson::on() { kernel64::mips64::loongson::UART } else { UART });
    // SAFETY: Malta's 16550 is there, reached uncached.
    unsafe { uart::init(registers) };
    false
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
/// interrupt here, so as `console_empty`.
pub fn console_room() -> bool {
    console_empty()
}

/// No transmit interrupt (K22), as on AArch64, RISC-V and LoongArch.
pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// The TLB's size and state; programs' hardware registers (`rdhwr`:
/// the CPU's number, the cache line step, the counter and its
/// resolution - and UserLocal where the core has it). The exception
/// vectors are EBASE's since the first instruction (entry.rs). The FPU
/// starts off (Status.CU1 clear): the kernel is soft-float, and a
/// program's first FP instruction turns it on for that thread.
pub fn init_cpu() {
    mmu::init();
    let user_local = if context::has_user_local() { 1 << 29 } else { 0 };
    // SAFETY: only says which hardware registers programs may read.
    unsafe { asm!(".set push", ".set noat", "mtc0 {}, $7", "ehb", ".set pop", in(reg) 0xFu64 | user_local, options(nomem, nostack, preserves_flags)) };
}

/// Raises `break` with a known value in 28 registers and checks they
/// all come back: the whole exception path round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 28 registers were changed by an exception that should have restored them all");
}

/// The kernel's faults on its own pages that another CPU had mapped
/// (k173-8, traps.rs).
pub fn spurious_faults() -> u64 {
    traps::SPURIOUS.load(Ordering::Relaxed)
}

pub fn interrupts_enabled() -> bool {
    traps::status() & status::IE != 0
}

/// # Safety
/// The new Status must keep the kernel running: kernel mode, 64-bit.
unsafe fn write_status(value: u64) {
    // SAFETY: the caller's promise.
    unsafe { asm!(".set push", ".set noat", "mtc0 {}, $12", "ehb", ".set pop", in(reg) value, options(nomem, nostack, preserves_flags)) };
}

/// Interrupts off; whether they were on. MIPS64 release 2's `di`
/// clears Status.IE in one instruction, so no interrupt can come
/// between the read and the write.
pub fn disable_interrupts() -> bool {
    let old: u64;
    // SAFETY: only Status.IE changes.
    unsafe { asm!(".set push", ".set noat", "di {}", "ehb", ".set pop", out(reg) old, options(nomem, nostack, preserves_flags)) };
    old & status::IE != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: sets Status.IE (`ei`); the trap entry handles what then
    // arrives.
    unsafe { asm!("ei", "ehb", options(nomem, nostack, preserves_flags)) };
}

/// Lets the lines `mask` (Status.IM's bits, in place) in.
///
/// # Safety
/// Whatever arrives on them must be handled (`interrupt`).
pub unsafe fn let_in(mask: u64) {
    let were_enabled = disable_interrupts();
    // SAFETY: the caller's promise; only IM bits are added.
    unsafe { write_status(traps::status() | (mask & status::IM_MASK)) };
    restore_interrupts(were_enabled);
}

/// No frame-pointer chain to walk on MIPS: n64's frame pointer is the
/// bottom of a function's frame, with the return address at an offset
/// only the function knows (`sd ra, N-8(sp)`), not a record two words
/// from it as on the other CPUs (symbols.rs, `walk`). So 0: a backtrace
/// gives the place and ra, and no walk - rather than a walk of guesses.
#[inline(always)]
pub fn frame_pointer() -> u64 {
    0
}

/// This CPU's number: Context's software bits (k173-8), set at its
/// first instruction (entry.rs).
pub fn cpu() -> usize {
    let context: u64;
    // SAFETY: reads a register.
    unsafe { asm!(".set push", ".set noat", "dmfc0 {}, $4", ".set pop", out(reg) context, options(nomem, nostack, preserves_flags)) };
    kernel64::mips64::cpu_number(context) as usize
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

/// CPU `cpu` is going offline (K256): nothing to move, as on LoongArch.
pub fn cpu_leaving(_cpu: usize) {}

/// CPU `cpu` is back (K256). Nothing to move back.
pub fn cpu_back(_cpu: usize) {}

/// LoongArch's answers (K256): one CPU, never switched off.
pub fn can_power_off() -> bool {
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
    // No ticks, no beats: not watched while idle (K223).
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    // Watched again, from now (K223).
    crate::watchdog::ticking();
}

/// No random numbers from the CPU: MIPS has no such instruction.
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

/// No I/O ports the kernel hands out (Malta's ISA ports are memory to
/// the CPU, and no driver asks for them yet).
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: the kernel's half of the port contract's step 6. The entry
/// to user mode goes through traps.rs's `enter_user_frame`, as
/// LoongArch's.
pub mod syscall {
    /// As on the other CPUs but the PC: nothing pushed, the gap only
    /// keeping the stack pointer a multiple of 16.
    pub const ENTRY_STACK_GAP: u64 = 16;

    pub fn set_kernel_stack(top: u64) {
        super::traps::set_kernel_stack(top);
    }

    /// Drops to user mode at `entry`, with stack pointer `stack`, two
    /// arguments for `_start` in a0 and a1, and t9 = `entry` (n64's
    /// position-independent code computes gp from it). Every other
    /// register is zero, so nothing of the kernel's leaks to the
    /// program. The thread pointer is the thread's record's (threads.rs),
    /// loaded at the switch where the core has UserLocal, answered for
    /// `rdhwr` where not. `step` is never asked for here: STEP answers
    /// UnknownCall on MIPS (debug.rs).
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "MIPS cannot single-step a program");
        let top = super::traps::kernel_stack();
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe {
            super::context::load_thread_pointer(crate::threads::pointer());
            super::traps::enter_user_frame(top, entry, stack, first, second)
        }
    }
}

/// The idle loop's halt (K?-cpu2-idle): called with interrupts masked,
/// as the PC's `sti; hlt` - one already pending is taken in the halt,
/// which then ends, and interrupts are on after it. QEMU's `wait` (as
/// most pre-release-6 cores') ends only for an interrupt Status.IE lets
/// in, so the halt turns IE on first: `ei`, then `wait`. An interrupt
/// that comes between the two would leave `wait` waiting for the next
/// one - a tick away, or with ticks stopped half a turn of Count - so
/// the trap entry moves a return to that `wait` past it
/// (`skip_idle_wait`), as Linux's MIPS idle does with its own small
/// window.
pub fn halt_masked() {
    // SAFETY: turns interrupts on and waits for one; touches no memory.
    unsafe { mips_idle() };
}

/// Lets interrupts in and sleeps until one is pending: the same.
pub fn wait_for_interrupt() {
    // SAFETY: as `halt_masked`.
    unsafe { mips_idle() };
}

core::arch::global_asm!(
    r#"
    .section .text
    .set push
    .set noreorder
    .global mips_idle
mips_idle:
    ei
    ehb
    .global mips_idle_wait
mips_idle_wait:
    wait
    jr      $31
    nop
    .set pop
"#
);

extern "C" {
    fn mips_idle();
    static mips_idle_wait: u8;
}

/// An interrupt arrived at `epc`: if it is in the idle's window, after
/// `ei` and up to its `wait`, the return goes past the `wait` - the
/// interrupt it waits for has just been taken.
fn skip_idle_wait(epc: u64) -> u64 {
    let wait = &raw const mips_idle_wait as u64;
    if (wait - 4..=wait).contains(&epc) { wait + 4 } else { epc }
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub timer_hz: u64,
}

/// Caches and devices: no DMA is done yet on Malta (no PCI driver
/// started); ordering memory before a device is told is `sync`.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("sync", options(nostack, preserves_flags)) };
}

/// Measures Count's rate and starts the timer; the board's interrupt
/// controller, every line held (Malta's i8259 pair, loongson3-virt's
/// LIOINTC); loongson3-virt's IPIs. Interrupts stay masked. None if the
/// rate cannot be measured.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(_machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    let hz = timer::rate_from_cpu();
    if hz == 0 {
        return None;
    }
    // SAFETY: the caller's promises are `init`'s.
    unsafe { timer::init(hz) };
    if loongson::on() {
        // The LIOINTC (k173-8), every input held and routed to this
        // CPU's IP2; and this CPU's IPIs on IP6, once smp.rs knows the
        // registers' layout (`smp::start`).
        loongson::liointc_init();
        // SAFETY: IP2 is the LIOINTC's; no input of it is enabled.
        unsafe { let_in(line::LIOINTC << status::IM_SHIFT) };
        return Some(Interrupts { timer_hz: hz });
    }
    // The i8259 pair (k173-4), every line masked: IP2 let in, and a
    // line through only when a driver is given it (controller.rs).
    i8259::init();
    // SAFETY: IP2 is the pair's output; no line of theirs is open.
    unsafe { let_in(line::I8259 << status::IM_SHIFT) };
    Some(Interrupts { timer_hz: hz })
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

static DEVICE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

/// Device interrupts taken (the i8259 pair's lines, the LIOINTC's).
pub fn device_interrupts() -> u64 {
    DEVICE_INTERRUPTS.load(Ordering::Relaxed)
}

/// The interrupts pending (Cause.IP) that Status.IM let in: the timer's,
/// the i8259 pair's (asked which line, until none is left), or one
/// nothing asked for. Then the scheduler may take the CPU
/// (`interrupt_done`), as on the other CPUs.
fn interrupt(pending: u64) {
    // A started CPU not yet in the scheduler (k173-8): an IPI that ends
    // its wait, nothing more.
    if loongson::on() && !smp::joined() {
        smp::early_interrupt();
        return;
    }
    crate::interrupts::handler_entered_for(if pending & line::TIMER != 0 {
        kernel64::irqtime::Source::Timer
    } else if pending & line::IPI != 0 && loongson::on() {
        kernel64::irqtime::Source::Reschedule
    } else if pending & line::I8259 != 0 {
        kernel64::irqtime::Source::Device
    } else {
        kernel64::irqtime::Source::Other
    });
    crate::tracing::point(abi::trace::kind::INTERRUPT, pending);
    if pending & line::TIMER != 0 {
        timer::on_interrupt();
    }
    if pending & line::IPI != 0 && loongson::on() {
        // Another CPU's (k173-8): what it asked, cleared, then done.
        smp::on_ipi(loongson::ipi_take());
    }
    if pending & line::LIOINTC != 0 && loongson::on() {
        // A device's: held by `liointc_next`, then counted - its driver
        // lets it through again when it waits (`rearm`).
        while let Some(source) = loongson::liointc_next() {
            if crate::interrupts::source_fired(source) {
                DEVICE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
            } else {
                UNEXPECTED.fetch_add(1, Ordering::Relaxed);
                kprintln!("[irq] unexpected interrupt from LIOINTC input {source}: held");
            }
        }
    } else if pending & line::I8259 != 0 {
        // A device's: masked and acknowledged by `next`, then counted -
        // its driver lets it through again when it waits (`rearm`).
        while let Some(source) = i8259::next() {
            if crate::interrupts::source_fired(u32::from(source)) {
                DEVICE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
            } else {
                UNEXPECTED.fetch_add(1, Ordering::Relaxed);
                kprintln!("[irq] unexpected interrupt from i8259 line {source}: masked");
            }
        }
    }
    let other = pending & !(line::TIMER | line::I8259 | if loongson::on() { line::IPI } else { 0 });
    if other != 0 {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        kprintln!("[irq] unexpected interrupt, lines {other:#x}");
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// LoongArch's checks (mod.rs there): a switch keeps every register it
/// must; interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 10 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 10 registers, none changed");

    let changed = traps::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 25 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 25 registers, none changed");

    let taken = timer::interrupts_taken();
    disable_interrupts();
    let (before, start) = (ticks(), timer::counter());
    let interrupts_before = taken.load(Ordering::Relaxed);
    while timer::milliseconds_since(start) < 35 {
        core::hint::spin_loop();
    }
    let during = taken.load(Ordering::Relaxed) - interrupts_before;
    enable_interrupts();
    let mut spins = 0u32;
    while taken.load(Ordering::Relaxed) == interrupts_before + during && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let came = taken.load(Ordering::Relaxed) - interrupts_before;
    let after = ticks() - before;
    assert!(during == 0, "{during} timer interrupts arrived while interrupts were masked");
    assert!(came >= 1, "no timer interrupt came within a million spins of unmasking");
    assert!(after >= 3, "after 35 ms masked only {after} ticks were counted, not the 3 that passed");
    kprintln!("[selftest] interrupts masked for 35 ms: no tick arrived; unmasked: {after} counted at once");

    let unexpected = UNEXPECTED.load(Ordering::Relaxed);
    assert!(unexpected == 0, "{unexpected} interrupts arrived that nothing asked for");
}

pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good. `wait` may end for a pending interrupt even
/// when masked, hence the loop.
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        // SAFETY: wait touches no memory.
        unsafe { asm!("wait", options(nomem, nostack, preserves_flags)) };
    }
}

/// What the kernel can say about the CPU: PRId (who made it, which
/// core), Config1 (the TLB's size, the FPU), Config3 (UserLocal), and
/// Count's rate.
pub struct Report {
    pub id: u64,
    pub config1: u64,
    pub config3: u64,
    pub counter_hz: u64,
}

impl Report {
    pub fn tlb_entries(&self) -> u64 {
        ((self.config1 >> 25) & 0x3F) + 1
    }
    pub fn has_fpu(&self) -> bool {
        self.config1 & 1 != 0
    }
    pub fn has_user_local(&self) -> bool {
        self.config3 & (1 << 13) != 0
    }
}

pub fn report() -> Report {
    let (id, config1, config3): (u64, u64, u64);
    // SAFETY: reading the CPU's description.
    unsafe {
        asm!(
            ".set push",
            ".set noat",
            "mfc0 {id}, $15",
            "mfc0 {c1}, $16, 1",
            "mfc0 {c3}, $16, 3",
            ".set pop",
            id = out(reg) id,
            c1 = out(reg) config1,
            c3 = out(reg) config3,
            options(nomem, nostack, preserves_flags),
        )
    };
    Report { id: id & 0xFFFF_FFFF, config1: config1 & 0xFFFF_FFFF, config3: config3 & 0xFFFF_FFFF, counter_hz: timer::frequency() }
}

/// No device tree on Malta: QEMU makes none for it (`-machine dumpdtb`
/// says so), and the board describes itself by YAMON's arguments.
/// loongson3-virt neither: LEFI's tables (loongson.rs).
pub fn device_tree(_physical: u64) -> Option<&'static [u8]> {
    None
}

/// Deliberate faults, for checking the trap entry's reports. Only built
/// with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    /// The image is in ckseg0, which has no permissions: this write
    /// succeeds on MIPS (the journal says so), and the test reports it.
    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault, where it can.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// Nothing stops the kernel running data on these cores (no XI).
    pub fn execute_data() {}

    /// An address no table maps, in xkseg.
    pub fn page_fault() -> u64 {
        let address = (kernel64::mips64::KERNEL_MAPPED | 0x7000_0000_0000) as *const u64;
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

/// A line for a PCI pin wired to `gsi` (K14; k173-6): `gsi` is the
/// i8259 line pci.rs routed the pin to, level-triggered in the ELCR - or
/// on loongson3-virt the LIOINTC input (k173-8).
pub fn wire_pci(gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    use crate::arch::irq::InterruptController;
    controller::CONTROLLER.wired(gsi, false)
}
