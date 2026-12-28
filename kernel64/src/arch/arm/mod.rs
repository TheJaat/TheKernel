//! ARMv7-A (K175, k175-armv7-1): the 32-bit Arm port, on QEMU's `virt`
//! with a Cortex-A15.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions and the MMU with LPAE's long
//! descriptors and the 2/2 split (entry.rs, mmu.rs), the PL011 console
//! (AArch64's driver, by path), exceptions (vectors.rs), the GICv2 and
//! the generic timer, context switches with the VFP registers, system
//! calls by `svc`; the other CPUs by PSCI (smp.rs, k175-armv7-2), each
//! knowing its number from TPIDRPRW.
//!
//! The kernel runs in supervisor mode (PL1); QEMU starts it there, with
//! PSCI answered by QEMU itself through `hvc` (or `smc`, as the tree
//! says).

pub mod context;
mod controller;
pub mod energy;
mod entry;
mod gic;
pub mod mmu;
/// PCI Express through ECAM: AArch64's code, which has nothing of
/// AArch64 in it (QEMU's generic host bridge on `virt`, the same for
/// both). Its devices' interrupts are not wired yet.
#[path = "../aarch64/pci.rs"]
pub mod pci;
#[path = "../aarch64/pl011.rs"]
mod pl011;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
mod vectors;
/// The hardware watchdog (K223): none - the stubs every port without one
/// shares. Not aarch64/watchdog.rs, which these were when K175 began:
/// k223-arm-1 made that AArch64's real one (SBSA's watchdog, pseudo-NMIs
/// on the 64-bit timer registers) and moved the stubs to
/// watchdog_none.rs.
#[path = "../watchdog_none.rs"]
pub mod watchdog;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use kernel64::armv7::regs;

pub use entry::{boot_cpsr, boot_r2};

/// QEMU `virt`'s PL011, if the tree names none.
const QEMU_VIRT_UART: u64 = 0x0900_0000;
const QEMU_VIRT_UART_CLOCK: u32 = 24_000_000;

/// The console: the PL011 the tree names (or `virt`'s), mapped in the
/// early device window. True if the tree named it and its clock.
pub fn init_early_console(serial: Option<kernel64::devicetree::Serial>) -> bool {
    let address = serial.map(|serial| serial.registers.start);
    let clock = serial.and_then(|serial| serial.clock_hz);
    let registers = mmu::map_early_device(address.unwrap_or(QEMU_VIRT_UART));
    // SAFETY: the tree (or `virt`'s layout) says a PL011 is there, just
    // mapped as device memory; once, before anything is printed.
    unsafe { pl011::init(registers, clock.unwrap_or(QEMU_VIRT_UART_CLOCK)) };
    address.is_some() && clock.is_some()
}

pub fn console_write(text: &str) {
    pl011::write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    pl011::write_bytes(bytes);
}

pub fn console_empty() -> bool {
    pl011::transmit_empty()
}

/// No transmit interrupt taken yet (K22's is AArch64's): as RISC-V's.
pub fn console_room() -> bool {
    console_empty()
}

pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// The VFP on, for programs (context.rs); the other CPUs' own call is
/// in smp.rs.
pub fn init_cpu() {
    // SAFETY: once, on the boot CPU, before any program.
    unsafe { context::enable_fpu() };
}

/// Runs the breakpoint (an undefined instruction of the kernel's own)
/// with a known value in r0 to r12: every exception's way in and out
/// round-trips them.
pub fn breakpoint() {
    let changed = vectors::round_trip();
    assert!(changed == 0, "{changed} of 13 registers were changed by an exception that should have restored them all");
}

pub fn interrupts_enabled() -> bool {
    let cpsr: u32;
    // SAFETY: reading the CPSR.
    unsafe { asm!("mrs {}, cpsr", out(reg) cpsr, options(nomem, nostack, preserves_flags)) };
    cpsr & regs::CPSR_I == 0
}

pub fn disable_interrupts() -> bool {
    let were = interrupts_enabled();
    // SAFETY: sets the I bit only.
    unsafe { asm!("cpsid i", options(nomem, nostack, preserves_flags)) };
    were
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: clears the I bit; the vectors handle what then arrives.
    unsafe { asm!("cpsie i", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u32;
    // SAFETY: reads a register.
    unsafe { asm!("mov {}, r11", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    u64::from(frame)
}

/// This CPU's number: TPIDRPRW, which only the kernel can read and
/// which `_start` (0) and `secondary_start` (the boot CPU's count) set.
pub fn cpu() -> usize {
    let number: u32;
    // SAFETY: reading a register that holds only what was put in it.
    unsafe { asm!("mrc p15, 0, {}, c13, c0, 4", out(reg) number, options(nomem, nostack, preserves_flags)) };
    number as usize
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

pub fn cpu_leaving(_cpu: usize) {}

pub fn cpu_back(_cpu: usize) {}

/// No CPU is switched off when offline here (K256). `cpu` asked as
/// x86_64's and AArch64's (k256-offline-1's signature).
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
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    crate::watchdog::ticking();
}

pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

/// No I/O ports on Arm.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs (k175-1's convention: `svc #0`, the number in r7, the six
/// arguments in a block at r0, the answer in r1:r0).
pub mod syscall {
    /// How far below the top of its stack a program's stack pointer
    /// starts: nothing pushed, the gap keeping it 8-aligned (16 for
    /// good measure, as AArch64's and RISC-V's).
    pub const ENTRY_STACK_GAP: u64 = 16;

    /// Each CPU's running thread's kernel stack, by CPU.
    static KERNEL_STACK: [core::sync::atomic::AtomicU64; kernel64::smp::MAX_CPUS] =
        [const { core::sync::atomic::AtomicU64::new(0) }; kernel64::smp::MAX_CPUS];

    /// The kernel stack this thread's traps land on. Nothing to load:
    /// a program's trap finds sp_svc at the top of it (vectors.rs);
    /// kept, for this CPU, for `enter_user`.
    pub fn set_kernel_stack(top: u64) {
        KERNEL_STACK[super::cpu()].store(top, core::sync::atomic::Ordering::Relaxed);
    }

    /// Drops to user mode at `entry` (Thumb if its low bit is set),
    /// stack pointer `stack`, the two u64 arguments in r0-r3; every
    /// other register zero. The thread pointer is TPIDRURO, loaded by
    /// the switch (context.rs). No single step on ARMv7 yet.
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "ARMv7 cannot single-step a program yet");
        let top = KERNEL_STACK[super::cpu()].load(core::sync::atomic::Ordering::Relaxed);
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        // SAFETY: TPIDRURO, the thread's pointer (THREAD_CREATE's, or 0).
        unsafe { super::context::load_thread_pointer(crate::threads::pointer()) };
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::vectors::enter_user(top, entry, stack, first, second) }
    }
}

/// The idle loop's halt: with interrupts masked, `wfi` still ends when
/// one is pending, and it is taken when the loop unmasks.
pub fn halt_masked() {
    // SAFETY: wfi changes no register and writes no memory.
    unsafe { asm!("dsb", "wfi", options(nostack, preserves_flags)) };
}

pub fn wait_for_interrupt() {
    // SAFETY: unmasks, then waits.
    unsafe { asm!("cpsie i", "wfi", options(nomem, nostack, preserves_flags)) };
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub lines: u32,
    pub timer_interrupt: u32,
    pub timer_hz: u64,
}

/// Every device of QEMU's `virt` sees the caches: a barrier is enough
/// (a board whose devices do not is a later step).
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// The GICv2 and the virtual timer the tree describes. Interrupts stay
/// masked. None without a GICv2 or the virtual timer's interrupt.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    let controller = machine.interrupt_controller.as_ref()?;
    // The tree's order: secure, non-secure, virtual, hypervisor.
    let timer_interrupt = machine.timer_interrupts[2]?;
    // SAFETY: the caller's promises.
    unsafe {
        let lines = gic::init(controller)?;
        let timer_hz = timer::init(timer_interrupt);
        Some(Interrupts { lines, timer_interrupt, timer_hz })
    }
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);
static DEVICE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

pub fn device_interrupts() -> u64 {
    DEVICE_INTERRUPTS.load(Ordering::Relaxed)
}

/// An IRQ: asks the GIC which, until none is left, as AArch64's.
fn interrupt() {
    crate::interrupts::handler_entered_for(kernel64::irqtime::Source::Other);
    while let Some(raw) = gic::acknowledge() {
        let id = raw & 0x3FF;
        crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(id));
        let mut source = kernel64::irqtime::Source::Other;
        if id == timer::interrupt() {
            timer::on_interrupt();
            source = kernel64::irqtime::Source::Timer;
        } else if id == kernel64::gic::SOFTWARE_RESCHEDULE {
            crate::interrupts::poked();
            source = kernel64::irqtime::Source::Reschedule;
        } else if id == kernel64::gic::SOFTWARE_STOP {
            gic::end(raw);
            halt_forever();
        } else if gic::has_shared(id) && {
            // A device's: off, then counted; its driver turns it back
            // on when it waits (`rearm`).
            gic::disable(id);
            crate::interrupts::source_fired(id)
        } {
            DEVICE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
            source = kernel64::irqtime::Source::Device;
        } else {
            UNEXPECTED.fetch_add(1, Ordering::Relaxed);
            gic::disable(id);
            kprintln!("[irq] unexpected interrupt {id}: disabled");
        }
        gic::end(raw);
        crate::interrupts::handler_served(source);
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// AArch64's and RISC-V's checks: a switch keeps every register it
/// must; interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 8 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 8 registers, none changed");

    let changed = vectors::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 12 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 12 registers, none changed");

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

pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        // SAFETY: wfi touches no memory.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// The CPU's identity, for the boot's line.
pub struct Report {
    pub midr: u32,
    pub mode: &'static str,
}

pub fn report() -> Report {
    let midr: u32;
    // SAFETY: reading MIDR.
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 0", out(reg) midr, options(nomem, nostack, preserves_flags)) };
    Report { midr, mode: regs::mode_name(boot_cpsr()) }
}

static TREE_LIMIT: AtomicUsize = AtomicUsize::new(0);

/// The device tree at `physical`: through the boot tables' window (the
/// RAM's first 256 MiB) before the kernel's tables, the direct map
/// after - which on this port is the same mapping.
pub fn device_tree(physical: u64) -> Option<&'static [u8]> {
    use kernel64::devicetree::{Header, HEADER_SIZE};
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};

    let reach = mmu::early_reach();
    if !physical.is_multiple_of(8) || !reach.contains(&physical) || reach.end - physical < HEADER_SIZE as u64 {
        return None;
    }
    let address = phys_to_virt(PhysAddr::new(physical));
    // SAFETY: the header's bytes are mapped (the window), and nothing
    // writes there while the slice is read.
    let header = unsafe { &*address.as_ptr::<[u8; HEADER_SIZE]>() };
    let size = u64::from(Header::parse(header).ok()?.total_size);
    if size > reach.end - physical {
        return None;
    }
    TREE_LIMIT.store(size as usize, Ordering::Relaxed);
    // SAFETY: as above, for the whole blob.
    Some(unsafe { core::slice::from_raw_parts(address.as_ptr::<u8>(), size as usize) })
}

/// The PL031 clock's seconds since 1970, if the tree has one.
static PL031: AtomicU64 = AtomicU64::new(0);

pub fn pl031_seconds(registers: kernel64::devicetree::Range) -> Option<u64> {
    let base = crate::mm::map_mmio(registers.start, registers.size.max(0x1000));
    PL031.store(base, Ordering::Relaxed);
    // SAFETY: mapped just now as device memory.
    let seconds = unsafe { (base as *const u32).read_volatile() };
    (seconds != 0).then_some(u64::from(seconds))
}

pub fn pl031_set(seconds: u64) -> Option<u64> {
    let base = PL031.load(Ordering::Relaxed);
    let seconds = u32::try_from(seconds).ok();
    if base == 0 {
        return None;
    }
    // SAFETY: the PL031's registers, mapped by `pl031_seconds`.
    unsafe {
        ((base + 8) as *mut u32).write_volatile(seconds?);
        let now = (base as *const u32).read_volatile();
        (now != 0).then_some(u64::from(now))
    }
}

/// No PCI pin routing (the tree's boot, as AArch64's).
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
