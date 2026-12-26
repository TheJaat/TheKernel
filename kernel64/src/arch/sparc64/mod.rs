//! SPARC64 (K173): the eighth architecture, first step - on QEMU's
//! sun4u (an UltraSPARC-IIi) under OpenBIOS (kernel64::sparc64 says what
//! the kernel takes from both).
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions, the trap table, the register
//! windows' spill and fill, and the TLB miss handler (entry.rs); the MMU
//! (mmu.rs); a console (the 16550 on the EBus, reached physically);
//! traps into Rust (traps.rs); %tick and TICK_CMPR as the timer;
//! context switches, threads - on one CPU; switching off through
//! OpenBIOS (firmware.rs). Not yet (k173-5): programs (user mode, the
//! trap from a program's windows, system calls), device interrupts
//! (sun4u's interrupt vectors), PCI.
//!
//! Registers with a meaning of the kernel's choosing: none. %g6 and %g7,
//! which the SPARC ABI leaves to the system, are not used yet.

pub mod context;
pub mod energy;
mod controller;
mod entry;
mod firmware;
pub mod mmu;
/// PCI Express through ECAM: AArch64's code, as LoongArch and MIPS use
/// it. sun4u has no ECAM (its Sabre bridge is configured through its own
/// registers), so nothing here starts it yet.
#[path = "../aarch64/pci.rs"]
pub mod pci;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
/// The hardware watchdog (K223): none, as on AArch64 - the same stubs.
#[path = "../aarch64/watchdog.rs"]
pub mod watchdog;
mod traps;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::sparc64::{asi, pstate, trap, UART};

pub use firmware::{cpu_node, find_device, property, property_u32, set as firmware_set};

// ---- the console: the 16550, physically ----------------------------------

/// The 16550's registers, by offset from UART.
const THR: u64 = 0;
const IER: u64 = 1;
const FCR: u64 = 2;
const LCR: u64 = 3;
const MCR: u64 = 4;
const LSR: u64 = 5;
const LSR_THRE: u8 = 0x20;
const LSR_TEMT: u8 = 0x40;

fn uart_read(register: u64) -> u8 {
    let value: u8;
    // SAFETY: a register of the 16550, reached physically, uncached.
    unsafe { asm!("lduba [{a}] {asi}, {v}", a = in(reg) UART + register, v = out(reg) value, asi = const asi::PHYS_BYPASS_EC_E, options(nostack, preserves_flags)) };
    value
}

fn uart_write(register: u64, value: u8) {
    // SAFETY: as `uart_read`.
    unsafe { asm!("stba {v}, [{a}] {asi}", a = in(reg) UART + register, v = in(reg) value, asi = const asi::PHYS_BYPASS_EC_E, options(nostack, preserves_flags)) };
}

/// The console: the 16550 OpenBIOS has set up already (its own console
/// is the same port); FIFOs on, no interrupts. No device tree: false,
/// "not named by a tree".
pub fn init_early_console(_serial: Option<kernel64::devicetree::Serial>) -> bool {
    uart_write(IER, 0);
    uart_write(FCR, 0x07);
    uart_write(LCR, 0x03);
    uart_write(MCR, 0x03);
    false
}

fn put(byte: u8) {
    while uart_read(LSR) & LSR_THRE == 0 {
        core::hint::spin_loop();
    }
    uart_write(THR, byte);
}

pub fn console_write(text: &str) {
    console_write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    for &byte in bytes {
        if byte == b'\n' {
            put(b'\r');
        }
        put(byte);
    }
}

pub fn console_empty() -> bool {
    uart_read(LSR) & LSR_TEMT != 0
}

/// No transmit interrupt (K22), as on MIPS: as `console_empty`.
pub fn console_room() -> bool {
    console_empty()
}

pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

// ---- the CPU ------------------------------------------------------------

unsafe extern "C" {
    static trap_table: u8;
}

/// The kernel's trap table in (OpenBIOS's kept, for `power-off`), and
/// the TLB's unlocked TTEs forgotten - OpenBIOS's, which its handler
/// made and the kernel's never would.
pub fn init_cpu() {
    let table = &raw const trap_table as u64;
    let old: u64;
    // SAFETY: reading TBA.
    unsafe { asm!("rdpr %tba, {}", out(reg) old, options(nomem, nostack, preserves_flags)) };
    firmware::keep_trap_table(old);
    // SAFETY: the table is in the image, under locked TTEs; interrupts
    // are off (since the first instruction).
    unsafe { asm!("wrpr {}, 0, %tba", in(reg) table, options(nomem, nostack, preserves_flags)) };
    mmu::init();
}

/// How many TTEs the first instructions locked for the image.
pub fn locked_ttes() -> u64 {
    entry::LOCKED_TTES.load(Ordering::Relaxed)
}

pub fn trap_table_address() -> u64 {
    &raw const trap_table as u64
}

/// Raises `ta 1` with a known value in 19 registers and checks they all
/// come back: the whole trap path round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 19 registers were changed by a trap that should have restored them all");
}

fn read_pstate() -> u64 {
    let value: u64;
    // SAFETY: reading PSTATE.
    unsafe { asm!("rdpr %pstate, {}", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

pub fn interrupts_enabled() -> bool {
    read_pstate() & pstate::IE != 0
}

/// Interrupts off; whether they were on. `wrpr` with an xor: PSTATE is
/// read, then written - nothing can come between with IE clear after.
pub fn disable_interrupts() -> bool {
    let old = read_pstate();
    if old & pstate::IE != 0 {
        // SAFETY: only IE changes.
        unsafe { asm!("wrpr {}, {ie}, %pstate", in(reg) old, ie = const pstate::IE, options(nomem, nostack, preserves_flags)) };
    }
    old & pstate::IE != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: sets IE; the trap table handles what then arrives.
    unsafe { asm!("wrpr {}, 0, %pstate", in(reg) read_pstate() | pstate::IE, options(nomem, nostack, preserves_flags)) };
}

/// No frame records to walk: SPARC's callers are in the register
/// windows, spilled only when the CPU runs out (`flushw` would put them
/// on the stack). So 0: a backtrace gives the place, and no walk.
#[inline(always)]
pub fn frame_pointer() -> u64 {
    0
}

/// The only CPU.
pub fn cpu() -> usize {
    0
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

/// MIPS's answers (K256): one CPU, never switched off.
pub fn cpu_leaving(_cpu: usize) {}

pub fn cpu_back(_cpu: usize) {}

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
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    crate::watchdog::ticking();
}

/// No random numbers from the CPU.
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: k173-5's. Until then the user checks are not run on SPARC64
/// (boot_sparc64.rs), and nothing reaches this.
pub mod syscall {
    pub const ENTRY_STACK_GAP: u64 = 16;

    pub fn set_kernel_stack(_top: u64) {}

    /// # Safety
    /// Never called yet (see the module).
    pub unsafe fn enter_user(_entry: u64, _stack: u64, _first: u64, _second: u64, _step: bool) -> ! {
        panic!("no programs on SPARC64 yet (k173-5)")
    }
}

/// Interrupts taken, of any kind, for the idle's wait.
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// The idle loop's halt: interrupts on, then the CPU spins until one
/// has been taken. The UltraSPARC-IIi has no instruction that sleeps
/// until an interrupt; QEMU runs the spin.
pub fn halt_masked() {
    let before = TAKEN.load(Ordering::Relaxed);
    enable_interrupts();
    while TAKEN.load(Ordering::Relaxed) == before {
        core::hint::spin_loop();
    }
}

pub fn wait_for_interrupt() {
    halt_masked();
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub timer_hz: u64,
}

/// No DMA yet; ordering memory before a device is told is `membar`.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("membar #Sync", options(nostack, preserves_flags)) };
}

/// %tick's rate, from the CPU's `clock-frequency` (boot_sparc64.rs reads
/// it while the firmware still answers).
static TICK_HZ: AtomicU64 = AtomicU64::new(0);

pub fn set_tick_hz(hz: u64) {
    TICK_HZ.store(hz, Ordering::Relaxed);
}

/// Starts the timer. No device interrupts yet (controller.rs).
/// Interrupts stay masked. None if the rate is not known.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(_machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    let hz = TICK_HZ.load(Ordering::Relaxed);
    if hz == 0 {
        return None;
    }
    // SAFETY: the caller's promises are `init`'s.
    unsafe { timer::init(hz) };
    Some(Interrupts { timer_hz: hz })
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// Device interrupts taken: none yet.
pub fn device_interrupts() -> u64 {
    0
}

/// An interrupt at `level` (1-15): the tick compare's at 14; any other is
/// one nothing asked for. Then the scheduler may take the CPU
/// (`interrupt_done`), as on the other CPUs.
fn interrupt(level: u64) {
    TAKEN.fetch_add(1, Ordering::Relaxed);
    let tick = level == trap::TICK_LEVEL;
    crate::interrupts::handler_entered_for(if tick { kernel64::irqtime::Source::Timer } else { kernel64::irqtime::Source::Other });
    crate::tracing::point(abi::trace::kind::INTERRUPT, level);
    if tick {
        timer::on_interrupt();
    } else {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        // The level's pending bit, cleared, so that it does not come back.
        // SAFETY: clears one SOFTINT bit.
        unsafe { asm!("wr %g0, {}, %asr21", in(reg) 1u64 << level, options(nomem, nostack, preserves_flags)) };
        kprintln!("[irq] unexpected interrupt at level {level}");
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// MIPS's checks (mod.rs there): a switch keeps every register it must;
/// interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 13 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 13 registers, none changed");

    let changed = traps::interrupted(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 19 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 19 registers, none changed");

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

/// Stops this CPU for good: interrupts off, a spin.
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        core::hint::spin_loop();
    }
}

/// What the kernel can say about the CPU: VER (who made it, which part,
/// its windows and trap levels), and %tick's rate.
pub struct Report {
    pub ver: u64,
    pub tick_hz: u64,
}

pub fn report() -> Report {
    let ver: u64;
    // SAFETY: reading VER.
    unsafe { asm!("rdpr %ver, {}", out(reg) ver, options(nomem, nostack, preserves_flags)) };
    Report { ver, tick_hz: timer::frequency() }
}

/// OpenBIOS's tree is read through its client interface, not handed
/// over flat: no device tree here.
pub fn device_tree(_physical: u64) -> Option<&'static [u8]> {
    None
}

/// Deliberate faults, for checking the trap path's reports.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    /// The image's window has no permissions (its TTEs are writable).
    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault, where it can.
        unsafe { address.write_volatile(0xBAD) };
    }

    pub fn execute_data() {}

    pub fn page_fault() -> u64 {
        let address = 0xFFFF_F000_0000_0000u64 as *const u64;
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

/// A line for a PCI pin wired to `gsi` (K14): not here.
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
