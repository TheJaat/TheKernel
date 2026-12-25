//! i686 (K175): the 32-bit PC - its first slice, k175-5a.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as this
//! slice goes: the first instructions after a multiboot-1 loader, with
//! boot-time page tables in PAE format (entry.rs), the kernel's own GDT
//! with a TSS (gdt.rs), an IDT whose exception stubs say what happened
//! and stop (idt.rs), the console on COM1 (x86_64's driver, by path),
//! and the panic path. The kernel's half is k175-4's layout
//! (`memory::windows::W32`): 0x8000_0000 up, the image in the direct map.
//!
//! Not yet - k175-5b's, and each one says so where it is reached, with a
//! panic naming k175-5b rather than a silent wrong answer: `int 0x80`
//! and system calls, the context switch, the thread pointer through GS,
//! the kernel's own page tables (and so the memory manager), the other
//! CPUs, the PC's drivers (PIC, PIT, local APIC and I/O APIC, PCI
//! through 0xCF8), the timer, programs. boot_i686.rs stops before any
//! of them is needed.
//!
//! Registers with a meaning of the kernel's choosing: none yet. GS will
//! hold the CPU's block (k175-5b), as it does on x86_64.

pub mod context;
pub mod energy;
mod controller;
mod entry;
mod gdt;
mod idt;
pub mod mmu;
/// PCI configuration through 0xCF8/0xCFC: x86_64's, the same ports in
/// 32-bit mode - the first of the PC's drivers shared by path.
#[path = "../x86_64/pci.rs"]
pub mod pci;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
/// The hardware watchdog (K223): none yet, as on AArch64 - the same
/// stubs (the PC's, x86_64's TCO and iTCO, are k175-5b's PC drivers).
#[path = "../aarch64/watchdog.rs"]
pub mod watchdog;
/// I/O ports: x86_64's `in` and `out`, which are the same instructions
/// in 32-bit mode.
#[path = "../x86_64/port.rs"]
#[allow(dead_code)]
mod port;
/// COM1: x86_64's driver, which is nothing but I/O ports.
#[path = "../x86_64/serial.rs"]
mod serial;

pub use gdt::set_io_bitmap;
pub use entry::{multiboot_magic, multiboot_info, no_execute};

use core::arch::asm;

/// What is not written for i686 yet: a panic that names the step that
/// will write it, so that a boot reaching it says so in its last line.
macro_rules! k175_5b {
    ($what:literal) => {
        panic!(concat!("i686: ", $what, " - not written yet (k175-5b)"))
    };
}
pub(crate) use k175_5b;

/// Sets up the earliest output there is: the COM1 serial port.
pub fn init_early_console() {
    serial::init();
}

pub fn console_write(text: &str) {
    serial::write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    serial::write_bytes(bytes);
}

/// Whether the console could take a chunk without waiting (K22): the
/// 16550's transmit FIFO is empty - as on x86_64.
pub fn console_empty() -> bool {
    serial::transmit_empty()
}

pub fn console_room() -> bool {
    console_empty()
}

/// The transmit interrupt (K22): its line is not routed until the PIC
/// and the I/O APIC are driven (k175-5b), so it stays off.
pub fn console_transmit_interrupt(_on: bool) {}

/// From the transmit interrupt, which never comes yet: x86_64's filling
/// of the FIFO, ready for when it does.
pub fn console_fill(mut next: impl FnMut() -> Option<u8>) -> usize {
    let mut out = [0u8; serial::FIFO_SIZE];
    let (mut n, mut taken) = (0, 0);
    while n + 2 <= serial::FIFO_SIZE {
        let Some(byte) = next() else { break };
        taken += 1;
        if byte == b'\n' {
            out[n] = b'\r';
            n += 1;
        }
        out[n] = byte;
        n += 1;
    }
    serial::fill(&out[..n]);
    taken
}

/// Replaces the loader's descriptor tables (a multiboot loader leaves a
/// GDT the kernel may not rely on, and no IDT) with the kernel's own: a
/// GDT with kernel and user segments and a TSS, and an IDT that catches
/// every CPU exception.
pub fn init_cpu() {
    // SAFETY: called once, from kernel_main, on the only CPU running,
    // with interrupts disabled (the loader leaves them so).
    unsafe {
        gdt::init();
        idt::init();
    }
}

/// Raises `int3`, whose handler says where it came from and returns:
/// the one exception that round-trips in this slice.
pub fn breakpoint() {
    let before = idt::breakpoints();
    // SAFETY: int3 only raises vector 3, whose handler returns.
    unsafe { asm!("int3", options(nomem, nostack)) };
    assert_eq!(idt::breakpoints(), before + 1, "the breakpoint's handler did not run");
}

/// The frame pointer, for a backtrace - which reads 8-byte frame
/// records (symbols::walk). i686's are two 4-byte words, so a walk here
/// would read nonsense: 0, which ends it at once, until the walk takes
/// the width (k175-5b).
#[inline(always)]
pub fn frame_pointer() -> u64 {
    0
}

/// This CPU's number. One CPU in this slice; GS will say (k175-5b).
pub fn cpu() -> usize {
    0
}

/// Whether this CPU accepts interrupts now (EFLAGS.IF).
pub fn interrupts_enabled() -> bool {
    let flags: u32;
    // SAFETY: reading EFLAGS has no side effects.
    unsafe { asm!("pushfd", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & (1 << 9) != 0
}

pub fn disable_interrupts() -> bool {
    let were_enabled = interrupts_enabled();
    // SAFETY: cli only changes EFLAGS.IF.
    unsafe { asm!("cli", options(nomem, nostack)) };
    were_enabled
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

/// Interrupts on: no device or timer is set up to send any (k175-5b),
/// so nothing comes but what the IDT catches as unexpected.
pub fn enable_interrupts() {
    // SAFETY: the IDT has an entry for every vector by the time anyone
    // calls this.
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Enables interrupts and sleeps until one arrives (`sti` holds them
/// back for one more instruction, so none slips in before `hlt`).
pub fn wait_for_interrupt() {
    // SAFETY: as enable_interrupts; hlt only waits.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// The idle loop's halt: called with interrupts masked, returning with
/// them still masked - as x86_64's.
pub fn halt_masked() {
    // SAFETY: as wait_for_interrupt; cli again after the wake.
    unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
}

/// The PC keeps DMA coherent with the caches: nothing to do.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {}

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

pub fn timer_stop_ticks() {
    timer::stop_ticks();
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    crate::watchdog::ticking();
}

/// CPU `cpu` going offline or back (K256): one CPU, nothing to move.
pub fn cpu_leaving(_cpu: usize) {}

pub fn cpu_back(_cpu: usize) {}

/// No CPU is switched off when offline here (K256), as on LoongArch.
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

/// RDRAND and RDSEED: x86_64's use of them, k175-5b's here (with
/// CPUID's answer read in 32-bit mode). None until then: the generator
/// is seeded from what else it has.
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none yet (k175-5b)"
}

/// Programs: k175-5b's `int 0x80` with the argument block (abi's
/// 32-bit convention). Nothing enters user mode in this slice.
pub mod syscall {
    /// What the entry pushes under a thread's kernel stack top: the
    /// CPU's interrupt frame from ring 3 (ss, esp, eflags, cs, eip) and
    /// the error code's place, five words and one - kept a multiple of 16.
    pub const ENTRY_STACK_GAP: u64 = 32;

    pub fn set_kernel_stack(top: u64) {
        super::gdt::set_kernel_stack(top);
    }

    /// Drops to ring 3 at `entry`: k175-5b's.
    ///
    /// # Safety
    /// As on the other CPUs.
    pub unsafe fn enter_user(_entry: u64, _stack: u64, _first: u64, _second: u64, _step: bool) -> ! {
        super::k175_5b!("entering user mode (int 0x80's return path)")
    }
}

/// Stops the other CPUs: there are none yet.
pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: cli and hlt touch no memory; this CPU simply stops.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// A line for a PCI pin wired to `gsi` (K14): none until the I/O APIC
/// is driven (k175-5b).
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
