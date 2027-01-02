//! PowerPC64 little-endian (K171): the eighth architecture - on QEMU's
//! pseries with a POWER9 (`-M pseries -cpu power9`), a logical partition
//! under a hypervisor (kernel64::ppc64 says what that means here).
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions and the vectors (entry.rs),
//! what the firmware says (firmware.rs), a console (the hypervisor's
//! vty, H_PUT_TERM_CHAR), interrupts (traps.rs), the radix MMU (mmu.rs,
//! paging.rs's `Format::Radix`), the timebase and the decrementer,
//! context switches, threads, programs (the problem state, `sc`, their
//! faults and signals, their FP/VMX/VSX registers on first use);
//! switching off through RTAS. XICS takes the interrupts (an IPI to
//! itself is the boot's check). Since k171-2 the vty's input and the PCI
//! host bridge; since k171-3 the other CPUs (smp.rs: RTAS's start-cpu,
//! XICS IPIs, each CPU its own PID and decrementer). Not yet: XIVE. Where the shared kernel asks for those,
//! the answers here say "not yet" rather than pretend.
//!
//! The kernel runs in supervisor state (MSR[PR] clear, [HV] the
//! hypervisor's) with translation on through radix quadrant 3; a program
//! in problem state through quadrant 0. SPRG0 holds this CPU's area
//! (traps.rs), SPRG1 is the vectors' scratch; in the kernel r13 is the
//! area too, in a program its thread pointer.

pub mod context;
mod controller;
pub mod energy;
mod entry;
pub mod firmware;
mod hv;
pub mod mmu;
/// The PCI host bridge, PAPR's (k171-2): configuration through RTAS,
/// DMA through its TCE table.
pub mod pci;
pub mod rtas;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
mod traps;
pub mod vty;
/// The hardware watchdog (K223): none - the stubs every port without one
/// shares (`arch/watchdog_none.rs`). Not aarch64/watchdog.rs, which this
/// port took when it began: k223-arm-1 made that AArch64's real one (SBSA's
/// watchdog, pseudo-NMIs) and moved the stubs (gaps-1).
#[path = "../watchdog_none.rs"]
pub mod watchdog;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::ppc64::{hcall, msr, KERNEL_BASE, RELOCATED_VECTORS};

/// The console's vty, from the firmware (0 before: QEMU then takes the
/// lowest vty, which is the console).
static TERMINAL: AtomicU64 = AtomicU64::new(0);

/// The console: the hypervisor's vty, named by the firmware's stdout.
/// Always true: an hcall needs nothing set up.
pub fn init_early_console(terminal: u64) -> bool {
    TERMINAL.store(terminal, Ordering::Relaxed);
    true
}

pub fn console_write(text: &str) {
    hv::put_terminal(TERMINAL.load(Ordering::Relaxed), text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    hv::put_terminal(TERMINAL.load(Ordering::Relaxed), bytes);
}

/// Every write is done when the hcall returns: always empty.
pub fn console_empty() -> bool {
    true
}

pub fn console_room() -> bool {
    console_empty()
}

/// No transmit interrupt (K22), as on s390x.
pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// The vectors copied to both places (physical 0 and 0x4000, entry.rs),
/// this CPU's area in SPRG0, interrupts in little-endian (H_SET_MODE's
/// ILE) and at 0xC000_0000_0000_4000 with translation on (its AIL 3),
/// and the process table registered.
pub fn init_cpu() {
    // SAFETY: once, on the only CPU running, before any interrupt.
    unsafe { traps::init(0) };
    let start = &raw const entry::vector_block;
    // SAFETY: the block is in the image; the two destinations are
    // physical 0 and 0x4000, reached in real mode at the direct map's
    // addresses, and nothing of the kernel's is there (the firmware,
    // quiesced, is done with it; boot_powerpc64.rs keeps it out of the
    // allocator).
    unsafe {
        for destination in [KERNEL_BASE, RELOCATED_VECTORS] {
            core::ptr::copy_nonoverlapping(start, destination as *mut u8, kernel64::ppc64::VECTOR_BLOCK as usize);
            mmu::code_written(destination as *const u8, kernel64::ppc64::VECTOR_BLOCK as usize);
        }
    }
    let little = hv::set_mode(1, hcall::MODE_LITTLE_ENDIAN);
    let relocated = hv::set_mode(hcall::AIL_3, hcall::MODE_ADDRESS_TRANSLATION);
    let table = mmu::register();
    INIT_RESULTS.store((little as u64 & 0xFFFF) | (relocated as u64 & 0xFFFF) << 16 | (table as u64 & 0xFFFF) << 32, Ordering::Relaxed);
}

static INIT_RESULTS: AtomicU64 = AtomicU64::new(0);

/// What the three hcalls of `init_cpu` answered: little-endian
/// interrupts, AIL 3, the process table (0 each: done).
pub fn init_results() -> (i16, i16, i16) {
    let word = INIT_RESULTS.load(Ordering::Relaxed);
    (word as i16, (word >> 16) as i16, (word >> 32) as i16)
}

/// Raises a program interrupt (`trap`) with a known value in 31
/// registers and checks they all come back: the whole interrupt path
/// round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 31 registers were changed by an interrupt that should have restored them all");
}

fn msr_now() -> u64 {
    let value: u64;
    // SAFETY: reads the MSR.
    unsafe { asm!("mfmsr {}", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

pub fn interrupts_enabled() -> bool {
    msr_now() & msr::EE != 0
}

/// MSR[EE] off; whether it was on. `mtmsrd` with L=1 changes only EE
/// and RI, so the read and the write need nothing in between kept.
pub fn disable_interrupts() -> bool {
    let old = msr_now();
    // SAFETY: only EE changes (RI stays set).
    unsafe { asm!("mtmsrd {}, 1", in(reg) msr::RI, options(nomem, nostack, preserves_flags)) };
    old & msr::EE != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: sets EE (and RI); the vectors handle what then arrives.
    unsafe { asm!("mtmsrd {}, 1", in(reg) msr::RI | msr::EE, options(nomem, nostack, preserves_flags)) };
}

/// No frame-pointer record to walk: ELFv2 frames are chained through r1
/// (the back chain), with the return address in the caller's frame, not
/// a pair two words from a frame pointer (symbols.rs, `walk`). So 0: a
/// backtrace gives the place and LR, as on MIPS.
#[inline(always)]
pub fn frame_pointer() -> u64 {
    0
}

/// This CPU's number: its area's.
pub fn cpu() -> usize {
    traps::area().cpu.load(Ordering::Relaxed) as usize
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

/// CPU `cpu` is going offline (K256): nothing to move, as on s390x.
pub fn cpu_leaving(_cpu: usize) {}

/// CPU `cpu` is back (K256). Nothing to move back.
pub fn cpu_back(_cpu: usize) {}

/// s390x's answers (K256): no CPU is switched off when offline.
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
    // A console polled from the tick (vty.rs, when its interrupt was
    // refused) needs the tick while idle too.
    if vty::polled() {
        return;
    }
    timer::stop_ticks();
    // No ticks, no beats: not watched while idle (K223).
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    crate::watchdog::ticking();
}

/// POWER9's `darn` gives random numbers: its conditioned 64-bit form
/// (L=1), u64::MAX meaning "none this time" - asked a few times.
pub fn hardware_random() -> Option<u64> {
    for _ in 0..10 {
        let value: u64;
        // SAFETY: reads the CPU's random number generator.
        unsafe { asm!(".machine power9", "darn {}, 1", out(reg) value, options(nomem, nostack, preserves_flags)) };
        if value != u64::MAX {
            return Some(value);
        }
    }
    None
}

pub fn hardware_random_name() -> &'static str {
    "darn"
}

/// No I/O ports.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: the kernel's half of the port contract's step 6. The entry
/// to the problem state goes through traps.rs's `enter_user_frame`.
pub mod syscall {
    /// The ELFv2 frame header: a function stores its return address at
    /// 16 bytes above its stack pointer, in its caller's frame - so a
    /// program's `_start`, or a new thread's first function, gets 32
    /// bytes below the top of its stack, as from a caller. A multiple
    /// of 16.
    pub const ENTRY_STACK_GAP: u64 = kernel64::ppc64::elfv2::FRAME_HEADER;

    pub fn set_kernel_stack(top: u64) {
        super::traps::set_kernel_stack(top);
    }

    /// Drops to the problem state at `entry`, with stack pointer `stack`,
    /// two arguments for `_start` in r3 and r4, r12 the entry (ELFv2's
    /// global entry computes the TOC from it) and r13 the thread's
    /// pointer. Every other register is zero, so nothing of the kernel's
    /// leaks to the program; its FP, VMX and VSX registers are not the
    /// CPU's until it uses them. `step` is never asked for here: STEP
    /// answers UnknownCall on PowerPC64.
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "PowerPC64 cannot single-step a program yet");
        let top = super::traps::kernel_stack();
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        super::context::forget_units();
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::traps::enter_user_frame(top, entry, stack, first, second, crate::threads::pointer()) }
    }
}

/// The idle loop's halt: H_CEDE, which sets MSR[EE] and gives the CPU
/// to the hypervisor until an interrupt is pending - taken as soon as
/// the call returns, with EE on. One already pending ends it at once.
/// So it returns with interrupts on, as MIPS's.
pub fn halt_masked() {
    hv::call(hcall::CEDE, [0; 6]);
}

/// Lets interrupts in and sleeps until one is pending: the same.
pub fn wait_for_interrupt() {
    hv::call(hcall::CEDE, [0; 6]);
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub timer_hz: u64,
}

/// pseries's DMA is coherent with the caches: a barrier orders memory
/// before the device is told.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("sync", options(nostack, preserves_flags)) };
}

/// Starts the decrementer ticking at the firmware's timebase rate, and
/// lets every XICS priority in (H_CPPR 0xFF). Interrupts stay masked.
/// None if the firmware gave no rate.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(timebase_hz: u64) -> Option<Interrupts> {
    // SAFETY: the caller's promises are `init`'s.
    if timebase_hz == 0 || !unsafe { timer::init(timebase_hz) } {
        return None;
    }
    hv::call(hcall::CPPR, [hcall::XICS_ALL, 0, 0, 0, 0, 0]);
    Some(Interrupts { timer_hz: timebase_hz })
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);
static IPIS: AtomicU64 = AtomicU64::new(0);
static DEVICE: AtomicU64 = AtomicU64::new(0);

/// Device interrupts taken: the vty's (k171-2).
pub fn device_interrupts() -> u64 {
    DEVICE.load(Ordering::Relaxed)
}

/// The decrementer's interrupt. Then the scheduler may take the CPU
/// (`interrupt_done`), as on the other CPUs.
fn decrementer() {
    crate::interrupts::handler_entered_for(kernel64::irqtime::Source::Timer);
    crate::tracing::point(abi::trace::kind::INTERRUPT, kernel64::ppc64::vector::DECREMENTER);
    timer::on_interrupt();
    if cpu() == 0 {
        vty::poll();
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// An external interrupt: asked of XICS (H_XIRR) until none is left,
/// each ended (H_EOI). An IPI's source is cleared first (H_IPI to this
/// CPU's own server back to "none", 0xFF), and once ended it is a poke
/// (smp.rs); any other source is one nothing asked for.
fn external() {
    crate::interrupts::handler_entered_for(kernel64::irqtime::Source::Other);
    let server = smp::server(cpu());
    let mut poked = false;
    loop {
        let (result, [xirr, ..]) = hv::call(hcall::XIRR, [0; 6]);
        let source = (xirr & 0xFF_FFFF) as u32;
        if result != hcall::SUCCESS || source == 0 {
            break;
        }
        crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(source));
        if source == hcall::XICS_IPI {
            hv::call(hcall::IPI, [server, hcall::XICS_ALL, 0, 0, 0, 0]);
            IPIS.fetch_add(1, Ordering::Relaxed);
            poked = true;
        } else if vty::is_source(source) {
            DEVICE.fetch_add(1, Ordering::Relaxed);
            vty::interrupt();
        } else if pci::message(source) {
            DEVICE.fetch_add(1, Ordering::Relaxed);
        } else {
            UNEXPECTED.fetch_add(1, Ordering::Relaxed);
            kprintln!("[irq] unexpected interrupt from XICS source {source:#x}");
        }
        hv::call(hcall::EOI, [xirr, 0, 0, 0, 0, 0]);
    }
    if poked {
        smp::ipi_arrived();
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// s390x's checks (mod.rs there): a switch keeps every register it
/// must; interrupts keep every register; masked means masked - and an
/// IPI to this CPU arrives through XICS.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 18 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 18 registers, none changed");

    let changed = traps::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 29 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 29 registers, none changed");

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

    // An IPI to this CPU: masked, it waits; unmasked, it is taken.
    let server = u64::from(firmware::said().server);
    let before = IPIS.load(Ordering::Relaxed);
    disable_interrupts();
    let (sent, _) = hv::call(hcall::IPI, [server, 0, 0, 0, 0, 0]);
    let start = timer::counter();
    while timer::milliseconds_since(start) < 2 {
        core::hint::spin_loop();
    }
    let early = IPIS.load(Ordering::Relaxed) - before;
    enable_interrupts();
    let mut spins = 0u32;
    while IPIS.load(Ordering::Relaxed) == before && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let ipis = IPIS.load(Ordering::Relaxed) - before;
    assert!(sent == hcall::SUCCESS, "H_IPI answered {sent}");
    assert!(early == 0, "an IPI arrived while interrupts were masked");
    assert!(ipis == 1, "{ipis} IPIs arrived for the one sent");
    kprintln!("[selftest] XICS: an IPI to server {server} waited while masked, then arrived once through H_XIRR, ended by H_EOI");

    let unexpected = UNEXPECTED.load(Ordering::Relaxed);
    assert!(unexpected == 0, "{unexpected} interrupts arrived that nothing asked for");
}

pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good: interrupts off, the decrementer far off, a
/// loop (H_CEDE would let interrupts in).
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        timer::quiet();
        core::hint::spin_loop();
    }
}

/// What the kernel can say about the CPU: its version, and the
/// firmware's rate for the timebase.
pub struct Report {
    pub pvr: u32,
    pub timebase_hz: u64,
}

impl Report {
    /// POWER9 is 0x004E, POWER10 0x0080 (the version's high half).
    pub fn name(&self) -> &'static str {
        match self.pvr >> 16 {
            0x004E => "POWER9",
            0x0080 => "POWER10",
            0x004B | 0x004C | 0x004D => "POWER8",
            _ => "a POWER CPU",
        }
    }
}

pub fn report() -> Report {
    let said = firmware::said();
    Report { pvr: said.pvr, timebase_hz: said.timebase_hz }
}

/// Deliberate faults, for checking the trap entry's reports. Only built
/// with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// `blr` (0x4e800020), stored as data, which is not runnable.
    #[used]
    static mut DATA: [u32; 1] = [0x4E80_0020];

    pub fn execute_data() {
        let address = core::hint::black_box(&raw const DATA as *const ());
        kprintln!("[test] the data is at {:#x}", address as u64);
        // SAFETY: none - this is meant to fault.
        let code: extern "C" fn() = unsafe { core::mem::transmute(address) };
        code();
    }

    /// An address no table maps, in quadrant 3.
    pub fn page_fault() -> u64 {
        let address = (kernel64::ppc64::KERNEL_BASE | 0x7000_0000_0000) as *const u64;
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

/// A line for a PCI pin wired to `gsi` (K14): no PCI here yet.
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
